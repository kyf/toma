//! Exercise both wire paths against a synthetic gateway. No API account required.
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};
use toma_core::{Error, Reply, Result, Turn};
use toma_model::{DeltaSink, ModelProvider, ModelRequest, StreamEnd};
use toma_openai::{OpenAi, Responses};

#[derive(Default)]
struct Text(String);

#[async_trait]
impl DeltaSink for Text {
    async fn push(&mut self, delta: &str) -> Result<()> {
        self.0.push_str(delta);
        Ok(())
    }
}

async fn respond(listener: &TcpListener, path: &str, key: &str, reply: &str) -> Value {
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(line, format!("POST {path} HTTP/1.1\r\n"));
    let mut len = None;
    let mut auth = Vec::new();
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (header, value) = line.trim().split_once(':').unwrap();
        match header.to_ascii_lowercase().as_str() {
            "content-length" => len = Some(value.trim().parse::<usize>().unwrap()),
            "authorization" => auth.push(value.trim().to_string()),
            _ => {}
        }
    }
    assert_eq!(auth, [format!("Bearer {key}")]);
    let mut bytes = vec![0; len.unwrap()];
    socket.read_exact(&mut bytes).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    socket.write_all(reply.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
    body
}

fn request(history: &[Turn]) -> ModelRequest<'_> {
    ModelRequest {
        instructions: "",
        history,
        tools: &[],
    }
}

async fn verify(
    provider: &dyn ModelProvider,
    listener: &TcpListener,
    path: &str,
    key: &str,
    text: Value,
    sse: String,
    cap: &str,
) {
    let history = [Turn::User("ping".into())];
    for stream in [false, true] {
        let (mime, data) = if stream {
            ("text/event-stream", sse.clone())
        } else {
            ("application/json", text.to_string())
        };
        let reply = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        let send = async {
            if stream {
                let mut sink = Text::default();
                assert_eq!(
                    provider.stream(request(&history), &mut sink).await.unwrap(),
                    StreamEnd::Text
                );
                assert_eq!(sink.0, "ok");
            } else {
                assert_eq!(
                    provider.generate(request(&history)).await.unwrap(),
                    Reply::Final(json!("ok"))
                );
            }
        };
        let (body, ()) = tokio::join!(respond(listener, path, key, &reply), send);
        assert_eq!(body["store"], false);
        assert_eq!(body["model"], "ep-synthetic");
        assert_eq!(body[cap], 64);
        assert_eq!(body["stream"].as_bool().unwrap_or(false), stream);
        assert!(!body.to_string().contains(key));
    }
}

#[tokio::test]
async fn two_prefixes_and_credentials_are_isolated_for_json_and_sse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let chat = OpenAi::new("ep-synthetic", "key-chat")
        .unwrap()
        .with_base_url(format!("{origin}/tenant/openai/v1/"))
        .unwrap()
        .max_completion_tokens(64)
        .unwrap();
    let responses = Responses::new("ep-synthetic", "key-ark", 64)
        .unwrap()
        .with_base_url(format!("{origin}/api/v3"))
        .unwrap();

    let message = json!({"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"ok"}]});
    let output = json!({"id":"r","status":"completed","output":[message]});
    let events = [
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg"}}),
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg","delta":"ok"}),
        json!({"type":"response.completed","response":output}),
    ];
    let mut sse = String::new();
    for (i, mut event) in events.into_iter().enumerate() {
        event["sequence_number"] = json!(i);
        sse.push_str(&format!("data: {event}\n\n"));
    }
    timeout(Duration::from_secs(5), async {
        verify(&responses, &listener, "/api/v3/responses", "key-ark", output, sse, "max_output_tokens").await;
        let text = json!({"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]});
        let delta = json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]});
        verify(&chat, &listener, "/tenant/openai/v1/chat/completions", "key-chat", text,
            format!("data: {delta}\n\ndata: [DONE]\n\n"), "max_completion_tokens").await;
    }).await.unwrap();
}

