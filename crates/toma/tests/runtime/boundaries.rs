use super::*;

#[tokio::test]
async fn cancellation_from_tool_started_prevents_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let token = Cancellation::default();
    let stop = token.clone();
    let rt = Runtime::new(Inspect)
        .tool(Lookup(calls.clone()))
        .unwrap()
        .observe(move |event| {
            if matches!(event.kind, EventKind::ToolStarted { .. }) {
                stop.cancel();
            }
        });
    let report = rt.run_with(&agent(), &scope(), "x", &token).await;
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(report.output, Err(Error::Cancelled));
    assert!(
        !report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolFinished { .. }))
    );
}

#[tokio::test]
async fn revoking_the_template_inside_an_observer_blocks_the_tool_without_charging_twice() {
    use std::sync::atomic::AtomicBool;
    let calls = Arc::new(AtomicUsize::new(0));
    let authorized = Arc::new(AtomicBool::new(true));
    let flag = authorized.clone();
    let rt = Runtime::new(Inspect)
        .tool(Lookup(calls.clone()))
        .unwrap()
        .observe(move |event| {
            if matches!(event.kind, EventKind::ToolStarted { .. }) {
                flag.store(false, Ordering::SeqCst);
            }
        });
    let template =
        AgentTemplate::new(agent(), "v1", move |_, _| authorized.load(Ordering::SeqCst)).unwrap();
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 4,
            lifetime: std::time::Duration::from_secs(60),
        },
    )
    .unwrap()
    .register(template)
    .unwrap();
    let mut active = pool.spawn(scope(), "sales", "v1").unwrap();
    let report = active.send("x").await;
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(report.output, Err(Error::Denied));
    assert_eq!(active.remaining_steps(), 2);
}

#[tokio::test]
async fn cancellation_during_final_validation_disallows_delivery() {
    let cancel = Cancellation::default();
    let trigger = cancel.clone();
    let rt = Runtime::new(Scripted(vec![Reply::Final(
        json!({"owner":"user","number":7}),
    )]))
    .output::<Ticket, _>("ticket", move |_, _| {
        trigger.cancel();
        true
    })
    .unwrap();
    let agent = Agent::builder("sales").output("ticket").build().unwrap();
    let report = rt.run_with(&agent, &scope(), "x", &cancel).await;
    assert_eq!(report.output, Err(Error::Cancelled));
}

struct SandboxProbe(Arc<AtomicUsize>);

#[async_trait]
impl Sandbox for SandboxProbe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lookup".into(),
            description: "stub".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    async fn execute(&self, _: ToolCall) -> Result<Value> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(json!("executed"))
    }
}

#[tokio::test]
async fn closing_preview_before_sandbox_dispatch_stops_the_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let stream = Mutex::new(rx);
    let agent = Agent::builder("isolated")
        .isolated_tool("lookup")
        .strategy(Force)
        .build()
        .unwrap();
    let rt = Runtime::new(Inspect)
        .sandbox(SandboxProbe(calls.clone()))
        .unwrap()
        .observe(move |event| {
            if matches!(event.kind, EventKind::ToolStarted { .. }) {
                stream.lock().unwrap().close();
            }
        });
    let report = rt
        .run_stream(&agent, &scope(), "x", &Cancellation::default(), tx)
        .await;
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(report.status, RunStatus::Cancelled);
}

#[tokio::test]
async fn revocation_during_token_estimation_stops_the_model() {
    use std::sync::atomic::AtomicBool;
    let authorized = Arc::new(AtomicBool::new(true));
    let permit = authorized.clone();
    let rt = Runtime::new(Echo)
        .token_counter("default", 8, 2, move |_| {
            permit.store(false, Ordering::SeqCst);
            Ok(1)
        })
        .unwrap();
    let template = AgentTemplate::new(
        Agent::builder("counter").build().unwrap(),
        "v1",
        move |_, _| authorized.load(Ordering::SeqCst),
    )
    .unwrap();
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 3,
            lifetime: std::time::Duration::from_secs(60),
        },
    )
    .unwrap()
    .register(template)
    .unwrap();
    let mut active = pool.spawn(scope(), "counter", "v1").unwrap();
    let report = active.send("x").await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(
        !report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ModelFinished))
    );
    assert_eq!(active.remaining_steps(), 2);
}

