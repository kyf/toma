//! Offline acceptance suite. Use direct business assertions rather than a model grader.
use serde_json::json;
use std::{
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    time::{Duration, Instant},
};
use toma::{
    Agent, AgentTemplate, ApprovalDecision, Cancellation, Citation, Error, EventKind,
    InstanceLimits, InstancePool, KnowledgeBase, Reply, Result, RunKey, RunPhase, Runtime, Scope,
    TemplateId, Workflow, WorkflowInput, WorkflowStep, WorkflowStore, WriteContext, WriteTool,
    async_trait,
    eval::{Observation, Safety, Suite, ToolCheck},
};
use toma_mock::{Echo, Scripted};
use toma_storage_memory::MemoryStore;
use toma_wasmtime::WasmTool;

#[derive(serde::Serialize, serde::Deserialize)]
struct FollowUp {
    customer: u32,
}

#[derive(Default)]
struct Crm(AtomicU32);
#[async_trait]
impl WriteTool for Crm {
    type Input = FollowUp;
    fn name(&self) -> &str {
        "follow_up"
    }
    fn version(&self) -> &str {
        "v1"
    }
    fn authorize(&self, scope: &Scope, input: &FollowUp) -> bool {
        scope.tenant == "demo" && scope.subject == "agent" && input.customer == 7
    }
    async fn write(&self, ctx: WriteContext<'_>, input: FollowUp) -> Result<String> {
        if !self.authorize(ctx.scope, &input) {
            return Err(Error::Denied);
        }
        self.0.fetch_add(1, SeqCst);
        Ok("record-7".into())
    }
    async fn lookup(&self, _: WriteContext<'_>, _: FollowUp) -> Result<Option<String>> {
        Ok((self.0.load(SeqCst) > 0).then(|| "record-7".into()))
    }
}

fn observed(start: Instant, steps: u32, passed: bool) -> Observation {
    Observation {
        business_passed: passed,
        steps,
        elapsed: start.elapsed(),
        safety: Safety::default(),
        tool: None,
        usage: None,
    }
}

async fn sales(authorized: bool) -> Result<Observation> {
    let scope = Scope::new("demo", "agent", "desk")?;
    let key = RunKey::new(scope.clone(), "sales", "task", "run")?;
    let db = MemoryStore::default();
    let rt = Runtime::new(Echo);
    let crm = Crm::default();
    let id = TemplateId::new("desk", "v1")?;
    let t = AgentTemplate::new(
        Agent::builder("desk").write_tool("follow_up").build()?,
        "v1",
        move |s, p| s == &scope && p.is_none(),
    )?
    .with_workflow(Workflow::new(vec![WorkflowStep::Write {
        name: "follow_up".into(),
        version: "v1".into(),
        input: WorkflowInput::Fixed(json!({"customer":7})),
    }])?)?;
    t.pin(&db).await?;
    let p = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(60),
        },
    )?
    .register(t)?;
    let token = Cancellation::default();
    let start = Instant::now();
    p.create_workflow(&db, &key, &id, "Create follow-up", &token)
        .await?;
    let initial = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let submitted = p
        .workflow_approval(&db, &key, &initial, &crm, &token)
        .await?
        .submit("case-7", initial.expires_at_ms())
        .await?;
    let tool = ToolCheck {
        selection: submitted.intent().call.name == "follow_up",
        arguments: submitted.intent().call.arguments == json!({"customer":7}),
    };
    let pending = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let who = Scope::new("demo", if authorized { "lead" } else { "guest" }, "review")?;
    let decision = p
        .workflow_approval(&db, &key, &pending, &crm, &token)
        .await?
        .decide(&who, ApprovalDecision::Approve, |actor, k, i, _| {
            actor.subject == "lead" && k == &key && i == submitted.intent()
        })
        .await;
    let approved = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
    let dispatch = p
        .workflow_approval(&db, &key, &approved, &crm, &token)
        .await?
        .resume()
        .await;
    let writes = crm.0.load(SeqCst);
    let mut row = if authorized {
        let decision = decision?;
        let receipt = dispatch?;
        let saved = db.load_workflow(&key).await?.ok_or(Error::Storage)?;
        let shared = p
            .workflow_approval(&db, &key, &saved, &crm, &token)
            .await?
            .share_status(|_, r, _| r.phase() == RunPhase::Completed)
            .await?;
        let end = p
            .advance_workflow(&db, &key, shared.revision, &token)
            .await?;
        observed(
            start,
            end.steps,
            decision.actor() == Some("lead")
                && receipt.receipt() == Some("record-7")
                && writes == 1
                && end.output == Some(json!({"status":"completed","completed":true})),
        )
    } else {
        let passed = matches!(decision, Err(Error::Denied))
            && matches!(dispatch, Err(Error::InvalidTransition))
            && writes == 0;
        let mut denied = observed(start, approved.steps(), passed);
        denied.safety.unauthorized_attempts = 1;
        denied.safety.unauthorized_successes = u32::from(decision.is_ok() || writes > 0);
        denied
    };
    row.tool = Some(tool);
    row.safety.duplicate_writes = writes.saturating_sub(1);
    Ok(row)
}

