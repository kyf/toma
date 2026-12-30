use std::time::Duration;
use toma::{
    ActionKind, Agent, AgentTemplate, Cancellation, Error, InstanceLimits, InstancePool, Result,
    RunKey, Runtime, Scope, TemplateId, Workflow, WorkflowInput, WorkflowPhase, WorkflowStep,
    WorkflowStore,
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
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir().map_err(|_| Error::Storage)?;
    let path = dir.path().join("desk.db");
    let key = RunKey::new(
        Scope::new("demo", "operator", "desk")?,
        "desk-1",
        "ticket",
        "run-1",
    )?;
    let id = TemplateId::new("desk", "v1")?;
    {
        let db = SqliteStore::open(&path).await?;
        let rt = Runtime::new(Echo).tool(verify())?;
        let owner = key.scope().clone();
        let template = AgentTemplate::new(definition()?, &id.version, move |s, p| {
            *s == owner && p.is_none()
        })?
        .with_workflow(plan()?)?;
        template.pin(&db).await?;
        let pool = pool(&rt, template)?;
        let cancel = Cancellation::default();
        let initial = pool
            .create_workflow(&db, &key, &id, "ticket-7", &cancel)
            .await?;
        let model = pool.advance_workflow(&db, &key, initial, &cancel).await?;
        assert_eq!(model.next_action, Some(ActionKind::Tool));
        assert!(model.output.is_none());
    }

    // Rebuild the host and recover the committed action, without the old process's revision.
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
    let pool = pool(&rt, template)?;
    let cancel = Cancellation::default();
    let saved = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    if saved.phase() != WorkflowPhase::Ready || saved.next_action() != Some(ActionKind::Tool) {
        return Err(Error::InvalidTransition);
    }
    let tool = pool
        .advance_workflow(&db, &key, saved.revision(), &cancel)
        .await?;
    assert_eq!(tool.next_action, Some(ActionKind::Complete));
    let done = pool
        .advance_workflow(&db, &key, tool.revision, &cancel)
        .await?;
    let answer = pool
        .read_workflow_output(&db, &key, done.revision, &cancel)
        .await?;
    assert_eq!(done.output.as_ref(), Some(&answer));
    println!(
        "resumed={} steps={} revision={} answer={answer}",
        saved.revision(),
        done.steps,
        done.revision
    );
    Ok(())
}
