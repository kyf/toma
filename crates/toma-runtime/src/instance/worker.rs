//! In-process wakeups. The host owns the future and supplies its stop token.
use super::{BatchReport, Cancellation, InstanceCursor, InstancePool};
use toma_core::{Error, Result, Scope};
use toma_scheduler::{EventInbox, WakeListener, event_channel};
use toma_storage::{InstanceIndex, MAX_SCAN_LIMIT};

/// A single consumer of coalesced wakeups for an authenticated scope.
/// No implicit polling, retry loop or background task.
pub struct EventWorker<'a> {
    pool: &'a InstancePool<'a>,
    store: &'a dyn InstanceIndex,
    scope: Scope,
    listener: WakeListener,
    scan_limit: usize,
    max_in_flight: usize,
    pass: Pass,
}

enum Pass {
    Waiting,
    Scanning(Option<InstanceCursor>),
}

impl InstancePool<'_> {
    /// Pair this store and scope with a local consumer. Enqueue through the returned
    /// inbox to notify it. The first pass finds events committed before registration.
    pub fn event_worker<'a>(
        &'a self,
        store: &'a dyn InstanceIndex,
        scope: Scope,
        scan_limit: usize,
        max_in_flight: usize,
    ) -> Result<(EventInbox<'a>, EventWorker<'a>)> {
        if !(1..=MAX_SCAN_LIMIT).contains(&scan_limit)
            || !(1..=MAX_SCAN_LIMIT).contains(&max_in_flight)
        {
            return Err(Error::InvalidInput);
        }
        let (inbox, listener) = event_channel(store, &scope)?;
        Ok((
            inbox,
            EventWorker {
                pool: self,
                store,
                scope,
                listener,
                scan_limit,
                max_in_flight,
                pass: Pass::Waiting,
            },
        ))
    }
}

impl EventWorker<'_> {
    /// Wait for work, then dispatch one bounded page. Keep calling even after empty
    /// pages. None means the producers are gone and outstanding scans have drained.
    /// Cancel via the token and await completion before dropping the worker.
    pub async fn next_batch(&mut self, cancel: &Cancellation) -> Result<Option<BatchReport>> {
        let after = match &self.pass {
            Pass::Scanning(cursor) => cursor.as_ref(),
            Pass::Waiting => {
                log::trace!(target: "toma::scheduler", "event=worker_waiting");
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        log::debug!(target: "toma::scheduler", "event=worker_stopped reason=cancelled");
                        return Err(Error::Cancelled)
                    },
                    ready = self.listener.wait() => if !ready {
                        log::debug!(target: "toma::scheduler", "event=worker_stopped reason=drained");
                        return Ok(None)
                    },
                }
                log::debug!(target: "toma::scheduler", "event=worker_awake");
                self.pass = Pass::Scanning(None);
                None
            }
        };
        // Retain the current position on discovery error. No report is silently skipped.
        let report = self
            .pool
            .dispatch_batch(
                self.store,
                &self.scope,
                after,
                self.scan_limit,
                self.max_in_flight,
                cancel,
            )
            .await?;
        self.pass = if report.cancelled {
            Pass::Scanning(None)
        } else if let Some(cursor) = &report.next {
            Pass::Scanning(Some(cursor.clone()))
        } else {
            Pass::Waiting
        };
        Ok(Some(report))
    }
}
