//! Bounded, host-driven discovery. Reading a page never claims an event.
use super::InstancePool;
use super::durable::now_ms;
use toma_core::{Error, Result, Scope};
use toma_storage::{InstanceIndex, InstanceKey, InstancePhase, InstanceRange};

/// In-process continuation bound to one exact authenticated scope. Keep it private.
#[derive(Clone)]
pub struct InstanceCursor(InstanceKey);

/// A hint, not an execution lease. Use the same ID and revision for delivery.
pub struct QueuedEvent {
    pub key: InstanceKey,
    pub event_id: String,
    pub revision: u64,
}

pub struct QueuedPage {
    pub events: Vec<QueuedEvent>,
    /// Even an empty page can have a continuation when candidates were filtered.
    pub next: Option<InstanceCursor>,
}

pub(super) async fn page_keys(
    store: &dyn InstanceIndex,
    scope: &Scope,
    after: Option<&InstanceCursor>,
    limit: usize,
) -> Result<(Vec<InstanceKey>, Option<InstanceCursor>)> {
    let range = InstanceRange::new(scope, after.map(|c| &c.0), limit)?;
    let mut keys = range.decode(store.instance_keys(&range).await?)?;
    let next = if keys.len() > limit {
        keys.truncate(limit);
        Some(InstanceCursor(keys.last().ok_or(Error::Storage)?.clone()))
    } else {
        None
    };
    Ok((keys, next))
}

impl InstancePool<'_> {
    /// Inspect at most 64 instances in one authenticated tenant, subject and session.
    /// The result can change concurrently. Start a fresh scan after reaching the end.
    pub async fn queued_events(
        &self,
        store: &dyn InstanceIndex,
        scope: &Scope,
        after: Option<&InstanceCursor>,
        limit: usize,
    ) -> Result<QueuedPage> {
        let (keys, next) = page_keys(store, scope, after, limit).await?;
        let mut events = Vec::new();
        for key in keys {
            let state = store.load_instance(&key).await?.ok_or(Error::Storage)?;
            if !state.belongs_to(&key)? {
                return Err(Error::Storage);
            }
            if state.phase() != InstancePhase::Queued
                || state.expires_at_ms() <= now_ms()?
                || !self.template_allows_root(scope, &state)?
            {
                continue;
            }
            let (id, _) = state.pending_event().ok_or(Error::Storage)?;
            events.push(QueuedEvent {
                key,
                event_id: id.into(),
                revision: state.revision(),
            });
        }
        Ok(QueuedPage { events, next })
    }
}
