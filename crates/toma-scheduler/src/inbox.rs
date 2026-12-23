//! Wake a single consumer only after an event has been committed.
//! The signal is an in-memory hint. Durable work remains in the underlying store.
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::mpsc::{self, error::TrySendError};
use toma_core::{Error, Result, Scope};
use toma_storage::{InstanceCommand, InstanceKey, InstanceState, InstanceStore};

/// A scoped view of a trusted store for host-side enqueue operations.
/// Use the runtime for template checks and authorization as with any InstanceStore.
#[derive(Clone)]
pub struct EventInbox<'s> {
    store: &'s dyn InstanceStore,
    scope: Arc<Scope>,
    tx: mpsc::Sender<()>,
}

/// One pending signal is sufficient: each signal starts a scan from the beginning.
pub struct WakeListener(mpsc::Receiver<()>);

/// Start with one signal so a new worker also discovers pre-existing work.
/// No runtime task is created. The caller owns and polls the listener.
pub fn event_channel<'s>(
    store: &'s dyn InstanceStore,
    scope: &Scope,
) -> Result<(EventInbox<'s>, WakeListener)> {
    InstanceKey::validate_scope(scope)?;
    let (tx, rx) = mpsc::channel(1);
    let inbox = EventInbox {
        store,
        scope: Arc::new(scope.clone()),
        tx,
    };
    inbox.request_scan()?;
    Ok((inbox, WakeListener(rx)))
}

impl EventInbox<'_> {
    /// Coalesce wakeups. A full channel already guarantees another pass.
    /// Call after a write on a different connection or when capacity has returned.
    pub fn request_scan(&self) -> Result<()> {
        match self.tx.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Closed(())) => Err(Error::Unavailable),
        }
    }

    /// A closed listener does not prevent durable enqueue. Start a new worker to recover.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    fn check(&self, key: &InstanceKey) -> Result<()> {
        if key.scope() != self.scope.as_ref() {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

impl WakeListener {
    /// False only when all senders are gone and all outstanding signals were consumed.
    pub async fn wait(&mut self) -> bool {
        self.0.recv().await.is_some()
    }
}

#[async_trait]
impl InstanceStore for EventInbox<'_> {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        self.check(key)?;
        self.store.load_instance(key).await
    }

    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        self.check(key)?;
        let enqueue = matches!(change, InstanceCommand::Enqueue { .. });
        let state = self.store.change_instance(key, expected, change).await?;
        if enqueue {
            // Never report an already committed enqueue as failed if the consumer exited.
            let _ = self.request_scan();
        }
        Ok(state)
    }
}
