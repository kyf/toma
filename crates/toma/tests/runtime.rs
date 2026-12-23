use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use toma::*;
use toma_mock::{Echo, Scripted};

fn scope() -> Scope {
    Scope::new("org", "user", "s1").unwrap()
}
fn call() -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: "lookup".into(),
        arguments: json!({"id":7}),
    }
}
fn agent() -> Agent {
    Agent::builder("sales").tool("lookup").build().unwrap()
}
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Query {
    id: u32,
}
#[derive(Default)]
struct Lookup(Arc<AtomicUsize>);
#[async_trait]
impl Tool for Lookup {
    type Input = Query;
    type Output = Value;
    fn name(&self) -> &str {
        "lookup"
    }
    fn description(&self) -> &str {
        "lookup by id"
    }
    async fn execute(&self, scope: &Scope, q: Query) -> Result<Value> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(json!({"id":q.id,"owner":scope.subject}))
    }
}

struct Inspect;
#[async_trait]
impl ModelProvider for Inspect {
    fn capabilities(&self) -> toma::ModelCapabilities {
        toma::ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        assert_eq!(req.tools.len(), 1);
        assert_eq!(
            req.tools[0].input_schema["properties"]["id"]["type"],
            "integer"
        );
        match req.history {
            [Turn::User(_)] => Ok(Reply::Call(call())),
            [
                Turn::User(_),
                Turn::Assistant(Reply::Call(c)),
                Turn::ToolResult { call_id, output },
            ] if &c.id == call_id => Ok(Reply::Final(output.clone())),
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::test]
async fn tool_result_is_correlated_and_events_do_not_expose_payloads() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let sink = observed.clone();
    let rt = Runtime::new(Inspect)
        .tool(Lookup::default())
        .unwrap()
        .observe(move |e| sink.lock().unwrap().push(e.clone()));
    let report = rt.run(&agent(), &scope(), "PRIVATE").await;
    assert_eq!(report.output, Ok(json!({"id":7,"owner":"user"})));
    assert_eq!(report.steps, 4);
    assert_eq!(*observed.lock().unwrap(), report.events);
    for (i, e) in report.events.iter().enumerate() {
        assert_eq!(e.run_id, report.id);
        assert_eq!(e.sequence, i as u64);
    }
    assert!(
        !serde_json::to_string(&report.events)
            .unwrap()
            .contains("PRIVATE")
    );
    assert_eq!(
        report.events.last().unwrap().kind,
        EventKind::Ended(RunStatus::Completed)
    );
}

#[tokio::test]
async fn no_cross_run_history_or_identity_leakage() {
    let rt = Runtime::new(Inspect).tool(Lookup::default()).unwrap();
    let agent = agent();
    let (a, b) = (scope(), Scope::new("other", "other", "s1").unwrap());
    let (left, right) = tokio::join!(rt.run(&agent, &a, "x"), rt.run(&agent, &b, "y"));
    assert_ne!(left.id, right.id);
    assert_eq!(left.output.unwrap()["owner"], "user");
    assert_eq!(right.output.unwrap()["owner"], "other");
}
#[tokio::test]
async fn config_and_builder_are_equivalent() {
    let rt = Runtime::new(Inspect).tool(Lookup::default()).unwrap();
    let parsed = Agent::from_toml("[agent]\nname='sales'\ntools=['lookup']").unwrap();
    assert_eq!(
        rt.run(&parsed, &scope(), "x").await.output,
        rt.run(&agent(), &scope(), "x").await.output
    );
    assert!(Agent::from_toml("[agent]\nname='sales'\nunknown=true").is_err());
    assert!(Agent::builder("x").max_steps(0).build().is_err());
    assert!(
        Agent::builder("x")
            .tool("lookup")
            .isolated_tool("lookup")
            .build()
            .is_err()
    );
}
struct Force;
impl Strategy for Force {
    fn decide(&self, _: &[Turn]) -> Result<Action> {
        Ok(Action::CallTool(call()))
    }
}
#[tokio::test]
async fn policy_cannot_be_skipped_by_custom_strategy() {
    let count = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Echo)
        .tool(Lookup(count.clone()))
        .unwrap()
        .policy(|_: &Scope, a: &Action| !matches!(a, Action::CallTool(_)));
    let a = Agent::builder("forced")
        .tool("lookup")
        .strategy(Force)
        .build()
        .unwrap();
    assert_eq!(rt.run(&a, &scope(), "x").await.output, Err(Error::Denied));
    assert_eq!(count.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn cannot_call_unlisted_or_fall_back_to_native() {
    let count = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Scripted(vec![Reply::Call(call())]))
        .tool(Lookup(count.clone()))
        .unwrap();
    let missing = Agent::builder("x").build().unwrap();
    let isolated = Agent::builder("x").isolated_tool("lookup").build().unwrap();
    for a in [missing, isolated] {
        assert_eq!(rt.run(&a, &scope(), "x").await.output, Err(Error::Denied));
    }
    assert_eq!(count.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn invalid_input_is_rejected_before_side_effect() {
    let count = Arc::new(AtomicUsize::new(0));
    let mut bad = call();
    bad.arguments = json!({"id":2,"subject":"admin"});
    let rt = Runtime::new(Scripted(vec![Reply::Call(bad)]))
        .tool(Lookup(count.clone()))
        .unwrap();
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::InvalidInput)
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn repeated_call_id_is_not_executed_twice() {
    let count = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Scripted(vec![Reply::Call(call()), Reply::Call(call())]))
        .tool(Lookup(count.clone()))
        .unwrap();
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::Protocol)
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
}
#[tokio::test]
async fn bounded_steps_include_completion() {
    let a = Agent::builder("one").max_steps(1).build().unwrap();
    let r = Runtime::new(Echo).run(&a, &scope(), "x").await;
    assert_eq!(r.output, Err(Error::StepLimit));
    assert_eq!(r.steps, 1);
}
struct Pending;
#[async_trait]
impl ModelProvider for Pending {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        std::future::pending().await
    }
}
#[tokio::test]
async fn cancellation_interrupts_pending_model() {
    let rt = Runtime::new(Pending);
    let cancel = Cancellation::default();
    let a = Agent::builder("x").timeout_ms(1000).build().unwrap();
    let s = scope();
    let (r, ()) = tokio::join!(rt.run_with(&a, &s, "x", &cancel), async {
        tokio::task::yield_now().await;
        cancel.cancel()
    });
    assert_eq!(r.status, RunStatus::Cancelled);
    assert_eq!(r.output, Err(Error::Cancelled));
}
#[tokio::test]
async fn deadline_interrupts_pending_model() {
    let a = Agent::builder("x").timeout_ms(5).build().unwrap();
    let report = Runtime::new(Pending).run(&a, &scope(), "x").await;
    assert_eq!(report.output, Err(Error::Timeout));
    assert_eq!(report.status, RunStatus::TimedOut);
}
#[tokio::test]
async fn skill_permissions_never_grant_tools() {
    let skill = Skill::parse(
        "---\nname: lookup\ndescription: example\nallowed-tools: lookup\n---\nuse lookup",
    )
    .unwrap();
    let a = Agent::builder("x").skill("lookup").build().unwrap();
    let rt = Runtime::new(Scripted(vec![Reply::Call(call())]))
        .skill(skill)
        .unwrap()
        .tool(Lookup::default())
        .unwrap();
    assert_eq!(rt.run(&a, &scope(), "x").await.output, Err(Error::Denied));
    assert!(Skill::parse("---\nname: ../bad\ndescription: x\n---\nbody").is_err());
}
#[tokio::test]
async fn unknown_capabilities_and_duplicate_names_fail_closed() {
    let rt = Runtime::new(Echo);
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::Unknown("lookup".into()))
    );
    assert!(
        rt.tool(Lookup::default())
            .unwrap()
            .tool(Lookup::default())
            .is_err()
    );
}

