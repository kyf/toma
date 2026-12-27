//! SQLite checkpoints and a separate audit archive. Hosts choose a private local database path, never model input.
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{sync::Mutex, task::spawn_blocking};
use toma_core::{Error, Result};
use toma_memory::{FactStore, MemoryChange, MemoryKey};
use toma_storage::{
    BudgetChange, BudgetKey, BudgetState, BudgetStore, InstanceCommand, InstanceIndex, InstanceKey,
    InstanceRange, InstanceState, InstanceStore, MAX_CHECKPOINT_BYTES, MAX_ENCODED_KEY_BYTES,
    RunKey, RunState, RunStore, Transition,
};
use toma_storage::{LoopChange, LoopState, LoopStore};
use toma_storage::{OutboxCommand, OutboxState, OutboxStore};
use toma_storage::{TemplateBytes, TemplateId, TemplateStore};
use toma_storage::{WorkflowChange, WorkflowState, WorkflowStore};

mod audit;
pub use audit::{ArchivedRun, SqliteAuditArchive};

#[derive(Clone)]
pub struct SqliteStore(Arc<Mutex<Connection>>);

impl SqliteStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_database(path, false).await
    }

    async fn open_database(path: impl AsRef<Path>, audit_only: bool) -> Result<Self> {
        let path = path.as_ref().to_owned();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(Error::Config("expected a persistent database path".into()));
        }
        let conn = spawn_blocking(move || -> rusqlite::Result<Connection> {
            let mut db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(Duration::from_secs(3))?;
            db.execute_batch("PRAGMA synchronous=FULL;")?;
            // Choose one role under the same write lock as schema creation.
            // Opening an audit file must never grant access to business snapshots.
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mixed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table'
                  AND name NOT GLOB 'sqlite_*' AND (lower(name) GLOB 'toma_audit_*') != ?1)",
                [audit_only],
                |row| row.get(0),
            )?;
            if mixed {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute_batch(if audit_only {
                audit::SCHEMA
            } else {
                "CREATE TABLE IF NOT EXISTS toma_write_runs_v1 (
                    run_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_instances_v1 (
                    instance_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_budgets_v1 (
                    budget_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_outboxes_v1 (
                    instance_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_templates_v1 (
                    template_key TEXT PRIMARY KEY NOT NULL,
                    manifest BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_facts_v1 (
                    fact_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_workflows_v1 (
                    run_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS toma_loops_v1 (
                    run_key TEXT PRIMARY KEY NOT NULL,
                    checkpoint BLOB NOT NULL
                ) WITHOUT ROWID;"
            })?;
            tx.commit()?;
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

fn read_template(db: &Connection, key: &str) -> Result<Option<TemplateBytes>> {
    let found = db
        .query_row(
            "SELECT CASE WHEN length(CAST(manifest AS BLOB))<=?2 THEN manifest END
         FROM toma_templates_v1 WHERE template_key=?1",
            params![key, MAX_CHECKPOINT_BYTES as i64],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map_err(|_| Error::Storage)?;
    found
        .map(|bytes| TemplateBytes::new(bytes).map_err(|_| Error::Storage))
        .transpose()
}

#[async_trait]
impl TemplateStore for SqliteStore {
    async fn pin_template(&self, id: &TemplateId, template: TemplateBytes) -> Result<()> {
        let key = id.encoded()?;
        self.access(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| Error::Storage)?;
            match read_template(&tx, &key)? {
                Some(existing) if existing != template => return Err(Error::Conflict),
                Some(_) => (),
                None => {
                    let count = tx
                        .execute(
                            "INSERT INTO toma_templates_v1 (template_key,manifest) VALUES (?1,?2)",
                            params![key, template.bytes()],
                        )
                        .map_err(|_| Error::Storage)?;
                    if count != 1 {
                        return Err(Error::Storage);
                    }
                }
            }
            tx.commit().map_err(|_| Error::Storage)
        })
        .await
    }
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>> {
        let key = id.encoded()?;
        self.access(move |db| read_template(db, &key)).await
    }
}

#[derive(Clone, Copy)]
enum Table {
    Facts,
    Writes,
    Instances,
    Outboxes,
    Budgets,
    Loops,
    Workflows,
}
impl Table {
    fn read(self, conn: &Connection, key: &str) -> Result<Option<Vec<u8>>> {
        // Do not allocate a corrupt, arbitrarily large blob on the Rust side.
        let sql = match self {
            Self::Facts => {
                "SELECT CASE WHEN length(CAST(checkpoint AS BLOB))<=?2 THEN checkpoint END
                FROM toma_facts_v1 WHERE fact_key=?1"
            }
            Self::Workflows => {
                "SELECT CASE WHEN length(CAST(checkpoint AS BLOB))<=?2 THEN checkpoint END
                FROM toma_workflows_v1 WHERE run_key=?1"
            }
            Self::Loops => {
                "SELECT CASE WHEN length(CAST(checkpoint AS BLOB))<=?2 THEN checkpoint END
                FROM toma_loops_v1 WHERE run_key=?1"
            }
            Self::Budgets => {
                "SELECT CASE WHEN length(CAST(checkpoint AS BLOB))<=?2 THEN checkpoint END
                FROM toma_budgets_v1 WHERE budget_key=?1"
            }
            Self::Writes => {
                "SELECT CASE WHEN length(checkpoint)<=?2 THEN checkpoint END
                FROM toma_write_runs_v1 WHERE run_key=?1"
            }
            Self::Outboxes => {
                "SELECT CASE WHEN length(CAST(checkpoint AS BLOB))<=?2 THEN checkpoint END
                FROM toma_outboxes_v1 WHERE instance_key=?1"
            }
            Self::Instances => {
                "SELECT CASE WHEN length(checkpoint)<=?2 THEN checkpoint END
                FROM toma_instances_v1 WHERE instance_key=?1"
            }
        };
        let limit = match self {
            Self::Facts => toma_memory::MAX_RECORD_BYTES,
            _ => MAX_CHECKPOINT_BYTES,
        };
        conn.query_row(sql, params![key, limit as i64], |row| row.get(0))
            .optional()
            .map_err(|_| Error::Storage)
    }

    fn change<T>(
        self,
        conn: &mut Connection,
        key: &str,
        advance: impl FnOnce(Option<&[u8]>) -> Result<(T, Vec<u8>)>,
    ) -> Result<T> {
        // Serialize the read/compare/write across independent connections.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::Storage)?;
        let current = self.read(&tx, key)?;
        let (next, bytes) = advance(current.as_deref())?;
        self.write(&tx, key, bytes)?;
        tx.commit().map_err(|_| Error::Storage)?;
        Ok(next)
    }

    fn write(self, tx: &rusqlite::Transaction<'_>, key: &str, bytes: Vec<u8>) -> Result<()> {
        let sql = match self {
            Self::Facts => {
                "INSERT INTO toma_facts_v1 (fact_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(fact_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Workflows => {
                "INSERT INTO toma_workflows_v1 (run_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(run_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Loops => {
                "INSERT INTO toma_loops_v1 (run_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(run_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Budgets => {
                "INSERT INTO toma_budgets_v1 (budget_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(budget_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Writes => {
                "INSERT INTO toma_write_runs_v1 (run_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(run_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Outboxes => {
                "INSERT INTO toma_outboxes_v1 (instance_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(instance_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
            Self::Instances => {
                "INSERT INTO toma_instances_v1 (instance_key,checkpoint) VALUES (?1,?2)
                ON CONFLICT(instance_key) DO UPDATE SET checkpoint=excluded.checkpoint"
            }
        };
        if tx
            .execute(sql, params![key, bytes])
            .map_err(|_| Error::Storage)?
            != 1
        {
            return Err(Error::Storage);
        }
        Ok(())
    }
}

#[async_trait]
impl OutboxStore for SqliteStore {
    async fn load_outbox(&self, key: &InstanceKey) -> Result<Option<OutboxState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Outboxes
                .read(db, &key.encoded()?)?
                .map(|b| OutboxState::decode(&key, &b))
                .transpose()
        })
        .await
    }

    async fn change_outbox(&self, key: &InstanceKey, change: OutboxCommand) -> Result<OutboxState> {
        let key = key.clone();
        self.access(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| Error::Storage)?;
            let encoded = key.encoded()?;
            let recipient = Table::Instances.read(&tx, &encoded)?.ok_or(Error::Denied)?;
            let recipient = InstanceState::decode(&key, &recipient)?;
            let current = Table::Outboxes
                .read(&tx, &encoded)?
                .map(|b| OutboxState::decode(&key, &b))
                .transpose()?;
            let prior = current.as_ref().map_or(0, OutboxState::revision);
            let (state, inbox) = OutboxState::advance(&key, current, &recipient, change)?;
            if let Some(next) = inbox {
                Table::Instances.write(&tx, &encoded, next.encode()?)?;
            }
            if state.revision() != prior {
                Table::Outboxes.write(&tx, &encoded, state.encode()?)?;
            }
            tx.commit().map_err(|_| Error::Storage)?;
            Ok(state)
        })
        .await
    }
}

#[async_trait]
impl LoopStore for SqliteStore {
    async fn load_loop(&self, key: &RunKey) -> Result<Option<LoopState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Loops
                .read(db, &key.encoded()?)?
                .map(|b| LoopState::decode(&key, &b))
                .transpose()
        })
        .await
    }
    async fn change_loop(
        &self,
        key: &RunKey,
        expected: Option<&LoopState>,
        change: LoopChange,
    ) -> Result<LoopState> {
        let key = key.clone();
        let expected = expected.cloned();
        self.access(move |db| {
            Table::Loops.change(db, &key.encoded()?, |bytes| {
                let current = bytes.map(|b| LoopState::decode(&key, b)).transpose()?;
                let next = LoopState::advance(&key, current.as_ref(), expected.as_ref(), change)?;
                let bytes = next.encode()?;
                Ok((next, bytes))
            })
        })
        .await
    }
}

