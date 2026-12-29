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
