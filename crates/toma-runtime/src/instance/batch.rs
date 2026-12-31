//! One host-driven page of independent deliveries. No detached tasks or implicit retries.
use super::{Cancellation, InstanceCursor, InstancePool, QueuedEvent};
use futures_util::{StreamExt, stream};
use std::future::ready;
use std::sync::atomic::{AtomicU64, Ordering};

// Process-local correlation only. Never log event IDs or durable cursor values.
static NEXT_BATCH: AtomicU64 = AtomicU64::new(1);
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
        let batch = NEXT_BATCH.fetch_add(1, Ordering::Relaxed);
        log::debug!(target: "toma::scheduler",
            "batch={batch} event=scan_started limit={scan_limit} resumed={}", after.is_some());
        let page = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.queued_events(store,scope,after,scan_limit) => result,
        }.inspect_err(|err| {
            let (level,code) = crate::diagnostics::failure(err);
            log::log!(target: "toma::scheduler",level,"batch={batch} event=scan_failed code={code}");
        })?;
        let parallelism = max_in_flight.min(self.limits.max_live_per_tenant);
        log::debug!(target: "toma::scheduler",
            "batch={batch} event=scan_ready queued={} requested={max_in_flight} tenant_limit={} parallelism={parallelism} more={}",
            page.events.len(), self.limits.max_live_per_tenant, page.next.is_some());
        let items: Vec<_> = stream::iter(page.events.into_iter().enumerate())
            .take_while(|_| ready(!cancel.is_cancelled()))
            .map(|(index, event)| async move {
                let item = index + 1;
                log::trace!(target: "toma::scheduler",
                    "batch={batch} item={item} event=delivery_started revision={}", event.revision);
                let result = self
                    .deliver_event(store, &event.key, event.revision, &event.event_id, cancel)
                    .await
                    .map(|wake| BatchDelivery {
                        run_id: wake.report.id,
                        revision: wake.state.revision(),
                        run_result: wake.report.output.map(|_| ()),
                    });
                match &result {
                    Ok(delivery) => log::debug!(target: "toma::scheduler",
                        "batch={batch} item={item} run={} event=delivery_committed revision={} status={}",
                        delivery.run_id, delivery.revision,
                        delivery.run_result.as_ref().err().map_or("ok", |e| crate::diagnostics::failure(e).1)),
                    Err(err) => {
                        let (level, code) = crate::diagnostics::failure(err);
                        log::log!(target: "toma::scheduler", level,
                            "batch={batch} item={item} event=delivery_failed code={code}");
                    }
                }
                BatchItem { event, result }
            })
            .buffer_unordered(parallelism)
            .collect()
            .await;
        let cancelled = cancel.is_cancelled();
        log::debug!(target: "toma::scheduler",
            "batch={batch} event=batch_finished attempts={} cancelled={cancelled} next={}",
            items.len(), if cancelled { "rescan" } else if page.next.is_some() { "page" } else { "wait" });
        Ok(BatchReport {
            items,
            cancelled,
            next: if cancelled { None } else { page.next },
        })
    }
}
