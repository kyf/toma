use super::*;
use ApprovalDecision::{Approve, Reject};
use WorkflowStep::Approval;

fn gated_plan() -> Result<Workflow> {
    Workflow::new(vec![Model, Approval])
}
fn gated_agent() -> Result<Agent> {
    Agent::builder("support")
        .output("answer")
        .max_steps(2)
        .build()
}
fn gated_template() -> Result<AgentTemplate> {
    AgentTemplate::new(gated_agent()?, "v1", |s, parent| {
        *s == scope() && parent.is_none()
    })?
    .with_workflow(gated_plan()?)
}
fn reviewer() -> Scope {
    Scope::new("org", "supervisor", "desk-review").unwrap()
}
fn runtime(allowed: bool) -> Result<Runtime> {
    Runtime::new(Echo).output::<String, _>("answer", move |_, _| allowed)
}
async fn pending(
    db: &dyn WorkflowStore,
    p: &InstancePool<'_>,
    input: &str,
) -> Result<WorkflowState> {
    gated_template()?.pin(db).await?;
    let token = Cancellation::default();
    let rev = p.create_workflow(db, &key(), &id(), input, &token).await?;
    let model = p.advance_workflow(db, &key(), rev, &token).await?;
    let hold = p
        .advance_workflow(db, &key(), model.revision, &token)
        .await?;
    assert_eq!(hold.phase, WorkflowPhase::WaitingApproval);
    assert_eq!((hold.steps, hold.revision), (2, 5));
    assert_eq!(hold.next_action, None);
    assert!(hold.output.is_none());
    assert_eq!(
        hold.events.last().unwrap().kind,
        EventKind::Ended(RunStatus::Paused)
    );
    assert!(
        !serde_json::to_string(&hold.events)
            .unwrap()
            .contains("private")
    );
    let state = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(state.phase(), hold.phase);
    assert!(state.output().is_none());
    assert!(state.output_review().is_none());
    assert_eq!(
        p.read_workflow_output(db, &key(), 5, &token).await,
        Err(Error::InvalidTransition)
    );
    assert!(matches!(
        p.advance_workflow(db, &key(), 5, &token).await,
        Err(Error::InvalidTransition)
    ));
    Ok(state)
}

#[tokio::test]
async fn reopen_for_approval_and_again_for_delivery_under_current_contract() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("approval.db");
    {
        let db = SqliteStore::open(&path).await?;
        let rt = runtime(true)?;
        pending(&db, &pool(&rt, gated_template()?, 2), r#""private""#).await?;
    }
    let token = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        let original = gated_agent()?;
        let t = AgentTemplate::restore_workflow(
            &db,
            &id(),
            gated_plan()?,
            |d, c| d == original.definition() && c.is_empty(),
            |s, _| s == &scope(),
        )
        .await?;
        let state = db.load_workflow(&key()).await?.unwrap();
        assert_eq!(state.pending_output(), Some(&json!("private")));
        let stricter = runtime(false)?;
        assert_eq!(
            pool(&stricter, gated_template()?, 2)
                .review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| panic!(
                    "no access"
                ))
                .await,
            Err(Error::InvalidOutput)
        );
        let rt = runtime(true)?;
        let p = pool(&rt, t, 2);
        let rev = p
            .review_workflow_output(&db, &key(), &state, &reviewer(), &token, |s, k, value| {
                assert_eq!(s, &reviewer());
                assert!(k == &key());
                assert_eq!(value, "private");
                Ok(Approve)
            })
            .await?;
        assert_eq!(rev, 6);
        assert_eq!(
            p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| panic!(
                "stale"
            ))
            .await,
            Err(Error::Conflict)
        );
    }
    let db = SqliteStore::open(&path).await?;
    let state = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(
        (state.phase(), state.steps()),
        (WorkflowPhase::Completed, 2)
    );
    let review = state.output_review().unwrap();
    assert!(review.approved);
    assert_eq!(review.actor, "supervisor");
    assert_eq!(review.reviewed_revision, 5);
    assert!(state.pending_output().is_none());
    for accept in [false, true] {
        let rt = runtime(accept)?;
        let p = pool(&rt, gated_template()?, 2);
        let result = p.read_workflow_output(&db, &key(), 6, &token).await;
        assert_eq!(
            result,
            if accept {
                Ok(json!("private"))
            } else {
                Err(Error::InvalidOutput)
            }
        );
    }
    assert_eq!(db.load_workflow(&key()).await?.unwrap().steps(), 2);
    Ok(())
}