#[async_trait]
impl WorkflowStore for SqliteStore {
    async fn load_workflow(&self, key: &RunKey) -> Result<Option<WorkflowState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Workflows
                .read(db, &key.encoded()?)?
                .map(|b| WorkflowState::decode(&key, &b))
                .transpose()
        })
        .await
    }
    async fn change_workflow(
        &self,
        key: &RunKey,
        expected: Option<&WorkflowState>,
        change: WorkflowChange,
    ) -> Result<WorkflowState> {
        let key = key.clone();
        let expected = expected.cloned();
        self.access(move |db| {
            Table::Workflows.change(db, &key.encoded()?, |bytes| {
                let current = bytes.map(|b| WorkflowState::decode(&key, b)).transpose()?;
                let next =
                    WorkflowState::advance(&key, current.as_ref(), expected.as_ref(), change)?;
                let bytes = next.encode()?;
                Ok((next, bytes))
            })
        })
        .await
    }
}

#[async_trait]
impl BudgetStore for SqliteStore {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Budgets
                .read(db, &key.encoded()?)?
                .map(|blob| BudgetState::decode(&key, &blob))
                .transpose()
        })
        .await
    }
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()> {
        let key = key.clone();
        self.access(move |db| {
            Table::Budgets.change(db, &key.encoded()?, |bytes| {
                let current = bytes.map(|b| BudgetState::decode(&key, b)).transpose()?;
                let next = BudgetState::advance(&key, current, change)?;
                Ok(((), next.encode()?))
            })
        })
        .await
    }
}