struct Recall;
#[async_trait]
impl ModelProvider for Recall {
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        if let Some(Turn::User(text)) = r.history.last()
            && text == "fail"
        {
            return Err(Error::Model);
        }
        Ok(Reply::Final(json!(
            r.history
                .iter()
                .filter_map(|t| if let Turn::User(s) = t { Some(s) } else { None })
                .collect::<Vec<_>>()
        )))
    }
}
#[tokio::test]
async fn session_retains_only_bounded_successful_pairs() {
    let rt = Runtime::new(Recall);
    let a = Agent::builder("chat").build().unwrap();
    let mut s = rt.session(&a, scope(), 1).unwrap();
    assert_eq!(s.send("a").await.output, Ok(json!(["a"])));
    assert_eq!(s.send("fail").await.output, Err(Error::Model));
    assert_eq!(s.send("b").await.output, Ok(json!(["a", "b"])));
    assert_eq!(s.send("c").await.output, Ok(json!(["b", "c"])));
    s.clear();
    assert_eq!(s.send("d").await.output, Ok(json!(["d"])));
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Ticket {
    owner: String,
    number: u32,
}
fn accepted(scope: &Scope, t: &Ticket) -> bool {
    scope.subject == t.owner && t.number > 0
}

#[tokio::test]
async fn output_contract_validates_schema_and_scope() {
    let a = Agent::from_toml("[agent]\nname='tickets'\noutput='ticket'").unwrap();
    let rt = Runtime::new(Echo).output("ticket", accepted).unwrap();
    let valid = json!({"owner":"user","number":7});
    assert_eq!(
        rt.run(&a, &scope(), &valid.to_string()).await.output,
        Ok(valid)
    );
    for text in [
        "{}",
        "not JSON",
        r#"{"owner":"other","number":7}"#,
        r#"{"owner":"user","number":0}"#,
    ] {
        let report = rt.run(&a, &scope(), text).await;
        assert_eq!(report.output, Err(Error::InvalidOutput));
        assert_eq!(report.status, RunStatus::Failed);
    }
}
struct CountTurns;
#[async_trait]
impl ModelProvider for CountTurns {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        assert!(req.instructions.contains("number"));
        let owner = if req.history.last() == Some(&Turn::User("bad".into())) {
            "other"
        } else {
            "user"
        };
        Ok(Reply::Final(
            json!({"owner":owner,"number":req.history.len()}),
        ))
    }
}
#[tokio::test]
async fn invalid_output_cannot_pollute_a_session() {
    let a = Agent::builder("tickets").output("ticket").build().unwrap();
    let rt = Runtime::new(CountTurns).output("ticket", accepted).unwrap();
    let mut s = rt.session(&a, scope(), 5).unwrap();
    assert_eq!(s.send("bad").await.output, Err(Error::InvalidOutput));
    assert_eq!(s.send("ok").await.output.unwrap()["number"], 1);
    assert_eq!(s.send("again").await.output.unwrap()["number"], 3);
}
#[tokio::test]
async fn missing_contract_fails_and_model_capability_is_checked() {
    let a = Agent::builder("tickets").output("ticket").build().unwrap();
    let rt = Runtime::new(Echo).tool(Lookup::default()).unwrap();
    assert_eq!(
        rt.run(&a, &scope(), "x").await.output,
        Err(Error::Unknown("ticket".into()))
    );
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::UnsupportedModel)
    );
}

