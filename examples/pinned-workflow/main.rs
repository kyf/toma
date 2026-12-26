use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, Error, InstanceKey, InstanceLimits, InstancePool, Result,
    Runtime, Scope, TemplateId, Workflow, WorkflowInput, WorkflowStep,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

#[toma::tool(description = "Validate a ticket number")]
async fn verify(_scope: &Scope, value: String) -> Result<String> {
    if value != "ticket-7" {
        return Err(Error::InvalidInput);
    }
    Ok(format!("verified {value}"))
}

fn plan() -> Result<Workflow> {
    Workflow::new(vec![
        WorkflowStep::Model,
        WorkflowStep::Tool {
            name: "verify".into(),
            input: WorkflowInput::Previous,
        },
    ])
}

fn pool(rt: &Runtime, template: AgentTemplate) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 3,
            lifetime: Duration::from_secs(120),
        },
    )?
    .register(template)
}

fn definition() -> Result<Agent> {
    Agent::builder("desk").tool("verify").max_steps(3).build()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let dir = tempfile::tempdir().map_err(|_| Error::Storage)?;
    let path = dir.path().join("desk.db");
    let key = InstanceKey::new(Scope::new("demo", "operator", "desk")?, "desk-1")?;
    let id = TemplateId::new("desk", "v1")?;
    let revision = {
        let db = SqliteStore::open(&path).await?;
        let rt = Runtime::new(Echo).tool(verify())?;
        let owner = key.scope().clone();
        let template = AgentTemplate::new(definition()?, &id.version, move |s, p| {
            *s == owner && p.is_none()
        })?
        .with_workflow(plan()?)?;
        template.pin(&db).await?;
        let pool = pool(&rt, template)?;
        let state = pool
            .create_sleeping(&db, &key, &id.name, &id.version)
            .await?;
        pool.enqueue_event(&db, &key, state.revision(), "event-1", "ticket-7")
            .await?
            .revision()
    };

    let db = SqliteStore::open(&path).await?;
    let expected = definition()?;
    let owner = key.scope().clone();
    let template = AgentTemplate::restore_workflow(
        &db,
        &id,
        plan()?,
        |d, c| d == expected.definition() && c.is_empty(),
        move |s, p| *s == owner && p.is_none(),
    )
    .await?;
    let rt = Runtime::new(Echo).tool(verify())?;
    let wake = pool(&rt, template)?
        .deliver_event(&db, &key, revision, "event-1", &Cancellation::default())
        .await?;
    println!(
        "{} steps={} remaining={}",
        wake.report.output?,
        wake.report.steps,
        wake.state.remaining()
    );
    Ok(())
}
