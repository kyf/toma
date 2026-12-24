use super::*;
use std::sync::Mutex;
use toma_mock::Scripted;

async fn finish(db: &dyn LoopStore, p: &InstancePool<'_>) -> Result<LoopState> {
    let token = Cancellation::default();
    let mut rev = start(db, p).await?;
    loop {
        let report = p.advance_loop(db, &key(), rev, &token).await?;
        if report.output.is_some() {
            return Ok(db.load_loop(&key()).await?.unwrap());
        }
        rev = report.revision;
    }
}

#[tokio::test]
async fn exhausted_loop_can_be_read_concurrently_without_another_charge_or_step() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("results.db");
    let account = BudgetKey::new(scope(), "month")?;
    let calls = Counts::default();
    let runtime = |db: SqliteStore| {
        let account = account.clone();
        calls
            .runtime()
            .token_counter("default", 100, 5, |_| Ok(3))?
            .stored_model_meter(
                "default",
                TokenRates {
                    input: 2,
                    output: 5,
                },
                db,
                move |_, _, step| Some((account.clone(), format!("ticket-1/{step}"))),
            )
    };
    let build = || {
        AgentTemplate::new(
            Agent::builder("support")
                .tool("lookup")
                .run_budget(14, 52)
                .max_steps(4)
                .build()?,
            "v1",
            |s, _| s == &scope(),
        )
    };
    let empty = ModelBudget {
        tokens: 0,
        cost_units: 0,
    };
    let saved = {
        let db = SqliteStore::open(&path).await?;
        db.change_budget(
            &account,
            BudgetChange::Open(ModelBudget {
                tokens: 14,
                cost_units: 52,
            }),
        )
        .await?;
        build()?.pin(&db).await?;
        let rt = runtime(db.clone())?;
        finish(&db, &pool(&rt, build()?, 4)).await?
    };
    assert_eq!(saved.remaining_budget(), Some(empty));
    assert_eq!(saved.steps(), saved.max_steps());
    assert_eq!(calls.totals(), (2, 1));
    let (a, b) = (
        SqliteStore::open(&path).await?,
        SqliteStore::open(&path).await?,
    );
    let (left, right) = (runtime(a.clone())?, runtime(b.clone())?);
    let (p, q) = (pool(&left, build()?, 4), pool(&right, build()?, 4));
    let (target, token) = (key(), Cancellation::default());
    let (x, y) = tokio::join!(
        p.read_loop_output(&a, &target, 9, &token),
        q.read_loop_output(&b, &target, 9, &token),
    );
    assert_eq!(x?, json!("approved"));
    assert_eq!(y?, json!("approved"));
    assert!(a.load_loop(&target).await?.unwrap() == saved);
    let budget = b.load_budget(&account).await?.unwrap();
    assert_eq!(budget.remaining(), empty);
    assert_eq!(budget.reservations().len(), 2);
    assert_eq!(calls.totals(), (2, 1));
    Ok(())
}

#[tokio::test]
async fn read_requires_current_scope_revision_template_and_bindings_even_for_null() -> Result<()> {
    let db = MemoryStore::default();
    let token = Cancellation::default();
    template().pin(&db).await?;
    let rt = Runtime::new(Scripted(vec![Reply::Final(Value::Null)])).tool(Counts::default())?;
    let p = pool(&rt, template(), 2);
    start(&db, &p).await?;
    p.advance_loop(&db, &key(), 1, &token).await?;
    assert_eq!(
        p.read_loop_output(&db, &key(), 3, &token).await,
        Err(Error::InvalidTransition)
    );
    p.advance_loop(&db, &key(), 3, &token).await?;
    let state = db.load_loop(&key()).await?.unwrap();
    let other = RunKey::new(
        Scope::new("other", "operator", "queue")?,
        "desk",
        "ticket",
        "attempt-1",
    )?;
    assert_eq!(
        p.read_loop_output(&db, &other, 5, &token).await,
        Err(Error::Denied)
    );
    assert_eq!(
        p.read_loop_output(&db, &key(), 3, &token).await,
        Err(Error::Conflict)
    );
    let revoked = AgentTemplate::new(agent(), "v1", |_, _| false)?;
    let changed = AgentTemplate::new(Agent::builder("support").build()?, "v1", |_, _| true)?;
    let drift = Counts::default().runtime();
    for denied in [
        pool(&rt, revoked, 2),
        pool(&rt, changed, 2),
        pool(&drift, template(), 2),
    ] {
        assert_eq!(
            denied.read_loop_output(&db, &key(), 5, &token).await,
            Err(Error::Denied)
        );
    }
    assert_eq!(
        p.read_loop_output(&db, &key(), 5, &token).await?,
        Value::Null
    );
    token.cancel();
    assert_eq!(
        p.read_loop_output(&db, &key(), 5, &token).await,
        Err(Error::Cancelled)
    );
    assert!(db.load_loop(&key()).await?.unwrap() == state);
    Ok(())
}