#[toma::tool(name = "lookup", description = "Query by customer number")]
async fn query_customer(scope: &Scope, query: Query) -> Result<Value> {
    Ok(json!({"id":query.id,"owner":scope.subject}))
}

#[tokio::test]
async fn attributed_tool_preserves_description_schema_and_scope() {
    let tool = query_customer();
    let spec = tool.spec().unwrap();
    assert_eq!(spec.name, "lookup");
    assert_eq!(spec.description, "Query by customer number");
    let rt = Runtime::new(Inspect).tool(tool).unwrap();
    assert_eq!(
        rt.run(&agent(), &scope(), "lookup").await.output,
        Ok(json!({"id":7,"owner":"user"}))
    );
}

#[tokio::test]
async fn context_budget_trims_only_the_request_and_preserves_session() {
    let rt = Runtime::new(Recall);
    let a = Agent::from_toml("[agent]\nname='chat'\nmax_context_bytes=130").unwrap();
    let mut s = rt.session(&a, scope(), 4).unwrap();
    assert!(s.send("one").await.output.is_ok());
    let long = "z".repeat(100);
    let r = s.send(&long).await;
    assert_eq!(r.output, Ok(json!([long])));
    assert!(r.events.iter().any(|e| matches!(
        e.kind,
        EventKind::ContextTrimmed {
            dropped_pairs: 1,
            ..
        }
    )));
    assert_eq!(
        s.send(&"z".repeat(200)).await.output,
        Err(Error::ContextLimit)
    );
    let r = s.send("two").await;
    assert!(r.events.iter().any(|e| matches!(
        e.kind,
        EventKind::ContextTrimmed {
            dropped_pairs: 2,
            ..
        }
    )));
    assert_eq!(r.output, Ok(json!(["two"])));
}