#[async_trait]
impl RunStore for SqliteStore {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Writes
                .read(db, &key.encoded()?)?
                .map(|blob| RunState::decode(&key, &blob))
                .transpose()
        })
        .await
    }
    async fn commit(&self, key: &RunKey, expected: u64, change: Transition) -> Result<RunState> {
        let key = key.clone();
        self.access(move |db| {
            Table::Writes.change(db, &key.encoded()?, |bytes| {
                let current = bytes.map(|b| RunState::decode(&key, b)).transpose()?;
                let next = RunState::advance(&key, current.as_ref(), expected, change)?;
                let blob = next.encode()?;
                Ok((next, blob))
            })
        })
        .await
    }
}

#[async_trait]
impl InstanceStore for SqliteStore {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        let key = key.clone();
        self.access(move |db| {
            Table::Instances
                .read(db, &key.encoded()?)?
                .map(|blob| InstanceState::decode(&key, &blob))
                .transpose()
        })
        .await
    }
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        let key = key.clone();
        self.access(move |db| {
            Table::Instances.change(db, &key.encoded()?, |bytes| {
                let current = bytes.map(|b| InstanceState::decode(&key, b)).transpose()?;
                let next = InstanceState::advance(&key, current.as_ref(), expected, change)?;
                let blob = next.encode()?;
                Ok((next, blob))
            })
        })
        .await
    }
}

#[async_trait]
impl InstanceIndex for SqliteStore {
    async fn instance_keys(&self, range: &InstanceRange) -> Result<Vec<String>> {
        let range = range.clone();
        self.access(move |db| {
            let (lower, upper) = range.bounds();
            let mut statement = db.prepare(
                "SELECT CASE WHEN length(CAST(instance_key AS BLOB)) <= ?4 THEN instance_key END
                FROM toma_instances_v1 WHERE instance_key > ?1 AND instance_key < ?2
                ORDER BY instance_key LIMIT ?3"
            ).map_err(|_| Error::Storage)?;
            statement
                .query_map(
                    params![
                        lower,
                        upper,
                        range.fetch_count() as i64,
                        MAX_ENCODED_KEY_BYTES as i64
                    ],
                    |row| row.get(0),
                )
                .map_err(|_| Error::Storage)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| Error::Storage)
        })
        .await
    }
}

#[async_trait]
impl FactStore for SqliteStore {
    async fn load_fact(&self, key: &MemoryKey) -> Result<Option<Vec<u8>>> {
        let key = key.encoded()?;
        self.access(move |db| Table::Facts.read(db, &key)).await
    }

    async fn commit_fact(&self, change: MemoryChange) -> Result<()> {
        let key = change.key().encoded()?;
        self.access(move |db| Table::Facts.change(db, &key, |bytes| Ok(((), change.apply(bytes)?))))
            .await
    }
}
