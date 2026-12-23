//! Sleep between turns. No automatic replay of an interrupted in-flight turn.
use super::InstancePool;
use crate::Cancellation;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;
use toma_core::{Error, Reply, Result, RunReport, Turn};
use toma_storage::{
    Exchange, InstanceCommand, InstanceKey, InstancePhase, InstanceState, InstanceStore,
};

fn now_ms() -> Result<u64> {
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

impl InstancePool<'_> {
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
        store
            .change_instance(
                key,
                0,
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
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let old = store.load_instance(key).await?.ok_or(Error::Denied)?;
        if !old.belongs_to(key)? {
            return Err(Error::Denied);
        }
        if old.revision() != expected {
            return Err(Error::Conflict);
        }
        if old.phase() != InstancePhase::Sleeping {
            return Err(Error::InvalidTransition);
        }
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
        for pair in old
            .history()
            .iter()
            .skip(old.history().len().saturating_sub(max_pairs))
        {
            root.session.turns.push(Turn::User(pair.user.clone()));
            root.session
                .turns
                .push(Turn::Assistant(Reply::Final(pair.answer.clone())));
        }
        root.control.check(key.scope())?;
        let claimed = store
            .change_instance(key, expected, InstanceCommand::Claim)
            .await?;
        if claimed.phase() != InstancePhase::Processing
            || !claimed.belongs_to(key)?
            || claimed.revision() != expected.checked_add(1).ok_or(Error::Storage)?
            || claimed.name() != old.name()
            || claimed.version() != old.version()
            || claimed.expires_at_ms() != old.expires_at_ms()
            || claimed.remaining() != old.remaining()
            || claimed.max_pairs() != old.max_pairs()
            || claimed.history() != old.history()
        {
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
        let saved = store
            .change_instance(key, claimed.revision(), park(exchange))
            .await;
        match saved {
            Ok(state) => Ok(WakeReport { state, report }),
            Err(error @ (Error::ContextLimit | Error::InvalidInput)) if report.output.is_ok() => {
                // A result too large or lossy to persist is not delivered. The spent
                // steps are still charged without adding a partial exchange.
                store
                    .change_instance(key, claimed.revision(), park(None))
                    .await?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Permanently close an idle identity and remove its conversation from the current snapshot.
    pub async fn close_sleeping(
        &self,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
    ) -> Result<InstanceState> {
        let old = store.load_instance(key).await?.ok_or(Error::Denied)?;
        if !old.belongs_to(key)? {
            return Err(Error::Denied);
        }
        if old.revision() != expected {
            return Err(Error::Conflict);
        }
        let template = self
            .templates
            .get(&super::TemplateId::new(old.name(), old.version())?)
            .ok_or(Error::Denied)?;
        if !(template.allowed)(key.scope(), None) {
            return Err(Error::Denied);
        }
        store
            .change_instance(key, expected, InstanceCommand::Close)
            .await
    }
}
