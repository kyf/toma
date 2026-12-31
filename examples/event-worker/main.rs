use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, DeliveryStatus, Error, InstanceKey, InstanceLimits,
    InstancePool, InstanceStore, Runtime, Scope,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir()?;
    let store = SqliteStore::open(dir.path().join("events.db")).await?;
    let scope = Scope::new("demo", "operator", "orders")?;
    let key = InstanceKey::new(scope.clone(), "order-1")?;
    let runtime = Runtime::new(Echo);
    let allowed = scope.clone();
    let template = AgentTemplate::new(
        Agent::builder("tracking").build()?,
        "v1",
        move |scope, parent| scope == &allowed && parent.is_none(),
    )?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: 4,
            lifetime: Duration::from_secs(600),
        },
    )?
    .register(template)?;
    let (inbox, mut worker) = pool.event_worker(&store, scope, 8, 1)?;
    let initial = pool.create_sleeping(&inbox, &key, "tracking", "v1").await?;
    let cancel = Cancellation::default();
    // The first scan recovers existing rows. This new database has none queued.
    let first = worker
        .next_batch(&cancel)
        .await?
        .ok_or(Error::Unavailable)?;
    assert!(first.items.is_empty());
    let producer = async {
        let saved = pool
            .enqueue_event(&inbox, &key, initial.revision(), "update-1", "shipped")
            .await;
        drop(inbox);
        saved
    };
    let consumer = async {
        let mut completed = 0;
        while let Some(batch) = worker.next_batch(&cancel).await? {
            for item in batch.items {
                item.result?.run_result?;
                completed += 1;
            }
        }
        Ok::<_, Error>(completed)
    };
    let (processed, saved) = tokio::join!(biased; consumer, producer);
    assert_eq!(
        saved?.delivery_status("update-1"),
        Some(DeliveryStatus::Queued)
    );
    let state = store.load_instance(&key).await?.ok_or(Error::Storage)?;
    let status = state.delivery_status("update-1").ok_or(Error::Storage)?;
    println!(
        "processed={} status={status:?} revision={}",
        processed?,
        state.revision()
    );
    Ok(())
}
