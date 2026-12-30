//! SDK dispatch through synthetic providers and real scoped tool handlers.
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use toma::*;
use toma_mock::{Echo, Scripted};

fn scope() -> Scope {
    Scope::new("shop", "sales", "case").unwrap()
}
fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    }
}
fn proposal(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Call(call(id, name, arguments))
}
#[derive(Clone, Default)]
struct Stats {
    calls: Arc<AtomicUsize>,
    running: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    revoked: Arc<AtomicBool>,
}
struct Read(&'static str, Stats);
struct Guard(Arc<AtomicUsize>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}
#[async_trait]
impl DynTool for Read {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: self.0.into(),
            description: "order status".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    fn check_binding(&self, scope: &Scope) -> Result<()> {
        if scope.tenant != "shop" || self.1.revoked.load(SeqCst) {
            return Err(Error::Denied);
        }
        Ok(())
    }
    async fn call(&self, _: &Scope, args: Value) -> Result<Value> {
        self.1.calls.fetch_add(1, SeqCst);
        let active = self.1.running.fetch_add(1, SeqCst) + 1;
        self.1.peak.fetch_max(active, SeqCst);
        let _guard = Guard(self.1.running.clone());
        if args["block"] == true {
            return std::future::pending().await;
        }
        if args["fail"] == true {
            return Err(Error::Tool);
        }
        if args["slow"] == true {
            tokio::task::yield_now().await;
        }
        Ok(args.get("value").cloned().unwrap_or_else(|| json!(self.0)))
    }
}
struct Batch(Vec<ToolCall>);
#[async_trait]
impl ModelProvider for Batch {
    fn accepts_parts(&self) -> bool {
        true
    }
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Err(Error::Protocol)
    }
    async fn generate_in(
        &self,
        req: ModelRequest<'_>,
        state: &mut ModelState,
    ) -> Result<ModelTurn<Reply>> {
        let first = req.history.len() == 1;
        state.report_usage(TokenUsage {
            input: 10,
            output: 3,
            cached_input: Some(2),
            reasoning_output: first.then_some(1),
        })?;
        if first {
            return Ok(ModelTurn::Batch(self.0.clone()));
        }
        let mut outputs = Vec::new();
        assert_eq!(req.history.len(), 1 + 2 * self.0.len());
        for (pair, c) in req.history[1..].as_chunks::<2>().0.iter().zip(&self.0) {
            assert_eq!(pair[0], Turn::Assistant(Reply::Call(c.clone())));
            let Turn::ToolResult { call_id, output } = &pair[1] else {
                panic!("missing result")
            };
            assert_eq!(call_id, &c.id);
            outputs.push(output.clone());
        }
        Ok(ModelTurn::Single(Reply::Final(Value::Array(outputs))))
    }
}
fn reads(n: usize) -> Vec<ToolCall> {
    (0..n)
        .map(|i| {
            call(
                &format!("id{i}"),
                "lookup",
                json!({"slow":i%2==0,"value":i}),
            )
        })
        .collect()
}
fn app(batch: Vec<ToolCall>, stats: &Stats) -> Result<Runtime> {
    Runtime::new(Batch(batch))
        .tool(Read("lookup", stats.clone()))?
        .parallel_reads(2, ["lookup"])
}
fn agent() -> Agent {
    Agent::builder("demo").tool("lookup").build().unwrap()
}

