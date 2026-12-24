use super::*;
use toma_mock::Scripted;

fn proposed(tool: &str) -> Reply {
    Reply::Call(ToolCall {
        id: "call-1".into(),
        name: tool.into(),
        arguments: json!({"ticket":7}),
    })
}

struct Isolated(Counts);
#[async_trait]
impl Sandbox for Isolated {
    fn spec(&self) -> ToolSpec {
        self.0.spec().unwrap()
    }
    async fn execute(&self, call: ToolCall) -> Result<Value> {
        assert_eq!(call.id, "call-1");
        self.0.call(&scope(), call.arguments).await
    }
}

#[tokio::test]
async fn a_pending_isolated_tool_cannot_be_rebound_as_native() -> Result<()> {
    let db = MemoryStore::default();
    let build = || {
        AgentTemplate::new(
            Agent::builder("support").isolated_tool("lookup").build()?,
            "v1",
            |_, _| true,
        )
    };
    build()?.pin(&db).await?;
    let c = Counts::default();
    let rt = Runtime::new(c.clone()).sandbox(Isolated(c.clone()))?;
    let p = pool(&rt, build()?, 8);
    let cancel = Cancellation::default();
    let rev = start(&db, &p).await?;
    p.advance_loop(&db, &key(), rev, &cancel).await?;
    let native = c.runtime();
    assert!(matches!(
        pool(&native, build()?, 8)
            .advance_loop(&db, &key(), 3, &cancel)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(c.totals(), (1, 0));
    p.advance_loop(&db, &key(), 3, &cancel).await?;
    assert_eq!(c.totals(), (1, 1));
    Ok(())
}

#[tokio::test]
async fn write_aliases_are_never_an_implicit_approval() -> Result<()> {
    let db = MemoryStore::default();
    let t = AgentTemplate::new(
        Agent::builder("support").write_tool("lookup").build()?,
        "v1",
        |_, _| true,
    )?;
    t.pin(&db).await?;
    let calls = Counts::default();
    let rt = Runtime::new(Scripted(vec![proposed("lookup")])).tool(calls.clone())?;
    let p = pool(&rt, t, 8);
    let token = Cancellation::default();
    let rev = start(&db, &p).await?;
    p.advance_loop(&db, &key(), rev, &token).await?;
    assert!(matches!(
        p.advance_loop(&db, &key(), 3, &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(
        db.load_loop(&key()).await?.unwrap().phase(),
        LoopPhase::Ready
    );
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}

#[tokio::test]
async fn repeated_call_id_cannot_schedule_a_second_dispatch() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let rt =
        Runtime::new(Scripted(vec![proposed("lookup"), proposed("lookup")])).tool(calls.clone())?;
    let p = pool(&rt, template(), 8);
    let cancel = Cancellation::default();
    start(&db, &p).await?;
    p.advance_loop(&db, &key(), 1, &cancel).await?;
    p.advance_loop(&db, &key(), 3, &cancel).await?;
    assert!(matches!(
        p.advance_loop(&db, &key(), 5, &cancel).await,
        Err(Error::Protocol)
    ));
    let state = db.load_loop(&key()).await?.unwrap();
    assert_eq!(state.phase(), LoopPhase::InFlight);
    assert!(matches!(
        p.advance_loop(&db, &key(), state.revision(), &cancel).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(calls.totals(), (0, 1));
    Ok(())
}

#[tokio::test]
async fn ordinary_final_reply_still_needs_the_output_contract_and_live_authority() -> Result<()> {
    for valid in [false, true] {
        let db = MemoryStore::default();
        let t = AgentTemplate::new(
            Agent::builder("support").output("number").build()?,
            "v1",
            |_, _| true,
        )?;
        t.pin(&db).await?;
        let rt = Runtime::new(Scripted(vec![Reply::Final(json!("7"))]))
            .output::<u64, _>("number", move |_, number| valid && *number == 7)?;
        let p = pool(&rt, t, 8);
        let cancel = Cancellation::default();
        start(&db, &p).await?;
        let raw = p.advance_loop(&db, &key(), 1, &cancel).await?;
        assert!(raw.output.is_none());
        assert_eq!(raw.next_action, Some(ActionKind::Complete));
        let result = p.advance_loop(&db, &key(), 3, &cancel).await;
        if valid {
            assert_eq!(result?.output, Some(json!(7)));
        } else {
            assert!(matches!(result, Err(Error::InvalidOutput)));
            assert!(db.load_loop(&key()).await?.unwrap().output().is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_late_cancellation_stops_tool_dispatch_and_cannot_reclaim_the_action() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let token = Cancellation::default();
    let stop = token.clone();
    let rt = calls.runtime().observe(move |e| {
        if matches!(e.kind, EventKind::ToolStarted { .. }) {
            stop.cancel();
        }
    });
    let p = pool(&rt, template(), 8);
    start(&db, &p).await?;
    p.advance_loop(&db, &key(), 1, &token).await?;
    assert!(matches!(
        p.advance_loop(&db, &key(), 3, &token).await,
        Err(Error::Cancelled)
    ));
    let s = db.load_loop(&key()).await?.unwrap();
    assert_eq!(s.phase(), LoopPhase::InFlight);
    assert!(matches!(
        p.advance_loop(&db, &key(), s.revision(), &Cancellation::default())
            .await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(calls.totals(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn expired_loop_cannot_refresh_its_deadline_on_a_new_pool() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    start(&db, &p).await?;
    let old = db.load_loop(&key()).await?.unwrap();
    let plan = old.plan().clone();
    let other = RunKey::new(scope(), "desk", "expired", "attempt-1")?;
    db.change_loop(
        &other,
        None,
        LoopChange::Create {
            plan,
            input: "private-ticket".into(),
            started_at_ms: 1,
            expires_at_ms: 2,
            max_steps: 8,
        },
    )
    .await?;
    assert!(matches!(
        p.advance_loop(&db, &other, 1, &Cancellation::default())
            .await,
        Err(Error::Timeout)
    ));
    assert_eq!(db.load_loop(&other).await?.unwrap().revision(), 1);
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}

#[tokio::test]
async fn a_fresh_local_balance_is_not_a_durable_meter() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let account = BudgetAccount::new(
        scope(),
        ModelBudget {
            tokens: 100,
            cost_units: 100,
        },
    )?;
    let rt = calls
        .runtime()
        .token_counter("default", 100, 8, |_| Ok(3))?
        .model_meter(
            "default",
            TokenRates {
                input: 2,
                output: 5,
            },
            move |_| Some(account.clone()),
        )?;
    assert!(matches!(
        start(&db, &pool(&rt, template(), 8)).await,
        Err(Error::Config(_))
    ));
    assert!(db.load_loop(&key()).await?.is_none());
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}
