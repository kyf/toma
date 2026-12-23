use super::*;
use std::{num::NonZeroU32, sync::Barrier, time::Duration};

const RATES: TokenRates = TokenRates {
    input: 2,
    output: 5,
};
const ONE: ModelBudget = ModelBudget {
    tokens: 7,
    cost_units: 26,
};
const EMPTY: ModelBudget = ModelBudget {
    tokens: 0,
    cost_units: 0,
};

#[derive(Clone, Default)]
struct Capped(Arc<AtomicUsize>);

impl Capped {
    fn calls(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl ModelProvider for Capped {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    fn stream_support(&self) -> StreamSupport {
        StreamSupport::Text
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::Relaxed);
        match req.history.last() {
            Some(Turn::User(s)) if s == "fail" => Err(Error::Model),
            Some(Turn::User(_)) if !req.tools.is_empty() => Ok(Reply::Call(call())),
            _ => Ok(Reply::Final(json!("ok"))),
        }
    }
    async fn stream(&self, _: ModelRequest<'_>, sink: &mut dyn DeltaSink) -> Result<StreamEnd> {
        self.0.fetch_add(1, Ordering::Relaxed);
        sink.push("ok").await?;
        Ok(StreamEnd::Text)
    }
}

fn simple() -> Agent {
    Agent::builder("simple").build().unwrap()
}
fn account(initial: ModelBudget) -> BudgetAccount {
    BudgetAccount::new(scope(), initial).unwrap()
}
fn counted(model: &Capped) -> Runtime {
    Runtime::new(model.clone())
        .token_counter("default", 100, 8, |_| Ok(3))
        .unwrap()
}
fn metered(model: &Capped, balance: &BudgetAccount) -> Runtime {
    let shared = balance.clone();
    counted(model)
        .model_meter("default", RATES, move |_| Some(shared.clone()))
        .unwrap()
}

#[tokio::test]
async fn toml_and_sdk_enforce_same_limits_and_reject_missing_dependencies() -> Result<()> {
    let text = "[agent]\nname='simple'\n[agent.run_budget]\ntokens=7\ncost_units=26";
    let config = Agent::from_toml(text)?;
    let sdk = Agent::builder("simple").run_budget(7, 26).build()?;
    for invalid in ["\nrate=0", "\noutput=4"] {
        assert!(Agent::from_toml(&format!("{text}{invalid}")).is_err());
    }
    assert!(Agent::from_toml(&text.replace("tokens=7", "tokens=-1")).is_err());
    let model = Capped::default();
    assert!(matches!(
        Runtime::new(model.clone()).model_meter("default", RATES, |_| None),
        Err(Error::UnsupportedModel)
    ));
    assert!(matches!(
        Runtime::new(Echo)
            .token_counter("default", 100, 8, |_| Ok(3))?
            .model_meter("default", RATES, |_| None),
        Err(Error::UnsupportedModel)
    ));
    assert!(matches!(
        counted(&model).model_meter("other", RATES, |_| None),
        Err(Error::Unknown(_))
    ));
    assert!(matches!(
        metered(&model, &account(ONE)).model_meter("default", RATES, |_| None),
        Err(Error::Config(_))
    ));
    for agent in [config, sdk] {
        assert_eq!(agent.definition().run_budget, Some(ONE));
        assert_eq!(
            counted(&model).run(&agent, &scope(), "x").await.output,
            Err(Error::UnsupportedModel)
        );
        let balance = account(ONE);
        assert_eq!(
            metered(&model, &balance)
                .run(&agent, &scope(), "x")
                .await
                .output,
            Ok(json!("ok"))
        );
        assert_eq!(balance.remaining()?, EMPTY);
    }
    assert_eq!(model.calls(), 2);
    Ok(())
}

#[tokio::test]
async fn stream_and_audit_charge_selected_estimate_plus_provider_cap_once() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let events = Arc::new(Mutex::new(Vec::new()));
    let recorded = events.clone();
    let rt = metered(&model, &balance).audit(
        |_, _| AuditContext::new(1, 2, 3, 4, 5).ok(),
        move |e| recorded.lock().unwrap().push(e.kind),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let r = rt
        .run_stream(&simple(), &scope(), "x", &Cancellation::default(), tx)
        .await;
    assert_eq!(r.output, Ok(json!("ok")));
    assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("ok"));
    assert_eq!(balance.remaining()?, EMPTY);
    assert_eq!(
        rt.run(&simple(), &scope(), "y").await.output,
        Err(Error::BudgetExceeded)
    );
    assert_eq!(model.calls(), 1);
    let events = events.lock().unwrap();
    assert!(events.contains(&AuditKind::TokensEstimated {
        input: 3,
        window: 100,
        reserve_output: 8
    }));
    let reservations = events
        .iter()
        .filter(|k| matches!(k, AuditKind::ModelReserved { .. }))
        .collect::<Vec<_>>();
    assert_eq!(
        reservations,
        vec![&AuditKind::ModelReserved {
            input: 3,
            output_cap: 4,
            cost_units: 26
        }]
    );
    Ok(())
}

