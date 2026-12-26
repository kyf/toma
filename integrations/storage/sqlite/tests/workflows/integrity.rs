use super::*;

#[tokio::test]
async fn restart_preserves_the_third_step_meter_reservation_and_rejects_price_changes() -> Result<()>
{
    let dir = tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let budget = BudgetKey::new(scope(), "month")?;
    let probe = Probe::default();
    let priced = |db: SqliteStore, rate: u64| {
        let account = budget.clone();
        probe
            .runtime()
            .token_counter("default", 100, 5, |req| {
                assert!(req.tools.is_empty());
                Ok(3)
            })?
            .stored_model_meter(
                "default",
                TokenRates {
                    input: rate,
                    output: 5,
                },
                db,
                move |_, _, step| Some((account.clone(), format!("wf-ticket/{step}"))),
            )
    };
    let limited = || {
        AgentTemplate::new(
            Agent::builder("support")
                .tool("check")
                .max_steps(5)
                .run_budget(7, 26)
                .build()?,
            "v1",
            |_, _| true,
        )?
        .with_workflow(plan())
    };
    let token = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        db.change_budget(
            &budget,
            BudgetChange::Open(ModelBudget {
                tokens: 21,
                cost_units: 78,
            }),
        )
        .await?;
        limited()?.pin(&db).await?;
        let rt = priced(db.clone(), 2)?;
        let p = pool(&rt, limited()?, 5);
        start(&db, &p).await?;
        for rev in [1, 3, 5] {
            p.advance_workflow(&db, &key(), rev, &token).await?;
        }
    }
    let db = SqliteStore::open(&path).await?;
    let model_done = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(
        model_done.remaining_budget(),
        Some(ModelBudget {
            tokens: 0,
            cost_units: 0
        })
    );
    let bytes = String::from_utf8(model_done.encode()?).unwrap();
    let forged = bytes.replace(r#""metered_input":3"#, r#""metered_input":2"#);
    assert_ne!(forged, bytes);
    assert!(matches!(
        WorkflowState::decode(&key(), forged.as_bytes()),
        Err(Error::Storage)
    ));
    let altered = priced(db.clone(), 3)?;
    assert!(matches!(
        pool(&altered, limited()?, 5)
            .advance_workflow(&db, &key(), 7, &token)
            .await,
        Err(Error::Denied)
    ));
    let rt = priced(db.clone(), 2)?;
    let p = pool(&rt, limited()?, 5);
    p.advance_workflow(&db, &key(), 7, &token).await?;
    p.advance_workflow(&db, &key(), 9, &token).await?;
    assert_eq!(
        p.read_workflow_output(&db, &key(), 11, &token).await?,
        json!({"state":"accepted"})
    );
    let ledger = db.load_budget(&budget).await?.unwrap();
    assert_eq!(ledger.reservations().len(), 1);
    assert!(ledger.find("wf-ticket/3").is_some());
    assert_eq!(
        ledger.remaining(),
        ModelBudget {
            tokens: 14,
            cost_units: 52
        }
    );
    assert_eq!(
        probe.calls(),
        ["private-ticket", "review", "model", "approved"]
    );
    Ok(())
}

#[tokio::test]
async fn an_insufficient_run_budget_blocks_model_dispatch_before_charging_the_account() -> Result<()>
{
    let db = MemoryStore::default();
    let budget = BudgetKey::new(scope(), "month")?;
    let initial = ModelBudget {
        tokens: 100,
        cost_units: 100,
    };
    db.change_budget(&budget, BudgetChange::Open(initial))
        .await?;
    let account = budget.clone();
    let probe = Probe::default();
    let rt = probe
        .runtime()
        .token_counter("default", 100, 5, |_| Ok(3))?
        .stored_model_meter(
            "default",
            TokenRates {
                input: 2,
                output: 5,
            },
            db.clone(),
            move |_, _, _| Some((account.clone(), "wf-ticket/3".into())),
        )?;
    let agent = Agent::builder("support")
        .tool("check")
        .run_budget(6, 100)
        .build()?;
    let t = AgentTemplate::new(agent, "v1", |_, _| true)?.with_workflow(plan())?;
    t.pin(&db).await?;
    let p = pool(&rt, t, 5);
    let token = Cancellation::default();
    start(&db, &p).await?;
    for rev in [1, 3] {
        p.advance_workflow(&db, &key(), rev, &token).await?;
    }
    assert!(matches!(
        p.advance_workflow(&db, &key(), 5, &token).await,
        Err(Error::BudgetExceeded)
    ));
    assert_eq!(probe.calls(), ["private-ticket", "review"]);
    assert_eq!(db.load_budget(&budget).await?.unwrap().remaining(), initial);
    assert_eq!(
        db.load_workflow(&key()).await?.unwrap().phase(),
        WorkflowPhase::InFlight
    );
    Ok(())
}

