//! Bind a single approved write to the host's live root instance.
use super::AgentInstance;
use std::time::Duration;
use tokio::time::Instant;
use toma_core::{Error, Result};
use toma_storage::{RunKey, RunPhase, RunStore};
use toma_tool::WriteTool;

impl AgentInstance<'_> {
    /// Consume one step on a fresh root and return only the phase. The host
    /// selects the operation and tool, and must keep checking request access.
    /// This does not create a write, approve one, or expose a receipt.
    pub async fn resume_write_once<T: WriteTool>(
        mut self,
        store: &dyn RunStore,
        key: &RunKey,
        tool: &T,
        allowed: impl Fn() -> bool,
    ) -> Result<RunPhase> {
        let session = &self.session;
        if &session.scope != key.scope()
            || self.control.lineage.len() != 1
            || !session.history.turns.is_empty()
            || session.agent.strategy.is_some()
        {
            return Err(Error::Denied);
        }
        let version = self.template().version.clone();
        let run = self
            .pool
            .runtime
            .write_run(session.agent, &version, store, tool)?;
        let control = &self.control;
        let deadline = control.deadline().min(
            Instant::now()
                .checked_add(Duration::from_millis(session.agent.definition.timeout_ms))
                .ok_or(Error::Timeout)?,
        );
        let check = || {
            if !allowed() {
                return Err(Error::Denied);
            }
            control.check_active(key.scope())?;
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            Ok(())
        };
        check()?;
        control.charge(key.scope())?;
        let state = run
            .resume_checked(key, &control.tree.cancel, deadline, check)
            .await?;
        drop(self._permit.take());
        check()?;
        if !state.belongs_to(key)? {
            return Err(Error::Storage);
        }
        run.authorize(key, state.intent())?;
        check()?;
        Ok(state.phase())
    }
}