#[tokio::test]
async fn charges_only_the_fitted_history_and_resets_only_the_run_limit() -> Result<()> {
    let balance = account(ModelBudget {
        tokens: 14,
        cost_units: 52,
    });
    let shared = balance.clone();
    let rt = Runtime::new(Capped::default())
        .token_counter("default", 7, 1, |req| Ok(3 * req.history.len()))?
        .model_meter("default", RATES, move |_| Some(shared.clone()))?;
    let agent = Agent::builder("demo").run_budget(7, 26).build()?;
    let mut session = rt.session(&agent, scope(), 4)?;
    session.send("one").await.output?;
    let next = session.send("two").await;
    assert!(next.events.iter().any(|e| matches!(
        e.kind,
        EventKind::ContextTrimmed {
            dropped_pairs: 1,
            ..
        }
    )));
    next.output?;
    assert_eq!(balance.remaining()?, EMPTY);
    session.clear();
    assert_eq!(
        session.send("three").await.output,
        Err(Error::BudgetExceeded)
    );
    Ok(())
}

#[tokio::test]
async fn cumulative_run_limit_blocks_second_call_after_tool_without_extra_debit() -> Result<()> {
    for (tokens, cost) in [(13, 52), (14, 51), (14, 52)] {
        let balance = account(ModelBudget {
            tokens: 14,
            cost_units: 52,
        });
        let model = Capped::default();
        let lookup = Lookup::default();
        let calls = lookup.0.clone();
        let rt = metered(&model, &balance).tool(lookup)?;
        let a = Agent::builder("sales")
            .tool("lookup")
            .run_budget(tokens, cost)
            .build()?;
        let r = rt.run(&a, &scope(), "x").await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        if (tokens, cost) == (14, 52) {
            assert_eq!(r.output, Ok(json!("ok")));
            assert_eq!(model.calls(), 2);
            assert_eq!(balance.remaining()?, EMPTY);
        } else {
            assert_eq!(r.output, Err(Error::BudgetExceeded));
            assert_eq!(model.calls(), 1);
            assert_eq!(balance.remaining()?, ONE);
        }
    }
    Ok(())
}

#[tokio::test]
async fn failed_scope_resolution_and_foreign_accounts_cannot_spend() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let rt = metered(&model, &balance);
    for wrong in [
        Scope::new("other", "user", "s1")?,
        Scope::new("org", "other", "s1")?,
        Scope::new("org", "user", "other")?,
    ] {
        assert_eq!(
            rt.run(&simple(), &wrong, "x").await.output,
            Err(Error::Denied)
        );
    }
    let unbound = counted(&model).model_meter("default", RATES, |_| None)?;
    assert_eq!(
        unbound.run(&simple(), &scope(), "x").await.output,
        Err(Error::Denied)
    );
    assert_eq!(balance.remaining()?, ONE);
    assert_eq!(model.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn checked_prices_and_atomic_balances_fail_closed() -> Result<()> {
    let model = Capped::default();
    let max = ModelBudget {
        tokens: u64::MAX,
        cost_units: u64::MAX,
    };
    for (initial, rates) in [
        (ModelBudget { tokens: 6, ..ONE }, RATES),
        (
            ModelBudget {
                cost_units: 25,
                ..ONE
            },
            RATES,
        ),
        (
            max,
            TokenRates {
                input: u64::MAX,
                output: 0,
            },
        ),
        (
            max,
            TokenRates {
                input: 0,
                output: u64::MAX,
            },
        ),
        (
            max,
            TokenRates {
                input: u64::MAX / 3,
                output: 1,
            },
        ),
    ] {
        let balance = account(initial);
        let shared = balance.clone();
        let rt = counted(&model).model_meter("default", rates, move |_| Some(shared.clone()))?;
        let r = rt.run(&simple(), &scope(), "x").await;
        assert_eq!(r.output, Err(Error::BudgetExceeded));
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ModelReserved { .. }))
        );
        assert_eq!(balance.remaining()?, initial);
    }
    assert_eq!(model.calls(), 0);
    let balance = account(ModelBudget {
        tokens: 7,
        cost_units: 0,
    });
    let shared = balance.clone();
    let free = counted(&model).model_meter(
        "default",
        TokenRates {
            input: 0,
            output: 0,
        },
        move |_| Some(shared.clone()),
    )?;
    free.run(&simple(), &scope(), "x").await.output?;
    assert_eq!(balance.remaining()?, EMPTY);
    Ok(())
}