#[tokio::test]
async fn oversized_fixed_instructions_fail_before_calling_model() {
    assert!(Agent::builder("x").max_context_bytes(0).build().is_err());
    let a = Agent::builder("x")
        .instructions("x".repeat(128))
        .max_context_bytes(128)
        .timeout_ms(500)
        .build()
        .unwrap();
    let report = Runtime::new(Pending).run(&a, &scope(), "input").await;
    assert_eq!(report.output, Err(Error::ContextLimit));
    assert_eq!(report.steps, 1);
}

#[test]
fn token_budget_builder_toml_and_registration_are_strict() {
    let from_toml =
        Agent::from_toml("[agent]\nname='x'\n[agent.token_budget]\nwindow=24\nreserve_output=8")
            .unwrap();
    let rust = Agent::builder("x").token_budget(24, 8).build().unwrap();
    assert_eq!(
        from_toml.definition().token_budget,
        rust.definition().token_budget
    );
    assert!(
        Agent::from_toml(
            "[agent]\nname='x'\n[agent.token_budget]\nwindow=24\nreserve_output=8\nextra=1"
        )
        .is_err()
    );
    for (window, reserve) in [(0, 0), (8, 0), (8, 8), (8, 9)] {
        assert!(
            Agent::builder("x")
                .token_budget(window, reserve)
                .build()
                .is_err()
        );
        assert!(
            Runtime::new(Echo)
                .token_counter("default", window, reserve, |_| Ok(1))
                .is_err()
        );
    }
    assert!(
        Runtime::new(Echo)
            .token_counter("missing", 24, 8, |_| Ok(1))
            .is_err()
    );
    assert!(
        Runtime::new(Echo)
            .token_counter("default", 24, 8, |_| Ok(1))
            .unwrap()
            .token_counter("default", 48, 8, |_| Ok(1))
            .is_err()
    );
}

