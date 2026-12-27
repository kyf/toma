use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;
use std::{cell::Cell, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use toma_http1::{Http1, Incoming, TransportError};

const VALID: &str = "POST /v1/runs HTTP/1.1\r\nHost: app.invalid\r\nContent-Length: 0\r\n\r\n";

fn transport() -> Http1 {
    Http1::new("app.invalid", 1, Duration::from_secs(2)).unwrap()
}

async fn echo(_: Request<Incoming>) -> Response<Full<Bytes>> {
    Response::new(Full::new(Bytes::from_static(b"ok")))
}

async fn exchange(endpoint: &Http1, wire: &str) -> (usize, String) {
    let (mut client, stream) = duplex(64 * 1024);
    client.write_all(wire.as_bytes()).await.unwrap();
    let calls = Cell::new(0);
    let _outcome = endpoint
        .serve_one(stream, |req| {
            calls.set(calls.get() + 1);
            echo(req)
        })
        .await;
    let mut raw = String::new();
    client.read_to_string(&mut raw).await.unwrap();
    (calls.get(), raw)
}

#[test]
fn validate_endpoint_before_accepting_connections() {
    for (host, limit, seconds) in [
        ("", 1, 1),
        ("user@host.invalid", 1, 1),
        ("app.invalid:", 1, 1),
        ("app.invalid:bad", 1, 1),
        ("app.invalid:65536", 1, 1),
        ("app.invalid:0", 1, 1),
        ("a,b", 1, 1),
        ("app.invalid", 0, 1),
        ("app.invalid", 4097, 1),
        ("app.invalid", 1, 0),
        ("app.invalid", 1, 301),
    ] {
        assert!(matches!(
            Http1::new(host, limit, Duration::from_secs(seconds)),
            Err(TransportError::Configuration)
        ));
    }
}

#[tokio::test]
async fn one_request_per_connection_even_when_pipelined() {
    let (calls, raw) = exchange(&transport(), &VALID.repeat(2)).await;
    assert_eq!(calls, 1);
    assert!(raw.starts_with("HTTP/1.1 200 "));
    assert!(raw.ends_with("\r\n\r\nok"));
    assert_eq!(raw.matches("HTTP/1.1").count(), 1);
}

#[tokio::test]
async fn reject_ambiguous_or_unsupported_envelopes_before_dispatch() {
    let endpoint = transport();
    let length = "Content-Length: 0";
    for request in [
        VALID.replace("app.invalid", "other.invalid"),
        VALID.replace("app.invalid", "app.invalid:444"),
        VALID.replace("Host: app.invalid\r\n", ""),
        VALID.replace("app.invalid", "app.invalid\r\nHost: app.invalid"),
        VALID.replace("/v1/runs", "http://app.invalid/v1/runs"),
        VALID.replace("HTTP/1.1", "HTTP/1.0"),
        VALID.replace(length, "Transfer-Encoding: chunked"),
        VALID.replace(length, "Transfer-Encoding: chunked\r\nContent-Length: 0"),
        VALID.replace(length, "Content-Length: 0\r\nTransfer-Encoding: chunked"),
        VALID.replace(length, "Content-Length: 0\r\nContent-Length: 5"),
        VALID.replace(length, "Content-Length: 0\r\nUpgrade: websocket"),
        VALID.replace(length, "Content-Length: 0\r\nExpect: 100-continue"),
        VALID.replace(length, "Trailer: X-Id"),
        VALID.replace(length, &format!("{length}\r\nX-Id: {}", "a".repeat(18_000))),
        VALID.replace(length, &format!("{length}{}", "\r\nX-Id: 1".repeat(70))),
    ] {
        let (calls, raw) = exchange(&endpoint, &request).await;
        assert_eq!(calls, 0);
        assert!(!raw.contains("200 OK"));
        assert!(!raw.contains("app.invalid"));
    }
    assert_eq!(exchange(&endpoint, VALID).await.0, 1);
}

#[tokio::test(start_paused = true)]
async fn deadline_and_dropped_connection_return_admission_permit() {
    let endpoint = transport();
    let (mut client, stream) = duplex(128);
    client.write_all(b"POST /").await.unwrap();
    let (idle, competing) = tokio::join!(
        biased;
        endpoint.serve_one(stream, echo),
        endpoint.serve_one(duplex(128).0, echo)
    );
    assert_eq!(idle, Err(TransportError::Timeout));
    assert_eq!(competing, Err(TransportError::Busy));
    let (_client, stream) = duplex(128);
    {
        let job = endpoint.serve_one(stream, echo);
        tokio::pin!(job);
        tokio::select! {
            biased;
            _ = &mut job => panic!("pending header completed"),
            _ = std::future::ready(()) => {}
        }
    }
    assert_eq!(exchange(&endpoint, VALID).await.0, 1);
}

#[tokio::test(start_paused = true)]
async fn deadline_also_bounds_a_stalled_response_writer() {
    let endpoint = transport();
    let (mut client, stream) = duplex(128);
    client.write_all(VALID.as_bytes()).await.unwrap();
    let result = endpoint
        .serve_one(stream, |_| async {
            Response::new(Full::new(Bytes::from(vec![1; 2048])))
        })
        .await;
    assert_eq!(result, Err(TransportError::Timeout));
    assert_eq!(exchange(&endpoint, VALID).await.0, 1);
}
