use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use toma::{Action, Agent, DynTool, Runtime, Scope, ToolSpec};

fn call(name: &str, id: &str) -> Value {
    json!({"type":"function_call","status":"completed","name":name,"call_id":id,"arguments":"{}"})
}
fn response(items: Value) -> Value {
    json!({"status":"completed","id":"r","output":items})
}
fn message() -> Value {
    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"通过"}]})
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
async fn fragmented_text_checks_terminal_identity_and_content() {
    let first = json!({"type":"response.created","response":{"id":"r"}});
    let delta = json!({"type":"response.output_text.delta","delta":"通过"});
    let mut end = json!({"type":"response.completed","response":response(json!([message()]))});
    let mut sink = Sink::default();
    assert_eq!(
        feed(vec![first.clone(), delta.clone()], &mut sink)
            .await
            .unwrap(),
        None
    );
    assert_eq!(sink.0, "通过");
    assert_eq!(
        feed(
            vec![first.clone(), delta.clone(), end.clone()],
            &mut Sink::default()
        )
        .await
        .unwrap(),
        Some(ModelTurn::Single(StreamEnd::Text))
    );
    end["response"]["id"] = json!("other");
    assert!(
        feed(vec![first, delta, end], &mut Sink::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn interleaved_argument_fragments_never_reach_preview() {
    let mut frames = vec![json!({"type":"response.created","response":{"id":"r"}})];
    for (index, part) in [(1, "{"), (0, "{}"), (1, "}")] {
        frames.push(json!({"type":"response.function_call_arguments.delta","output_index":index,"delta":part}));
    }
    frames.push(json!({"type":"response.completed","response":response(json!([call("first","1"),call("second","2")]))}));
    let mut sink = Sink::default();
    assert!(
        matches!(feed(frames.clone(),&mut sink).await,Ok(Some(ModelTurn::Batch(c))) if c.len()==2)
    );
    frames[1]["delta"] = json!("{\"wrong\":1");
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