#[tokio::test]
async fn custom_endpoint_does_not_follow_redirects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let provider = Responses::new("model", "fixture", 64)
        .unwrap()
        .with_base_url(&origin)
        .unwrap();
    let reply = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {origin}/unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let history = [Turn::User("ping".into())];
    timeout(Duration::from_secs(5), async {
        let (_, result) = tokio::join!(
            respond(&listener, "/responses", "fixture", &reply),
            provider.generate(request(&history))
        );
        assert_eq!(result, Err(Error::Model));
    })
    .await
    .unwrap();
}

use toma::{Agent, ContentPart, ImageDetail, MediaSource, Runtime, Scope};
use toma_model::ModelState;
use toma_openai::{Continuation, api::Operation};

fn complete(id: &str, text: &str) -> Value {
    json!({"id":id,"status":"completed","output":[{"id":"msg","type":"message","phase":"final_answer","role":"assistant","content":[{"type":"output_text","text":text}]}]})
}
fn packet(mime: &str, data: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    )
}
async fn response<T>(
    listener: &TcpListener,
    doc: Value,
    send: impl Future<Output = T>,
) -> (Value, T) {
    let reply = packet("application/json", &doc.to_string());
    timeout(Duration::from_secs(4), async {
        tokio::join!(respond(listener, "/v1/responses", "fixture", &reply), send)
    })
    .await
    .unwrap()
}
async fn setup(mode: Continuation) -> (TcpListener, Responses) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = Responses::new("gpt-fixture", "fixture", 2048)
        .unwrap()
        .with_base_url(format!("http://{}/v1", listener.local_addr().unwrap()))
        .unwrap()
        .continuation(mode);
    (listener, p)
}

#[tokio::test]
async fn sessions_only_advance_on_success_and_never_share_or_revive_trimmed_ids() -> Result<()> {
    let (listener, p) = setup(Continuation::PreviousResponse).await;
    let agent = Agent::builder("probe").instructions("rules").build()?;
    let runtime = Runtime::new(p);
    let mut a = runtime.session(&agent, Scope::new("a", "user", "one")?, 1)?;
    let mut b = runtime.session(&agent, Scope::new("b", "user", "one")?, 3)?;
    let image = ContentPart::Image {
        source: MediaSource::FileId("file-1".into()),
        detail: ImageDetail::High,
    };
    let (first, r) = response(
        &listener,
        complete("r1", "one"),
        a.send_parts(vec![ContentPart::Text("describe".into()), image]),
    )
    .await;
    assert_eq!(r.output?, "one");
    assert_eq!(first["store"], true);
    assert_eq!(
        first["input"][0]["content"][1],
        json!({"type":"input_image","detail":"high","file_id":"file-1"})
    );
    let (other, r) = response(&listener, complete("b1", "ok"), b.send("hello")).await;
    assert!(other["previous_response_id"].is_null());
    r.output?;
    let (retry, r) = response(
        &listener,
        json!({"id":"bad","status":"incomplete"}),
        a.send("second"),
    )
    .await;
    assert!(r.output.is_err());
    assert_eq!(retry["previous_response_id"], "r1");
    let (next, r) = response(&listener, complete("r2", "two"), a.send("second")).await;
    assert_eq!(r.output?, "two");
    assert_eq!(next, retry);
    assert_eq!(next["input"], json!([{"role":"user","content":"second"}]));
    assert_eq!(next["instructions"], "rules");
    let (third, r) = response(&listener, complete("r3", "three"), a.send("third")).await;
    r.output?;
    assert!(third["previous_response_id"].is_null());
    assert_eq!(third["input"].as_array().unwrap().len(), 3);
    assert!(!third.to_string().contains("file-1"));
    b.clear();
    let (new, r) = response(&listener, complete("b2", "ok"), b.send("again")).await;
    r.output?;
    assert!(new["previous_response_id"].is_null());
    Ok(())
}

fn function() -> Value {
    json!({"type":"function_call","name":"lookup","id":"fc_1","call_id":"call_1","arguments":"{}","status":"completed"})
}
fn reasoning() -> Value {
    json!({"type":"reasoning","id":"rs_1","encrypted_content":"opaque","summary":[]})
}

