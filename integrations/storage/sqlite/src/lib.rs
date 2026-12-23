//! SQLite checkpoints. Hosts choose a private local database path, never model input.
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{sync::Mutex, task::spawn_blocking};
use toma_core::{Error, Result};
use toma_storage::{MAX_CHECKPOINT_BYTES, RunKey, RunState, RunStore, Transition};

#[derive(Clone)]
pub struct SqliteStore(Arc<Mutex<Connection>>);

impl SqliteStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(Error::Config("expected a persistent database path".into()));
        }
        let conn = spawn_blocking(move || -> rusqlite::Result<Connection> {
            let db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(Duration::from_secs(3))?;
            db.execute_batch(
                "PRAGMA synchronous=FULL;
                CREATE TABLE IF NOT EXISTS toma_write_runs_v1 (
                    run_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;",
            )?;
            Ok(db)
        })
        .await
        .map_err(|_| Error::Storage)?
        .map_err(|_| Error::Storage)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    async fn access<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut conn = self.0.clone().lock_owned().await;
        spawn_blocking(move || op(&mut conn))
            .await
            .map_err(|_| Error::Storage)?
    }
}

fn read(conn: &Connection, key: &RunKey) -> Result<Option<RunState>> {
    // Do not allocate a corrupt, arbitrarily large blob on the Rust side.
    let bytes:Option<Vec<u8>>=conn.query_row(
        "SELECT CASE WHEN length(checkpoint) <= ?2 THEN checkpoint END FROM toma_write_runs_v1 WHERE run_key=?1",
        params![key.encoded()?,MAX_CHECKPOINT_BYTES as i64],|row|row.get(0))
        .optional().map_err(|_|Error::Storage)?;
    bytes.map(|blob| RunState::decode(key, &blob)).transpose()
}

#[async_trait]
impl RunStore for SqliteStore {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>> {
        let key = key.clone();
        self.access(move |conn| read(conn, &key)).await
    }

    async fn commit(
        &self,
        key: &RunKey,
        expected: u64,
        transition: Transition,
    ) -> Result<RunState> {
        let key = key.clone();
        self.access(move |conn| {
            // Serialize the read/compare/write across independent processes.
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| Error::Storage)?;
            let current = read(&tx, &key)?;
            let next = RunState::advance(&key, current.as_ref(), expected, transition)?;
            let affected = tx
                .execute(
                    "INSERT INTO toma_write_runs_v1 (run_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(run_key) DO UPDATE SET checkpoint=excluded.checkpoint",
                    params![key.encoded()?, next.encode()?],
                )
                .map_err(|_| Error::Storage)?;
            if affected != 1 {
                return Err(Error::Storage);
            }
            tx.commit().map_err(|_| Error::Storage)?;
            Ok(next)
        })
        .await
    }
}