#[tokio::test]
async fn rejects_wrong_tenant_changed_snapshot_and_revocation_then_reject_is_final() -> Result<()> {
    let db = MemoryStore::default();
    let flag = Arc::new(AtomicBool::new(true));
    let live = flag.clone();
    let rt = runtime(true)?.policy(move |_: &Scope, _: &Action| live.load(SeqCst));
    let p = pool(&rt, gated_template()?, 2);
    let state = pending(&db, &p, r#""private""#).await?;
    let token = Cancellation::default();
    let other = Scope::new("elsewhere", "supervisor", "other")?;
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &other, &token, |_, _, _| panic!())
            .await,
        Err(Error::Denied)
    );
    let changed = pending(&MemoryStore::default(), &p, r#""different""#).await?;
    assert_eq!(
        p.review_workflow_output(
            &db,
            &key(),
            &changed,
            &reviewer(),
            &token,
            |_, _, _| panic!()
        )
        .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| Err(
            Error::Denied
        ))
        .await,
        Err(Error::Denied)
    );
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| {
            flag.store(false, SeqCst);
            Ok(Approve)
        })
        .await,
        Err(Error::Denied)
    );
    flag.store(true, SeqCst);
    let cancelled = Cancellation::default();
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &cancelled, |_, _, _| {
            cancelled.cancel();
            Ok(Approve)
        })
        .await,
        Err(Error::Cancelled)
    );
    assert!(db.load_workflow(&key()).await?.as_ref() == Some(&state));
    let rev = p
        .review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| {
            Ok(Reject)
        })
        .await?;
    let end = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(end.phase(), WorkflowPhase::Rejected);
    assert!(!end.output_review().unwrap().approved);
    assert!(end.output().is_none() && end.pending_output().is_none());
    assert_eq!(
        p.read_workflow_output(&db, &key(), rev, &token).await,
        Err(Error::InvalidTransition)
    );
    assert_eq!(
        p.review_workflow_output(&db, &key(), &end, &reviewer(), &token, |_, _, _| panic!())
            .await,
        Err(Error::InvalidTransition)
    );
    assert!(matches!(
        p.advance_workflow(&db, &key(), rev, &token).await,
        Err(Error::InvalidTransition)
    ));
    Ok(())
}

#[tokio::test]
async fn competing_approval_and_rejection_save_only_one_decision() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("decide.db");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    let rt = runtime(true)?;
    let p = pool(&rt, gated_template()?, 2);
    let state = pending(&a, &p, r#""private""#).await?;
    let key = key();
    let token = Cancellation::default();
    let left = reviewer();
    let right = Scope::new("org", "admin", "check")?;
    let (yes, no) = tokio::join!(
        p.review_workflow_output(&a, &key, &state, &left, &token, |_, _, _| Ok(Approve)),
        p.review_workflow_output(&b, &key, &state, &right, &token, |_, _, _| Ok(Reject))
    );
    let end = b.load_workflow(&key).await?.unwrap();
    let decision = end.output_review().unwrap();
    match (yes, no) {
        (Ok(6), Err(Error::Conflict)) => {
            assert_eq!(decision.actor, left.subject);
            assert_eq!(end.phase(), WorkflowPhase::Completed);
            assert_eq!(
                p.read_workflow_output(&a, &key, 6, &token).await?,
                "private"
            );
        }
        (Err(Error::Conflict), Ok(6)) => {
            assert_eq!(decision.actor, right.subject);
            assert_eq!(end.phase(), WorkflowPhase::Rejected);
            assert!(end.output().is_none());
        }
        _ => panic!("expected exactly one durable decision"),
    }
    Ok(())
}

