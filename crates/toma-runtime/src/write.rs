//! A durable single-write path. Only a winning reservation can call WriteTool::write.
use crate::{Agent, Cancellation, Runtime};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, sleep_until};
use toma_core::{Action, Error, Result, Scope, ToolCall};
use toma_storage::{RunKey, RunPhase, RunState, RunStore, Transition, WriteIntent};
use toma_tool::{WriteContext, WriteTool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Reject,
}

/// A binding to trusted host objects. Recreate with the same versions after restart.
pub struct WriteRun<'a, T> {
    runtime: &'a Runtime,
    agent: &'a Agent,
    definition_version: &'a str,
    store: &'a dyn RunStore,
    tool: &'a T,
}

impl Runtime {
    /// Write tools are explicitly supplied by the host and never exposed to the model.
    pub fn write_run<'a, T: WriteTool>(
        &'a self,
        agent: &'a Agent,
        definition_version: &'a str,
        store: &'a dyn RunStore,
        tool: &'a T,
    ) -> Result<WriteRun<'a, T>> {
        if !agent
            .definition
            .write_tools
            .iter()
            .any(|name| name == tool.name())
            || self.tools.contains_key(tool.name())
        {
            return Err(Error::Denied);
        }
        if definition_version.trim().is_empty() || tool.version().trim().is_empty() {
            return Err(Error::Config("missing write version".into()));
        }
        Ok(WriteRun {
            runtime: self,
            agent,
            definition_version,
            store,
            tool,
        })
    }
}

fn expired(intent: &WriteIntent) -> Result<bool> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Denied)?;
    Ok(now.as_millis() >= u128::from(intent.expires_at_ms))
}

