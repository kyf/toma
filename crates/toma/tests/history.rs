//! Ordinary sessions: execution records, delivery, and model access are distinct.
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use toma::*;

fn scope() -> Scope {
    Scope::new("org", "sales", "conversation").unwrap()
}
fn agent() -> Result<Agent> {
    Agent::builder("orders").tool("orders").build()
}

#[derive(Clone, Default)]
struct Orders {
    calls: Arc<AtomicUsize>,
    waiting: Arc<tokio::sync::Notify>,
}
#[async_trait]
impl DynTool for Orders {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: "orders".into(),
            description: "lookup".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    async fn call(&self, _: &Scope, args: Value) -> Result<Value> {
        self.calls.fetch_add(1, SeqCst);
        if args["key"] == "error" {
            return Err(Error::Tool);
        }
        Ok(json!({"private_count":32}))
    }
}
#[async_trait]
impl ModelProvider for Orders {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        match r.history.last().unwrap() {
            Turn::User(text) if text == "count" => {
                let n = r.history.iter().filter(|step|
                    matches!(step,Turn::ToolResult { output, .. } if output["private_count"] == 32)
                ).count();
                Ok(Reply::Final(n.into()))
            }
            Turn::User(text) => Ok(Reply::Call(ToolCall {
                name: "orders".into(),
                id: text.clone(),
                arguments: json!({"key":text}),
            })),
            Turn::ToolResult { call_id, .. } if call_id == "wait" => {
                self.waiting.notify_one();
                std::future::pending().await
            }
            Turn::ToolResult { call_id, .. } if call_id == "bad" => Err(Error::Model),
            Turn::ToolResult { .. } => Ok(Reply::Final("done".into())),
            _ => Err(Error::Protocol),
        }
    }
}
fn runtime(orders: &Orders) -> Result<Runtime> {
    Runtime::new(orders.clone()).tool(orders.clone())
}

#[tokio::test]
async fn chat_excludes_tool_steps_even_when_host_replays_them() -> Result<()> {
    let orders = Orders::default();
    let agent = agent()?;
    for allowed in [false, true] {
        let mut rt = runtime(&orders)?;
        if allowed {
            rt = rt.tool_replay(1, |who, call| who == &scope() && call.name == "orders")?;
        }
        let mut s = rt.session(&agent, scope(), 4)?;
        let report = s.send("a").await;
        assert_eq!(report.output?, "done");
        assert!(
            !serde_json::to_string(&report.events)
                .unwrap()
                .contains("private_count")
        );
        assert_eq!(
            s.messages().collect::<Vec<_>>(),
            [
                &Turn::User("a".into()),
                &Turn::Assistant(Reply::Final("done".into()))
            ]
        );
        assert!(
            matches!(s.exchanges().next().unwrap().steps, [Turn::Assistant(Reply::Call(c)), Turn::ToolResult{call_id,output}] if call_id==&c.id && output["private_count"]==32)
        );
        assert_eq!(s.send("count").await.output?, usize::from(allowed));
        assert_eq!(s.send("count").await.output?, 0);
        assert_eq!(s.exchanges().next().unwrap().steps.len(), 2);
        assert_eq!(s.context_stats()?.pairs, 3);
    }
    assert_eq!(orders.calls.load(SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn revocation_evicts_the_pair_and_invalidates_the_provider_cursor() -> Result<()> {
    struct Cursor(Orders);
    #[async_trait]
    impl ModelProvider for Cursor {
        fn capabilities(&self) -> ModelCapabilities {
            self.0.capabilities()
        }
        async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
            unreachable!()
        }
        async fn generate_in(
            &self,
            req: ModelRequest<'_>,
            state: &mut ModelState,
        ) -> Result<ModelTurn<Reply>> {
            if matches!(req.history.last(), Some(Turn::User(t)) if t=="count") {
                assert!(state.get::<usize>().is_none());
            }
            state.replace(1usize);
            self.0.generate(req).await.map(ModelTurn::Single)
        }
    }
    let granted = Arc::new(AtomicBool::new(true));
    let check = granted.clone();
    let orders = Orders::default();
    let rt = Runtime::new(Cursor(orders.clone()))
        .tool(orders)?
        .tool_replay(4, move |_, _| check.load(SeqCst))?;
    let agent = agent()?;
    let mut s = rt.session(&agent, scope(), 4)?;
    s.send("a").await.output?;
    granted.store(false, SeqCst);
    assert_eq!(s.send("count").await.output?, 0);
    assert_eq!(s.exchanges().next().unwrap().steps.len(), 2);
    Ok(())
}

#[tokio::test]
async fn fork_rewind_compaction_and_fifo_use_whole_exchanges() -> Result<()> {
    let rt = runtime(&Orders::default())?.tool_replay(4, |_, _| true)?;
    let a = agent()?;
    let mut s = rt.session(&a, scope(), 3)?;
    for q in ["a", "count", "c"] {
        s.send(q).await.output?;
    }
    let mut b = s.fork();
    let stats = b.compact(1, 32, |old| {
        assert_eq!(old.len(), 6);
        assert!(matches!(old[2], Turn::ToolResult { .. }));
        Ok("summary".into())
    })?;
    assert_eq!(stats.pairs, 2);
    assert_eq!(b.exchanges().last().unwrap().steps.len(), 2);
    b.rewind(1)?;
    assert_eq!(b.send("count").await.output?, 0);
    assert_eq!(s.send("count").await.output?, 2);
    assert_eq!(
        s.exchanges().map(|x| x.steps.len()).collect::<Vec<_>>(),
        [0, 2, 0]
    );
    assert_eq!(s.send("count").await.output?, 1);
    Ok(())
}

#[tokio::test]
async fn error_and_dropped_future_keep_execution_evidence_out_of_chat_and_model() -> Result<()> {
    let orders = Orders::default();
    let rt = runtime(&orders)?.tool_replay(4, |_, _| true)?;
    let a = agent()?;
    let mut s = rt.session(&a, scope(), 3)?;
    s.send("a").await.output?;
    let before = s.context_stats()?;
    assert_eq!(s.send("error").await.output, Err(Error::Tool));
    assert_eq!(s.send("bad").await.output, Err(Error::Model));
    tokio::select! {
        _ = orders.waiting.notified() => (),
        _ = s.send("wait") => panic!("expected a pending response"),
    }
    assert_eq!(s.context_stats()?, before);
    let attempts = s.attempts().collect::<Vec<_>>();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].error, Error::Tool);
    assert_eq!(attempts[1].status, RunStatus::Failed);
    assert_eq!(attempts[2].status, RunStatus::Cancelled);
    for attempt in &attempts[1..] {
        assert!(matches!(
            attempt.turns.last(),
            Some(Turn::ToolResult { .. })
        ));
    }
    assert_eq!(s.fork().attempts().len(), 0);
    assert_eq!(s.send("count").await.output?, 1);
    assert_eq!(orders.calls.load(SeqCst), 4);
    s.clear();
    assert_eq!(s.attempts().len(), 0);
    assert_eq!(s.messages().count(), 0);
    Ok(())
}

