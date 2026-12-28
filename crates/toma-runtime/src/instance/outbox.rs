//! Delivery into a durable inbox, never a model call or a writable tool.
use super::{AgentTemplate, Cancellation, InstanceCursor, InstancePool, discovery::page_keys};
use toma_core::{Error, Result, Scope};
use toma_storage::{
    InstanceIndex, InstanceKey, InstanceState, OutboxCommand, OutboxGuard, OutboxState,
    OutboxStatus, OutboxStore, TemplateId,
};

/// A discovery hint only. Always reauthorize the transfer through flush_event.
pub struct StagedEvent {
    pub key: InstanceKey,
    pub event_id: String,
    pub expires_at_ms: u64,
}

pub struct StagedPage {
    pub events: Vec<StagedEvent>,
    pub next: Option<InstanceCursor>,
}

/// An attempted transfer. A storage error may mean the commit response was lost.
/// Consult outbox_status with this same ID before deciding what to do next.
pub struct FlushItem {
    pub event: StagedEvent,
    pub result: Result<OutboxStatus>,
}

/// One bounded page of transfers. No event bodies or model output.
pub struct FlushReport {
    pub items: Vec<FlushItem>,
    /// Attempts whose details were withheld after loss of access.
    pub denied: usize,
    /// When cancelled, discard progress and rescan from the beginning.
    pub cancelled: bool,
    pub next: Option<InstanceCursor>,
}

struct Candidate<'a> {
    event: StagedEvent,
    template: &'a AgentTemplate,
}

