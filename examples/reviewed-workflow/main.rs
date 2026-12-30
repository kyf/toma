use std::time::Duration;
use toma::{
    Agent, AgentTemplate, ApprovalDecision, Cancellation, Error, InstanceLimits, InstancePool,
    Reply, Result, RunKey, Runtime, Scope, TemplateId, Workflow, WorkflowPhase, WorkflowStep,
    WorkflowStore,
};
use toma_mock::Scripted;
use toma_storage_sqlite::SqliteStore;

fn plan() -> Result<Workflow> {
    Workflow::new(vec![WorkflowStep::Model, WorkflowStep::Approval])
}

fn definition() -> Result<Agent> {
    Agent::builder("tutor")
        .output("feedback")
        .max_steps(2)
        .timeout_ms(600_000)
        .build()
}

fn pool(rt: &Runtime, template: AgentTemplate) -> Result<InstancePool<'_>> {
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
    .register(template)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir().map_err(|_| Error::Storage)?;
    let path = dir.path().join("lesson.db");
    let student = Scope::new("demo", "learner", "exercise")?;
    let key = RunKey::new(student.clone(), "tutor-1", "exercise-7", "attempt-1")?;
    let id = TemplateId::new("tutor", "v1")?;
    let cancel = Cancellation::default();
    let fixture = "Use the past tense here.";
    {
        let db = SqliteStore::open(&path).await?;
        let owner = student.clone();
        let template = AgentTemplate::new(definition()?, &id.version, move |s, parent| {
            *s == owner && parent.is_none()
        })?
        .with_workflow(plan()?)?;
        template.pin(&db).await?;
        let raw = serde_json::to_string(fixture).map_err(|_| Error::InvalidOutput)?;
        let rt = Runtime::new(Scripted(vec![Reply::Final(raw.into())]))
            .output::<String, _>("feedback", |_, value| !value.is_empty())?;
        let p = pool(&rt, template)?;
        let rev = p
            .create_workflow(&db, &key, &id, "Yesterday I walk to school.", &cancel)
            .await?;
        let model = p.advance_workflow(&db, &key, rev, &cancel).await?;
        let hold = p
            .advance_workflow(&db, &key, model.revision, &cancel)
            .await?;
        assert_eq!(hold.phase, WorkflowPhase::WaitingApproval);
        assert!(hold.output.is_none());
        println!("{:?} revision={}", hold.phase, hold.revision);
    }

    // Reopen with no remaining model replies. The host must re-authorize the reviewer.
    let db = SqliteStore::open(&path).await?;
    let expected = definition()?;
    let template = AgentTemplate::restore_workflow(
        &db,
        &id,
        plan()?,
        |def, children| def == expected.definition() && children.is_empty(),
        move |s, parent| *s == student && parent.is_none(),
    )
    .await?;
    let rt = Runtime::new(Scripted(vec![]))
        .output::<String, _>("feedback", |_, value| !value.is_empty())?;
    let p = pool(&rt, template)?;
    let snapshot = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let teacher = Scope::new("demo", "teacher", "review")?;
    // Offline stand-in for a teacher's authenticated decision on this exact answer.
    let rev = p
        .review_workflow_output(
            &db,
            &key,
            &snapshot,
            &teacher,
            &cancel,
            |actor, run, value| {
                if actor != &teacher || run != &key || value != fixture {
                    return Err(Error::Denied);
                }
                Ok(ApprovalDecision::Approve)
            },
        )
        .await?;
    let feedback = p.read_workflow_output(&db, &key, rev, &cancel).await?;
    println!("approved revision={rev} feedback={feedback}");
    Ok(())
}