#[tokio::test]
async fn owned_multimodal_input_keeps_the_same_allocation_across_requests() -> Result<()> {
    struct Inspect(usize);
    #[async_trait]
    impl ModelProvider for Inspect {
        fn accepts_parts(&self) -> bool {
            true
        }
        async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
            let Turn::UserParts(parts) = &r.history[0] else {
                panic!("missing media")
            };
            let ContentPart::Image {
                source: MediaSource::Bytes { data, .. },
                ..
            } = &parts[0]
            else {
                panic!("missing buffer")
            };
            assert_eq!(data.as_ptr() as usize, self.0);
            Ok(Reply::Final("ok".into()))
        }
    }
    let data = vec![1; 4 * 1024 * 1024];
    let rt = Runtime::new(Inspect(data.as_ptr() as usize));
    let a = Agent::builder("media").build()?;
    let mut s = rt.session(&a, scope(), 4)?;
    s.send_parts(vec![ContentPart::Image {
        source: MediaSource::Bytes {
            data,
            mime: "image/jpeg".into(),
        },
        detail: ImageDetail::Auto,
    }])
    .await
    .output?;
    s.send("follow up").await.output?;
    Ok(())
}

#[tokio::test]
async fn previews_mask_before_trimming_and_leave_raw_steps_unchanged() -> Result<()> {
    struct Sensitive;
    #[async_trait]
    impl DynTool for Sensitive {
        fn spec(&self) -> Result<ToolSpec> {
            Orders::default().spec()
        }
        async fn call(&self, _: &Scope, _: Value) -> Result<Value> {
            Ok(json!({"api_key":"sensitive", "body":"长".repeat(300), "password":"hidden"}))
        }
    }
    let rt = Runtime::new(Orders::default())
        .tool(Sensitive)?
        .redact_log_secret("opaque")?;
    let agent = agent()?;
    let mut s = rt.session(&agent, scope(), 1)?;
    s.send("opaque").await.output?;
    let exchange = s.exchanges().next().unwrap();
    let preview = exchange.tool_previews().next().unwrap();
    assert_eq!(preview.name, "orders");
    assert_eq!(preview.arguments, r#"{"key":"*"}"#);
    assert!(preview.result.len() <= 512 && preview.result.contains("truncated"));
    assert!(!preview.result.contains("sensitive") && !preview.result.contains("hidden"));
    assert!(
        matches!(&exchange.steps[1], Turn::ToolResult{output,..} if output["api_key"]=="sensitive")
    );
    Ok(())
}

#[tokio::test]
async fn revoking_in_token_estimator_stops_dispatch_after_authorized_projection() -> Result<()> {
    let granted = Arc::new(AtomicBool::new(true));
    let check = granted.clone();
    let orders = Orders::default();
    let rt = runtime(&orders)?
        .tool_replay(2, move |_, _| check.load(SeqCst))?
        .token_counter("default", 128, 16, move |req| {
            if matches!(req.history.last(),Some(Turn::User(t)) if t=="count") {
                granted.store(false, SeqCst);
            }
            Ok(req.history.len())
        })?;
    let agent = agent()?;
    let mut s = rt.session(&agent, scope(), 2)?;
    s.send("lookup").await.output?;
    assert_eq!(s.send("count").await.output, Err(Error::Denied));
    assert_eq!(s.send("count").await.output?, 0);
    assert_eq!(orders.calls.load(SeqCst), 1);
    Ok(())
}