fn typed() -> Result<AgentTemplate> {
    AgentTemplate::new(
        Agent::builder("support").output("answer").build()?,
        "v1",
        |s, _| s == &scope(),
    )
}

#[tokio::test]
async fn raw_json_and_decoded_output_both_need_current_policy_and_business_acceptance() -> Result<()>
{
    let db = MemoryStore::default();
    typed()?.pin(&db).await?;
    let raw = json!("\"private-answer\"");
    let decoded = json!("private-answer");
    let runtime = |blocked: Option<Value>, allowed: bool| {
        Runtime::new(Scripted(vec![Reply::Final(raw.clone())]))
            .output::<String, _>("answer", move |s, v| {
                allowed && s == &scope() && v == "private-answer"
            })
            .map(|rt| {
                rt.policy(move |_: &Scope, a: &Action| {
                !matches!(a, Action::Complete(v) if Some(v)==blocked.as_ref())
            })
            })
    };
    let rt = runtime(None, true)?;
    let p = pool(&rt, typed()?, 2);
    let saved = finish(&db, &p).await?;
    let token = Cancellation::default();
    assert_eq!(p.read_loop_output(&db, &key(), 5, &token).await?, decoded);
    for block in [raw.clone(), decoded] {
        let rt = runtime(Some(block), true)?;
        assert_eq!(
            pool(&rt, typed()?, 2)
                .read_loop_output(&db, &key(), 5, &token)
                .await,
            Err(Error::Denied)
        );
    }
    let invalid = runtime(None, false)?;
    assert_eq!(
        pool(&invalid, typed()?, 2)
            .read_loop_output(&db, &key(), 5, &token)
            .await,
        Err(Error::InvalidOutput)
    );
    assert!(db.load_loop(&key()).await?.unwrap() == saved);
    Ok(())
}

#[tokio::test]
async fn audit_requires_a_live_mapping_and_only_projects_metadata_for_the_new_read() -> Result<()> {
    let db = MemoryStore::default();
    let calls = Counts::default();
    let events = Arc::new(Mutex::new(Vec::new()));
    let context = AuditContext::new(3, 4, 5, 6, 7)?;
    let mapped = Arc::new(AtomicBool::new(true));
    let live = mapped.clone();
    let sink = events.clone();
    let rt = calls.runtime().audit(
        move |s, _| (s == &scope() && live.load(Ordering::SeqCst)).then_some(context),
        move |e| sink.lock().unwrap().push(e),
    );
    template().pin(&db).await?;
    let p = pool(&rt, template(), 4);
    finish(&db, &p).await?;
    let token = Cancellation::default();
    let last = events.lock().unwrap().last().unwrap().run_id;
    events.lock().unwrap().clear();
    mapped.store(false, Ordering::SeqCst);
    assert_eq!(
        p.read_loop_output(&db, &key(), 9, &token).await,
        Err(Error::Denied)
    );
    assert!(events.lock().unwrap().is_empty());
    mapped.store(true, Ordering::SeqCst);
    assert_eq!(
        p.read_loop_output(&db, &key(), 9, &token).await?,
        json!("approved")
    );
    let events = events.lock().unwrap();
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            AuditKind::Started,
            AuditKind::OutputRecoveryRequested,
            AuditKind::Ended {
                status: RunStatus::Completed
            }
        ]
    );
    for (i, event) in events.iter().enumerate() {
        assert_ne!(event.run_id, last);
        assert_eq!(event.context, context);
        assert_eq!(event.sequence, i as u64);
        assert_eq!(event.step, 4);
    }
    let encoded = serde_json::to_string(&*events).unwrap();
    for private in ["operator", "lookup", "approved", "private-"] {
        assert!(!encoded.contains(private));
    }
    assert_eq!(calls.totals(), (2, 1));
    Ok(())
}

