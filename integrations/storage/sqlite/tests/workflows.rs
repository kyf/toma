use serde_json::{Value, json};
use std::{
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::{
    WorkflowInput::{Fixed, Previous},
    WorkflowStep::{Branch, Model},
    storage::{TemplateBytes, WorkflowChange},
    *,
};
use toma_mock::{Echo, Scripted};
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn scope() -> Scope {
    Scope::new("org", "operator", "case").unwrap()
}
fn key() -> RunKey {
    RunKey::new(scope(), "desk", "ticket", "attempt-1").unwrap()
}
fn id() -> TemplateId {
    TemplateId::new("support", "v1").unwrap()
}
fn tool(input: WorkflowInput) -> WorkflowStep {
    WorkflowStep::Tool {
        name: "check".into(),
        input,
    }
}
fn plan() -> Workflow {
    Workflow::new(vec![
        tool(Previous),
        Branch {
            field: "urgent".into(),
            if_true: vec![tool(Fixed(json!("review")))],
            if_false: vec![tool(Fixed(json!("standard")))],
        },
        Model,
        tool(Previous),
    ])
    .unwrap()
}
fn agent() -> Agent {
    Agent::builder("support")
        .tool("check")
        .max_steps(5)
        .build()
        .unwrap()
}
fn template() -> AgentTemplate {
    AgentTemplate::new(agent(), "v1", |s, p| s == &scope() && p.is_none())
        .unwrap()
        .with_workflow(plan())
        .unwrap()
}
fn pool(rt: &Runtime, template: AgentTemplate, steps: u32) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: steps,
            lifetime: Duration::from_secs(180),
        },
    )
    .unwrap()
    .register(template)
    .unwrap()
}

#[derive(Default, Clone)]
struct Probe(Arc<Mutex<Vec<String>>>);
impl Probe {
    fn runtime(&self) -> Runtime {
        Runtime::new(self.clone()).tool(self.clone()).unwrap()
    }
    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}
#[async_trait]
impl Tool for Probe {
    type Input = String;
    type Output = Value;
    fn name(&self) -> &str {
        "check"
    }
    fn description(&self) -> &str {
        "Validate the routing suggestion"
    }
    async fn execute(&self, s: &Scope, input: String) -> Result<Value> {
        assert_eq!(s, &scope());
        self.0.lock().unwrap().push(input.clone());
        Ok(match input.as_str() {
            "private-ticket" => json!({"urgent":true}),
            "review" | "standard" => json!(input),
            "approved" => json!({"state":"accepted"}),
            _ => return Err(Error::InvalidInput),
        })
    }
}

#[async_trait]
impl ModelProvider for Probe {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        assert!(req.tools.is_empty());
        assert!(matches!(req.history, [Turn::User(_),
            Turn::Assistant(Reply::Call(a)),Turn::ToolResult{call_id:first,..},
            Turn::Assistant(Reply::Call(b)),Turn::ToolResult{call_id:second,output}]
            if a.id=="wf-1" && first==&a.id && b.id=="wf-2" && second==&b.id && output=="review"));
        self.0.lock().unwrap().push("model".into());
        Ok(Reply::Final(json!("approved")))
    }
}

async fn start(db: &dyn WorkflowStore, p: &InstancePool<'_>) -> Result<u64> {
    p.create_workflow(
        db,
        &key(),
        &id(),
        "private-ticket",
        &Cancellation::default(),
    )
    .await
}

async fn contract(db: &dyn WorkflowStore) -> Result<()> {
    let probe = Probe::default();
    let rt = probe.runtime();
    let t = template();
    t.pin(db).await?;
    let p = pool(&rt, t, 5);
    let token = Cancellation::default();
    let mut rev = start(db, &p).await?;
    assert_eq!(rev, 1);
    assert_eq!(start(db, &p).await, Err(Error::Conflict));
    assert!(probe.calls().is_empty());
    let kinds = [
        ActionKind::Tool,
        ActionKind::Tool,
        ActionKind::Model,
        ActionKind::Tool,
        ActionKind::Complete,
    ];
    for (index, kind) in kinds.iter().enumerate() {
        let state = db.load_workflow(&key()).await?.unwrap();
        assert_eq!(state.phase(), WorkflowPhase::Ready);
        assert_eq!(state.steps(), index as u32);
        assert_eq!(state.next_action(), Some(*kind));
        assert_eq!(state.history().len(), [1, 3, 5, 6, 8][index]);
        let report = p.advance_workflow(db, &key(), rev, &token).await?;
        assert_eq!(report.steps, index as u32 + 1);
        assert_eq!(report.revision, rev + 2);
        assert_eq!(report.next_action, kinds.get(index + 1).copied());
        assert_eq!(
            report.output,
            (index == 4).then(|| json!({"state":"accepted"}))
        );
        assert!(
            !serde_json::to_string(&report.events)
                .unwrap()
                .contains("private-ticket")
        );
        assert!(matches!(
            p.advance_workflow(db, &key(), rev, &token).await,
            Err(Error::Conflict)
        ));
        rev = report.revision;
    }
    assert!(matches!(
        p.advance_workflow(db, &key(), rev, &token).await,
        Err(Error::InvalidTransition)
    ));
    for _ in 0..2 {
        assert_eq!(
            p.read_workflow_output(db, &key(), rev, &token).await?,
            json!({"state":"accepted"})
        );
    }
    assert_eq!(
        probe.calls(),
        ["private-ticket", "review", "model", "approved"]
    );
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 11);
    Ok(())
}