#[tokio::test]
async fn replay_preserves_order_and_previous_sends_only_matching_tool_results() -> Result<()> {
    for mode in [Continuation::Replay, Continuation::PreviousResponse] {
        let (listener, p) = setup(mode).await;
        let p = p
            .option("reasoning", json!({"effort":"high"}))?
            .option("prompt_cache_key", json!("synthetic"))?;
        let mut state = ModelState::default();
        let mut history = vec![Turn::User("hello".into())];
        let doc = json!({"id":"r1","status":"completed","output":[reasoning(),function()]});
        let (first, result) =
            response(&listener, doc, p.generate_in(request(&history), &mut state)).await;
        assert_eq!(first["reasoning"]["effort"], "high");
        let call = result?.single()?;
        history.push(Turn::Assistant(call));
        history.push(Turn::ToolResult {
            call_id: "wrong".into(),
            output: json!({"ok":true}),
        });
        assert!(matches!(
            p.generate_in(request(&history), &mut state).await,
            Err(Error::Protocol)
        ));
        history.pop();
        history.push(Turn::ToolResult {
            call_id: "call_1".into(),
            output: json!({"ok":true}),
        });
        let (next, result) = response(
            &listener,
            complete("r2", "done"),
            p.generate_in(request(&history), &mut state),
        )
        .await;
        assert_eq!(result?.single()?, Reply::Final(json!("done")));
        let output =
            json!({"type":"function_call_output","call_id":"call_1","output":"{\"ok\":true}"});
        if mode == Continuation::Replay {
            assert_eq!(first["include"], json!(["reasoning.encrypted_content"]));
            assert_eq!(next["store"], false);
            assert_eq!(
                next["input"],
                json!([first["input"][0], reasoning(), function(), output])
            );
        } else {
            assert_eq!(next["input"], json!([output]));
            assert_eq!(next["previous_response_id"], "r1");
        }
    }
    Ok(())
}