impl InstancePool<'_> {
    /// Scan at most 64 provisioned recipients and return the oldest pending
    /// ID per recipient. Keep expired entries visible for terminal settlement.
    pub async fn staged_events<S: OutboxStore + InstanceIndex>(
        &self,
        store: &S,
        scope: &Scope,
        after: Option<&InstanceCursor>,
        limit: usize,
    ) -> Result<StagedPage> {
        let (candidates, next) = self.staged_candidates(store, scope, after, limit).await?;
        let events = candidates
            .into_iter()
            .filter(|c| (c.template.allowed)(scope, None))
            .map(|c| c.event)
            .collect();
        Ok(StagedPage { events, next })
    }

    /// Transfer the oldest staged event per recipient on one page in key order.
    /// Each transfer is a separate transaction. Never retries or calls a model.
    /// Cancellation stops new attempts and awaits the current one. If the future
    /// is dropped its last commit may be unknown. Reconcile using the original ID.
    pub async fn flush_batch<S: OutboxStore + InstanceIndex>(
        &self,
        store: &S,
        scope: &Scope,
        after: Option<&InstanceCursor>,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<FlushReport> {
        let (candidates, next) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            page = self.staged_candidates(store, scope, after, limit) => page?,
        };
        let mut attempts = Vec::with_capacity(candidates.len());
        for Candidate { event, template } in candidates {
            if cancel.is_cancelled() {
                break;
            }
            let result = self.flush_event(store, &event.key, &event.event_id).await;
            attempts.push((FlushItem { event, result }, template));
        }
        // A later transfer may have suspended while an earlier grant was revoked.
        let total = attempts.len();
        let items: Vec<_> = attempts
            .into_iter()
            .filter(|(item, template)| {
                item.result != Err(Error::Denied) && (template.allowed)(scope, None)
            })
            .map(|(item, _)| item)
            .collect();
        let cancelled = cancel.is_cancelled();
        Ok(FlushReport {
            denied: total - items.len(),
            items,
            cancelled,
            next: if cancelled { None } else { next },
        })
    }

    async fn staged_candidates<S: OutboxStore + InstanceIndex>(
        &self,
        store: &S,
        scope: &Scope,
        after: Option<&InstanceCursor>,
        limit: usize,
    ) -> Result<(Vec<Candidate<'_>>, Option<InstanceCursor>)> {
        let (keys, next) = page_keys(store, scope, after, limit).await?;
        let mut candidates = Vec::new();
        for key in keys {
            let recipient = store.load_instance(&key).await?.ok_or(Error::Storage)?;
            if !recipient.belongs_to(&key)? {
                return Err(Error::Storage);
            }
            let target = TemplateId::new(recipient.name(), recipient.version())?;
            let Some(template) = self.templates.get(&target) else {
                continue;
            };
            if !(template.allowed)(scope, None) {
                continue;
            }
            let saved = Self::matching_outbox(store, &key, &recipient).await;
            // Recheck before disclosing either the event or an outbox error.
            if (template.allowed)(scope, None)
                && let Some(state) = saved?
                && let Some((id, expires_at_ms)) = state.pending().next()
            {
                candidates.push(Candidate {
                    template,
                    event: StagedEvent {
                        key,
                        event_id: id.to_owned(),
                        expires_at_ms,
                    },
                });
            }
        }
        Ok((candidates, next))
    }

    async fn recipient(&self, store: &dyn OutboxStore, key: &InstanceKey) -> Result<InstanceState> {
        let recipient = store.load_instance(key).await?.ok_or(Error::Denied)?;
        if !recipient.belongs_to(key)? || !self.template_allows_root(key.scope(), &recipient)? {
            return Err(Error::Denied);
        }
        Ok(recipient)
    }

    async fn read_outbox(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
    ) -> Result<Option<OutboxState>> {
        let recipient = self.recipient(store, key).await?;
        let saved = Self::matching_outbox(store, key, &recipient).await;
        if !self.template_allows_root(key.scope(), &recipient)? {
            return Err(Error::Denied);
        }
        saved
    }

    // Fetch private outbox data only after checking the recipient. A transfer
    // between reads can give us a receipt newer than the initial inbox.
    async fn matching_outbox(
        store: &dyn OutboxStore,
        key: &InstanceKey,
        recipient: &InstanceState,
    ) -> Result<Option<OutboxState>> {
        let saved = store.load_outbox(key).await?;
        if let Some(ref outbox) = saved
            && !outbox.belongs_to(key, recipient)?
        {
            let latest = store.load_instance(key).await?.ok_or(Error::Storage)?;
            if latest.revision() <= recipient.revision()
                || latest.name() != recipient.name()
                || latest.version() != recipient.version()
                || !outbox.belongs_to(key, &latest)?
            {
                return Err(Error::Storage);
            }
        }
        Ok(saved)
    }

    /// Discover staged IDs and deadlines after a restart. Expired entries
    /// remain pending until explicitly flushed or withdrawn.
    pub async fn pending_outbox(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
    ) -> Result<Vec<(String, u64)>> {
        Ok(self
            .read_outbox(store, key)
            .await?
            .iter()
            .flat_map(|state| {
                state
                    .pending()
                    .map(|(id, expires)| (id.to_owned(), expires))
            })
            .collect())
    }

    /// Query a stable host ID after a lost commit response.
    pub async fn outbox_status(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
        id: &str,
    ) -> Result<Option<OutboxStatus>> {
        Ok(self
            .read_outbox(store, key)
            .await?
            .and_then(|state| state.status(id)))
    }

    async fn commit_outbox(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
        id: &str,
        prepare: impl FnOnce(&InstanceState, OutboxGuard) -> Result<OutboxCommand>,
    ) -> Result<OutboxStatus> {
        let recipient = self.recipient(store, key).await?;
        let target = TemplateId::new(recipient.name(), recipient.version())?;
        let allowed = self
            .templates
            .get(&target)
            .ok_or(Error::Denied)?
            .allowed
            .clone();
        let change = prepare(&recipient, Box::new(move |scope| allowed(scope, None)))?;
        let state = store.change_outbox(key, change).await?;
        if !self.template_allows_root(key.scope(), &recipient)? {
            return Err(Error::Denied);
        }
        state.status(id).ok_or(Error::Storage)
    }

    /// Save an event for a provisioned instance even when the inbox is busy.
    /// The deadline limits admission to the inbox, not subsequent execution.
    pub async fn stage_event(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
        id: &str,
        input: &str,
        expires_at_ms: u64,
    ) -> Result<OutboxStatus> {
        self.commit_outbox(store, key, id, |r, guard| {
            OutboxCommand::stage(key, r, id, input, expires_at_ms, guard)
        })
        .await
    }

    /// Try one delivery. Full leaves it pending. A repeated transfer returns
    /// the original receipt even after the consumer has processed the message.
    pub async fn flush_event(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
        id: &str,
    ) -> Result<OutboxStatus> {
        self.commit_outbox(store, key, id, |r, guard| {
            OutboxCommand::transfer(key, r, id, guard)
        })
        .await
    }

    /// Only withdraw an undelivered outbox item. An enqueued message is now
    /// controlled by the recipient's ordinary inbox lifecycle.
    pub async fn withdraw_staged_event(
        &self,
        store: &dyn OutboxStore,
        key: &InstanceKey,
        id: &str,
    ) -> Result<OutboxStatus> {
        self.commit_outbox(store, key, id, |r, guard| {
            OutboxCommand::withdraw(key, r, id, guard)
        })
        .await
    }
}