#[tokio::test]
async fn rejects_corrupt_history_overflow_and_a_different_scope_before_execution() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("broken.db");
    let db = SqliteStore::open(&path).await?;
    let probe = Probe::default();
    let rt = probe.runtime();
    template().pin(&db).await?;
    let p = pool(&rt, template(), 5);
    let token = Cancellation::default();
    start(&db, &p).await?;
    p.advance_workflow(&db, &key(), 1, &token).await?;
    let old = db.load_workflow(&key()).await?.unwrap();
    let raw = String::from_utf8(old.encode()?).unwrap();
    let other = RunKey::new(
        Scope::new("org", "operator", "other")?,
        "desk",
        "ticket",
        "attempt-1",
    )?;
    assert!(matches!(
        WorkflowState::decode(&other, raw.as_bytes()),
        Err(Error::Storage)
    ));
    let sql = rusqlite::Connection::open(&path).unwrap();
    for changed in [
        raw.replace(r#""call_id":"wf-1""#, r#""call_id":"wf-2""#),
        raw.replace(r#""steps":1"#, r#""steps":2"#),
        raw.replace(r#""revision":3"#, r#""revision":4"#),
        raw.replace(r#""format":1"#, r#""format":2"#),
        raw.replace(r#""arguments":"private-ticket""#, r#""arguments":"other""#),
        raw.replace(r#""action":"Tool""#, r#""action":"Complete""#),
        raw.replace(r#""name":"check""#, r#""name":"unknown""#),
    ] {
        assert_ne!(raw, changed);
        sql.execute(
            "UPDATE toma_workflows_v1 SET checkpoint=?1",
            [changed.as_bytes()],
        )
        .unwrap();
        assert!(matches!(
            p.advance_workflow(&db, &key(), 3, &token).await,
            Err(Error::Storage | Error::Protocol)
        ));
    }
    sql.execute(
        "UPDATE toma_workflows_v1 SET checkpoint=zeroblob(?1)",
        [storage::MAX_CHECKPOINT_BYTES as i64 + 1],
    )
    .unwrap();
    assert!(matches!(
        db.load_workflow(&key()).await,
        Err(Error::Storage)
    ));
    assert_eq!(probe.calls(), ["private-ticket"]);
    Ok(())
}

#[tokio::test]
async fn a_failed_commit_rolls_back_without_reopening_the_claim() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("write-error.db");
    let db = SqliteStore::open(&path).await?;
    let probe = Probe::default();
    let rt = probe.runtime();
    template().pin(&db).await?;
    let p = pool(&rt, template(), 5);
    let token = Cancellation::default();
    start(&db, &p).await?;
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER reject_result BEFORE UPDATE ON toma_workflows_v1
        WHEN json_extract(CAST(NEW.checkpoint AS TEXT),'$.revision') = 3
        BEGIN SELECT RAISE(ABORT,'unavailable'); END;",
    )
    .unwrap();
    assert!(matches!(
        p.advance_workflow(&db, &key(), 1, &token).await,
        Err(Error::Storage)
    ));
    let reopened = SqliteStore::open(&path).await?;
    let state = reopened.load_workflow(&key()).await?.unwrap();
    assert_eq!(
        (state.phase(), state.revision()),
        (WorkflowPhase::InFlight, 2)
    );
    assert!(matches!(
        p.advance_workflow(&reopened, &key(), 2, &token).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(probe.calls(), ["private-ticket"]);
    Ok(())
}

#[tokio::test]
async fn cancellation_expiry_and_illegal_transitions_leave_the_last_snapshot_intact() -> Result<()>
{
    let db = MemoryStore::default();
    let probe = Probe::default();
    let rt = probe.runtime();
    template().pin(&db).await?;
    let p = pool(&rt, template(), 5);
    start(&db, &p).await?;
    let ready = db.load_workflow(&key()).await?.unwrap();
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        p.advance_workflow(&db, &key(), 1, &cancelled).await,
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        db.change_workflow(&key(), Some(&ready), WorkflowChange::Complete(json!(true)))
            .await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        db.change_workflow(
            &key(),
            Some(&ready),
            WorkflowChange::Claim {
                max_steps: ready.max_steps() + 1,
                expires_at_ms: ready.expires_at_ms()
            }
        )
        .await,
        Err(Error::InvalidTransition)
    ));
    assert!(db.load_workflow(&key()).await?.as_ref() == Some(&ready));
    let old = RunKey::new(scope(), "desk", "ticket", "expired")?;
    db.change_workflow(
        &old,
        None,
        WorkflowChange::Create {
            plan: ready.plan().clone(),
            input: "private-ticket".into(),
            first: ActionKind::Tool,
            started_at_ms: 1,
            expires_at_ms: 2,
            max_steps: 5,
        },
    )
    .await?;
    assert!(matches!(
        p.advance_workflow(&db, &old, 1, &Cancellation::default())
            .await,
        Err(Error::Timeout)
    ));
    assert_eq!(db.load_workflow(&old).await?.unwrap().revision(), 1);
    assert!(probe.calls().is_empty());
    Ok(())
}

struct Isolated(Probe);

#[async_trait]
impl Sandbox for Isolated {
    fn spec(&self) -> ToolSpec {
        self.0.spec().unwrap()
    }
    async fn execute(&self, call: ToolCall) -> Result<Value> {
        assert_eq!(call.id, "wf-1");
        assert_eq!(call.arguments, "private-ticket");
        self.0.0.lock().unwrap().push(call.id);
        Ok(Value::Null)
    }
}

#[tokio::test]
async fn isolated_step_cannot_fall_back_to_native_and_null_is_a_real_result() -> Result<()> {
    let db = MemoryStore::default();
    let build = || {
        AgentTemplate::new(
            Agent::builder("support").isolated_tool("check").build()?,
            "v1",
            |_, _| true,
        )?
        .with_workflow(Workflow::new(vec![tool(Previous)])?)
    };
    build()?.pin(&db).await?;
    let probe = Probe::default();
    let rt = Runtime::new(Echo).sandbox(Isolated(probe.clone()))?;
    let p = pool(&rt, build()?, 2);
    let token = Cancellation::default();
    let first = start(&db, &p).await?;
    let native = probe.runtime();
    assert!(matches!(
        pool(&native, build()?, 2)
            .advance_workflow(&db, &key(), first, &token)
            .await,
        Err(Error::Denied)
    ));
    assert!(probe.calls().is_empty());
    assert_eq!(
        p.advance_workflow(&db, &key(), first, &token).await?.output,
        None
    );
    let done = p.advance_workflow(&db, &key(), 3, &token).await?;
    assert_eq!(done.output, Some(Value::Null));
    assert_eq!(
        p.read_workflow_output(&db, &key(), done.revision, &token)
            .await?,
        Value::Null
    );
    assert_eq!(probe.calls(), ["wf-1"]);
    Ok(())
}

#[tokio::test]
async fn review_rejects_a_different_pinned_plan_even_when_the_first_step_matches() -> Result<()> {
    let original = MemoryStore::default();
    let rt = Probe::default().runtime();
    template().pin(&original).await?;
    start(&original, &pool(&rt, template(), 5)).await?;
    let ready = original.load_workflow(&key()).await?.unwrap();
    let other = MemoryStore::default();
    let replacement = AgentTemplate::new(agent(), "v1", |_, _| true)?
        .with_workflow(Workflow::new(vec![tool(Previous)])?)?;
    replacement.pin(&other).await?;
    let copied = other
        .change_workflow(
            &key(),
            None,
            WorkflowChange::Create {
                plan: ready.plan().clone(),
                input: "private-ticket".into(),
                first: ActionKind::Tool,
                started_at_ms: ready.started_at_ms(),
                expires_at_ms: ready.expires_at_ms(),
                max_steps: ready.max_steps(),
            },
        )
        .await?;
    let claim = other
        .change_workflow(
            &key(),
            Some(&copied),
            WorkflowChange::Claim {
                max_steps: ready.max_steps(),
                expires_at_ms: ready.expires_at_ms(),
            },
        )
        .await?;
    let p = pool(&rt, replacement, 5);
    let reviewer = Scope::new("org", "reviewer", "review")?;
    assert!(matches!(
        p.close_interrupted_workflow(
            &other,
            &key(),
            &claim,
            &reviewer,
            "case-1",
            |_, _, _, _| panic!("plan mismatch must block review")
        )
        .await,
        Err(Error::Denied)
    ));
    assert_eq!(other.load_workflow(&key()).await?.unwrap().revision(), 2);
    Ok(())
}