#[tokio::test]
async fn token_limits_are_bound_to_model_alias_and_tightened_by_config() {
    let rt = Runtime::new(Echo)
        .model("small", Recall)
        .unwrap()
        .token_counter("small", 7, 2, |r| Ok(r.history.len()))
        .unwrap();
    let wrong = Agent::builder("x").token_budget(7, 2).build().unwrap();
    assert_eq!(
        rt.run(&wrong, &scope(), "a").await.output,
        Err(Error::UnsupportedModel)
    );
    let a = Agent::builder("x")
        .model("small")
        .token_budget(99, 4)
        .build()
        .unwrap();
    let mut s = rt.session(&a, scope(), 4).unwrap();
    assert_eq!(s.send("one").await.output, Ok(json!(["one"])));
    assert_eq!(s.send("two").await.output, Ok(json!(["one", "two"])));
    let report = s.send("three").await;
    assert_eq!(report.output, Ok(json!(["two", "three"])));
    assert!(report.events.iter().any(|e| matches!(
        e.kind,
        EventKind::TokensEstimated {
            input: 3,
            window: 7,
            reserve_output: 4
        }
    )));
    assert!(report.events.iter().any(|e| matches!(
        e.kind,
        EventKind::ContextTrimmed {
            dropped_pairs: 1,
            ..
        }
    )));
    let a = Agent::builder("x")
        .model("small")
        .token_budget(2, 1)
        .build()
        .unwrap();
    assert_eq!(
        rt.run(&a, &scope(), "x").await.output,
        Err(Error::ContextLimit)
    );
}

#[tokio::test]
async fn host_token_window_includes_schema_and_tool_result_on_each_step() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let rt = Runtime::new(Inspect)
        .tool(Lookup::default())
        .unwrap()
        .token_counter("default", 9, 2, move |r| {
            assert_eq!(r.instructions, "rules");
            assert_eq!(
                r.tools[0].input_schema["properties"]["id"]["type"],
                "integer"
            );
            count.fetch_add(1, Ordering::Relaxed);
            match r.history {
                [Turn::User(_)] => Ok(7),
                [
                    Turn::User(_),
                    Turn::Assistant(Reply::Call(c)),
                    Turn::ToolResult { call_id, .. },
                ] if c.id == *call_id => Ok(8),
                _ => panic!("unexpected history"),
            }
        })
        .unwrap();
    let agent = Agent::builder("x")
        .instructions("rules")
        .tool("lookup")
        .build()
        .unwrap();
    let report = rt.run(&agent, &scope(), "PRIVATE").await;
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(report.output, Err(Error::ContextLimit));
    assert_eq!(
        report
            .events
            .iter()
            .filter(|e| e.kind == EventKind::ModelFinished)
            .count(),
        1
    );
    assert!(
        !serde_json::to_string(&report.events)
            .unwrap()
            .contains("PRIVATE")
    );
}

#[tokio::test]
async fn streaming_never_sends_an_over_budget_request_or_keeps_its_history() {
    let rt = Runtime::new(Echo)
        .token_counter("default", 12, 5, |r| match r.history.last() {
            Some(Turn::User(s)) if s == "large" => Ok(8),
            _ => {
                assert_eq!(r.history.len(), 1);
                Ok(7)
            }
        })
        .unwrap();
    let a = Agent::builder("x").build().unwrap();
    let mut s = rt.session(&a, scope(), 2).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let report = s.send_stream("large", &Cancellation::default(), tx).await;
    assert_eq!(report.output, Err(Error::ContextLimit));
    assert!(rx.recv().await.is_none());
    assert_eq!(s.send("ok").await.output, Ok(json!("ok")));
}

#[tokio::test]
async fn cancellation_during_estimation_stops_before_dispatch() {
    let cancel = Cancellation::default();
    let trigger = cancel.clone();
    let rt = Runtime::new(Echo)
        .token_counter("default", 8, 2, move |_| {
            trigger.cancel();
            Ok(1)
        })
        .unwrap();
    let agent = Agent::builder("x").build().unwrap();
    let report = rt.run_with(&agent, &scope(), "x", &cancel).await;
    assert_eq!(report.output, Err(Error::Cancelled));
    assert!(
        !report
            .events
            .iter()
            .any(|e| e.kind == EventKind::ModelFinished)
    );
}

#[path = "runtime/boundaries.rs"]
mod boundaries;

#[path = "runtime/meter.rs"]
mod meter;
