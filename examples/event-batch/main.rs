use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, Error, InstanceKey, InstanceLimits, InstancePool,
    ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, Turn, async_trait,
};
use toma_storage_sqlite::SqliteStore;

struct Offline;

#[async_trait]
impl ModelProvider for Offline {
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        match request.history.last() {
            Some(Turn::User(input)) if input == "simulate-error" => Err(Error::Model),
            Some(Turn::User(_)) => Ok(Reply::Final("handled".into())),
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let scope = Scope::new("demo", "operator", "tickets")?;
    let runtime = Runtime::new(Offline);
    let allowed = scope.clone();
    let template = AgentTemplate::new(
        Agent::builder("support").build()?,
        "v1",
        move |scope, parent| scope == &allowed && parent.is_none(),
    )?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: 8,
            lifetime: Duration::from_secs(600),
        },
    )?
    .register(template)?;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queue.db");
    {
        let store = SqliteStore::open(&path).await?;
        for (id, input) in [
            ("ticket-1", "opened"),
            ("ticket-2", "simulate-error"),
            ("ticket-3", "updated"),
        ] {
            let key = InstanceKey::new(scope.clone(), id)?;
            let initial = pool.create_sleeping(&store, &key, "support", "v1").await?;
            pool.enqueue_event(&store, &key, initial.revision(), "change-1", input)
                .await?;
        }
    }
    let store = SqliteStore::open(&path).await?;
    let token = Cancellation::default();
    let (mut pages, mut completed, mut failed) = (0, 0, 0);
    let mut cursor = None;
    loop {
        let batch = pool
            .dispatch_batch(&store, &scope, cursor.as_ref(), 2, 2, &token)
            .await?;
        pages += 1;
        for item in batch.items {
            match item.result?.run_result {
                Ok(()) => completed += 1,
                Err(Error::Model) => failed += 1,
                Err(other) => return Err(other.into()),
            }
        }
        if batch.cancelled {
            return Err(Error::Cancelled.into());
        }
        cursor = batch.next;
        if cursor.is_none() {
            break;
        }
    }
    let remaining = pool.queued_events(&store, &scope, None, 8).await?;
    println!(
        "pages={pages} completed={completed} failed={failed} queued={}",
        remaining.events.len()
    );
    Ok(())
}