#[tokio::test]
async fn live_stream_continuation_waits_for_validated_terminal() -> Result<()> {
    let (listener, p) = setup(Continuation::PreviousResponse).await;
    let mut terminal = complete("r1", "ok");
    terminal["usage"] = json!({"input_tokens":21,"output_tokens":6});
    let events = [
        json!({"type":"response.created","response":{"id":"r1"}}),
        json!({"type":"response.reasoning_summary_text.delta","delta":"not a preview"}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg","type":"message","phase":"final_answer"}}),
        json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg","content_index":0,"delta":"ok"}),
        json!({"type":"response.completed","response":terminal}),
    ];
    let mut wire = String::new();
    for (n, mut e) in events.into_iter().enumerate() {
        e["sequence_number"] = n.into();
        wire.push_str(&format!("data: {e}\r\n\r\n"))
    }
    let reply = packet("text/event-stream", &wire);
    let mut state = ModelState::default();
    let mut sink = Text::default();
    let mut h = vec![Turn::User("u".into())];
    let (_, res) = tokio::join!(
        respond(&listener, "/v1/responses", "fixture", &reply),
        p.stream_in(request(&h), &mut sink, &mut state)
    );
    res?;
    assert_eq!(state.take_usage().unwrap().total()?, 27);
    assert_eq!(sink.0, "ok");
    h.extend([
        Turn::Assistant(Reply::Final(json!("ok"))),
        Turn::User("next".into()),
    ]);
    let (data, out) = response(
        &listener,
        complete("r2", "end"),
        p.generate_in(request(&h), &mut state),
    )
    .await;
    out?;
    assert_eq!(data["previous_response_id"], "r1");
    Ok(())
}

#[tokio::test]
async fn host_wire_preserves_builtin_tools_metadata_and_usage_without_dispatch() -> Result<()> {
    let (listener, p) = setup(Continuation::Stateless).await;
    let api = p.api();
    let doc = json!({"id":"r","status":"completed","output":[{"type":"web_search_call","status":"completed"}],"usage":{"input_tokens":117,"output_tokens":12}});
    let body = json!({"input":"hello","tools":[{"type":"web_search"}],"background":true,"store":true,"metadata":{"key":"v"}});
    let (sent, res) = response(
        &listener,
        doc.clone(),
        api.call(Operation::Respond, body.clone(), &[]),
    )
    .await;
    assert_eq!(res?, doc);
    assert_eq!(sent["tools"], body["tools"]);
    assert_eq!(sent["model"], "gpt-fixture");
    assert!(matches!(
        api.call(
            Operation::Respond,
            json!({"previous_response_id":"p","conversation":"c"}),
            &[]
        )
        .await,
        Err(Error::InvalidInput)
    ));
    let (_, result) = response(
        &listener,
        doc,
        p.generate(request(&[Turn::User("hi".into())])),
    )
    .await;
    assert_eq!(result, Err(Error::Protocol));
    Ok(())
}

#[tokio::test]
async fn server_sent_events_are_lossless_and_reject_truncation() -> Result<()> {
    let (listener, p) = setup(Continuation::Stateless).await;
    for terminal in [true, false] {
        let a = json!({"type":"response.web_search_call.in_progress","item_id":"ws","sequence_number":1});
        let b = json!({"type":"response.completed","response":complete("r","完成"),"sequence_number":2});
        let mut wire = format!(": heartbeat\r\nevent: progress\r\ndata: {a}\r\n\r\n");
        if terminal {
            wire.push_str(&format!("data: {b}\n\n"))
        }
        let reply = packet("text/event-stream", &wire);
        let api = p.api();
        let (sent, events) = tokio::join!(
            respond(&listener, "/v1/responses", "fixture", &reply),
            api.stream(Operation::Respond, json!({"input":"check"}), &[])
        );
        let mut events = events?;
        assert_eq!(sent["stream"], true);
        assert_eq!(events.next_event().await?, Some(a));
        if terminal {
            assert_eq!(events.next_event().await?, Some(b));
            assert_eq!(events.next_event().await?, None)
        } else {
            assert_eq!(events.next_event().await, Err(Error::Protocol))
        }
    }
    Ok(())
}

#[tokio::test]
async fn responses_socket_forwards_incremental_events_and_lane_ids() -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let (listener, p) = setup(Continuation::Stateless).await;
    let serve = async {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(tcp).await.unwrap();
        for i in 1..=2 {
            let doc: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(doc["type"], "response.create");
            assert_eq!(doc["stream_id"], "main");
            assert_eq!(doc["store"], false);
            assert_eq!(doc["model"], "gpt-fixture");
            if i == 2 {
                assert_eq!(doc["previous_response_id"], "r1")
            }
            let e = json!({"type":"response.completed","stream_id":"main","response":complete(&format!("r{i}"),"ok")});
            ws.send(Message::text(e.to_string())).await.unwrap();
        }
        let _ = ws.next().await;
    };
    let send = async {
        let mut ws = p.api().socket().await?;
        assert_eq!(
            ws.create(json!({"stream":true})).await,
            Err(Error::InvalidInput)
        );
        ws.create(json!({"input":"first","stream_id":"main"}))
            .await?;
        let e = ws.next_event().await?;
        ws.create(
            json!({"input":"second","stream_id":"main","previous_response_id":e["response"]["id"]}),
        )
        .await?;
        assert_eq!(ws.next_event().await?["response"]["id"], "r2");
        ws.close().await
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(
            async {
                serve.await;
                Ok(())
            },
            send
        )
    })
    .await
    .unwrap()?;
    Ok(())
}

use toma_openai::ark::Ark;

struct Lookup;
#[async_trait]
impl toma::DynTool for Lookup {
    fn spec(&self) -> Result<toma::ToolSpec> {
        Ok(toma::ToolSpec {
            name: "lookup".into(),
            description: "Synthetic lookup".into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        })
    }
    async fn call(&self, scope: &Scope, args: Value) -> Result<Value> {
        assert_eq!(scope.tenant, "a");
        assert_eq!(args, json!({}));
        Ok(json!({"answer":42}))
    }
}

