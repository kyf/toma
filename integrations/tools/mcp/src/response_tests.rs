//! Exercise raw bytes before serde_json can collapse repeated keys.
use super::{Stdio, Transport, streamable};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, duplex, split};
use toma_core::{Error, Result};

async fn http(mime: &str, body: &str) -> Result<Value> {
    let response = http::Response::builder()
        .header("content-type", mime)
        .body(body.to_owned())
        .unwrap();
    streamable::decode(response.into(), 1).await
}

async fn stdio(body: &str) -> Result<Value> {
    let (client, mut peer) = duplex(4096);
    let (output, input) = split(client);
    let pipe = Stdio::new(input, output, Duration::from_secs(2)).unwrap();
    peer.write_all(body.as_bytes()).await.unwrap();
    let result = pipe.exchange(json!({"id":1})).await;
    if result.is_err() {
        assert_eq!(
            pipe.exchange(json!({"id":2})).await,
            Err(Error::Unavailable)
        );
    }
    result
}

async fn check_all(raw: &str, expected: Result<Value>) {
    let event = format!("data: {raw}\n\n");
    let line = format!("{raw}\n");
    let replies = [
        http("application/json", raw).await,
        http("text/event-stream", &event).await,
        stdio(&line).await,
    ];
    assert_eq!(replies, [expected.clone(), expected.clone(), expected]);
}

#[tokio::test]
async fn conflicting_fields_fail_before_correlation_and_schema_validation() {
    for raw in [
        r#"{"jsonrpc":"2.0","id":3,"id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"\u0069d":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"isError":true,"isError":false}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"text":"a","te\u0078t":"b"}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"inputSchema":{"type":"string","type":"null"}}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"code":-2}}"#,
    ] {
        check_all(raw, Err(Error::Protocol)).await;
    }
}

#[tokio::test]
async fn discarded_notifications_also_reject_ambiguous_fields() {
    let notice =
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"token":1,"token":2}}"#;
    let valid = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
    let events = format!("data: {notice}\n\ndata: {valid}\n\n");
    let lines = format!("{notice}\n{valid}\n");
    let a = http("text/event-stream", &events).await;
    let b = stdio(&lines).await;
    assert_eq!([a, b], [Err(Error::Protocol), Err(Error::Protocol)]);
}

#[tokio::test]
async fn sibling_keys_and_all_json_types_round_trip_across_transports() {
    let value = json!({"jsonrpc":"2.0","id":1,"result":{
        "content":[{"text":"工单\n七"},{"text":"下一项"}],
        "structuredContent":{"numbers":[-7, -0.25, u64::MAX],"extra":[null,true,false,[]]}
    }});
    check_all(&value.to_string(), Ok(value)).await;
}