#[tokio::test]
async fn call_pairs_cost_one_step_and_every_mandatory_node_runs_on_both_stores() -> Result<()> {
    contract(&MemoryStore::default()).await?;
    let dir = tempdir().unwrap();
    contract(&SqliteStore::open(dir.path().join("workflow.db")).await?).await
}

#[tokio::test]
async fn two_connections_may_only_dispatch_a_step_once() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("workflow.db");
    let left = SqliteStore::open(&file).await?;
    let right = SqliteStore::open(&file).await?;
    template().pin(&left).await?;
    let probe = Probe::default();
    let rt = probe.runtime();
    let a = pool(&rt, template(), 5);
    let b = pool(&rt, template(), 5);
    let rev = start(&left, &a).await?;
    let key = key();
    let token = Cancellation::default();
    let (l, r) = tokio::join!(
        a.advance_workflow(&left, &key, rev, &token),
        b.advance_workflow(&right, &key, rev, &token)
    );
    assert!(matches!(
        (l, r),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(probe.calls(), ["private-ticket"]);
    let state = right.load_workflow(&key).await?.unwrap();
    assert_eq!(state.revision(), 3);
    assert_eq!(state.history().len(), 3);
    Ok(())
}

#[tokio::test]
async fn smaller_step_limits_persist_and_preclaim_revocation_preserves_ready() -> Result<()> {
    let db = MemoryStore::default();
    let probe = Probe::default();
    let flag = Arc::new(AtomicBool::new(true));
    let live = flag.clone();
    let rt = probe
        .runtime()
        .policy(move |_: &Scope, _: &Action| live.load(SeqCst));
    template().pin(&db).await?;
    let wide = pool(&rt, template(), 5);
    let small = pool(&rt, template(), 1);
    start(&db, &wide).await?;
    let token = Cancellation::default();
    flag.store(false, SeqCst);
    assert!(matches!(
        wide.advance_workflow(&db, &key(), 1, &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 1);
    flag.store(true, SeqCst);
    small.advance_workflow(&db, &key(), 1, &token).await?;
    assert!(matches!(
        wide.advance_workflow(&db, &key(), 3, &token).await,
        Err(Error::StepLimit)
    ));
    assert_eq!(db.load_workflow(&key()).await?.unwrap().max_steps(), 1);
    assert_eq!(probe.calls(), ["private-ticket"]);
    Ok(())
}

#[tokio::test]
async fn current_template_and_runtime_bindings_must_match_and_writes_are_excluded() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Probe::default().runtime();
    let p = pool(&rt, template(), 5);
    assert_eq!(start(&db, &p).await, Err(Error::Denied));
    template().pin(&db).await?;
    start(&db, &p).await?;
    assert!(db.load_loop(&key()).await?.is_none());
    let token = Cancellation::default();
    let changed = AgentTemplate::new(agent(), "v1", |_, _| true)?
        .with_workflow(Workflow::new(vec![Model])?)?;
    assert!(matches!(
        pool(&rt, changed, 5)
            .advance_workflow(&db, &key(), 1, &token)
            .await,
        Err(Error::Denied)
    ));
    let drift = Probe::default()
        .runtime()
        .policy(|_: &Scope, _: &Action| true);
    assert!(matches!(
        pool(&drift, template(), 5)
            .advance_workflow(&db, &key(), 1, &token)
            .await,
        Err(Error::Denied)
    ));
    let plain = AgentTemplate::new(agent(), "v1", |_, _| true)?;
    assert!(matches!(
        pool(&rt, plain, 5)
            .advance_workflow(&db, &key(), 1, &token)
            .await,
        Err(Error::Config(_))
    ));
    let foreign = RunKey::new(
        Scope::new("other", "operator", "case")?,
        "desk",
        "ticket",
        "attempt-1",
    )?;
    assert!(matches!(
        p.advance_workflow(&db, &foreign, 1, &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 1);
    let write = AgentTemplate::new(
        Agent::builder("support").write_tool("submit").build()?,
        "v1",
        |_, _| true,
    )?
    .with_workflow(Workflow::new(vec![Model])?)?;
    let separate = MemoryStore::default();
    write.pin(&separate).await?;
    assert!(matches!(
        start(&separate, &pool(&rt, write, 5)).await,
        Err(Error::Config(_))
    ));
    assert!(separate.load_workflow(&key()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_model_cannot_turn_an_intermediate_reply_into_a_tool_request() -> Result<()> {
    let db = MemoryStore::default();
    let probe = Probe::default();
    let rt = Runtime::new(Scripted(vec![Reply::Call(ToolCall {
        id: "wf-1".into(),
        name: "check".into(),
        arguments: json!("review"),
    })]))
    .tool(probe.clone())?;
    let t = AgentTemplate::new(agent(), "v1", |_, _| true)?
        .with_workflow(Workflow::new(vec![Model, tool(Previous)])?)?;
    t.pin(&db).await?;
    let p = pool(&rt, t, 5);
    start(&db, &p).await?;
    let token = Cancellation::default();
    assert!(matches!(
        p.advance_workflow(&db, &key(), 1, &token).await,
        Err(Error::Protocol)
    ));
    assert_eq!(
        db.load_workflow(&key()).await?.unwrap().phase(),
        WorkflowPhase::InFlight
    );
    assert!(matches!(
        p.advance_workflow(&db, &key(), 2, &token).await,
        Err(Error::InvalidTransition)
    ));
    assert!(probe.calls().is_empty());
    Ok(())
}

#[path = "workflows/integrity.rs"]
mod integrity;
#[path = "workflows/recovery.rs"]
mod recovery;

#[path = "workflows/approval.rs"]
mod approval;

#[path = "workflows/writes.rs"]
mod writes;