#[tokio::test]
async fn both_profiles_run_the_same_tool_loop_with_encrypted_history() -> Result<()> {
    for ark in [false, true] {
        let (listener, mut p) = setup(Continuation::Replay).await;
        if ark {
            p = p.ark(Ark::default().thinking(true))
        }
        let app = Runtime::new(p).tool(Lookup)?;
        let agent = Agent::builder("probe").tool("lookup").build()?;
        let scope = Scope::new("a", "test", "one")?;
        let first = json!({"id":"resp-1","status":"completed","output":[reasoning(),function()]});
        let server = async {
            let mut seen = vec![];
            for document in [first, complete("resp-2", "42")] {
                let reply = packet("application/json", &document.to_string());
                seen.push(respond(&listener, "/v1/responses", "fixture", &reply).await);
            }
            seen
        };
        let (seen, r) = timeout(Duration::from_secs(5), async {
            tokio::join!(server, app.run(&agent, &scope, "query"))
        })
        .await
        .unwrap();
        assert_eq!(r.output?, "42");
        let data = &seen[1];
        assert_eq!(data["input"][1], reasoning());
        assert_eq!(data["input"][2], function());
        assert_eq!(data["input"][3]["call_id"], "call_1");
        assert_eq!(data["input"][3]["output"], "{\"answer\":42}");
        assert_eq!(data["store"], false);
        if ark {
            assert_eq!(data["thinking"]["type"], "enabled");
            assert!(data.get("include").is_none());
            assert!(data.get("parallel_tool_calls").is_none());
            assert!(data["tools"][0].get("strict").is_none());
        } else {
            assert!(data.get("thinking").is_none());
            assert_eq!(data["include"][0], "reasoning.encrypted_content");
            assert_eq!(data["parallel_tool_calls"], false);
        }
    }
    Ok(())
}

#[tokio::test]
async fn ark_cache_requires_opt_in_and_seeds_system_once() -> Result<()> {
    let (listener, p) = setup(Continuation::PreviousResponse).await;
    let p = p.ark(Ark::default().thinking(false).explicit_cache());
    let mut state = ModelState::default();
    let mut h = vec![Turn::UserParts(vec![
        ContentPart::Video(MediaSource::Url("https://media.example/intro.mp4".into())),
        ContentPart::Audio(MediaSource::Url("https://media.example/intro.wav".into())),
    ])];
    let (sent, r) = response(
        &listener,
        complete("a1", "ok"),
        p.generate_in(
            ModelRequest {
                instructions: "fixed",
                ..request(&h)
            },
            &mut state,
        ),
    )
    .await;
    r?;
    assert_eq!(sent["input"][0], json!({"role":"system","content":"fixed"}));
    assert_eq!(sent["input"][1]["content"][0]["type"], "input_video");
    assert_eq!(sent["input"][1]["content"][1]["type"], "input_audio");
    assert_eq!(sent["thinking"]["type"], "disabled");
    assert!(sent.get("instructions").is_none());
    assert_eq!(sent["caching"]["type"], "enabled");
    assert_eq!(sent["store"], true);
    h.extend([
        Turn::Assistant(Reply::Final("ok".into())),
        Turn::User("next".into()),
    ]);
    assert_eq!(
        p.generate_in(
            ModelRequest {
                instructions: "changed",
                ..request(&h)
            },
            &mut state
        )
        .await,
        Err(Error::InvalidTransition)
    );
    let (next, r) = response(
        &listener,
        complete("a2", "yes"),
        p.generate_in(
            ModelRequest {
                instructions: "fixed",
                ..request(&h)
            },
            &mut state,
        ),
    )
    .await;
    r?;
    assert_eq!(next["input"], json!([{"role":"user","content":"next"}]));
    assert_eq!(next["previous_response_id"], "a1");
    assert_eq!(next["caching"]["type"], "enabled");
    let p = Responses::new("m", "k", 42)?.ark(Ark::default().explicit_cache());
    assert!(matches!(
        p.generate(request(&h)).await,
        Err(Error::Config(_))
    ));
    Ok(())
}

#[tokio::test]
async fn ark_chat_is_explicit_and_does_not_retarget_credentials() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = OpenAi::new("ep-fixture", "fixture")?
        .with_base_url(format!("http://{}/api/v3", listener.local_addr().unwrap()))?
        .ark(Ark::default().thinking(false));
    let reply=packet("application/json",&json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]}).to_string());
    let h = [Turn::User("query".into())];
    let (sent, r) = tokio::join!(
        respond(&listener, "/api/v3/chat/completions", "fixture", &reply),
        p.generate(ModelRequest {
            instructions: "policy",
            ..request(&h)
        })
    );
    assert_eq!(r?, Reply::Final("ok".into()));
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["thinking"]["type"], "disabled");
    assert!(sent.get("store").is_none());
    Ok(())
}