#[tokio::test]
async fn reads_are_bounded_ordered_charged_and_measured() -> Result<()> {
    let stats = Stats::default();
    let rt = app(reads(5), &stats)?;
    let r = rt.run(&agent(), &scope(), "q").await;
    let u = r.token_usage()?.unwrap();
    assert_eq!(
        (u.total()?, u.cached_input, u.reasoning_output),
        (26, Some(4), None)
    );
    assert_eq!(r.output?, json!([0, 1, 2, 3, 4]));
    assert_eq!(r.steps, 8);
    assert_eq!(stats.peak.load(SeqCst), 2);
    assert_eq!(stats.calls.load(SeqCst), 5);
    assert!(r.events.windows(2).all(|e| e[0].step <= e[1].step));
    let short = Agent::builder("short")
        .tool("lookup")
        .max_steps(7)
        .build()?;
    assert_eq!(
        rt.run(&short, &scope(), "q").await.output,
        Err(Error::StepLimit)
    );
    assert_eq!(stats.calls.load(SeqCst), 5);
    Ok(())
}
#[tokio::test]
async fn preflight_stops_rejected_or_revoked_reads_before_handlers() -> Result<()> {
    for reject in ["policy", "observer", "duplicate", "profile"] {
        let stats = Stats::default();
        let mut calls = reads(2);
        if reject == "duplicate" {
            calls[1].id = "id0".into();
        }
        let mut rt = app(calls, &stats)?;
        if reject == "profile" {
            rt = rt.model_profile("default", ModelProfile::text_only().with_tools(1)?)?;
        }
        if reject == "observer" {
            let flag = stats.revoked.clone();
            rt = rt.observe(move |event| {
                if matches!(event.kind, EventKind::ToolStarted { .. }) {
                    flag.store(true, SeqCst);
                }
            });
        }
        if reject == "policy" {
            rt = rt.policy(|_: &Scope, a: &Action| !matches!(a,Action::CallTool(c) if c.id=="id1"));
        }
        let outcome = rt.run(&agent(), &scope(), "q").await.output;
        assert_eq!(
            outcome,
            Err(match reject {
                "duplicate" => Error::Protocol,
                "profile" => Error::UnsupportedModel,
                _ => Error::Denied,
            })
        );
        assert_eq!(stats.calls.load(SeqCst), 0);
    }
    Ok(())
}
#[tokio::test]
async fn failed_or_cancelled_wave_drops_siblings_without_later_dispatch() -> Result<()> {
    for failure in [true, false] {
        let stats = Stats::default();
        let mut calls = reads(4);
        calls[0].arguments = json!({"block":true});
        calls[1].arguments = if failure {
            json!({"fail":true})
        } else {
            json!({"block":true})
        };
        let runtime = app(calls, &stats)?;
        let (agent, scope, token) = (agent(), scope(), Cancellation::default());
        let stop = async {
            for _ in 0..50 {
                if stats.calls.load(SeqCst) == 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            if !failure {
                token.cancel();
            }
        };
        let (r, _) = tokio::join!(runtime.run_with(&agent, &scope, "q", &token), stop);
        assert_eq!(
            r.output,
            Err(if failure {
                Error::Tool
            } else {
                Error::Cancelled
            })
        );
        assert_eq!(stats.calls.load(SeqCst), 2);
        assert_eq!(stats.running.load(SeqCst), 0);
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ToolFinished { .. }))
        );
    }
    Ok(())
}
#[tokio::test]
async fn mixed_batch_is_serial_and_large_unicode_text_is_explicitly_bounded() -> Result<()> {
    let stats = Stats::default();
    let mut calls = reads(2);
    calls[0].arguments = json!({"value":format!("首{}尾","🧪".repeat(100)),"slow":true});
    calls[1].name = "other".into();
    let rt = app(calls, &stats)?
        .tool(Read("other", stats.clone()))?
        .tool_text_limit("lookup", 64)?;
    let a = Agent::builder("a").tool("lookup").tool("other").build()?;
    let v = rt.run(&a, &scope(), "q").await.output?;
    let out = v[0].as_str().unwrap();
    assert!(
        out.starts_with('首')
            && out.ends_with('尾')
            && out.contains("truncated")
            && out.len() <= 64
    );
    assert_eq!(stats.peak.load(SeqCst), 1);
    Ok(())
}
struct SearchModel;
#[async_trait]
impl ModelProvider for SearchModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        let names: Vec<_> = r.tools.iter().map(|s| s.name.as_str()).collect();
        match r.history.last() {
            Some(Turn::User(_)) => {
                assert_eq!(names, ["search"]);
                Ok(proposal("s", "search", json!({"query":"ORDER"})))
            }
            Some(Turn::ToolResult { call_id, output }) if call_id == "s" => {
                assert_eq!(output, &json!({"available":["order"]}));
                assert_eq!(names, ["search", "order"]);
                Ok(proposal("q", "order", json!({})))
            }
            Some(Turn::ToolResult { output, .. }) => Ok(Reply::Final(output.clone())),
            _ => Err(Error::Protocol),
        }
    }
}
#[tokio::test]
async fn discovery_restricts_visibility_and_resets_for_each_run() -> Result<()> {
    let stats = Stats::default();
    let blocked = Stats::default();
    blocked.revoked.store(true, SeqCst);
    let runtime = Runtime::new(SearchModel)
        .tool_search("search", 1)?
        .tool(Read("another", stats.clone()))?
        .tool(Read("private", blocked))?
        .tool(Read("order", stats.clone()))?
        .tool(Read("secret", stats.clone()))?;
    let a = Agent::builder("a")
        .tool("another")
        .tool("private")
        .tool("order")
        .tool("search")
        .build()?;
    let mut s = runtime.session(&a, scope(), 4)?;
    for _ in 0..2 {
        assert_eq!(s.send("q").await.output?, "order");
    }
    assert_eq!(stats.calls.load(SeqCst), 2);
    Ok(())
}
#[tokio::test]
async fn hidden_prior_results_are_rechecked_on_menu_replacement() -> Result<()> {
    let stats = Stats::default();
    let revoked = stats.revoked.clone();
    let model = Scripted(vec![
        proposal("1", "search", json!({"query":"lookup"})),
        proposal("2", "lookup", json!({})),
        proposal("3", "search", json!({"query":"nothing"})),
        Reply::Final(json!("forbidden")),
    ]);
    let rt = Runtime::new(model)
        .tool_search("search", 1)?
        .tool(Read("lookup", stats.clone()))?
        .observe(move |e| {
            if e.step == 6 && matches!(e.kind, EventKind::ToolFinished { .. }) {
                revoked.store(true, SeqCst);
            }
        });
    let a = Agent::builder("a").tool("search").tool("lookup").build()?;
    let r = rt.run(&a, &scope(), "q").await;
    assert_eq!(r.output, Err(Error::Denied));
    assert_eq!(stats.calls.load(SeqCst), 1);
    assert_eq!(
        r.events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ModelFinished))
            .count(),
        3
    );
    Ok(())
}
#[tokio::test]
async fn guessing_hidden_tools_and_mixing_search_and_batch_fail_closed() -> Result<()> {
    let stats = Stats::default();
    let a = Agent::builder("a").tool("search").tool("lookup").build()?;
    let rt = Runtime::new(Scripted(vec![proposal("x", "lookup", json!({}))]))
        .tool_search("search", 2)?
        .tool(Read("lookup", stats.clone()))?;
    assert_eq!(rt.run(&a, &scope(), "q").await.output, Err(Error::Denied));
    let rt = Runtime::new(Batch(vec![
        call("s", "search", json!({"query":"lookup"})),
        call("q", "lookup", json!({})),
    ]))
    .tool_search("search", 2)?
    .tool(Read("lookup", stats.clone()))?;
    assert_eq!(
        rt.run(&a, &scope(), "q").await.output,
        Err(Error::UnsupportedModel)
    );
    assert_eq!(stats.calls.load(SeqCst), 0);
    Ok(())
}
#[tokio::test]
async fn failed_edits_leave_state_and_automatic_summary_preserves_newest_pairs() -> Result<()> {
    let rt = Runtime::new(Echo);
    let a = Agent::builder("a").build()?;
    let mut session = rt.session(&a, scope(), 3)?;
    for _ in 0..2 {
        session.send(&"old".repeat(100)).await.output?;
    }
    let before = session.context_stats()?;
    assert_eq!(
        session.compact(0, 30, |_| Err(Error::Tool)),
        Err(Error::Tool)
    );
    assert_eq!(
        session.compact(0, 3, |_| Ok("oops".into())),
        Err(Error::ContextLimit)
    );
    assert_eq!(session.rewind(3), Err(Error::InvalidInput));
    assert_eq!(session.context_stats()?, before);
    let mut fork = session.fork().with_auto_compaction(1, 1, 48, |prefix| {
        assert_eq!(prefix.len(), 4);
        assert!(!format!("{prefix:?}").contains("latest"));
        Ok("retained".into())
    })?;
    fork.send("latest").await.output?;
    assert_eq!(fork.context_stats()?.pairs, 2);
    assert!(fork.context_stats()?.bytes < before.bytes);
    fork.rewind(2)?;
    assert_eq!(fork.context_stats()?.pairs, 0);
    assert_eq!(session.context_stats()?, before);
    Ok(())
}
#[tokio::test]
async fn failed_automatic_summary_keeps_fifo() -> Result<()> {
    let rt = Runtime::new(Echo);
    let a = Agent::builder("a").build()?;
    let mut s = rt
        .session(&a, scope(), 2)?
        .with_auto_compaction(1, 1, 10, |_| Err(Error::Tool))?;
    assert_eq!(s.rewind(1), Err(Error::InvalidInput));
    for q in ["1", "2", "3"] {
        s.send(q).await.output?;
    }
    assert_eq!(s.context_stats()?.pairs, 2);
    let res = s.compact(0, 1, |turns| {
        assert_eq!(turns[0], Turn::User("2".into()));
        Err(Error::Tool)
    });
    assert_eq!(res, Err(Error::Tool));
    Ok(())
}
#[tokio::test]
async fn plan_is_scoped_validated_and_absent_from_audit_text() -> Result<()> {
    for invalid in [true, false] {
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let input = json!({"plan":[{"step":"private-one","status":"in_progress"},{"step":"private-two","status":if invalid{"in_progress"}else{"pending"}}]});
        let rt = Runtime::new(Scripted(vec![
            proposal("plan", "progress", input),
            Reply::Final(json!("ok")),
        ]))
        .plan_updates("progress", move |s, id, p: &PlanUpdate| {
            assert_eq!(s, &scope());
            assert!(id > 0);
            assert_eq!(p.plan[0].status, PlanStatus::InProgress);
            c.fetch_add(1, SeqCst);
            Ok(())
        })?
        .audit(
            |_, _| AuditContext::new(1, 2, 3, 4, 5).ok(),
            |event| {
                assert!(!serde_json::to_string(&event).unwrap().contains("private"));
            },
        );
        let a = Agent::builder("a").tool("progress").build()?;
        let r = rt.run(&a, &scope(), "q").await;
        if invalid {
            assert_eq!(r.output, Err(Error::InvalidInput));
        } else {
            assert_eq!(r.output?, "ok");
        }
        assert_eq!(count.load(SeqCst), usize::from(!invalid));
        assert_eq!(
            r.events.iter().any(|e| matches!(
                e.kind,
                EventKind::PlanUpdated {
                    items: 2,
                    active: true,
                    completed: 0
                }
            )),
            !invalid
        );
    }
    Ok(())
}
#[tokio::test]
async fn model_profile_blocks_unsupported_inputs_before_estimation() -> Result<()> {
    let rt = Runtime::new(Batch(reads(2)))
        .tool(Read("lookup", Stats::default()))?
        .model_profile("default", ModelProfile::text_only())?
        .token_counter("default", 100, 10, |_| panic!("unexpected estimate"))?;
    let a = Agent::builder("a").build()?;
    assert_eq!(
        rt.run(&agent(), &scope(), "q").await.output,
        Err(Error::UnsupportedModel)
    );
    assert_eq!(
        rt.run_parts(
            &a,
            &scope(),
            vec![ContentPart::Audio(MediaSource::FileId("a".into()))]
        )
        .await
        .output,
        Err(Error::UnsupportedModel)
    );
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    assert_eq!(
        rt.run_stream(&a, &scope(), "q", &Cancellation::default(), tx)
            .await
            .output,
        Err(Error::UnsupportedModel)
    );
    Ok(())
}

#[tokio::test]
async fn a_skill_request_in_a_batch_prevents_all_effects() -> Result<()> {
    let stats = Stats::default();
    let provider = Batch(vec![
        call("first", "lookup", json!({})),
        call("second", "skill_search", json!({"query":"*"})),
    ]);
    let rt = Runtime::new(provider)
        .tool(Read("lookup", stats.clone()))?
        .skill(Skill::parse(
            "---\nname: guide\ndescription: example\n---\nbody",
        )?)?;
    let a = Agent::builder("a")
        .available_skill("guide")
        .tool("lookup")
        .build()?;
    assert_eq!(
        rt.run(&a, &scope(), "test").await.output,
        Err(Error::UnsupportedModel)
    );
    assert_eq!(stats.calls.load(SeqCst), 0);
    Ok(())
}
