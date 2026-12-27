//! Verify actual HTTP/1.1 framing on in-memory streams without TLS or TCP.
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use toma::{Agent, Runtime, Scope};
use toma_http1::Http1;
use toma_mcp::{HttpEndpoint, Server, VERSION};
use toma_mock::Echo;

async fn exchange(api: &HttpEndpoint, token: &str, method: &str, mut params: Value) -> String {
    let transport = Http1::new("desk.invalid", 1, Duration::from_secs(3)).unwrap();
    let (mut client, io) = duplex(2048);
    params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":VERSION});
    let name = if method == "tools/call" {
        "Mcp-Name: query\r\n"
    } else {
        ""
    };
    let body = json!({"jsonrpc":"2.0","id":4,"method":method,"params":params}).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: desk.invalid\r\nAuthorization: Bearer {token}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         Mcp-Protocol-Version: {VERSION}\r\nMcp-Method: {method}\r\n{name}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (served, response) = tokio::join!(transport.serve_one(io, |req| api.handle(req)), async {
        client.write_all(request.as_bytes()).await.unwrap();
        let mut text = String::new();
        client.read_to_string(&mut text).await.unwrap();
        text
    });
    served.unwrap();
    response
}

fn response(text: &str) -> Value {
    assert!(text.starts_with("HTTP/1.1 200 "));
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    let reply: Value = serde_json::from_str(body).unwrap();
    assert_eq!(reply["id"], 4);
    reply["result"].clone()
}

#[tokio::test]
async fn mcp_http1_over_duplex_checks_identity_lists_exports_and_invokes_the_agent() {
    let catalog = Server::new(|s, name| s.tenant == "desk" && name == "query")
        .export(
            "query",
            "Ticket",
            Runtime::new(Echo),
            Agent::builder("private").build().unwrap(),
        )
        .unwrap();
    let api = HttpEndpoint::new(
        "desk.invalid",
        Arc::new(catalog),
        1,
        Duration::from_secs(2),
        |token| (token == "reader").then(|| Scope::new("desk", "operator", "session").unwrap()),
    )
    .unwrap();

    let denied = exchange(&api, "invalid", "tools/list", json!({})).await;
    assert!(denied.starts_with("HTTP/1.1 401 "));
    assert!(!denied.contains("query"));
    let list = response(&exchange(&api, "reader", "tools/list", json!({})).await);
    assert_eq!(list["tools"][0]["name"], "query");
    assert!(!list.to_string().contains("private"));
    let args = json!({"name":"query","arguments":{"input":"工单-7"}});
    let result = response(&exchange(&api, "reader", "tools/call", args).await);
    assert_eq!(result["structuredContent"]["output"], "工单-7");
    assert_eq!(result["isError"], false);
}
