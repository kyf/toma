//! Sleep between turns. No automatic replay of an interrupted in-flight turn.
use super::InstancePool;
use crate::Cancellation;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;
use toma_core::{Error, Reply, Result, RunReport, Scope, Turn};
use toma_storage::{
    Exchange, InstanceCommand, InstanceKey, InstancePhase, InstanceState, InstanceStore,
};

pub(super) fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Timeout)?
        .as_millis()
        .try_into()
        .map_err(|_| Error::Timeout)
}

/// A completed checkpoint transaction. Inspect report.output for the actual run outcome.
pub struct WakeReport {
    pub state: InstanceState,
    pub report: RunReport,
}

enum Trigger<'a> {
    Direct(&'a str),
    Event(&'a str),
}

impl InstancePool<'_> {
    // Validate the whole receipt. A matching revision alone cannot establish
    // which event, outcome, budget or review was committed. Claims have their
    // own allocation-free comparison via InstanceState::is_claim_of.
    async fn commit_instance(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        old: Option<&InstanceState>,
        command: InstanceCommand,
    ) -> Result<InstanceState> {
        let revision = old.map_or(0, InstanceState::revision);
        let expected = InstanceState::advance(key, old, revision, command.clone())?;
        let saved = store.change_instance(key, revision, command).await?;
        if saved != expected {
            return Err(Error::Storage);
        }
        if !self.template_allows_root(key.scope(), &saved)? {
            return Err(Error::Denied);
        }
        Ok(saved)
    }

    /// Check the pinned template and authorized scope before persisting a sleeping identity.
    pub async fn create_sleeping(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        name: &str,
        version: &str,
    ) -> Result<InstanceState> {
        let lifetime: u64 = self
            .limits
            .lifetime
            .as_millis()
            .try_into()
            .map_err(|_| Error::Timeout)?;
        if lifetime == 0 {
            return Err(Error::Config(
                "durable lifetime must be at least 1 ms".into(),
            ));
        }
        let expires_at_ms = now_ms()?.checked_add(lifetime).ok_or(Error::Timeout)?;
        let _admitted = self.spawn(key.scope().clone(), name, version)?;
        self.commit_instance(
            store,
            key,
            None,
            InstanceCommand::Create {
                name: name.into(),
                version: version.into(),
                expires_at_ms,
                steps: self.limits.tree_steps,
                max_pairs: self.limits.max_pairs,
            },
        )
        .await
    }

    /// Execute one turn at the supplied sleeping revision. Persist the consumed budget
    /// and only successful exchanges before returning. A cancelled wait on *this*
    /// future may leave Processing. Use the token and await cleanup when possible.
    pub async fn wake(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
        input: &str,
        cancel: &Cancellation,
    ) -> Result<WakeReport> {
        self.wake_inner(store, key, expected, Trigger::Direct(input), cancel)
            .await
    }

    /// Save a host-identified input without running the model. On a conflict, inspect
    /// the existing delivery status instead of assigning a fresh ID to a retry.
    pub async fn enqueue_event(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
        id: &str,
        input: &str,
    ) -> Result<InstanceState> {
        let old = self.authorized_state(store, key, expected).await?;
        if old.expires_at_ms() <= now_ms()? {
            return Err(Error::Timeout);
        }
        self.commit_instance(store, key, Some(&old), InstanceCommand::enqueue(id, input)?)
            .await
    }

    /// Claim the named event at its queued revision and run only its persisted input.
    /// A claimed event is never automatically dispatched a second time.
    pub async fn deliver_event(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
        id: &str,
        cancel: &Cancellation,
    ) -> Result<WakeReport> {
        self.wake_inner(store, key, expected, Trigger::Event(id), cancel)
            .await
    }

    async fn wake_inner(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
        trigger: Trigger<'_>,
        cancel: &Cancellation,
    ) -> Result<WakeReport> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let old = self.authorized_state(store, key, expected).await?;
        let (input, claim) = match (trigger, old.phase()) {
            (Trigger::Direct(input), InstancePhase::Sleeping) => (input, InstanceCommand::Claim),
            (Trigger::Event(id), InstancePhase::Queued) => {
                let (stored, input) = old.pending_event().ok_or(Error::Storage)?;
                if stored != id {
                    return Err(Error::Conflict);
                }
                (input, InstanceCommand::ClaimEvent { id: id.into() })
            }
            _ => return Err(Error::InvalidTransition),
        };
        if old.remaining() == 0 {
            return Err(Error::StepLimit);
        }
        let mut root = self.spawn(key.scope().clone(), old.name(), old.version())?;
        let left = old
            .expires_at_ms()
            .checked_sub(now_ms()?)
            .filter(|ms| *ms > 0)
            .ok_or(Error::Timeout)?;
        let expires = Instant::now()
            .checked_add(Duration::from_millis(left))
            .ok_or(Error::Timeout)?;
        let tree = Arc::get_mut(&mut root.control.tree).ok_or(Error::Unavailable)?;
        tree.deadline = tree.deadline.min(expires);
        tree.remaining = old.remaining().min(self.limits.tree_steps).into();
        tree.cancel = cancel.clone();
        let max_pairs = old.max_pairs().min(self.limits.max_pairs);
        root.session.max_pairs = max_pairs;
        for (index, pair) in old
            .history()
            .iter()
            .enumerate()
            .skip(old.history().len().saturating_sub(max_pairs))
        {
            let session = &mut root.session;
            session.history.turns.push(Turn::User(pair.user.clone()));
            if self.persist_tools && self.runtime.supports_replay(session.agent) {
                let steps = old.tool_steps(index).ok_or(Error::Storage)?;
                // Never load steps for a tool outside this template, even if the
                // scoped runtime has such a tool. send_turn rechecks grants.
                if steps.iter().all(|step| match step {
                    Turn::Assistant(Reply::Call(c)) => {
                        session.agent.definition.tools.contains(&c.name)
                    }
                    Turn::ToolResult { .. } => true,
                    _ => false,
                }) {
                    session.history.turns.extend_from_slice(steps);
                }
            }
            session
                .history
                .turns
                .push(Turn::Assistant(Reply::Final(pair.answer.clone())));
            session.history.record(vec![]);
        }
        root.control.check(key.scope())?;
        // A default ToolLoop always starts a user turn by offering its tools.
        // An unavailable binding must not consume an event or a sleeping turn.
        // Never run a custom strategy speculatively to predict its first action.
        if root.session.agent.strategy.is_none() {
            root.check_tool_bindings()?;
        }
        let claimed = store.change_instance(key, expected, claim).await?;
        if !claimed.is_claim_of(&old) {
            return Err(Error::Storage);
        }
        let report = root.send(input).await;
        let remaining = root.remaining_steps();
        let park = |exchange| InstanceCommand::Park {
            remaining,
            max_pairs,
            exchange,
        };
        let exchange = report.output.as_ref().ok().map(|answer| Exchange {
            user: input.into(),
            answer: answer.clone(),
        });
        let change = match exchange {
            Some(exchange) if self.persist_tools => {
                let steps = std::mem::take(&mut root.session.history).into_latest_model_steps();
                if steps.is_empty() {
                    park(Some(exchange))
                } else {
                    InstanceCommand::ParkWithTools {
                        remaining,
                        max_pairs,
                        exchange,
                        steps,
                    }
                }
            }
            other => park(other),
        };
        let saved = self
            .commit_instance(store, key, Some(&claimed), change)
            .await;
        match saved {
            Ok(state) => Ok(WakeReport { state, report }),
            Err(error @ (Error::ContextLimit | Error::InvalidInput)) if report.output.is_ok() => {
                // A result too large or lossy to persist is not delivered. The spent
                // steps are still charged without adding a partial exchange.
                self.commit_instance(store, key, Some(&claimed), park(None))
                    .await?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn template_allows_root(
        &self,
        scope: &Scope,
        state: &InstanceState,
    ) -> Result<bool> {
        let id = super::TemplateId::new(state.name(), state.version())?;
        Ok(self
            .templates
            .get(&id)
            .is_some_and(|template| (template.allowed)(scope, None)))
    }

    async fn authorized_state(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
    ) -> Result<InstanceState> {
        let old = store.load_instance(key).await?.ok_or(Error::Denied)?;
        if !old.belongs_to(key)? || !self.template_allows_root(key.scope(), &old)? {
            return Err(Error::Denied);
        }
        if old.revision() != expected {
            return Err(Error::Conflict);
        }
        Ok(old)
    }

    /// Close the identity, withdraw any unclaimed event and clear the current history.
    pub async fn close_sleeping(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
    ) -> Result<InstanceState> {
        let old = self.authorized_state(store, key, expected).await?;
        self.commit_instance(store, key, Some(&old), InstanceCommand::Close)
            .await
    }

    /// Terminal resolution only. The trusted host must verify reviewer permissions,
    /// fence the old worker and reconcile any side effects before confirming. Closing
    /// the snapshot cannot stop a running worker or undo an external operation.
    pub async fn close_interrupted(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        reviewed: &InstanceState,
        reviewer: &Scope,
        evidence: &str,
        confirm_stopped_and_reconciled: impl FnOnce(&Scope, &InstanceKey, &InstanceState, &str) -> bool,
    ) -> Result<InstanceState> {
        if reviewer.tenant != key.scope().tenant
            || !reviewed.belongs_to(key)?
            || [&reviewer.subject, &reviewer.session]
                .iter()
                .any(|v| v.trim().is_empty() || v.len() > 256 || v.chars().any(char::is_control))
        {
            return Err(Error::Denied);
        }
        if evidence.trim().is_empty()
            || evidence.len() > 256
            || evidence.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        let current = self
            .authorized_state(store, key, reviewed.revision())
            .await?;
        if &current != reviewed {
            return Err(Error::Conflict);
        }
        if current.phase() != InstancePhase::Processing {
            return Err(Error::InvalidTransition);
        }
        if !confirm_stopped_and_reconciled(reviewer, key, &current, evidence)
            || !self.template_allows_root(key.scope(), &current)?
        {
            return Err(Error::Denied);
        }
        self.commit_instance(
            store,
            key,
            Some(&current),
            InstanceCommand::CloseInterrupted {
                actor: reviewer.subject.clone(),
                evidence: evidence.into(),
                reviewed_at_ms: now_ms()?,
            },
        )
        .await
    }
}