#[tokio::test]
async fn audit_mapping_required_and_a_lost_approval_receipt_does_not_reopen_review() -> Result<()> {
    let db = super::recovery::FaultStore::default();
    let mapped = Arc::new(AtomicBool::new(true));
    let live = mapped.clone();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let context = AuditContext::new(1, 2, 3, 4, 5)?;
    let rt = runtime(true)?.audit(
        move |_, _| live.load(SeqCst).then_some(context),
        move |event| sink.lock().unwrap().push(event),
    );
    let p = pool(&rt, gated_template()?, 2);
    let state = pending(&db, &p, r#""private""#).await?;
    let token = Cancellation::default();
    events.lock().unwrap().clear();
    mapped.store(false, SeqCst);
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| panic!())
            .await,
        Err(Error::Denied)
    );
    assert!(events.lock().unwrap().is_empty());
    mapped.store(true, SeqCst);
    db.lost.store(6, SeqCst);
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| Ok(
            Approve
        ))
        .await,
        Err(Error::Storage)
    );
    {
        let events = events.lock().unwrap();
        assert_eq!(events[1].kind, AuditKind::OutputReviewRequested);
        let encoded = serde_json::to_string(&*events).unwrap();
        assert!(!encoded.contains("private") && !encoded.contains("supervisor"));
    }
    let end = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(end.phase(), WorkflowPhase::Completed);
    assert_eq!(
        p.review_workflow_output(&db, &key(), &state, &reviewer(), &token, |_, _, _| panic!())
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        p.read_workflow_output(&db, &key(), 6, &token).await?,
        "private"
    );
    Ok(())
}

