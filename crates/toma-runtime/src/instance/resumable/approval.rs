//! A private WriteRun store bound to one exact ToolLoop snapshot.
//! A normal RunStore cannot see or dispatch an embedded approval.
use super::{BoundLoop, Cancellation, InstancePool, now_ms};
use crate::{ApprovalDecision, SegmentOptions, WriteRun};
use async_trait::async_trait;
use std::sync::OnceLock;
use toma_core::{Action, Error, EventKind, Reply, Result, RunStatus, Scope, ToolCall, Turn};
use toma_storage::{
    InstanceKey, LoopChange, LoopPhase, LoopState, LoopStore, RunKey, RunPhase, RunState, RunStore,
    Transition, WriteIntent,
};
use toma_tool::WriteTool;

/// Short-lived host binding. Consume it for one operation, then reload
/// the parent. Only an explicit resume can dispatch or reconcile a write.
pub struct LoopApproval<'a, T>(ApprovalSlot<'a, T>);

struct ApprovalSlot<'a, T> {
    bound: BoundLoop<'a>,
    // If this handle won the reservation, the receipt must compare against
    // that precise successor, never an arbitrary later reload.
    reservation: OnceLock<LoopState>,
    store: &'a dyn LoopStore,
    key: &'a RunKey,
    tool: &'a T,
    cancel: &'a Cancellation,
}

impl InstancePool<'_> {
    /// Bind an explicitly selected write tool to the exact reviewed proposal.
    /// The model's call ID is only for conversation correlation. The host
    /// supplies a separate durable operation ID at submission.
    pub async fn loop_approval<'a, T: WriteTool>(
        &'a self,
        store: &'a dyn LoopStore,
        key: &'a RunKey,
        reviewed: &LoopState,
        tool: &'a T,
        cancel: &'a Cancellation,
    ) -> Result<LoopApproval<'a, T>> {
        if !reviewed.belongs_to(key)? {
            return Err(Error::Denied);
        }
        if !matches!(reviewed.phase(), LoopPhase::Ready | LoopPhase::WaitingWrite) {
            return Err(Error::InvalidTransition);
        }
        let bound = self
            .bind_loop(store, key, reviewed.revision(), reviewed.phase(), cancel)
            .await?;
        if &bound.state != reviewed {
            return Err(Error::Conflict);
        }
        if bound.state.steps() >= bound.max_steps {
            return Err(Error::StepLimit);
        }
        let slot = ApprovalSlot {
            bound,
            reservation: OnceLock::new(),
            store,
            key,
            tool,
            cancel,
        };
        slot.check_proposal()?;
        let run = slot.run()?;
        if let Some(write) = reviewed.pending_write() {
            run.authorize(key, write.intent())?;
        }
        Ok(LoopApproval(slot))
    }
}

impl<T: WriteTool> ApprovalSlot<'_, T> {
    fn current(&self) -> &LoopState {
        self.reservation.get().unwrap_or(&self.bound.state)
    }

    fn check_live(&self, intent: &WriteIntent) -> Result<()> {
        self.check_proposal()?;
        self.run()?.authorize(self.key, intent)?;
        self.bound
            .root
            .authorize(self.key, self.cancel, self.bound.expires_at_ms)
    }

    async fn dispatch(&self, intent: &WriteIntent) -> Result<RunState> {
        let root = &self.bound.root;
        // A handle may have been held across a cancellation or withdrawal.
        if self.store.load_loop(self.key).await?.as_ref() != Some(&self.bound.state) {
            return Err(Error::Conflict);
        }
        if root.loop_plan(self.store).await? != *self.bound.state.plan() {
            return Err(Error::Denied);
        }
        self.check_live(intent)?;
        self.run()?
            .resume_checked(self.key, self.cancel, root.control.deadline(), || {
                self.check_proposal()?;
                root.authorize(self.key, self.cancel, self.bound.expires_at_ms)
            })
            .await
    }

    fn run(&self) -> Result<WriteRun<'_, T>> {
        let root = &self.bound.root;
        root.pool.runtime.write_run(
            root.session.agent,
            &root.template().version,
            self,
            self.tool,
        )
    }

    fn check_proposal(&self) -> Result<&ToolCall> {
        let root = &self.bound.root;
        root.authorize(self.key, self.cancel, self.bound.expires_at_ms)?;
        let Some(Turn::Assistant(Reply::Call(call))) = self.bound.state.history().last() else {
            return Err(Error::InvalidTransition);
        };
        if self.tool.name() != call.name {
            return Err(Error::Denied);
        }
        let proposal = Action::CallTool(call.clone());
        if !root
            .pool
            .runtime
            .policies
            .iter()
            .all(|p| p.allows(self.key.scope(), &proposal))
        {
            return Err(Error::Denied);
        }
        Ok(call)
    }
}