impl<T: WriteTool> WriteRun<'_, T> {
    fn check_binding(&self, intent: &WriteIntent) -> Result<()> {
        if self.agent.definition.name != intent.agent
            || self.definition_version != intent.definition_version
            || self.tool.name() != intent.call.name
            || self.tool.version() != intent.tool_version
            || !self
                .agent
                .definition
                .write_tools
                .contains(&intent.call.name)
            || self.runtime.tools.contains_key(&intent.call.name)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(crate) fn authorize(&self, key: &RunKey, intent: &WriteIntent) -> Result<T::Input> {
        self.check_binding(intent)?;
        let input: T::Input = serde_json::from_value(intent.call.arguments.clone())
            .map_err(|_| Error::InvalidInput)?;
        if serde_json::to_value(&input).map_err(|_| Error::InvalidInput)? != intent.call.arguments {
            return Err(Error::InvalidInput);
        }
        let action = Action::CallTool(intent.call.clone());
        if !self
            .runtime
            .policies
            .iter()
            .all(|p| p.allows(key.scope(), &action))
            || !self.tool.authorize(key.scope(), &input)
        {
            return Err(Error::Denied);
        }
        Ok(input)
    }

    async fn load(&self, key: &RunKey) -> Result<RunState> {
        let state = self.store.load(key).await?.ok_or(Error::Denied)?;
        if !state.belongs_to(key)? {
            return Err(Error::Denied);
        }
        self.check_binding(state.intent())?;
        Ok(state)
    }

    /// Submit immutable, typed arguments. Use a stable host-selected operation ID.
    /// The deadline is Unix time in milliseconds. No external operation is issued here.
    pub async fn submit(
        &self,
        key: &RunKey,
        operation: &str,
        input: T::Input,
        expires_at_ms: u64,
    ) -> Result<RunState> {
        let intent = WriteIntent {
            agent: self.agent.definition.name.clone(),
            definition_version: self.definition_version.into(),
            tool_version: self.tool.version().into(),
            call: ToolCall {
                id: operation.into(),
                name: self.tool.name().into(),
                arguments: serde_json::to_value(input).map_err(|_| Error::InvalidInput)?,
            },
            expires_at_ms,
        };
        self.authorize(key, &intent)?;
        if expired(&intent)? {
            return Err(Error::Denied);
        }
        self.store.commit(key, 0, Transition::Submit(intent)).await
    }

    /// Consume the exact host-reviewed snapshot. The callback checks the authenticated
    /// reviewer's permission for this decision. Never populate it from a model response.
    pub async fn decide(
        &self,
        key: &RunKey,
        reviewed: &RunState,
        reviewer: &Scope,
        decision: ApprovalDecision,
        allowed: impl FnOnce(&Scope, &RunKey, &WriteIntent, ApprovalDecision) -> bool,
    ) -> Result<RunState> {
        if reviewer.tenant != key.scope().tenant
            || reviewer.subject.trim().is_empty()
            || reviewer.session.trim().is_empty()
            || !reviewed.belongs_to(key)?
        {
            return Err(Error::Denied);
        }
        let state = self.load(key).await?;
        if reviewed.revision() != state.revision() || reviewed.intent() != state.intent() {
            return Err(Error::Conflict);
        }
        if state.phase() != RunPhase::WaitingApproval {
            return Err(Error::InvalidTransition);
        }
        self.authorize(key, state.intent())?;
        if !allowed(reviewer, key, state.intent(), decision) {
            return Err(Error::Denied);
        }
        let actor = reviewer.subject.clone();
        let change = if expired(state.intent())? {
            Transition::Expire
        } else {
            match decision {
                ApprovalDecision::Approve => Transition::Approve { actor },
                ApprovalDecision::Reject => Transition::Reject { actor },
            }
        };
        self.store.commit(key, state.revision(), change).await
    }

    /// Withdraw a pending or approved operation before its reservation. A cancellation
    /// token only stops the current wait, it never withdraws a persisted approval.
    pub async fn withdraw(&self, key: &RunKey, reviewed: &RunState) -> Result<RunState> {
        if !reviewed.belongs_to(key)? {
            return Err(Error::Denied);
        }
        let state = self.load(key).await?;
        if reviewed.revision() != state.revision() || reviewed.intent() != state.intent() {
            return Err(Error::Conflict);
        }
        self.store
            .commit(key, state.revision(), Transition::Cancel)
            .await
    }

    /// A pending write is never replayed, even on cancellation, timeout or missing receipt.
    /// Reopen the same checkpoint and call resume to perform read-only reconciliation.
    pub async fn resume(&self, key: &RunKey, cancel: &Cancellation) -> Result<RunState> {
        let deadline = Instant::now() + Duration::from_millis(self.agent.definition.timeout_ms);
        self.resume_checked(key, cancel, deadline, || Ok(())).await
    }

    // The parent supplies a potentially tighter deadline and a live check
    // for the original proposal, including after the database reservation.
    pub(crate) async fn resume_checked(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        deadline: Instant,
        check: impl Fn() -> Result<()>,
    ) -> Result<RunState> {
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(Error::Cancelled),
            _=sleep_until(deadline)=>Err(Error::Timeout),
            result=self.execute(key,cancel,deadline,check)=>result,
        }
    }

    async fn execute(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        deadline: Instant,
        check: impl Fn() -> Result<()>,
    ) -> Result<RunState> {
        let state = self.load(key).await?;
        let input = self.authorize(key, state.intent())?;
        check()?;
        if matches!(
            state.phase(),
            RunPhase::WaitingApproval | RunPhase::Approved
        ) && expired(state.intent())?
        {
            return self
                .store
                .commit(key, state.revision(), Transition::Expire)
                .await;
        }
        let operation_id = key.operation_id(&state.intent().call)?;
        let context = WriteContext {
            scope: key.scope(),
            operation_id: &operation_id,
        };
        let ready = || {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            Ok(())
        };
        ready()?;
        let (revision, receipt) = match state.phase() {
            RunPhase::Approved => {
                let reserved = self
                    .store
                    .commit(key, state.revision(), Transition::ReserveWrite)
                    .await?;
                if !reserved.belongs_to(key)?
                    || reserved.phase() != RunPhase::Reconciling
                    || reserved.intent() != state.intent()
                    || reserved.actor() != state.actor()
                {
                    return Err(Error::Storage);
                }
                // Recheck after the storage await. Any uncertainty leaves the fence in place.
                let input = self.authorize(key, reserved.intent())?;
                check()?;
                if expired(reserved.intent())? {
                    return Err(Error::Denied);
                }
                ready()?;
                (reserved.revision(), self.tool.write(context, input).await?)
            }
            RunPhase::Reconciling => {
                check()?;
                ready()?;
                let Some(receipt) = self.tool.lookup(context, input).await? else {
                    return Ok(state);
                };
                (state.revision(), receipt)
            }
            _ => return Ok(state),
        };
        self.store
            .commit(key, revision, Transition::Complete { receipt })
            .await
    }
}