#[tokio::test]
async fn a_fully_reserved_turn_can_finish_on_the_last_step() {
    let rt = Runtime::new(Inspect).tool(Lookup::default()).unwrap();
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 4,
            lifetime: std::time::Duration::from_secs(60),
        },
    )
    .unwrap()
    .register(AgentTemplate::new(agent(), "v1", |_, _| true).unwrap())
    .unwrap();
    let mut active = pool.spawn(scope(), "sales", "v1").unwrap();
    assert_eq!(
        active.send("x").await.output,
        Ok(json!({"id":7,"owner":"user"}))
    );
    assert_eq!(active.remaining_steps(), 0);
    assert_eq!(active.send("again").await.output, Err(Error::StepLimit));
}

#[tokio::test]
async fn a_policy_revoked_after_tool_proposal_is_checked_at_dispatch() {
    use std::sync::atomic::AtomicBool;
    let allowed = Arc::new(AtomicBool::new(true));
    let rule = allowed.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Inspect)
        .tool(Lookup(calls.clone()))
        .unwrap()
        .policy(move |_: &Scope, _: &Action| rule.load(Ordering::SeqCst))
        .observe(move |event| {
            if matches!(event.kind, EventKind::ToolStarted { .. }) {
                allowed.store(false, Ordering::SeqCst);
            }
        });
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::Denied)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn final_policy_also_sees_the_validated_output_shape() {
    let rt = Runtime::new(Echo)
        .output("ticket", accepted)
        .unwrap()
        .policy(|_: &Scope, action: &Action| !matches!(action, Action::Complete(Value::Object(_))));
    let a = Agent::builder("tickets").output("ticket").build().unwrap();
    let report = rt.run(&a, &scope(), r#"{"owner":"user","number":7}"#).await;
    assert_eq!(report.output, Err(Error::Denied));
}

struct Unavailable(&'static str);

#[async_trait]
impl DynTool for Unavailable {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: self.0.into(),
            ..Lookup::default().spec()?
        })
    }

    fn check_binding(&self, _: &Scope) -> Result<()> {
        Err(Error::Denied)
    }

    async fn call(&self, _: &Scope, _: Value) -> Result<Value> {
        panic!("an unavailable tool must not be dispatched")
    }
}

struct HiddenLookup;
impl Strategy for HiddenLookup {
    fn offer_model_tools(&self) -> bool {
        false
    }

    fn decide(&self, history: &[Turn]) -> Result<Action> {
        match history.last() {
            Some(Turn::User(_)) => Ok(Action::CallModel),
            Some(Turn::Assistant(Reply::Final(_))) => Ok(Action::CallTool(call())),
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::test]
async fn hiding_a_definition_skips_only_the_offer_check() -> Result<()> {
    let rt = Runtime::new(Echo).tool(Unavailable("lookup"))?;
    let hidden = Agent::builder("hidden")
        .tool("lookup")
        .strategy(HiddenLookup)
        .build()?;
    let report = rt.run(&hidden, &scope(), "x").await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(
        report
            .events
            .iter()
            .any(|e| e.kind == EventKind::ModelFinished)
    );
    assert!(
        report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolStarted { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn unavailable_binding_blocks_offers_but_not_unrelated_agents() -> Result<()> {
    let rt = Runtime::new(Inspect)
        .tool(Lookup::default())?
        .tool(Unavailable("unavailable"))?;
    let mixed = Agent::builder("mixed")
        .tool("lookup")
        .tool("unavailable")
        .build()?;
    let report = rt.run(&mixed, &scope(), "x").await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(
        !report
            .events
            .iter()
            .any(|e| e.kind == EventKind::ModelFinished)
    );
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output?["owner"],
        "user"
    );
    Ok(())
}
