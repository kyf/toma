use super::*;
use toma::WorkflowStep::{Approval, Write};

#[derive(serde::Serialize, serde::Deserialize)]
struct Order {
    units: u32,
}

struct Orders {
    version: &'static str,
    live: AtomicBool,
    writes: AtomicUsize,
    lookups: AtomicUsize,
    receipt: AtomicBool,
}

impl Orders {
    fn new() -> Self {
        Self {
            version: "v2",
            live: AtomicBool::new(true),
            writes: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
            receipt: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl WriteTool for Orders {
    type Input = Order;
    fn name(&self) -> &str {
        "order"
    }
    fn version(&self) -> &str {
        self.version
    }
    fn authorize(&self, s: &Scope, input: &Order) -> bool {
        self.live.load(SeqCst) && s == &scope() && input.units == 7
    }
    async fn write(&self, c: WriteContext<'_>, _: Order) -> Result<String> {
        assert!(c.operation_id.contains("operation"));
        assert_eq!(c.scope, &scope());
        self.writes.fetch_add(1, SeqCst);
        self.receipt.store(true, SeqCst);
        Ok("secret-receipt".into())
    }
    async fn lookup(&self, c: WriteContext<'_>, _: Order) -> Result<Option<String>> {
        assert!(c.operation_id.contains("operation"));
        self.lookups.fetch_add(1, SeqCst);
        Ok(self.receipt.load(SeqCst).then(|| "secret-receipt".into()))
    }
}

fn write(input: WorkflowInput) -> WorkflowStep {
    Write {
        name: "order".into(),
        version: "v2".into(),
        input,
    }
}
fn fixed() -> WorkflowStep {
    write(Fixed(json!({"units":7})))
}
fn build(steps: Vec<WorkflowStep>) -> Result<AgentTemplate> {
    AgentTemplate::new(
        Agent::builder("support").write_tool("order").build()?,
        "v1",
        |s, p| s == &scope() && p.is_none(),
    )?
    .with_workflow(Workflow::new(steps)?)
}
fn gate() -> Scope {
    Scope::new("org", "admin", "orders").unwrap()
}
async fn current(db: &dyn WorkflowStore) -> Result<WorkflowState> {
    db.load_workflow(&key()).await?.ok_or(Error::Storage)
}
async fn setup<'a>(
    db: &dyn WorkflowStore,
    rt: &'a Runtime,
    steps: Vec<WorkflowStep>,
) -> Result<InstancePool<'a>> {
    let t = build(steps)?;
    t.pin(db).await?;
    let p = pool(rt, t, 6);
    start(db, &p).await?;
    Ok(p)
}
async fn submit(
    db: &dyn WorkflowStore,
    p: &InstancePool<'_>,
    t: &impl WriteTool,
    operation: &str,
) -> Result<RunState> {
    let s = current(db).await?;
    p.workflow_approval(db, &key(), &s, t, &Cancellation::default())
        .await?
        .submit(operation, s.expires_at_ms())
        .await
}
async fn decide(
    db: &dyn WorkflowStore,
    p: &InstancePool<'_>,
    t: &impl WriteTool,
    choice: ApprovalDecision,
) -> Result<RunState> {
    p.workflow_approval(db, &key(), &current(db).await?, t, &Cancellation::default())
        .await?
        .decide(&gate(), choice, |r, k, i, d| {
            r == &gate() && k == &key() && i.call.arguments == json!({"units":7}) && d == choice
        })
        .await
}
async fn dispatch(
    db: &dyn WorkflowStore,
    p: &InstancePool<'_>,
    t: &impl WriteTool,
) -> Result<RunState> {
    p.workflow_approval(db, &key(), &current(db).await?, t, &Cancellation::default())
        .await?
        .resume()
        .await
}
async fn share(
    db: &dyn WorkflowStore,
    p: &InstancePool<'_>,
    t: &impl WriteTool,
) -> Result<LoopReport> {
    p.workflow_approval(db, &key(), &current(db).await?, t, &Cancellation::default())
        .await?
        .share_status(|_, _, _| true)
        .await
}

#[tokio::test]
async fn private_write_and_delivery_approval_are_independent_across_restarts() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("write.db");
    let rt = Runtime::new(Echo);
    let t = Orders::new();
    let token = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        let p = setup(&db, &rt, vec![fixed(), Approval]).await?;
        let ready = current(&db).await?;
        assert_eq!(ready.next_action(), Some(ActionKind::Write));
        assert!(matches!(
            p.advance_workflow(&db, &key(), 1, &token).await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            db.change_workflow(
                &key(),
                Some(&ready),
                WorkflowChange::Claim {
                    max_steps: 5,
                    expires_at_ms: ready.expires_at_ms()
                }
            )
            .await,
            Err(Error::InvalidTransition)
        ));
        assert_eq!(
            submit(&db, &p, &t, "operation").await?.phase(),
            RunPhase::WaitingApproval
        );
        assert!(db.load(&key()).await?.is_none() && db.load_loop(&key()).await?.is_none());
        assert!(matches!(
            dispatch(&db, &p, &t).await,
            Err(Error::InvalidTransition)
        ));
        assert_eq!(
            decide(&db, &p, &t, ApprovalDecision::Approve)
                .await?
                .phase(),
            RunPhase::Approved
        );
        assert_eq!(t.writes.load(SeqCst), 0);
    }
    let db = SqliteStore::open(&path).await?;
    let t2 = AgentTemplate::restore_workflow(
        &db,
        &id(),
        Workflow::new(vec![fixed(), Approval])?,
        |d, c| d.write_tools == ["order"] && c.is_empty(),
        |s, _| s == &scope(),
    )
    .await?;
    let p = pool(&rt, t2, 6);
    let approved = current(&db).await?;
    assert_eq!(
        (approved.phase(), approved.revision(), approved.steps()),
        (WorkflowPhase::WaitingWrite, 3, 0)
    );
    assert!(matches!(
        p.advance_workflow(&db, &key(), 3, &token).await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        share(&db, &p, &t).await,
        Err(Error::InvalidTransition)
    ));
    let completed = dispatch(&db, &p, &t).await?;
    assert_eq!(completed.receipt(), Some("secret-receipt"));
    assert!(matches!(
        dispatch(&db, &p, &t).await,
        Err(Error::InvalidTransition)
    ));
    let state = current(&db).await?;
    assert!(matches!(
        p.workflow_approval(&db, &key(), &state, &t, &token)
            .await?
            .share_status(|_, _, _| false)
            .await,
        Err(Error::Denied)
    ));
    let shared = share(&db, &p, &t).await?;
    assert_eq!(
        (shared.steps, shared.revision, shared.next_action),
        (1, 6, Some(ActionKind::Complete))
    );
    let state = current(&db).await?;
    let transcript = serde_json::to_string(state.history()).unwrap();
    for secret in ["units", "operation", "secret-receipt", "admin"] {
        assert!(!transcript.contains(secret));
    }
    assert_eq!(
        state.settled_writes().next().unwrap().1.receipt(),
        Some("secret-receipt")
    );
    let hold = p.advance_workflow(&db, &key(), 6, &token).await?;
    assert_eq!(hold.phase, WorkflowPhase::WaitingApproval);
    assert!(hold.output.is_none());
    let rev = p
        .review_workflow_output(
            &db,
            &key(),
            &current(&db).await?,
            &gate(),
            &token,
            |_, _, v| {
                assert_eq!(v, &json!({"completed":true,"status":"completed"}));
                Ok(ApprovalDecision::Approve)
            },
        )
        .await?;
    assert_eq!(
        p.read_workflow_output(&db, &key(), rev, &token).await?,
        json!({"completed":true,"status":"completed"})
    );
    assert_eq!(t.writes.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn write_requires_the_declared_node_version_typed_input_and_both_policy_ids() -> Result<()> {
    let rt = Runtime::new(Echo);
    assert!(matches!(
        AgentTemplate::new(agent(), "v1", |_, _| true)?
            .with_workflow(Workflow::new(vec![fixed()])?),
        Err(Error::Denied)
    ));
    assert!(matches!(
        build(vec![WorkflowStep::Tool {
            name: "order".into(),
            input: Previous
        }]),
        Err(Error::Denied)
    ));
    let plain = Agent::builder("support")
        .write_tool("order")
        .strategy(Workflow::new(vec![fixed()])?)
        .build()?;
    assert_eq!(
        rt.run(&plain, &scope(), "private").await.output,
        Err(Error::Denied)
    );
    let t = Orders::new();
    let db = MemoryStore::default();
    let p = setup(&db, &rt, vec![fixed()]).await?;
    let drift = Orders {
        version: "v3",
        ..Orders::new()
    };
    assert!(matches!(
        submit(&db, &p, &drift, "operation").await,
        Err(Error::Denied)
    ));
    let ready = current(&db).await?;
    assert!(matches!(
        p.workflow_approval(&db, &key(), &ready, &t, &Cancellation::default())
            .await?
            .submit("operation", ready.expires_at_ms() + 1)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(current(&db).await?.revision(), 1);
    let db = MemoryStore::default();
    let p = setup(
        &db,
        &rt,
        vec![write(Fixed(json!({"units":7,"extra":false})))],
    )
    .await?;
    assert!(matches!(
        submit(&db, &p, &t, "operation").await,
        Err(Error::InvalidInput)
    ));
    for block in ["proposal", "wf-write-1", "operation"] {
        let db = MemoryStore::default();
        let rt = Runtime::new(Echo).policy(move |_: &Scope, a: &Action| match a {
            Action::RequestWrite { .. } => block != "proposal",
            Action::CallTool(c) => block != c.id,
            _ => true,
        });
        let p = setup(&db, &rt, vec![fixed()]).await?;
        assert!(matches!(
            submit(&db, &p, &t, "operation").await,
            Err(Error::Denied)
        ));
        assert_eq!(current(&db).await?.revision(), 1);
    }
    assert_eq!(t.writes.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn rejection_and_withdrawal_route_only_to_the_negative_branch() -> Result<()> {
    for status in ["rejected", "cancelled"] {
        let db = MemoryStore::default();
        let probe = Probe::default();
        let rt = probe.runtime();
        let template = AgentTemplate::new(
            Agent::builder("support")
                .tool("check")
                .write_tool("order")
                .build()?,
            "v1",
            |_, _| true,
        )?
        .with_workflow(Workflow::new(vec![
            fixed(),
            Branch {
                field: "completed".into(),
                if_true: vec![tool(Fixed(json!("approved")))],
                if_false: vec![tool(Fixed(json!("standard")))],
            },
        ])?)?;
        template.pin(&db).await?;
        let p = pool(&rt, template, 3);
        start(&db, &p).await?;
        let t = Orders::new();
        submit(&db, &p, &t, "operation").await?;
        let token = Cancellation::default();
        if status == "rejected" {
            decide(&db, &p, &t, ApprovalDecision::Reject).await?;
        } else {
            decide(&db, &p, &t, ApprovalDecision::Approve).await?;
            p.workflow_approval(&db, &key(), &current(&db).await?, &t, &token)
                .await?
                .withdraw()
                .await?;
        }
        assert!(matches!(
            dispatch(&db, &p, &t).await,
            Err(Error::InvalidTransition)
        ));
        assert_eq!(
            current(&db).await?.pending_write_status(),
            Some(json!({"status":status,"completed":false}))
        );
        let shared = share(&db, &p, &t).await?;
        let tool = p
            .advance_workflow(&db, &key(), shared.revision, &token)
            .await?;
        assert_eq!(
            p.advance_workflow(&db, &key(), tool.revision, &token)
                .await?
                .output,
            Some(json!("standard"))
        );
        assert_eq!(probe.calls(), ["standard"]);
        assert_eq!(t.writes.load(SeqCst), 0);
    }
    Ok(())
}

#[path = "writes/recovery.rs"]
mod recovery;

#[tokio::test]
async fn multiple_nodes_keep_stable_operations_and_preserve_step_limits() -> Result<()> {
    let rt = Runtime::new(Scripted(vec![Reply::Final(json!({"units":7}))]));
    let t = Orders::new();
    let db = MemoryStore::default();
    let steps = || vec![Model, write(Previous), fixed()];
    let p = setup(&db, &rt, steps()).await?;
    let token = Cancellation::default();
    p.advance_workflow(&db, &key(), 1, &token).await?;
    submit(&db, &p, &t, "operation-1").await?;
    decide(&db, &p, &t, ApprovalDecision::Approve).await?;
    dispatch(&db, &p, &t).await?;
    let first = share(&db, &p, &t).await?;
    assert_eq!(
        (first.steps, first.next_action),
        (2, Some(ActionKind::Write))
    );
    let small = pool(&rt, build(steps())?, 2);
    assert!(matches!(
        submit(&db, &small, &t, "operation-2").await,
        Err(Error::StepLimit)
    ));
    assert!(matches!(
        submit(&db, &p, &t, "operation-1").await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(current(&db).await?.revision(), first.revision);
    submit(&db, &p, &t, "operation-2").await?;
    decide(&db, &p, &t, ApprovalDecision::Reject).await?;
    let next = share(&db, &p, &t).await?;
    let state = current(&db).await?;
    assert_eq!(
        state
            .settled_writes()
            .map(|(i, w)| (i, w.phase()))
            .collect::<Vec<_>>(),
        [(2, RunPhase::Completed), (3, RunPhase::Rejected)]
    );
    let end = p
        .advance_workflow(&db, &key(), next.revision, &token)
        .await?;
    assert_eq!(
        end.output,
        Some(json!({"completed":false,"status":"rejected"}))
    );
    assert_eq!((end.steps, t.writes.load(SeqCst)), (4, 1));
    Ok(())
}

#[tokio::test]
async fn corrupted_status_or_intent_cannot_unlock_a_following_node() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("bad.db");
    let db = SqliteStore::open(&file).await?;
    let rt = Runtime::new(Echo);
    let t = Orders::new();
    let p = setup(&db, &rt, vec![fixed(), Model]).await?;
    submit(&db, &p, &t, "operation").await?;
    decide(&db, &p, &t, ApprovalDecision::Reject).await?;
    share(&db, &p, &t).await?;
    let saved = current(&db).await?;
    let raw = String::from_utf8(saved.encode()?).unwrap();
    let conn = rusqlite::Connection::open(&file).unwrap();
    for changed in [
        raw.replace(r#""units":7"#, r#""units":6"#),
        raw.replace(r#""tool_version":"v2""#, r#""tool_version":"v3""#),
        raw.replace(r#""step":1"#, r#""step":2"#),
        raw.replace(r#""completed":false"#, r#""completed":true"#),
        raw.replace(r#""call_id":"wf-write-1""#, r#""call_id":"wf-1""#),
        raw.replace(r#""arguments":{}"#, r#""arguments":{"units":7}"#),
        raw.replace(r#""format":3"#, r#""format":1"#),
    ] {
        assert_ne!(raw, changed);
        conn.execute(
            "UPDATE toma_workflows_v1 SET checkpoint=?1",
            [changed.as_bytes()],
        )
        .unwrap();
        assert!(matches!(
            p.advance_workflow(&db, &key(), saved.revision(), &Cancellation::default())
                .await,
            Err(Error::Storage | Error::Protocol)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn interruption_after_a_shared_write_redacts_the_private_records() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(Scripted(vec![]));
    let t = Orders::new();
    let p = setup(&db, &rt, vec![fixed(), Model]).await?;
    submit(&db, &p, &t, "operation").await?;
    decide(&db, &p, &t, ApprovalDecision::Approve).await?;
    dispatch(&db, &p, &t).await?;
    let shared = share(&db, &p, &t).await?;
    assert!(
        p.advance_workflow(&db, &key(), shared.revision, &Cancellation::default())
            .await
            .is_err()
    );
    let claim = current(&db).await?;
    let closed = p
        .close_interrupted_workflow(&db, &key(), &claim, &gate(), "case-1", |_, _, _, _| true)
        .await?;
    assert_eq!(closed.phase(), WorkflowPhase::Interrupted);
    let raw = closed.encode()?;
    assert!(WorkflowState::decode(&key(), &raw)? == closed);
    let bytes = String::from_utf8(raw).unwrap();
    for secret in ["order", "operation", "secret-receipt", "private-ticket"] {
        assert!(!bytes.contains(secret));
    }
    Ok(())
}

#[tokio::test]
async fn changed_version_subject_and_revocation_block_review_or_dispatch() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(Echo);
    let t = Orders::new();
    let p = setup(&db, &rt, vec![fixed()]).await?;
    submit(&db, &p, &t, "operation").await?;
    let s = current(&db).await?;
    let other = Scope::new("other", "admin", "desk")?;
    let token = Cancellation::default();
    assert!(matches!(
        p.workflow_approval(&db, &key(), &s, &t, &token)
            .await?
            .decide(&other, ApprovalDecision::Approve, |_, _, _, _| panic!())
            .await,
        Err(Error::Denied)
    ));
    let k = key();
    let held = p.workflow_approval(&db, &k, &s, &t, &token).await?;
    t.live.store(false, SeqCst);
    assert!(matches!(
        held.decide(&gate(), ApprovalDecision::Approve, |_, _, _, _| panic!())
            .await,
        Err(Error::Denied)
    ));
    t.live.store(true, SeqCst);
    decide(&db, &p, &t, ApprovalDecision::Approve).await?;
    let drift = Orders {
        version: "unbound",
        ..Orders::new()
    };
    assert!(matches!(
        dispatch(&db, &p, &drift).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        p.workflow_approval(&db, &k, &s, &t, &token).await,
        Err(Error::Conflict)
    ));
    assert_eq!(current(&db).await?.revision(), 3);
    assert_eq!(t.writes.load(SeqCst), 0);
    Ok(())
}

struct StatusOnly;
#[async_trait]
impl ModelProvider for StatusOnly {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        assert!(req.tools.is_empty());
        let [
            Turn::User(_),
            Turn::Assistant(Reply::Call(call)),
            Turn::ToolResult { call_id, output },
        ] = req.history
        else {
            return Err(Error::Protocol);
        };
        assert_eq!(call.id, "wf-write-1");
        assert_eq!(&call.id, call_id);
        assert_eq!(call.arguments, json!({}));
        assert_eq!(output, &json!({"status":"completed","completed":true}));
        let transcript = serde_json::to_string(req.history).unwrap();
        for private in ["units", "admin", "operation", "secret-receipt"] {
            assert!(!transcript.contains(private));
        }
        Ok(Reply::Final(json!("recorded")))
    }
}
#[tokio::test]
async fn subsequent_model_receives_only_a_redacted_call_and_an_authorized_status() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(StatusOnly);
    let t = Orders::new();
    let p = setup(&db, &rt, vec![fixed(), Model]).await?;
    submit(&db, &p, &t, "operation").await?;
    decide(&db, &p, &t, ApprovalDecision::Approve).await?;
    dispatch(&db, &p, &t).await?;
    let next = share(&db, &p, &t).await?;
    let token = Cancellation::default();
    let model = p
        .advance_workflow(&db, &key(), next.revision, &token)
        .await?;
    assert_eq!(
        p.advance_workflow(&db, &key(), model.revision, &token)
            .await?
            .output,
        Some(json!("recorded"))
    );
    Ok(())
}