#[tokio::test]
async fn zero_estimate_for_nonempty_request_must_not_undercharge() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let shared = balance.clone();
    let rt = Runtime::new(model.clone())
        .token_counter("default", 100, 4, |_| Ok(0))?
        .model_meter("default", RATES, move |_| Some(shared.clone()))?;
    assert_eq!(
        rt.run(&simple(), &scope(), "x").await.output,
        Err(Error::InvalidInput)
    );
    assert_eq!(balance.remaining()?, ONE);
    assert_eq!(model.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn cancellation_and_revocation_stop_dispatch_but_committed_amount_stays_reserved()
-> Result<()> {
    let model = Capped::default();
    for after in [false, true] {
        let cancel = Cancellation::default();
        let stop = cancel.clone();
        let balance = account(ONE);
        let rt = metered(&model, &balance).observe(move |e| {
            if matches!(
                (&e.kind, after),
                (EventKind::TokensEstimated { .. }, false)
                    | (EventKind::ModelReserved { .. }, true)
            ) {
                stop.cancel();
            }
        });
        assert_eq!(
            rt.run_with(&simple(), &scope(), "x", &cancel).await.output,
            Err(Error::Cancelled)
        );
        assert_eq!(balance.remaining()?, if after { EMPTY } else { ONE });
    }
    let balance = account(ONE);
    let policy = balance.clone();
    let rt = metered(&model, &balance)
        .policy(move |_: &Scope, _: &Action| policy.remaining() == Ok(ONE));
    assert_eq!(
        rt.run(&simple(), &scope(), "x").await.output,
        Err(Error::Denied)
    );
    assert_eq!(balance.remaining()?, EMPTY);
    assert_eq!(model.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn uncertain_provider_failure_never_refunds_or_retries() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let rt = metered(&model, &balance);
    assert_eq!(
        rt.run(&simple(), &scope(), "fail").await.output,
        Err(Error::Model)
    );
    assert_eq!(
        rt.run(&simple(), &scope(), "retry").await.output,
        Err(Error::BudgetExceeded)
    );
    assert_eq!(balance.remaining()?, EMPTY);
    assert_eq!(model.calls(), 1);
    Ok(())
}

#[test]
fn concurrent_runtimes_share_one_balance() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let barrier = Arc::new(Barrier::new(4));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let gate = barrier.clone();
        let shared = balance.clone();
        let rt = counted(&model).model_meter("default", RATES, move |_| {
            gate.wait();
            Some(shared.clone())
        })?;
        workers.push(std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(rt.run(&simple(), &scope(), "x"))
                .output
        }));
    }
    let mut wins = 0;
    for w in workers {
        match w.join().unwrap() {
            Ok(v) if v == json!("ok") => wins += 1,
            Err(Error::BudgetExceeded) => (),
            other => panic!("unexpected output {other:?}"),
        }
    }
    assert_eq!(wins, 1);
    assert_eq!(model.calls(), 1);
    assert_eq!(balance.remaining()?, EMPTY);
    Ok(())
}

#[tokio::test]
async fn child_must_tighten_both_limits_and_debits_the_same_account() -> Result<()> {
    let model = Capped::default();
    let balance = account(ONE);
    let rt = metered(&model, &balance);
    let parent = Agent::builder("parent").run_budget(8, 27).build()?;
    let mut root = AgentTemplate::new(parent, "v1", |_, p| p.is_none())?;
    let mut pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_depth: 1,
            max_pairs: 2,
            tree_steps: 10,
            lifetime: Duration::from_secs(30),
        },
    )?;
    for builder in [
        Agent::builder("unlimited"),
        Agent::builder("tokens").run_budget(9, 26),
        Agent::builder("cost").run_budget(7, 28),
        Agent::builder("ok").run_budget(7, 26),
    ] {
        let a = builder.build()?;
        root = root.allow_child(&a.definition().name, "v1")?;
        pool = pool.register(AgentTemplate::new(a, "v1", |_, p| p.is_some())?)?;
    }
    let pool = pool.register(root)?;
    let mut parent = pool.spawn(scope(), "parent", "v1")?;
    for name in ["unlimited", "tokens", "cost"] {
        assert!(matches!(parent.child(name, "v1"), Err(Error::Denied)));
    }
    parent.child("ok", "v1")?.send("x").await.output?;
    assert_eq!(parent.send("y").await.output, Err(Error::BudgetExceeded));
    assert_eq!(model.calls(), 1);
    Ok(())
}
