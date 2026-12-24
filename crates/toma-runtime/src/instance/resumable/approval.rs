//! A private WriteRun store bound to one exact ToolLoop snapshot.
//! A normal RunStore cannot see or dispatch an embedded approval.
use super::{BoundLoop, Cancellation, InstancePool, now_ms};
use crate::{ApprovalDecision, WriteRun};
use async_trait::async_trait;
use toma_core::{Action, Error, Reply, Result, Scope, ToolCall, Turn};
use toma_storage::{
    InstanceKey, LoopChange, LoopPhase, LoopState, LoopStore, RunKey, RunState, RunStore,
    Transition, WriteIntent,
};
use toma_tool::WriteTool;

/// Short-lived host binding. Consume it on a decision, then reload the parent
/// loop to see its new revision. No write or lookup can be issued here.
pub struct LoopApproval<'a, T>(ApprovalSlot<'a, T>);

struct ApprovalSlot<'a, T> {
    bound: BoundLoop<'a>,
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
        Ok(self.bound.state.pending_write())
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
            Transition::ReserveWrite | Transition::Complete { .. } => return Err(Error::Denied),
            _ => prior.as_ref().ok_or(Error::InvalidTransition)?.intent(),
        };
        // The reviewer callback may have revoked access or cancelled the run.
        self.check_proposal()?;
        self.run()?.authorize(key, intent)?;
        self.bound
            .root
            .authorize(key, self.cancel, self.bound.expires_at_ms)?;
        if matches!(
            transition,
            Transition::Submit(_) | Transition::Approve { .. }
        ) && now_ms()? >= intent.expires_at_ms
        {
            return Err(Error::Timeout);
        }
        let saved = self
            .store
            .change_loop(
                key,
                Some(&self.bound.state),
                LoopChange::WriteApproval {
                    transition,
                    max_steps: self.bound.max_steps,
                    expires_at_ms: self.bound.expires_at_ms,
                },
            )
            .await?;
        saved.pending_write().ok_or(Error::Storage)
    }
}