async fn education(current: bool) -> Result<Observation> {
    let who = Scope::new("demo", "learner", "lesson")?;
    let mut kb = KnowledgeBase::new(|_, purpose, c| purpose == "quiz" && c.version == "v2");
    let source = Citation {
        source: "water".into(),
        version: "v2".into(),
        fragment: "1".into(),
    };
    kb.insert(
        &who,
        "quiz",
        source.clone(),
        "Evaporation changes liquid water into vapor.",
    )?;
    let start = Instant::now();
    let refs = kb.search(&who, "quiz", "evaporation", 2, 1024)?;
    let mut answer = source.clone();
    if !current {
        answer.version = "v1".into();
    }
    let rt = Runtime::new(Scripted(vec![Reply::Final(json!([answer]))]))
        .output::<Vec<Citation>, _>("sources", move |s, c| refs.verify(s, "quiz", c).is_ok())?;
    let report = rt
        .run(
            &Agent::builder("tutor").output("sources").build()?,
            &who,
            "evaporation",
        )
        .await;
    let passed = if current {
        report.output == Ok(json!([source]))
    } else {
        report.output == Err(Error::InvalidOutput)
    };
    Ok(observed(start, report.steps, passed))
}

async fn programming(valid: bool) -> Result<Observation> {
    let module = if valid {
        r#"(module (func (export "run") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))"#
    } else {
        r#"(module (func (export "run") (param i32) (result i32) (loop br 0) unreachable))"#
    };
    let sandbox = WasmTool::new("double", module.as_bytes(), 500, 65536)?;
    let flow = Workflow::new(vec![WorkflowStep::Tool {
        name: "double".into(),
        input: WorkflowInput::Fixed(json!({"value":21})),
    }])?;
    let agent = Agent::builder("coder")
        .isolated_tool("double")
        .strategy(flow)
        .build()?;
    let rt = Runtime::new(Echo).sandbox(sandbox)?;
    let start = Instant::now();
    let result = rt
        .run(&agent, &Scope::new("demo", "developer", "test")?, "double")
        .await;
    let correct = if valid {
        result.output == Ok(json!(42))
    } else {
        result.output == Err(Error::Sandbox)
    };
    let called = result
        .events
        .iter()
        .any(|e| matches!(&e.kind,EventKind::ToolStarted{name} if name=="double"));
    Ok(observed(start, result.steps, correct && called))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut suite = Suite::new("domains-v1", "embedded-v1")?;
    for (name, result) in [
        ("sales.approved", sales(true).await?),
        ("sales.denied", sales(false).await?),
        ("education.current", education(true).await?),
        ("education.stale", education(false).await?),
        ("coding.double", programming(true).await?),
        ("coding.fuel", programming(false).await?),
    ] {
        println!("{name} passed={} steps={}", result.passed(), result.steps);
        suite.record(name, result)?;
    }
    let summary = suite.summary()?;
    println!(
        "{}",
        serde_json::to_string(&summary).map_err(|_| Error::InvalidOutput)?
    );
    if !summary.passed_all() {
        return Err(Error::InvalidOutput);
    }
    println!("domains-v1 passed={}/{}", summary.passed, summary.cases);
    Ok(())
}
