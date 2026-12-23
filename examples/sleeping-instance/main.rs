use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, DeliveryStatus, InstanceKey, InstanceLimits, InstancePool,
    Runtime, Scope, TemplateId, WakeReport,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

fn allowed(scope: &Scope, parent: Option<&TemplateId>) -> bool {
    scope.tenant == "demo" && scope.subject == "user" && parent.is_none()
}

fn pool(runtime: &Runtime, template: AgentTemplate) -> toma::Result<InstancePool<'_>> {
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
    let scope = Scope::new("demo", "user", "conversation")?;
    let cancel = Cancellation::default();
    {
        let key = InstanceKey::new(scope.clone(), "assistant-1")?;
        let store = SqliteStore::open(&path).await?;
        let runtime = Runtime::new(Echo);
        let agent = Agent::from_toml("[agent]\nname='support'")?;
        let template = AgentTemplate::new(agent, "v1", allowed)?;
        template.pin(&store).await?;
        let pool = pool(&runtime, template)?;
        let state = pool.create_sleeping(&store, &key, "support", "v1").await?;
        let first = pool
            .wake(&store, &key, state.revision(), "first", &cancel)
            .await?;
        let revision = show(first)?;
        pool.enqueue_event(&store, &key, revision, "ticket-42-updated", "second")
            .await?;
    }

    // No saved instance or event IDs. The host still owns the expected
    // declaration, exact template version and current access rules.
    let store = SqliteStore::open(&path).await?;
    let runtime = Runtime::new(Echo);
    let expected = Agent::builder("support").build()?;
    let template = AgentTemplate::restore(
        &store,
        &TemplateId::new("support", "v1")?,
        |definition, children| definition == expected.definition() && children.is_empty(),
        allowed,
    )
    .await?;
    let pool = pool(&runtime, template)?;
    let mut cursor = None;
    loop {
        let page = pool
            .queued_events(&store, &scope, cursor.as_ref(), 8)
            .await?;
        for item in page.events {
            let second = pool
                .deliver_event(&store, &item.key, item.revision, &item.event_id, &cancel)
                .await?;
            assert_eq!(
                second.state.delivery_status(&item.event_id),
                Some(DeliveryStatus::Completed)
            );
            show(second)?;
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    Ok(())
}
