//! One host-driven page of independent deliveries. No detached tasks or implicit retries.
use super::{Cancellation, InstanceCursor, InstancePool, QueuedEvent};
use futures_util::{StreamExt, stream};
use std::future::ready;
use toma_core::{Error, Result, Scope};
use toma_storage::{InstanceIndex, MAX_SCAN_LIMIT};

/// Committed turn metadata. Neither conversation history nor model output is retained here.
pub struct BatchDelivery {
    /// Local runtime ID. Combine with the producer alias when correlating audit events.
    pub run_id: u64,
    pub revision: u64,
    /// A stored failure is distinct from failure to acquire or commit the turn.
    pub run_result: Result<()>,
}

pub struct BatchItem {
    pub event: QueuedEvent,
    /// On error, read the durable status before making any further decision.
    pub result: Result<BatchDelivery>,
}

pub struct BatchReport {
    /// Attempts in completion order. Some items may have failed independently.
    pub items: Vec<BatchItem>,
    /// When cancelled, abandon the cursor and rescan for unclaimed events.
    pub cancelled: bool,
    pub next: Option<InstanceCursor>,
}

impl InstancePool<'_> {
    /// Discover at most one page and await all started deliveries, including cleanup.
    /// Use the token and await this future. Dropping it can leave in-flight claims
    /// in Processing. Only the host decides when to begin the next batch.
    pub async fn dispatch_batch(
        &self,
        store: &dyn InstanceIndex,
        scope: &Scope,
        after: Option<&InstanceCursor>,
        scan_limit: usize,
        max_in_flight: usize,
        cancel: &Cancellation,
    ) -> Result<BatchReport> {
        if !(1..=MAX_SCAN_LIMIT).contains(&max_in_flight) {
            return Err(Error::InvalidInput);
        }
        let page = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = self.queued_events(store,scope,after,scan_limit) => result?,
        };
        let parallelism = max_in_flight.min(self.limits.max_live_per_tenant);
        let items = stream::iter(page.events)
            .take_while(|_| ready(!cancel.is_cancelled()))
            .map(|event| async move {
                let result = self
                    .deliver_event(store, &event.key, event.revision, &event.event_id, cancel)
                    .await
                    .map(|wake| BatchDelivery {
                        run_id: wake.report.id,
                        revision: wake.state.revision(),
                        run_result: wake.report.output.map(|_| ()),
                    });
                BatchItem { event, result }
            })
            .buffer_unordered(parallelism)
            .collect()
            .await;
        let cancelled = cancel.is_cancelled();
        Ok(BatchReport {
            items,
            cancelled,
            next: if cancelled { None } else { page.next },
        })
    }
}
