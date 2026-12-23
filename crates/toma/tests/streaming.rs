use serde_json::json;
use tokio::sync::mpsc;
use toma::*;
use toma_mock::{Echo, Scripted};

fn scope() -> Scope {
    Scope::new("org", "staff", "chat").unwrap()
}
fn agent() -> Agent {
    Agent::builder("stream").timeout_ms(1500).build().unwrap()
}
fn terminal(report: &RunReport, status: RunStatus) {
    assert_eq!(report.status, status);
    assert_eq!(report.events.last().unwrap().kind, EventKind::Ended(status));
    assert_eq!(
        report
            .events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::Ended(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn previews_are_ordered_ephemeral_and_distinct_from_completion() {
    let (tx, mut rx) = mpsc::channel::<Preview>(1);
    let (rt, a, s, c) = (
        Runtime::new(Echo),
        agent(),
        scope(),
        Cancellation::default(),
    );
    let read = async {
        let mut seen = vec![];
        while let Some(delta) = rx.recv().await {
            seen.push(delta)
        }
        seen
    };
    let (report, seen) = tokio::join!(rt.run_stream(&a, &s, "私密 hello world", &c, tx), read);
    terminal(&report, RunStatus::Completed);
    assert_eq!(seen.len(), 3);
    let mut text = String::new();
    for (i, item) in seen.into_iter().enumerate() {
        assert_eq!(
            (item.run_id, item.step, item.sequence),
            (report.id, 1, i as u64)
        );
        let fragment = item.text.unwrap();
        assert_eq!(fragment.len(), item.bytes);
        text.push_str(&fragment);
    }
    assert_eq!(text, "私密 hello world");
    assert_eq!(report.output, Ok(json!(text)));
    assert!(
        !serde_json::to_string(&report.events)
            .unwrap()
            .contains("私密")
    );
}

#[tokio::test]
async fn slow_reader_backpressures_until_timeout() {
    let (tx, mut rx) = mpsc::channel(1);
    let a = Agent::builder("stream").timeout_ms(30).build().unwrap();
    let report = Runtime::new(Echo)
        .run_stream(&a, &scope(), "first second", &Cancellation::default(), tx)
        .await;
    terminal(&report, RunStatus::TimedOut);
    assert_eq!(report.output, Err(Error::Timeout));
    assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("first "));
    assert!(rx.recv().await.is_none());
}

struct Interrupted;
#[async_trait]
impl ModelProvider for Interrupted {
    fn stream_support(&self) -> toma::StreamSupport {
        toma::StreamSupport::Text
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        panic!("stream failure must never fall back")
    }
    async fn stream(&self, req: ModelRequest<'_>, sink: &mut dyn DeltaSink) -> Result<StreamEnd> {
        let Some(Turn::User(text)) = req.history.last() else {
            return Err(Error::Protocol);
        };
        match text.as_str() {
            "wait" => {
                sink.push("partial").await?;
                std::future::pending().await
            }
            "break" => {
                sink.push("partial").await?;
                Err(Error::Model)
            }
            "empty" => Ok(StreamEnd::Text),
            "big" => {
                let _ = sink.push(&"x".repeat(4 * 1024 * 1024 + 1)).await;
                Ok(StreamEnd::Text)
            }
            _ => {
                sink.push(&req.history.len().to_string()).await?;
                Ok(StreamEnd::Text)
            }
        }
    }
}

#[tokio::test]
async fn disconnect_and_explicit_cancel_stop_a_pending_provider() {
    let (rt, a, s) = (Runtime::new(Interrupted), agent(), scope());
    for disconnect in [true, false] {
        let cancel = Cancellation::default();
        let (tx, mut rx) = mpsc::channel::<Preview>(1);
        let read = async {
            assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("partial"));
            if disconnect {
                rx.close()
            } else {
                cancel.cancel()
            }
        };
        let (report, ()) = tokio::join!(rt.run_stream(&a, &s, "wait", &cancel, tx), read);
        terminal(&report, RunStatus::Cancelled);
        assert_eq!(report.output, Err(Error::Cancelled));
    }
}

#[tokio::test]
async fn partial_empty_and_oversized_streams_do_not_enter_session_history() {
    let (rt, a, c) = (Runtime::new(Interrupted), agent(), Cancellation::default());
    let mut session = rt.session(&a, scope(), 4).unwrap();
    for (input, err) in [
        ("break", Error::Model),
        ("empty", Error::Protocol),
        ("big", Error::StreamLimit),
    ] {
        let (tx, _rx) = mpsc::channel(2);
        let report = session.send_stream(input, &c, tx).await;
        terminal(&report, RunStatus::Failed);
        assert_eq!(report.output, Err(err));
    }
    for expected in ["1", "3"] {
        let (tx, _rx) = mpsc::channel(2);
        assert_eq!(
            session.send_stream("check", &c, tx).await.output,
            Ok(json!(expected))
        );
    }
}

#[tokio::test]
async fn structured_and_policy_rejected_text_never_appears_in_previews() {
    let (tx, mut rx) = mpsc::channel(2);
    let a = Agent::builder("tickets").output("number").build().unwrap();
    let rt = Runtime::new(Echo)
        .output("number", |_: &Scope, n: &u32| *n < 10)
        .unwrap();
    let report = rt
        .run_stream(&a, &scope(), "42", &Cancellation::default(), tx)
        .await;
    terminal(&report, RunStatus::Failed);
    assert_eq!(report.output, Err(Error::InvalidOutput));
    let item = rx.recv().await.unwrap();
    assert_eq!((item.text, item.bytes), (None, 2));
    let rt = Runtime::new(Echo)
        .policy(|_: &Scope, action: &Action| !matches!(action, Action::Complete(_)));
    let (tx, mut rx) = mpsc::channel(2);
    let report = rt
        .run_stream(&agent(), &scope(), "private", &Cancellation::default(), tx)
        .await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(rx.recv().await.unwrap().text.is_none());
}

#[tokio::test]
async fn unsupported_streaming_fails_without_generating() {
    let (tx, _rx) = mpsc::channel(1);
    let report = Runtime::new(Scripted(vec![Reply::Final(json!("fallback"))]))
        .run_stream(&agent(), &scope(), "input", &Cancellation::default(), tx)
        .await;
    assert_eq!(report.output, Err(Error::UnsupportedModel));
}

struct StreamTool(bool);
#[async_trait]
impl ModelProvider for StreamTool {
    fn stream_support(&self) -> toma::StreamSupport {
        toma::StreamSupport::TextAndTools
    }
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Err(Error::Model)
    }
    async fn stream(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        match request.history.last() {
            Some(Turn::User(_)) => {
                if self.0 {
                    sink.push("conflicting").await?
                }
                Ok(StreamEnd::Tool(ToolCall {
                    id: "t1".into(),
                    name: "increment".into(),
                    arguments: json!(5),
                }))
            }
            Some(Turn::ToolResult { call_id, output }) if call_id == "t1" => {
                sink.push(&output.to_string()).await?;
                Ok(StreamEnd::Text)
            }
            _ => Err(Error::Protocol),
        }
    }
}
#[toma::tool(description = "Increment")]
async fn increment(_scope: &Scope, n: u32) -> Result<u32> {
    Ok(n + 1)
}
#[tokio::test]
async fn only_complete_unmixed_calls_enter_the_tool_loop() {
    let a = Agent::builder("numbers").tool("increment").build().unwrap();
    for mixed in [true, false] {
        let rt = Runtime::new(StreamTool(mixed)).tool(increment()).unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let r = rt
            .run_stream(&a, &scope(), "go", &Cancellation::default(), tx)
            .await;
        if mixed {
            assert_eq!(r.output, Err(Error::Protocol));
            assert!(
                !r.events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::ToolStarted { .. }))
            );
        } else {
            assert_eq!(r.output, Ok(json!("6")));
            let preview = rx.recv().await.unwrap();
            assert_eq!(preview.step, 3);
            assert_eq!(preview.text, Some("6".into()));
            assert!(rx.recv().await.is_none());
        }
    }
}