#[tokio::test]
async fn last_observer_can_still_cancel_or_revoke_raw_candidate_access() -> Result<()> {
    let runtime = |token: &Cancellation, cancel: bool| -> Result<Runtime> {
        let stop = token.clone();
        let revoked = Arc::new(AtomicBool::new(false));
        let revoked_in_sink = revoked.clone();
        let rt = Runtime::new(Scripted(vec![Reply::Final(json!("\"answer\""))]))
            .output::<String, _>("answer", |_, _| true)?
            .observe(move |e| {
                if e.kind == EventKind::Ended(RunStatus::Completed) {
                    if cancel {
                        stop.cancel();
                    } else {
                        revoked_in_sink.store(true, Ordering::SeqCst);
                    }
                }
            })
            .policy(move |_: &Scope, a: &Action| {
                !(revoked.load(Ordering::SeqCst)
                    && matches!(a, Action::Complete(v) if v==&json!("\"answer\"")))
            });
        Ok(rt)
    };
    for cancel in [true, false] {
        let db = MemoryStore::default();
        typed()?.pin(&db).await?;
        let token = Cancellation::default();
        let rt = runtime(&token, cancel)?;
        let p = pool(&rt, typed()?, 2);
        let expected = if cancel {
            Error::Cancelled
        } else {
            Error::Denied
        };
        start(&db, &p).await?;
        p.advance_loop(&db, &key(), 1, &token).await?;
        assert_eq!(
            p.advance_loop(&db, &key(), 3, &token).await.err(),
            Some(expected.clone())
        );
        let saved = db.load_loop(&key()).await?.unwrap();
        assert_eq!(saved.phase(), LoopPhase::Completed);
        // Re-enable access for the start of recovery. Revoke it on the
        // recovery journal's final event, just before returning the value.
        let token = Cancellation::default();
        let reading = runtime(&token, cancel)?;
        assert_eq!(
            pool(&reading, typed()?, 2)
                .read_loop_output(&db, &key(), 5, &token)
                .await,
            Err(expected)
        );
        assert!(db.load_loop(&key()).await?.unwrap() == saved);
    }
    Ok(())
}

#[tokio::test]
async fn read_refuses_expired_or_inconsistent_final_records() -> Result<()> {
    let db = MemoryStore::default();
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 4);
    template().pin(&db).await?;
    start(&db, &p).await?;
    let original = db.load_loop(&key()).await?.unwrap();
    let token = Cancellation::default();
    for expired in [true, false] {
        let k = RunKey::new(
            scope(),
            "desk",
            if expired { "expired" } else { "changed" },
            "attempt-1",
        )?;
        let state = db
            .change_loop(
                &k,
                None,
                LoopChange::Create {
                    plan: original.plan().clone(),
                    input: "private-ticket".into(),
                    started_at_ms: if expired { 1 } else { original.started_at_ms() },
                    expires_at_ms: if expired { 2 } else { original.expires_at_ms() },
                    max_steps: 2,
                },
            )
            .await?;
        let claim = || LoopChange::Claim {
            max_steps: 2,
            expires_at_ms: state.expires_at_ms(),
        };
        let first = db.change_loop(&k, Some(&state), claim()).await?;
        let proposed = db
            .change_loop(
                &k,
                Some(&first),
                LoopChange::Append {
                    turn: Turn::Assistant(Reply::Final(json!("original"))),
                    metered_input: None,
                },
            )
            .await?;
        let last = db.change_loop(&k, Some(&proposed), claim()).await?;
        assert_eq!(
            p.read_loop_output(&db, &k, 4, &token).await,
            Err(Error::InvalidTransition)
        );
        let output = if expired {
            json!("original")
        } else {
            json!("replacement")
        };
        let saved = db
            .change_loop(&k, Some(&last), LoopChange::Complete(output))
            .await?;
        assert_eq!(
            p.read_loop_output(&db, &k, 5, &token).await,
            Err(if expired {
                Error::Timeout
            } else {
                Error::InvalidOutput
            })
        );
        assert!(db.load_loop(&k).await?.unwrap() == saved);
    }
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}