#[tokio::test]
async fn usage_is_per_response_not_settlement_or_stale_session_data() -> Result<()> {
    let (listener, p) = setup(Continuation::PreviousResponse).await;
    let app = Runtime::new(p);
    let agent = Agent::builder("probe").build()?;
    let mut session = app.session(&agent, Scope::new("a", "s", "c")?, 8)?;
    let mut doc = complete("r1", "ok");
    doc["usage"] = json!({"input_tokens":120,"input_tokens_details":{"cached_tokens":70},"output_tokens":50,"output_tokens_details":{"reasoning_tokens":25},"total_tokens":170,"private_id":"secret"});
    let (_, r) = response(&listener, doc, session.send("hello")).await;
    let u = r.token_usage()?.unwrap();
    assert_eq!(
        (u.total()?, u.cached_input, u.reasoning_output),
        (170, Some(70), Some(25))
    );
    assert!(!serde_json::to_string(&r.events).unwrap().contains("secret"));
    let mut bad = complete("bad", "ok");
    bad["usage"] = json!({"input_tokens":1,"output_tokens":1,"total_tokens":99});
    let (_, r) = response(&listener, bad, session.send("invalid")).await;
    assert_eq!(r.output, Err(Error::Protocol));
    let (sent, r) = response(&listener, complete("r2", "ok"), session.send("again")).await;
    assert_eq!(sent["previous_response_id"], "r1");
    assert_eq!(r.token_usage()?, None);
    Ok(())
}

#[tokio::test]
async fn chat_usage_only_chunk_is_optional_and_must_follow_a_valid_finish() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = OpenAi::new("m", "fixture")?
        .with_base_url(format!("http://{}/v1", listener.local_addr().unwrap()))?
        .include_stream_usage();
    let usage = json!({"prompt_tokens":11,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":1},"completion_tokens_details":{"reasoning_tokens":2}});
    let text = format!(
        "data: {}\n\n",
        json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]})
    );
    let receipt = format!("data: {}\n\n", json!({"choices":[],"usage":usage}));
    let mut state = ModelState::default();
    let h = [Turn::User("test".into())];
    for (wire, valid) in [
        (format!("{text}{receipt}data: [DONE]\n\n"), true),
        (format!("{receipt}{text}data: [DONE]\n\n"), false),
        (format!("{text}{receipt}{receipt}data: [DONE]\n\n"), false),
        (format!("{text}{receipt}"), false),
    ] {
        let mut sink = Text::default();
        let packet = packet("text/event-stream", &wire);
        let (sent, out) = tokio::join!(
            respond(&listener, "/v1/chat/completions", "fixture", &packet),
            p.stream_in(request(&h), &mut sink, &mut state)
        );
        assert_eq!(sent["stream_options"]["include_usage"], true);
        if valid {
            out?;
            let u = state.take_usage().unwrap();
            assert_eq!(
                (u.total()?, u.cached_input, u.reasoning_output),
                (14, Some(1), Some(2))
            );
            assert_eq!(sink.0, "ok");
        } else {
            assert_eq!(out, Err(Error::Protocol));
            assert_eq!(state.take_usage(), None);
        }
    }
    let reply=packet("application/json",&json!({"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":usage}).to_string());
    let (_, out) = tokio::join!(
        respond(&listener, "/v1/chat/completions", "fixture", &reply),
        p.generate_in(request(&h), &mut state)
    );
    out?;
    assert_eq!(state.take_usage().unwrap().total()?, 14);
    Ok(())
}