struct Limited {
    support: StreamSupport,
    limit: u32,
}
#[async_trait]
impl ModelProvider for Limited {
    fn stream_support(&self) -> StreamSupport {
        self.support
    }
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn max_output_tokens(&self) -> Option<std::num::NonZeroU32> {
        std::num::NonZeroU32::new(self.limit)
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Ok(Reply::Final(json!("ok")))
    }
    async fn stream(&self, _: ModelRequest<'_>, _: &mut dyn DeltaSink) -> Result<StreamEnd> {
        panic!("incompatible stream must not reach provider")
    }
}

#[tokio::test]
async fn stream_support_is_checked_before_counting_or_dispatch() {
    let agent = Agent::builder("x").tool("increment").build().unwrap();
    for support in [StreamSupport::Unsupported, StreamSupport::Text] {
        let rt = Runtime::new(Limited { support, limit: 4 })
            .tool(increment())
            .unwrap()
            .token_counter("default", 32, 2, |_| panic!("unexpected estimation"))
            .unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let report = rt
            .run_stream(&agent, &scope(), "x", &Cancellation::default(), tx)
            .await;
        assert_eq!(report.output, Err(Error::UnsupportedModel));
        assert!(rx.recv().await.is_none());
        terminal(&report, RunStatus::Failed);
    }
}
#[tokio::test]
async fn provider_completion_limit_is_a_floor_for_input_reservation() {
    let rt = Runtime::new(Limited {
        support: StreamSupport::TextAndTools,
        limit: 8,
    })
    .token_counter("default", 16, 3, |_| Ok(8))
    .unwrap();
    let report = rt.run(&agent(), &scope(), "ok").await;
    assert_eq!(report.output, Ok(json!("ok")));
    assert!(report.events.iter().any(|e| matches!(
        e.kind,
        EventKind::TokensEstimated {
            input: 8,
            reserve_output: 8,
            window: 16
        }
    )));
    let smaller = Agent::builder("x").token_budget(15, 2).build().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    assert_eq!(
        rt.run_stream(&smaller, &scope(), "small", &Cancellation::default(), tx)
            .await
            .output,
        Err(Error::ContextLimit)
    );
    let stricter = Agent::builder("x").token_budget(16, 9).build().unwrap();
    assert_eq!(
        rt.run(&stricter, &scope(), "small").await.output,
        Err(Error::ContextLimit)
    );
}
