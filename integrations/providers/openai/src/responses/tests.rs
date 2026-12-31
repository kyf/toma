use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use toma::{Action, Agent, DynTool, Runtime, Scope, ToolSpec};

#[test]
fn ark_prefix_changes_only_the_destination() -> Result<()> {
    let build = |provider: &Responses| {
        let body = provider.body(
            &ModelRequest {
                instructions: "",
                history: &[Turn::User("ping".into())],
                tools: &[],
            },
            false,
            &ModelState::default(),
        )?;
        provider.request(&body)?.build().map_err(|_| Error::Model)
    };
    let provider = Responses::new("ep-example", "fixture", 1024)?;
    let original = build(&provider)?;
    let ark = build(&provider.with_base_url("https://ark.cn-beijing.volces.com/api/v3/")?)?;
    assert_eq!(
        original.url().as_str(),
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        ark.url().as_str(),
        "https://ark.cn-beijing.volces.com/api/v3/responses"
    );
    assert_eq!(ark.headers(), original.headers());
    assert_eq!(
        ark.body().unwrap().as_bytes(),
        original.body().unwrap().as_bytes()
    );
    assert!(matches!(
        Responses::new("ep-test", "fixture", 42)?.with_base_url("http://gateway.example"),
        Err(Error::Config(_))
    ));
    Ok(())
}

fn call(name: &str, id: &str) -> Value {
    json!({"type":"function_call","id":format!("fc_{id}"),"status":"completed","name":name,"call_id":id,"arguments":"{}"})
}
fn response(items: Value) -> Value {
    json!({"status":"completed","id":"r","output":items})
}
fn message() -> Value {
    json!({"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"通过"}]})
}

#[test]
fn opaque_reasoning_must_not_be_dropped_to_dispatch_a_tool() {
    // Synthetic provider state. A final text is usable, but our stateless history
    // cannot round-trip a required reasoning item alongside a tool result.
    let state =
        json!({"type":"reasoning","id":"rs_1","encrypted_content":"opaque-fixture","summary":[]});
    let text = response(json!([state, message()]));
    assert_eq!(
        output(&text, false),
        Ok(ModelTurn::Single(Reply::Final(json!("通过"))))
    );
    for batch in [false, true] {
        let tool = response(json!([state, call("lookup", "1")]));
        assert_eq!(output(&tool, batch), Err(Error::UnsupportedModel));
    }
}

#[test]
fn rejects_ambiguous_or_unfinished_actions() {
    let one = call("first", "1");
    for document in [
        response(json!([])),
        response(json!([one, one])),
        response(json!([message(), one])),
        response(
            json!([{"type":"function_call","call_id":"1","name":"first","arguments":"{\"x\":1,\"x\":2}"}]),
        ),
        response(
            json!([{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"no"}]}]),
        ),
        json!({"status":"incomplete","output":[one]}),
        json!({"status":"completed","output":[one],"error":{}}),
    ] {
        assert_eq!(output(&document, true), Err(Error::Protocol));
    }
    assert!(output(&response(json!([one, call("second", "2")])), false).is_err());
    assert!(Responses::new("m", "k", 0).is_err());
}

#[derive(Default)]
struct Sink(String);
#[async_trait]
impl DeltaSink for Sink {
    async fn push(&mut self, s: &str) -> Result<()> {
        self.0.push_str(s);
        Ok(())
    }
}

async fn feed(events: Vec<Value>, sink: &mut Sink) -> Result<Option<ModelTurn<StreamEnd>>> {
    let mut decoder = events::Decoder::default();
    for (i, mut event) in events.into_iter().enumerate() {
        event["sequence_number"] = json!(i);
        for b in format!("event: {}\r\ndata: {event}\r\n\r\n", event["type"]).bytes() {
            if let Some(end) = decoder.feed(&[b], true, sink).await? {
                return Ok(Some(end));
            }
        }
    }
    Ok(None)
}