impl<T: WriteTool> LoopApproval<'_, T> {
    /// Submit only the model's exact arguments, decoded as T::Input. The
    /// approval may expire earlier than the parent, never later.
    pub async fn submit(self, operation: &str, expires_at_ms: u64) -> Result<RunState> {
        let slot = &self.0;
        if slot.bound.state.phase() != LoopPhase::Ready {
            return Err(Error::InvalidTransition);
        }
        if expires_at_ms > slot.bound.expires_at_ms {
            return Err(Error::Denied);
        }
        let call = slot.check_proposal()?;
        let input: T::Input =
            serde_json::from_value(call.arguments.clone()).map_err(|_| Error::InvalidInput)?;
        if serde_json::to_value(&input).map_err(|_| Error::InvalidInput)? != call.arguments {
            return Err(Error::InvalidInput);
        }
        slot.run()?
            .submit(slot.key, operation, input, expires_at_ms)
            .await
    }

    /// The reviewer must be authenticated by the host. The decision is
    /// committed only if the entire parent and nested state are still current.
    pub async fn decide(
        self,
        reviewer: &Scope,
        decision: ApprovalDecision,
        allowed: impl FnOnce(&Scope, &RunKey, &WriteIntent, ApprovalDecision) -> bool,
    ) -> Result<RunState> {
        let slot = &self.0;
        InstanceKey::validate_scope(reviewer).map_err(|_| Error::Denied)?;
        let write = slot
            .bound
            .state
            .pending_write()
            .ok_or(Error::InvalidTransition)?;
        slot.run()?
            .decide(slot.key, &write, reviewer, decision, allowed)
            .await
    }

    /// Approved may win the single write reservation. Reconciling only
    /// queries a receipt, even when the previous process exited before I/O.
    /// A successful call may still be Reconciling. Reload on any uncertainty.
    pub async fn resume(self) -> Result<RunState> {
        let slot = &self.0;
        let state = &slot.bound.state;
        let write = state.pending_write().ok_or(Error::InvalidTransition)?;
        let event = match write.phase() {
            RunPhase::Approved => EventKind::WriteRequested,
            RunPhase::Reconciling => EventKind::WriteLookupRequested,
            _ => return Err(Error::InvalidTransition),
        };
        let root = &slot.bound.root;
        let runtime = root.pool.runtime;
        let mut journal = runtime.open_journal(
            root.session.agent,
            slot.key.scope(),
            SegmentOptions {
                previews: None,
                control: Some(&root.control),
                checkpoint: Some(state),
            },
        );
        journal.step += 1;
        let result = if runtime.audit.is_some() && journal.audit.is_none() {
            Err(Error::Denied)
        } else {
            journal.record(event);
            slot.dispatch(write.intent()).await
        };
        journal.record(EventKind::Ended(match &result {
            Ok(_) => RunStatus::Paused,
            Err(Error::Cancelled) => RunStatus::Cancelled,
            Err(Error::Timeout) => RunStatus::TimedOut,
            Err(_) => RunStatus::Failed,
        }));
        let result = result?;
        slot.check_live(result.intent())?;
        Ok(result)
    }

    /// Cancel a waiting or approved request before a write reservation exists.
    pub async fn withdraw(self) -> Result<RunState> {
        let slot = &self.0;
        let write = slot
            .bound
            .state
            .pending_write()
            .ok_or(Error::InvalidTransition)?;
        slot.run()?.withdraw(slot.key, &write).await
    }
}

#[async_trait]
impl<T: WriteTool> RunStore for ApprovalSlot<'_, T> {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>> {
        if key != self.key {
            return Err(Error::Denied);
        }
        Ok(self.current().pending_write())
    }

    async fn commit(
        &self,
        key: &RunKey,
        expected: u64,
        transition: Transition,
    ) -> Result<RunState> {
        let prior = self.load(key).await?;
        if prior.as_ref().map_or(0, RunState::revision) != expected {
            return Err(Error::Conflict);
        }
        let intent = match &transition {
            Transition::Submit(intent) => intent,
            _ => prior.as_ref().ok_or(Error::InvalidTransition)?.intent(),
        };
        // A reviewer or observer may have revoked authority synchronously.
        self.check_live(intent)?;
        if matches!(
            transition,
            Transition::Submit(_) | Transition::Approve { .. } | Transition::ReserveWrite
        ) && now_ms()? >= intent.expires_at_ms
        {
            return Err(Error::Timeout);
        }
        let change = match transition {
            Transition::ReserveWrite => LoopChange::ReserveWrite {
                max_steps: self.bound.max_steps,
                expires_at_ms: self.bound.expires_at_ms,
            },
            Transition::Complete { receipt } => LoopChange::ConfirmWrite { receipt },
            transition => LoopChange::WriteApproval {
                transition,
                max_steps: self.bound.max_steps,
                expires_at_ms: self.bound.expires_at_ms,
            },
        };
        let current = self.current();
        let reserve = matches!(change, LoopChange::ReserveWrite { .. });
        let saved = self
            .store
            .change_loop(key, Some(current), change.clone())
            .await?;
        // Reject a substituted acknowledgement before granting dispatch rights.
        if saved != LoopState::advance(key, Some(current), Some(current), change)? {
            return Err(Error::Storage);
        }
        let nested = saved.pending_write().ok_or(Error::Storage)?;
        if reserve {
            self.reservation.set(saved).map_err(|_| Error::Conflict)?;
        }
        Ok(nested)
    }
}
