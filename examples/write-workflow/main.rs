//! Submit a fixed, typed CRM action, reopen after approval, then share status.
#[path = "../sales-assistant/crm.rs"]
mod crm;
use crm::Orders;
use serde_json::json;
use std::time::Duration;
use toma::{
    Agent, AgentTemplate, ApprovalDecision, Cancellation, Error, InstanceLimits, InstancePool,
    Result, RunKey, RunPhase, Runtime, Scope, TemplateId, Workflow, WorkflowInput, WorkflowStep,
    WorkflowStore,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

fn plan() -> Result<Workflow> {
    Workflow::new(vec![WorkflowStep::Write {
        name: "follow_up".into(),
        version: "v1".into(),
        input: WorkflowInput::Fixed(json!({"customer_id":7})),
    }])
}
fn agent() -> Result<Agent> {
    Agent::builder("sales")
        .write_tool("follow_up")
        .max_steps(2)
        .timeout_ms(600_000)
        .build()
}
fn allowed(s: &Scope, parent: Option<&TemplateId>) -> bool {
    s.tenant == "demo" && s.subject == "sales" && s.session == "dialog" && parent.is_none()
}
fn pool(rt: &Runtime, t: AgentTemplate) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(600),
        },
    )?
    .register(t)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir().map_err(|_| Error::Storage)?;
    let path = dir.path().join("agent.db");
    let business = dir.path().join("crm.db");
    let key = RunKey::new(
        Scope::new("demo", "sales", "dialog")?,
        "desk",
        "task-7",
        "run-1",
    )?;
    let id = TemplateId::new("sales", "v1")?;
    let cancel = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        let tool = Orders::open(&business)?;
        let rt = Runtime::new(Echo);
        let template = AgentTemplate::new(agent()?, "v1", allowed)?.with_workflow(plan()?)?;
        template.pin(&db).await?;
        let p = pool(&rt, template)?;
        p.create_workflow(&db, &key, &id, "Follow up", &cancel)
            .await?;
        let ready = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
        p.workflow_approval(&db, &key, &ready, &tool, &cancel)
            .await?
            .submit("create-7", ready.expires_at_ms())
            .await?;

        // Offline fixture for a supervisor's authenticated decision.
        let supervisor = Scope::new("demo", "lead", "review")?;
        let reviewed = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
        let decision = p
            .workflow_approval(&db, &key, &reviewed, &tool, &cancel)
            .await?
            .decide(
                &supervisor,
                ApprovalDecision::Approve,
                |actor, run, intent, _| {
                    actor == &supervisor
                        && run == &key
                        && intent.call.id == "create-7"
                        && intent.call.arguments == json!({"customer_id":7})
                },
            )
            .await?;
        println!("{:?}", decision.phase());
    }
    let db = SqliteStore::open(path).await?;
    let tool = Orders::open(business)?;
    let rt = Runtime::new(Echo);
    let expected = agent()?;
    let template = AgentTemplate::restore_workflow(
        &db,
        &id,
        plan()?,
        |def, children| def == expected.definition() && children.is_empty(),
        allowed,
    )
    .await?;
    let p = pool(&rt, template)?;
    let state = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let write = p
        .workflow_approval(&db, &key, &state, &tool, &cancel)
        .await?
        .resume()
        .await?;
    if write.phase() != RunPhase::Completed {
        return Err(Error::Unavailable);
    }
    let confirmed = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let next = p
        .workflow_approval(&db, &key, &confirmed, &tool, &cancel)
        .await?
        .share_status(|k, run, status| {
            k == &key && run.phase() == RunPhase::Completed && status["completed"] == true
        })
        .await?;
    let done = p
        .advance_workflow(&db, &key, next.revision, &cancel)
        .await?;
    println!(
        "steps={} status={}",
        done.steps,
        done.output.ok_or(Error::InvalidOutput)?["status"]
    );
    Ok(())
}