#[tokio::test]
async fn edited_transcripts_do_not_reuse_a_remote_branch() -> Result<()> {
    let (listener, p) = setup(Continuation::PreviousResponse).await;
    let app = Runtime::new(p);
    let agent = Agent::builder("reader").instructions("system").build()?;
    let mut a = app.session(&agent, Scope::new("t", "u", "chat")?, 8)?;
    for (idx, name) in ["one", "two", "confidential"].iter().enumerate() {
        let (_, r) = response(&listener, complete(&format!("r{idx}"), name), a.send(name)).await;
        r.output?;
    }
    let mut b = a.fork();
    b.rewind(1)?;
    let (sent, r) = response(&listener, complete("fork", "ok"), b.send("branch")).await;
    r.output?;
    assert!(sent["previous_response_id"].is_null());
    assert!(!sent.to_string().contains("confidential"));
    let (sent, r) = response(&listener, complete("r4", "ok"), a.send("original")).await;
    r.output?;
    assert_eq!(sent["previous_response_id"], "r2");
    a.rewind(1)?;
    let (sent, r) = response(&listener, complete("r5", "ok"), a.send("changed")).await;
    r.output?;
    assert!(sent["previous_response_id"].is_null());
    assert!(!sent.to_string().contains("original"));
    a.compact(1, 128, |older| {
        assert_eq!(older.len(), 6);
        Ok("summary".into())
    })?;
    let (sent, r) = response(&listener, complete("r6", "ok"), a.send("after")).await;
    r.output?;
    assert!(sent["previous_response_id"].is_null());
    assert!(!sent.to_string().contains("confidential"));
    assert_eq!(sent["input"][1]["content"], "summary");
    assert_eq!(sent["instructions"], "system");
    Ok(())
}

#[tokio::test]
async fn skill_activation_reseeds_only_instruction_bound_chains() -> Result<()> {
    for cached in [false, true] {
        let (listener, p) = setup(Continuation::PreviousResponse).await;
        let p = if cached {
            p.ark(Ark::default().explicit_cache())
        } else {
            p
        };
        let rt = Runtime::new(p).skill(toma::Skill::parse(
            "---\nname: guide\ndescription: tickets\n---\nRead the ticket.",
        )?)?;
        let agent = Agent::builder("service")
            .instructions("base")
            .available_skill("guide")
            .build()?;
        let mut session = rt.session(&agent, Scope::new("t", "user", "s")?, 3)?;
        let answer = |id: &str, name: &str, args: Value| json!({"id":id,"status":"completed","output":[{"type":"function_call","name":name,"id":format!("fc_{id}"),"call_id":format!("call_{id}"),"arguments":args.to_string(),"status":"completed"}]});
        let gateway = async {
            let mut sent = vec![];
            for doc in [
                answer("r1", "skill_search", json!({"query":"ticket"})),
                answer("r2", "skill_activate", json!({"skill":"guide"})),
                complete("r3", "done"),
            ] {
                let body = packet("application/json", &doc.to_string());
                sent.push(respond(&listener, "/v1/responses", "fixture", &body).await);
            }
            sent
        };
        let (sent, report) = timeout(Duration::from_secs(6), async {
            tokio::join!(gateway, session.send("ticket"))
        })
        .await
        .unwrap();
        assert_eq!(report.output?, "done");
        assert!(!sent[0].to_string().contains("Read the ticket."));
        assert_eq!(sent[1]["previous_response_id"], "r1");
        let last = &sent[2];
        if cached {
            assert!(last["previous_response_id"].is_null());
            assert_eq!(
                last["input"][0],
                json!({"role":"system","content":"base\n\n[skill guide]\nRead the ticket."})
            );
            assert_eq!(last["input"].as_array().unwrap().len(), 6);
        } else {
            assert_eq!(last["previous_response_id"], "r2");
            assert_eq!(
                last["instructions"],
                "base\n\n[skill guide]\nRead the ticket."
            );
        }
        let (next, r) = response(&listener, complete("r4", "ok"), session.send("next")).await;
        r.output?;
        assert!(next["previous_response_id"].is_null());
        assert!(!next.to_string().contains("Read the ticket."));
    }
    Ok(())
}

#[test]
fn configured_keys_are_masked_even_without_a_label_or_known_prefix() {
    let chat = OpenAi::new("model", "opaque-chat-value").unwrap();
    let responses = Responses::new("model", "opaque-responses-value", 64).unwrap();
    for (provider, raw) in [
        (
            &chat as &dyn ModelProvider,
            "repeat opaque-chat-value twice opaque-chat-value",
        ),
        (
            &responses,
            "repeat opaque-responses-value twice opaque-responses-value",
        ),
    ] {
        assert_eq!(
            toma_model::LogText::redacted([provider], raw, &[]),
            "repeat * twice *"
        );
    }
}
