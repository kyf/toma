use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, DeliveryStatus, InstanceKey, InstanceLimits, InstancePool,
    InstanceStore, Runtime, Scope, WakeReport,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

fn pool(runtime: &Runtime) -> toma::Result<InstancePool<'_>> {
    let agent = Agent::from_toml("[agent]\nname='support'")?;
    let template = AgentTemplate::new(agent, "v1", |scope, parent| {
        scope.tenant == "demo" && scope.subject == "user" && parent.is_none()
    })?;
    InstancePool::new(
        runtime,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 3,
            tree_steps: 6,
            lifetime: Duration::from_secs(3600),
        },
    )?
    .register(template)
}

fn show(wake: WakeReport) -> toma::Result<u64> {
    println!(
        "{} {:?} pairs={} steps={}",
        wake.report.output?,
        wake.state.phase(),
        wake.state.history().len(),
        wake.state.remaining()
    );
    Ok(wake.state.revision())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sessions.db");
    let key = InstanceKey::new(Scope::new("demo", "user", "conversation")?, "assistant-1")?;
    let cancel = Cancellation::default();
    let event = "ticket-42-updated";
    {
        let store = SqliteStore::open(&path).await?;
        let runtime = Runtime::new(Echo);
        let pool = pool(&runtime)?;
        let state = pool.create_sleeping(&store, &key, "support", "v1").await?;
        let first = pool
            .wake(&store, &key, state.revision(), "first", &cancel)
            .await?;
        let revision = show(first)?;
        pool.enqueue_event(&store, &key, revision, event, "second")
            .await?;
    }

    // Fresh runtime and connection. The host does not resubmit the event body.
    let store = SqliteStore::open(&path).await?;
    let runtime = Runtime::new(Echo);
    let pool = pool(&runtime)?;
    let state = store
        .load_instance(&key)
        .await?
        .ok_or(toma::Error::Storage)?;
    if state.delivery_status(event) == Some(DeliveryStatus::Queued) {
        let second = pool
            .deliver_event(&store, &key, state.revision(), event, &cancel)
            .await?;
        assert_eq!(
            second.state.delivery_status(event),
            Some(DeliveryStatus::Completed)
        );
        show(second)?;
    }
    Ok(())
}