#[tokio::test]
async fn corrupt_candidate_or_plain_completion_cannot_bypass_the_pinned_gate() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("binding.db");
    let db = SqliteStore::open(&path).await?;
    let rt = runtime(true)?;
    let p = pool(&rt, gated_template()?, 2);
    let state = pending(&db, &p, r#""private""#).await?;
    let raw = String::from_utf8(state.encode()?).unwrap();
    let sql = rusqlite::Connection::open(&path).unwrap();
    let replace = |changed: &str| {
        assert_ne!(raw, changed);
        sql.execute(
            "UPDATE toma_workflows_v1 SET checkpoint=?1",
            [changed.as_bytes()],
        )
        .unwrap();
    };
    let token = Cancellation::default();
    replace(&raw.replace(r#""output":"private""#, r#""output":"substitute""#));
    let forged = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(
        p.review_workflow_output(&db, &key(), &forged, &reviewer(), &token, |_, _, _| panic!(
            "mismatch"
        ))
        .await,
        Err(Error::InvalidOutput)
    );
    let plain = raw
        .replace(r#""format":2"#, r#""format":1"#)
        .replace("WaitingApproval", "Completed");
    replace(&plain);
    assert_eq!(
        db.load_workflow(&key()).await?.unwrap().phase(),
        WorkflowPhase::Completed
    );
    assert_eq!(
        p.read_workflow_output(&db, &key(), 5, &token).await,
        Err(Error::Storage)
    );
    let expired = raw
        .replace(
            &format!(r#""started_at_ms":{}"#, state.started_at_ms()),
            r#""started_at_ms":1"#,
        )
        .replace(
            &format!(r#""expires_at_ms":{}"#, state.expires_at_ms()),
            r#""expires_at_ms":2"#,
        );
    replace(&expired);
    let old = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(
        p.review_workflow_output(&db, &key(), &old, &reviewer(), &token, |_, _, _| panic!(
            "expired"
        ))
        .await,
        Err(Error::Timeout)
    );
    Ok(())
}

#[tokio::test]
async fn reviewed_result_requires_consistent_revision_actor_deadline_and_decision() -> Result<()> {
    let db = MemoryStore::default();
    let rt = runtime(true)?;
    let p = pool(&rt, gated_template()?, 2);
    let state = pending(&db, &p, r#""private""#).await?;
    for (actor, at, expiry) in [
        ("", state.started_at_ms(), state.expires_at_ms()),
        ("actor", state.expires_at_ms(), state.expires_at_ms()),
        ("actor", state.started_at_ms(), state.expires_at_ms() + 1),
    ] {
        assert!(matches!(
            db.change_workflow(
                &key(),
                Some(&state),
                WorkflowChange::ReviewOutput {
                    actor: actor.into(),
                    approved: true,
                    reviewed_at_ms: at,
                    expires_at_ms: expiry,
                }
            )
            .await,
            Err(Error::InvalidTransition)
        ));
    }
    p.review_workflow_output(
        &db,
        &key(),
        &state,
        &reviewer(),
        &Cancellation::default(),
        |_, _, _| Ok(Approve),
    )
    .await?;
    let end = db.load_workflow(&key()).await?.unwrap();
    let raw = String::from_utf8(end.encode()?).unwrap();
    for altered in [
        raw.replace(r#""reviewed_revision":5"#, r#""reviewed_revision":3"#),
        raw.replace(r#""approved":true"#, r#""approved":false"#),
        raw.replace(r#""actor":"supervisor""#, r#""actor":"""#),
        raw.replace(r#""revision":6"#, r#""revision":5"#),
        raw.replace(r#""format":2"#, r#""format":1"#),
        raw.replace("Completed", "WaitingApproval"),
    ] {
        assert_ne!(raw, altered);
        assert!(matches!(
            WorkflowState::decode(&key(), altered.as_bytes()),
            Err(Error::Storage)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn both_branch_results_including_json_null_require_an_explicit_decision() -> Result<()> {
    for (urgent, expected) in [(true, json!("review")), (false, Value::Null)] {
        let db = MemoryStore::default();
        let probe = Probe::default();
        let rt = Runtime::new(Scripted(vec![Reply::Final(json!({"urgent":urgent}))]))
            .tool(probe.clone())?
            .sandbox(IsolatedNull)?;
        let agent = Agent::builder("support")
            .tool("check")
            .isolated_tool("empty")
            .build()?;
        let t =
            AgentTemplate::new(agent, "v1", |_, _| true)?.with_workflow(Workflow::new(vec![
                Model,
                Branch {
                    field: "urgent".into(),
                    if_true: vec![tool(Fixed(json!("review")))],
                    if_false: vec![WorkflowStep::Tool {
                        name: "empty".into(),
                        input: Fixed(json!("empty")),
                    }],
                },
                Approval,
            ])?)?;
        t.pin(&db).await?;
        let p = pool(&rt, t, 3);
        let token = Cancellation::default();
        let mut rev = start(&db, &p).await?;
        for _ in 0..3 {
            let report = p.advance_workflow(&db, &key(), rev, &token).await?;
            assert_eq!(report.output, None);
            rev = report.revision;
        }
        let state = db.load_workflow(&key()).await?.unwrap();
        assert_eq!(state.phase(), WorkflowPhase::WaitingApproval);
        assert_eq!(state.pending_output(), Some(&expected));
        let accepted = p
            .review_workflow_output(
                &db,
                &key(),
                &state,
                &reviewer(),
                &token,
                |_, _, candidate| {
                    assert_eq!(candidate, &expected);
                    Ok(Approve)
                },
            )
            .await?;
        assert_eq!(
            p.read_workflow_output(&db, &key(), accepted, &token)
                .await?,
            expected
        );
        assert_eq!(probe.calls().len(), usize::from(urgent));
    }
    Ok(())
}

struct IsolatedNull;
#[async_trait]
impl Sandbox for IsolatedNull {
    fn spec(&self) -> ToolSpec {
        let mut spec = Probe::default().spec().unwrap();
        spec.name = "empty".into();
        spec
    }
    async fn execute(&self, call: ToolCall) -> Result<Value> {
        assert_eq!(call.arguments, json!("empty"));
        Ok(Value::Null)
    }
}