#[tokio::test]
async fn done_marker_cannot_commit_a_function_without_completed_response() {
    let mut decoder = events::Decoder::default();
    let mut sink = Sink::default();
    let frames = [
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.output_item.added","output_index":0,
            "item":{"type":"function_call","id":"fc_1","name":"lookup","call_id":"1","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{}"}),
    ];
    for (i, mut frame) in frames.into_iter().enumerate() {
        frame["sequence_number"] = json!(i);
        let bytes = format!("data: {frame}\n\n");
        assert_eq!(
            decoder.feed(bytes.as_bytes(), false, &mut sink).await,
            Ok(None)
        );
    }
    assert_eq!(
        decoder.feed(b"data: [DONE]\n\n", false, &mut sink).await,
        Err(Error::Protocol)
    );
    assert!(sink.0.is_empty());
}

#[tokio::test]
async fn fragmented_text_checks_terminal_identity_and_content() {
    let first = json!({"type":"response.created","response":{"id":"r"}});
    let item = json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg"}});
    let delta = json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg","delta":"通过"});
    let mut end = json!({"type":"response.completed","response":response(json!([message()]))});
    let mut sink = Sink::default();
    assert_eq!(
        feed(vec![first.clone(), item.clone(), delta.clone()], &mut sink)
            .await
            .unwrap(),
        None
    );
    assert_eq!(sink.0, "通过");
    assert_eq!(
        feed(
            vec![first.clone(), item.clone(), delta.clone(), end.clone()],
            &mut Sink::default()
        )
        .await
        .unwrap(),
        Some(ModelTurn::Single(StreamEnd::Text))
    );
    end["response"]["id"] = json!("other");
    assert!(
        feed(vec![first, item, delta, end], &mut Sink::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn interleaved_argument_fragments_never_reach_preview() {
    let mut frames = vec![json!({"type":"response.created","response":{"id":"r"}})];
    for (index, name, id) in [(0, "first", "1"), (1, "second", "2")] {
        let mut item = call(name, id);
        item["arguments"] = json!("");
        item["status"] = json!("in_progress");
        frames.push(json!({"type":"response.output_item.added","output_index":index,"item":item}));
    }
    for (index, part) in [(1, "{"), (0, "{}"), (1, "}")] {
        frames.push(json!({"type":"response.function_call_arguments.delta","output_index":index,"item_id":format!("fc_{}",index+1),"delta":part}));
    }
    frames.push(json!({"type":"response.completed","response":response(json!([call("first","1"),call("second","2")]))}));
    let mut sink = Sink::default();
    assert!(
        matches!(feed(frames.clone(),&mut sink).await,Ok(Some(ModelTurn::Batch(c))) if c.len()==2)
    );
    let mut changed = frames.clone();
    changed[1]["item"]["name"] = json!("different");
    assert!(feed(changed, &mut sink).await.is_err());
    frames[3]["delta"] = json!("{\"wrong\":1");
    assert!(feed(frames, &mut sink).await.is_err());
    assert!(sink.0.is_empty());
}

struct Lookup(&'static str, Arc<AtomicUsize>);
#[async_trait]
impl DynTool for Lookup {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: self.0.into(),
            description: "lookup".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    async fn call(&self, _: &Scope, _: Value) -> Result<Value> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(json!(self.0))
    }
}
struct Fixture(&'static str);
#[async_trait]
impl ModelProvider for Fixture {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn stream_support(&self) -> StreamSupport {
        StreamSupport::TextAndTools
    }
    async fn stream_turn(
        &self,
        req: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<ModelTurn<StreamEnd>> {
        match self.generate_turn(req).await? {
            ModelTurn::Batch(calls) => Ok(ModelTurn::Batch(calls)),
            ModelTurn::Single(Reply::Final(v)) => {
                sink.push(required(&v)?).await?;
                Ok(ModelTurn::Single(StreamEnd::Text))
            }
            _ => Err(Error::Protocol),
        }
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        unreachable!()
    }
    async fn generate_turn(&self, req: ModelRequest<'_>) -> Result<ModelTurn<Reply>> {
        let body = encode("m", NonZeroU32::new(200).unwrap(), req, false, true)?;
        assert_eq!(body["store"], false);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["max_output_tokens"], 200);
        let input = &body["input"];
        if input.as_array().unwrap().len() == 1 {
            let second = if self.0 == "duplicate" {
                call("second", "a")
            } else {
                call(self.0, "b")
            };
            return decode(
                response(json!([call("first", "a"), second]))
                    .to_string()
                    .as_bytes(),
                true,
            );
        }
        for (idx, id, name) in [(2, "a", "first"), (4, "b", "second")] {
            assert_eq!(input[idx]["call_id"], id);
            assert_eq!(input[idx]["type"], "function_call_output");
            assert_eq!(input[idx]["output"], json!(name).to_string());
        }
        output(&response(json!([message()])), true)
    }
}

#[tokio::test]
async fn runtime_serializes_a_batch_and_rechecks_every_dispatch() {
    let scope = Scope::new("tenant", "reader", "test").unwrap();
    for (name, steps, deny, count, expected) in [
        ("second", 5, false, 2, Ok(json!("通过"))),
        ("second", 4, false, 0, Err(Error::StepLimit)),
        ("second", 5, true, 1, Err(Error::Denied)),
        ("unknown", 5, false, 0, Err(Error::Denied)),
        ("duplicate", 5, false, 0, Err(Error::Protocol)),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let rt = Runtime::new(Fixture(name))
            .tool(Lookup("first", calls.clone()))
            .unwrap()
            .tool(Lookup("second", calls.clone()))
            .unwrap()
            .policy(move |_: &Scope, a: &Action| {
                !deny || !matches!(a,Action::CallTool(c) if c.name=="second")
            });
        let agent = Agent::builder("test")
            .tool("first")
            .tool("second")
            .max_steps(steps)
            .build()
            .unwrap();
        let report = rt.run(&agent, &scope, "test").await;
        assert_eq!(report.output, expected);
        assert_eq!(calls.load(Ordering::SeqCst), count);
    }
}

#[tokio::test]
async fn batch_stream_respects_cancellation_and_only_previews_final_text() {
    for stop in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let token = toma::Cancellation::default();
        let cancel = token.clone();
        let rt = Runtime::new(Fixture("second"))
            .tool(Lookup("first", calls.clone()))
            .unwrap()
            .tool(Lookup("second", calls.clone()))
            .unwrap()
            .observe(move |event| {
                if stop && matches!(event.kind, toma::EventKind::ToolFinished { .. }) {
                    cancel.cancel();
                }
            });
        let agent = Agent::builder("test")
            .tool("first")
            .tool("second")
            .build()
            .unwrap();
        let scope = Scope::new("demo", "reader", "test").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let report = rt.run_stream(&agent, &scope, "go", &token, tx).await;
        if stop {
            assert_eq!(report.output, Err(Error::Cancelled));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        } else {
            assert_eq!(report.output, Ok(json!("通过")));
            assert_eq!(report.steps, 5);
            assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("通过"));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }
        assert!(rx.recv().await.is_none());
    }
}

#[tokio::test]
async fn a_custom_strategy_cannot_be_bypassed_with_a_batch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Fixture("second"))
        .tool(Lookup("first", calls.clone()))
        .unwrap()
        .tool(Lookup("second", calls.clone()))
        .unwrap();
    let agent = Agent::builder("test")
        .tool("first")
        .tool("second")
        .strategy(toma::ToolLoop)
        .build()
        .unwrap();
    let scope = Scope::new("demo", "reader", "test").unwrap();
    assert_eq!(
        rt.run(&agent, &scope, "go").await.output,
        Err(Error::UnsupportedModel)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn output_and_function_schemas_are_separate_from_routing() -> Result<()> {
    let schema = json!({"type":"object","properties":{},"additionalProperties":false});
    let specs = [ToolSpec {
        name: "lookup".into(),
        description: "probe".into(),
        input_schema: schema.clone(),
    }];
    let p = Responses::new("m", "k", 512)?
        .strict_functions()
        .json_schema("result", schema)?
        .option("prompt_cache_retention", json!("24h"))?;
    let data = p.body(
        &ModelRequest {
            instructions: "policy",
            history: &[Turn::User("u".into())],
            tools: &specs,
        },
        false,
        &ModelState::default(),
    )?;
    assert_eq!(data["tools"][0]["strict"], true);
    assert_eq!(data["text"]["format"]["strict"], true);
    assert_eq!(data["text"]["format"]["type"], "json_schema");
    assert_eq!(data["prompt_cache_retention"], "24h");
    assert_eq!(data["store"], false);
    Ok(())
}

#[test]
fn replay_keeps_phase_and_rejects_missing_state_and_foreign_cursors() -> Result<()> {
    let p = Responses::new("m", "k", 256)?.continuation(Continuation::Replay);
    let mut state = ModelState::default();
    let h = [Turn::User("u".into())];
    let req = ModelRequest {
        history: &h,
        instructions: "",
        tools: &[],
    };
    let req_body = p.body(&req, false, &state)?;
    let mut comment = message();
    comment["phase"] = json!("commentary");
    comment["id"] = json!("status");
    let mut doc = response(json!([comment,{"type":"reasoning","id":"rs"},call("f","id")]));
    let result = checked_output(&doc, false, true)?;
    assert_eq!(
        p.advance(&mut state, &req, req_body.clone(), &doc, &result),
        Err(Error::UnsupportedModel)
    );
    doc["output"][1]["encrypted_content"] = json!("opaque");
    p.advance(&mut state, &req, req_body, &doc, &result)?;
    let other = Responses::new("m", "k", 256)?.continuation(Continuation::Replay);
    assert_eq!(
        other.body(&req, false, &state),
        Err(Error::InvalidTransition)
    );
    let h = [
        h[0].clone(),
        Turn::Assistant(result.single()?),
        Turn::ToolResult {
            call_id: "id".into(),
            output: json!(1),
        },
    ];
    let next = p.body(&ModelRequest { history: &h, ..req }, false, &state)?;
    assert_eq!(next["input"][1], comment);
    assert_eq!(next["input"][2]["encrypted_content"], "opaque");
    Ok(())
}

#[test]
fn replay_scopes_repeated_call_ids_to_their_original_exchange() -> Result<()> {
    let mut turns = vec![];
    for id in ["reused", "toma_history_0", "reused"] {
        turns.extend([
            Turn::User("question".into()),
            Turn::Assistant(Reply::Call(ToolCall {
                id: id.into(),
                name: "lookup".into(),
                arguments: json!({}),
            })),
            Turn::ToolResult {
                call_id: id.into(),
                output: json!("result"),
            },
            Turn::Assistant(Reply::Final("ok".into())),
        ]);
    }
    let req = || ModelRequest {
        instructions: "",
        history: &turns,
        tools: &[],
    };
    let chat = crate::encode("m", req())?;
    let response = encode("m", NonZeroU32::new(256).unwrap(), req(), false, false)?;
    for (idx, id) in [
        (1usize, "toma_history_1"),
        (5, "toma_history_0"),
        (9, "reused"),
    ] {
        assert_eq!(chat["messages"][idx]["tool_calls"][0]["id"], id);
        assert_eq!(chat["messages"][idx + 1]["tool_call_id"], id);
        assert_eq!(response["input"][idx]["call_id"], id);
        assert_eq!(response["input"][idx + 1]["call_id"], id);
    }
    turns.drain(3..9);
    assert_eq!(crate::history_aliases(&turns), Err(Error::Protocol));
    Ok(())
}
