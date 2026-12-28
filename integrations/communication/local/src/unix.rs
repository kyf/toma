//! A one-byte pipe signal asks a scoped worker to scan. It carries no routing fields,
//! authority or event data. Durable state is always the source of truth.
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::net::unix::pipe::Receiver;
use toma_core::{Error, Result, Scope};
use toma_runtime::{Cancellation, EventInbox, FlushReport, InstanceCursor, InstancePool};
use toma_storage::{
    InstanceIndex, InstanceKey, InstanceState, InstanceStore, OutboxStatus, OutboxStore,
};

const SCAN: [u8; 1] = [1];

/// Best effort only. A successful send is not a delivery acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notification {
    Sent,
    Backpressure,
    Unavailable,
}

/// The enqueue already committed, even if the notification could not be sent.
/// Never retry an enqueue solely because a notification failed.
pub struct Enqueued {
    pub state: InstanceState,
    pub notification: Notification,
}

/// Notification is independent of the outcome of each transfer.
/// None means there was no visible admission receipt to signal.
pub struct FlushedBatch {
    pub report: FlushReport,
    pub notification: Option<Notification>,
}

pub struct UnixWakeSender {
    endpoint: PathBuf,
    scope: Scope,
}

impl UnixWakeSender {
    /// The endpoint must be assigned by a trusted host, never by a model.
    /// A missing receiver does not prevent durable enqueue.
    pub fn new(scope: Scope, endpoint: impl Into<PathBuf>) -> Result<Self> {
        InstanceKey::validate_scope(&scope)?;
        let endpoint = endpoint.into();
        if !endpoint.is_absolute() {
            return Err(Error::InvalidInput);
        }
        Ok(Self { endpoint, scope })
    }

    /// Reuse the normal instance authorization and revision checks. Make
    /// exactly one nonblocking notification attempt after a successful commit.
    pub async fn enqueue(
        &self,
        pool: &InstancePool<'_>,
        store: &dyn InstanceStore,
        key: &InstanceKey,
        expected: u64,
        event_id: &str,
        input: &str,
    ) -> Result<Enqueued> {
        if key.scope() != &self.scope {
            return Err(Error::Denied);
        }
        let state = pool
            .enqueue_event(store, key, expected, event_id, input)
            .await?;
        Ok(Enqueued {
            state,
            notification: self.request_scan(),
        })
    }

    /// Transfer a single page within the sender's fixed scope. Signal once if
    /// at least one visible receipt confirms admission, including a partial
    /// page stopped by cancellation. Reconcile unknown commits separately.
    pub async fn flush_batch<S: InstanceIndex + OutboxStore>(
        &self,
        pool: &InstancePool<'_>,
        store: &S,
        after: Option<&InstanceCursor>,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<FlushedBatch> {
        let report = pool
            .flush_batch(store, &self.scope, after, limit, cancel)
            .await?;
        let notification = report
            .items
            .iter()
            .any(|item| matches!(item.result, Ok(OutboxStatus::Enqueued { .. })))
            .then(|| self.request_scan());
        Ok(FlushedBatch {
            report,
            notification,
        })
    }

    /// Retry only the hint, for example after an offline receiver returns.
    pub fn request_scan(&self) -> Notification {
        match open_pipe(&self.endpoint, true).and_then(|mut pipe| pipe.write(&SCAN)) {
            Ok(1) => Notification::Sent,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Notification::Backpressure,
            _ => Notification::Unavailable,
        }
    }
}

// Do not create, truncate, follow or replace a filesystem entry. The host
// controls the directory. Recheck the opened handle before any read or write.
fn open_pipe(endpoint: &Path, write: bool) -> io::Result<File> {
    let meta = fs::symlink_metadata(endpoint)?;
    if !meta.file_type().is_fifo() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = File::options()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(endpoint)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_fifo() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Pair one host-owned FIFO with a local inbox. No background task or
/// automatic filesystem cleanup. Drop the receiver to release the inbox.
pub struct UnixWakeReceiver<'a> {
    reader: Receiver,
    // Keep the read side from reaching EOF while no producer is connected.
    _writer: File,
    inbox: EventInbox<'a>,
}

impl<'a> UnixWakeReceiver<'a> {
    /// Open a pre-existing private FIFO inside a Tokio runtime with I/O enabled.
    pub fn open(endpoint: impl AsRef<Path>, inbox: EventInbox<'a>) -> Result<Self> {
        let path = endpoint.as_ref();
        if !path.is_absolute() {
            return Err(Error::InvalidInput);
        }
        let reader = open_pipe(path, false).map_err(|_| Error::Unavailable)?;
        let writer = open_pipe(path, true).map_err(|_| Error::Unavailable)?;
        let r = reader.metadata().map_err(|_| Error::Unavailable)?;
        let w = writer.metadata().map_err(|_| Error::Unavailable)?;
        if r.dev() != w.dev() || r.ino() != w.ino() {
            return Err(Error::Unavailable);
        }
        let reader = Receiver::from_file(reader).map_err(|_| Error::Unavailable)?;
        Ok(Self {
            reader,
            _writer: writer,
            inbox,
        })
    }

    /// Consume one byte. True means a scan was requested or coalesced.
    /// Unknown bytes are ignored. Cancel-safe while waiting.
    pub async fn receive_one(&self) -> Result<bool> {
        let mut byte = [0];
        loop {
            self.reader
                .readable()
                .await
                .map_err(|_| Error::Unavailable)?;
            match self.reader.try_read(&mut byte) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Ok(1) if byte == SCAN => {
                    self.inbox.request_scan()?;
                    return Ok(true);
                }
                Ok(1) => return Ok(false),
                _ => return Err(Error::Unavailable),
            }
        }
    }
}
