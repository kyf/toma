//! Host-driven audit storage, independent from business checkpoints.
use super::SqliteStore;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use toma_core::{Error, Result, RunStatus};
use toma_observability::{AuditContext, AuditEvent, AuditKind};
use toma_storage::MAX_SCAN_LIMIT;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS toma_audit_runs_v1 (
        run_key BLOB PRIMARY KEY NOT NULL,
        binding BLOB,
        next_sequence INTEGER NOT NULL,
        CHECK ((binding IS NULL AND next_sequence = 0) OR
               (binding IS NOT NULL AND next_sequence > 0))
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS toma_audit_events_v1 (
        run_key BLOB NOT NULL,
        sequence INTEGER NOT NULL CHECK(sequence >= 0),
        event BLOB NOT NULL,
        PRIMARY KEY(run_key, sequence)
    ) STRICT, WITHOUT ROWID;";

const MAX_EVENT_BYTES: usize = 1024;
const MAX_EVENTS: u64 = 100_000;

/// Use a dedicated, access-controlled file. The host authorizes all operations.
#[derive(Clone)]
pub struct SqliteAuditArchive(SqliteStore);

impl SqliteAuditArchive {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self(SqliteStore::open_database(path, true).await?))
    }

    /// Bind the authenticated mapping and immutable retention deadline.
    /// This does no I/O. Each operation verifies the binding in its transaction.
    pub fn run(
        &self,
        context: AuditContext,
        run_id: u64,
        retain_until_ms: u64,
    ) -> Result<ArchivedRun> {
        if run_id == 0 || retain_until_ms == 0 {
            return Err(Error::InvalidInput);
        }
        // Preserve all unsigned bits, even above SQLite's signed integer range.
        let mut key = [0; 16];
        key[..8].copy_from_slice(&context.producer.get().to_be_bytes());
        key[8..].copy_from_slice(&run_id.to_be_bytes());
        Ok(ArchivedRun {
            db: self.0.clone(),
            id: Identity {
                key,
                context,
                run_id,
                retain_until_ms,
            },
        })
    }
}

#[derive(Clone, Copy)]
struct Identity {
    key: [u8; 16],
    context: AuditContext,
    run_id: u64,
    retain_until_ms: u64,
}

/// A handle scoped to one run. Do not expose handles to untrusted request data.
#[derive(Clone)]
pub struct ArchivedRun {
    db: SqliteStore,
    id: Identity,
}

enum State {
    New,
    Live(u64),
    Expired,
}

fn storage(_: rusqlite::Error) -> Error {
    Error::Storage
}

impl Identity {
    fn binding(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(&(self.context, self.run_id, self.retain_until_ms))
            .map_err(|_| Error::Storage)
    }

    fn state(&self, db: &Connection) -> Result<State> {
        let row = db
            .query_row(
                "SELECT binding IS NULL, binding IS ?2, next_sequence
             FROM toma_audit_runs_v1 WHERE run_key=?1",
                params![self.key, self.binding()?],
                |r| {
                    Ok((
                        r.get::<_, bool>(0)?,
                        r.get::<_, bool>(1)?,
                        u64::from(r.get::<_, u32>(2)?),
                    ))
                },
            )
            .optional()
            .map_err(storage)?;
        if matches!(row, Some((false, false, _))) {
            return Err(Error::Denied);
        }
        // One indexed seek prevents a missing or stale header from hiding
        // the tail. Gaps inside a requested range are checked on read.
        let last = db
            .query_row(
                "SELECT sequence FROM toma_audit_events_v1 WHERE run_key=?1
             ORDER BY sequence DESC LIMIT 1",
                [self.key],
                |r| r.get::<_, u32>(0),
            )
            .optional()
            .map_err(storage)?;
        match (row, last) {
            (None, None) => Ok(State::New),
            (Some((true, _, 0)), None) => Ok(State::Expired),
            (Some((false, true, n @ 1..=MAX_EVENTS)), Some(last)) if u64::from(last) + 1 == n => {
                Ok(State::Live(n))
            }
            _ => Err(Error::Storage),
        }
    }

    fn check(&self, event: &AuditEvent) -> Result<()> {
        if event.context != self.context || event.run_id != self.run_id {
            return Err(Error::Denied);
        }
        if event.version != 1
            || event.sequence >= MAX_EVENTS
            || (event.sequence == 0) != matches!(event.kind, AuditKind::Started)
            || matches!(
                event.kind,
                AuditKind::Ended {
                    status: RunStatus::Running
                }
            )
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }

    // Bound both row count and blob size before loading records into Rust.
    fn range(&self, db: &Connection, first: u64, end: u64) -> Result<Vec<AuditEvent>> {
        let mut stmt = db
            .prepare(
                "SELECT sequence, CASE WHEN length(event)<=?4 THEN event END
             FROM toma_audit_events_v1 WHERE run_key=?1 AND sequence>=?2 AND sequence<?3
             ORDER BY sequence",
            )
            .map_err(storage)?;
        let mut rows = stmt
            .query(params![
                self.key,
                first as i64,
                end as i64,
                MAX_EVENT_BYTES as i64
            ])
            .map_err(storage)?;
        let mut out = Vec::new();
        for sequence in first..end {
            let row = rows.next().map_err(storage)?.ok_or(Error::Storage)?;
            let bytes = row
                .get_ref(1)
                .map_err(storage)?
                .as_blob()
                .map_err(|_| Error::Storage)?;
            let event: AuditEvent = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
            self.check(&event).map_err(|_| Error::Storage)?;
            if row.get::<_, i64>(0).map_err(storage)? != sequence as i64
                || event.sequence != sequence
                || serde_json::to_vec(&event).map_err(|_| Error::Storage)? != bytes
                || !follows(out.last(), &event)
            {
                return Err(Error::Storage);
            }
            out.push(event);
        }
        Ok(out)
    }
}

fn follows(previous: Option<&AuditEvent>, event: &AuditEvent) -> bool {
    previous.is_none_or(|p| p.step <= event.step && !matches!(p.kind, AuditKind::Ended { .. }))
}

impl ArchivedRun {
    /// Append in sequence order. An identical retry is a no-op, even after Ended.
    pub async fn append(&self, event: AuditEvent) -> Result<()> {
        let id = self.id;
        id.check(&event)?;
        let bytes = serde_json::to_vec(&event).map_err(|_| Error::InvalidInput)?;
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(Error::InvalidInput);
        }
        self.db
            .access(move |db| {
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(storage)?;
                let next = match id.state(&tx)? {
                    State::Expired => return Err(Error::InvalidTransition),
                    State::New => 0,
                    State::Live(n) => n,
                };
                if event.sequence < next {
                    let prior = id.range(&tx, event.sequence, event.sequence + 1)?;
                    return if prior == [event] {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                if event.sequence != next {
                    return Err(Error::Conflict);
                }
                if next > 0 && !follows(id.range(&tx, next - 1, next)?.last(), &event) {
                    return Err(Error::InvalidTransition);
                }
                tx.execute(
                    "INSERT INTO toma_audit_runs_v1(run_key,binding,next_sequence)
                        VALUES(?1,?2,?3) ON CONFLICT(run_key) DO UPDATE
                        SET next_sequence=excluded.next_sequence",
                    params![id.key, id.binding()?, next as i64 + 1],
                )
                .map_err(storage)?;
                tx.execute(
                    "INSERT INTO toma_audit_events_v1(run_key,sequence,event)
                        VALUES(?1,?2,?3)",
                    params![id.key, next as i64, bytes],
                )
                .map_err(storage)?;
                tx.commit().map_err(storage)
            })
            .await
    }

    /// Read at most 64 events starting at the inclusive sequence number.
    /// A new or expired run has no readable records.
    pub async fn page(&self, first: u64, limit: usize) -> Result<Vec<AuditEvent>> {
        if !(1..=MAX_SCAN_LIMIT).contains(&limit) {
            return Err(Error::InvalidInput);
        }
        let id = self.id;
        self.db
            .access(move |db| {
                let tx = db.transaction().map_err(storage)?;
                let State::Live(n) = id.state(&tx)? else {
                    return Ok(Vec::new());
                };
                if first >= n {
                    return Ok(Vec::new());
                }
                // Include one predecessor to validate the page boundary.
                let mut page =
                    id.range(&tx, first.saturating_sub(1), n.min(first + limit as u64))?;
                if first > 0 {
                    page.remove(0);
                }
                Ok(page)
            })
            .await
    }

    /// Use trusted host time. Explicitly remove even incomplete runs at expiry.
    /// Keep only the producer/run key so delayed retries cannot restore the data.
    pub async fn expire(&self, now_ms: u64) -> Result<bool> {
        let id = self.id;
        if now_ms < id.retain_until_ms {
            return Err(Error::InvalidTransition);
        }
        self.db
            .access(move |db| {
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(storage)?;
                let State::Live(n) = id.state(&tx)? else {
                    return Ok(false);
                };
                let removed = tx
                    .execute(
                        "DELETE FROM toma_audit_events_v1 WHERE run_key=?1",
                        [id.key],
                    )
                    .map_err(storage)?;
                if removed as u64 != n {
                    return Err(Error::Storage);
                }
                tx.execute(
                    "UPDATE toma_audit_runs_v1 SET binding=NULL,next_sequence=0 WHERE run_key=?1",
                    [id.key],
                )
                .map_err(storage)?;
                tx.commit().map_err(storage)?;
                Ok(true)
            })
            .await
    }
}
