use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, Error, InstanceKey, InstanceLimits, InstancePool,
    OutboxStatus, Runtime, Scope,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("events.db");
    let scope = Scope::new("demo", "operator", "tickets")?;
    let runtime = Runtime::new(Echo);
    let owner = scope.clone();
    let template = AgentTemplate::new(
        Agent::builder("support").build()?,
        "v1",
        move |scope, parent| scope == &owner && parent.is_none(),
    )?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: 8,
            lifetime: Duration::from_secs(600),
        },
    )?
    .register(template)?;
    {
        let db = SqliteStore::open(&path).await?;
        let key = InstanceKey::new(scope.clone(), "desk-7")?;
        let recipient = pool.create_sleeping(&db, &key, "support", "v1").await?;
        for (id, body) in [("v1", "opened"), ("v2", "reviewed")] {
            pool.stage_event(&db, &key, id, body, recipient.expires_at_ms())
                .await?;
        }
        // The inbox has only one slot. A busy recipient does not lose v2.
        pool.flush_event(&db, &key, "v1").await?;
        assert_eq!(pool.flush_event(&db, &key, "v2").await, Err(Error::Full));
    }

    // Startup knows the authenticated scope but no instance or event IDs.
    let db = SqliteStore::open(&path).await?;
    let token = Cancellation::default();
    let dispatch = async || -> toma::Result<()> {
        let mut batch = pool.dispatch_batch(&db, &scope, None, 8, 1, &token).await?;
        let item = batch.items.pop().ok_or(Error::Unavailable)?;
        item.result?.run_result
    };
    dispatch().await?;
    let mut page = pool.flush_batch(&db, &scope, None, 8, &token).await?;
    assert!(!page.cancelled && page.next.is_none() && page.denied == 0);
    let item = page.items.pop().ok_or(Error::Unavailable)?;
    let next = item.event;
    let received = item.result?;
    assert_eq!(received, OutboxStatus::Enqueued { revision: 5 });
    dispatch().await?;
    let duplicate = pool.flush_event(&db, &next.key, &next.event_id).await?;
    assert_eq!(duplicate, received);
    let queued = pool.queued_events(&db, &scope, None, 8).await?;
    let pending = pool.pending_outbox(&db, &next.key).await?;
    println!(
        "sent=2 same_receipt=true pending={} queued={}",
        pending.len(),
        queued.events.len()
    );
    Ok(())
}
