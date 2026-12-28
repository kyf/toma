use bytes::Bytes;
use futures_util::stream;
use http::{HeaderMap, Request, Response, Version, header};
use http_body::Frame;
use http_body_util::{BodyExt, Full, StreamBody};
use prost::Message;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use toma::{
    Action, Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId,
};
use toma_grpc::{RUN_PATH, ResponseBody, RunRequest, RunResponse, run};
use toma_mock::Echo;
use toma_server::{HttpTrace, Server, TraceSeed};

// Golden bytes written independently from the schema, including the unary prefix.
const CALL: &[u8] = b"\x00\x00\x00\x00\x0a\x0a\x04desk\x12\x02hi";
const RESULT: &[u8] = b"\x00\x00\x00\x00\x08\x0a\x04\"hi\"\x10\x02";

fn owner() -> Scope {
    Scope::new("demo", "operator", "s").unwrap()
}

fn pool(rt: &Runtime) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 3,
            lifetime: Duration::from_secs(10),
        },
    )
    .unwrap()
    .register(
        AgentTemplate::new(
            Agent::builder("support").build().unwrap(),
            "v1",
            |s, parent| *s == owner() && parent.is_none(),
        )
        .unwrap(),
    )
    .unwrap()
}

fn server<'a>(pool: &'a InstancePool<'a>) -> Server<'a> {
    Server::new(
        pool,
        1,
        |token| match token {
            "fixture" => Some(owner()),
            "other" => Scope::new("other", "operator", "s").ok(),
            _ => None,
        },
        |s, alias, id| {
            *s == owner() && alias == "desk" && id.name == "support" && id.version == "v1"
        },
    )
    .unwrap()
    .export("desk", TemplateId::new("support", "v1").unwrap())
    .unwrap()
}

fn request<B>(body: B) -> Request<B> {
    Request::post(format!("https://local.invalid{RUN_PATH}"))
        .version(Version::HTTP_2)
        .header(header::AUTHORIZATION, "Bearer fixture")
        .header(header::CONTENT_TYPE, "application/grpc")
        .header(header::TE, "trailers")
        .body(body)
        .unwrap()
}

fn full(data: &[u8]) -> Request<Full<Bytes>> {
    request(Full::new(Bytes::copy_from_slice(data)))
}

fn wire(data: &[u8]) -> Vec<u8> {
    let mut output = vec![0];
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(data);
    output
}

async fn check(reply: Response<ResponseBody>, code: u16) -> Bytes {
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "application/grpc");
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!reply.headers().contains_key("traceparent"));
    assert!(!reply.headers().contains_key("grpc-message"));
    if code != 0 {
        assert!(reply.extensions().get::<HttpTrace>().is_none());
    }
    let body = reply.into_body().collect().await.unwrap();
    let trailers = body.trailers().unwrap();
    assert_eq!(trailers.len(), 1);
    assert_eq!(trailers["grpc-status"].to_str().unwrap(), code.to_string());
    let data = body.to_bytes();
    if code != 0 {
        assert!(data.is_empty());
    }
    data
}

#[tokio::test]
async fn grpc_http_and_embedded_match_output_steps_policy_and_quota() {
    let rt = Runtime::new(Echo)
        .policy(|_: &Scope, action: &Action| !matches!(action,Action::Complete(v) if v=="blocked"));
    let pool = pool(&rt);
    let service = server(&pool);
    let instance = pool.spawn(owner(), "support", "v1").unwrap();
    check(run(full(CALL), |req| service.handle(req)).await, 8).await;
    let report = instance.run_once("hi").await;
    let raw = check(run(full(CALL), |req| service.handle(req)).await, 0).await;
    assert_eq!(raw.as_ref(), RESULT);
    let message = RunResponse::decode(&raw[5..]).unwrap();
    let output: Value = serde_json::from_slice(&message.output_json).unwrap();
    assert_eq!(report.output.unwrap(), output);
    assert_eq!(report.steps, message.steps);
    let http = Request::post("/v1/runs")
        .header(header::AUTHORIZATION, "Bearer fixture")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(
            br#"{"agent":"desk","input":"hi"}"#,
        )))
        .unwrap();
    let json = service
        .handle(http)
        .await
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&json).unwrap(),
        json!({"output":output,"steps":message.steps})
    );
    for (alias, input) in [("desk", "blocked"), ("support", "hi")] {
        let call = RunRequest {
            agent: alias.into(),
            input: input.into(),
        };
        check(
            run(full(&wire(&call.encode_to_vec())), |req| {
                service.handle(req)
            })
            .await,
            7,
        )
        .await;
    }
}

#[tokio::test]
async fn grpc_splits_frames_and_exposes_only_local_trace() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let service = server(&pool).with_tracing(|_, _| {
        TraceSeed::new(1, 2, true)
            .ok()
            .map(TraceSeed::accept_trusted_parent)
    });
    let chunks = CALL
        .iter()
        .map(|b| Ok::<_, Infallible>(Frame::data(Bytes::from(vec![*b]))));
    let mut req = request(StreamBody::new(stream::iter(chunks)));
    req.headers_mut().insert(
        "traceparent",
        "00-00000000000000000000000000000003-0000000000000004-00"
            .parse()
            .unwrap(),
    );
    req.headers_mut()
        .insert("baggage", "private".parse().unwrap());
    req.headers_mut()
        .insert("x-tenant", "fake".parse().unwrap());
    let response = run(req, |req| {
        assert!(!req.headers().contains_key("x-tenant"));
        assert!(!req.headers().contains_key("baggage"));
        service.handle(req)
    })
    .await;
    let trace = response.extensions().get::<HttpTrace>().unwrap();
    assert_eq!(trace.trace_id.get(), 3);
    assert_eq!(trace.parent_span_id.unwrap().get(), 4);
    assert!(trace.run_id.is_some());
    assert_eq!(check(response, 0).await.as_ref(), RESULT);
}

#[tokio::test]
async fn grpc_auth_precedes_body_and_ambiguous_identity_never_runs() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let service = server(&pool);
    for token in [None, Some("Bearer wrong"), Some("Bearer fixture")] {
        let input = StreamBody::new(stream::poll_fn(
            |_| -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
                panic!("read body before authentication")
            },
        ));
        let mut req = request(input);
        if token != Some("Bearer fixture") {
            req.headers_mut().remove(header::AUTHORIZATION);
        }
        if let Some(value) = token {
            req.headers_mut()
                .append(header::AUTHORIZATION, value.parse().unwrap());
        }
        check(run(req, |r| service.handle(r)).await, 16).await;
    }
    let mut other = full(CALL);
    other
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer other".parse().unwrap());
    check(run(other, |r| service.handle(r)).await, 7).await;
}

#[tokio::test]
async fn grpc_rejects_malformed_or_extra_messages_without_execution() {
    let events = Arc::new(AtomicUsize::new(0));
    let seen = events.clone();
    let rt = Runtime::new(Echo).observe(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    });
    let pool = pool(&rt);
    let service = server(&pool);
    for (raw, code) in [
        (vec![], 3),
        (CALL[..4].to_vec(), 3),
        (CALL[..CALL.len() - 1].to_vec(), 3),
        (CALL.repeat(2), 3),
        (wire(b"\x0a\x01\xff"), 3),
        (wire(&[&CALL[5..], b"\x18\x01"].concat()), 3),
        (wire(&[&CALL[5..], b"\x12\x02hi"].concat()), 3),
        (vec![1, 0, 0, 0, 0], 12),
        (vec![2, 0, 0, 0, 0], 3),
        (vec![0, 0, 1, 0, 1], 8),
        (vec![0; 65542], 8),
    ] {
        check(run(full(&raw), |r| service.handle(r)).await, code).await;
    }
    let frames = vec![
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(CALL))),
        Ok(Frame::trailers(HeaderMap::new())),
    ];
    check(
        run(request(StreamBody::new(stream::iter(frames))), |r| {
            service.handle(r)
        })
        .await,
        3,
    )
    .await;
    assert_eq!(events.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn grpc_invalid_envelopes_and_unsupported_routes_never_dispatch() {
    fn unexpected(_: Request<toma_grpc::RequestBody>) -> std::future::Ready<Response<Full<Bytes>>> {
        panic!("unexpected dispatch")
    }
    for (key, value, code) in [
        ("grpc-timeout", "0S", 4),
        ("grpc-timeout", "123456789S", 3),
        ("grpc-timeout", "2x", 3),
        ("grpc-encoding", "gzip", 12),
        ("te", "trailers", 3),
        ("content-length", "99999", 8),
        ("transfer-encoding", "chunked", 3),
        ("content-encoding", "gzip", 3),
    ] {
        let mut req = full(CALL);
        req.headers_mut().append(key, value.parse().unwrap());
        check(run(req, unexpected).await, code).await;
    }
    let mut req = full(CALL);
    *req.uri_mut() = "/v1/writes/resume".parse().unwrap();
    check(run(req, unexpected).await, 12).await;
    let mut req = full(CALL);
    *req.version_mut() = Version::HTTP_11;
    assert_eq!(run(req, unexpected).await.status(), 415);
    let mut req = full(CALL);
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    assert_eq!(run(req, unexpected).await.status(), 415);
}

#[tokio::test(start_paused = true)]
async fn grpc_deadline_cancels_body_and_releases_shared_server_slot() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let service = server(&pool);
    let mut req = request(StreamBody::new(stream::pending::<
        Result<Frame<Bytes>, Infallible>,
    >()));
    req.headers_mut()
        .insert("grpc-timeout", "1m".parse().unwrap());
    let (slow, busy) = tokio::join!(biased;
        run(req,|r|service.handle(r)),
        run(full(CALL),|r|service.handle(r))
    );
    check(busy, 8).await;
    check(slow, 4).await;
    check(run(full(CALL), |r| service.handle(r)).await, 0).await;
}

#[tokio::test]
async fn grpc_rechecks_revoked_credentials_after_body_read() {
    let revoked = Arc::new(AtomicBool::new(false));
    let state = revoked.clone();
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let service = Server::new(
        &pool,
        1,
        move |_| (!state.load(Ordering::SeqCst)).then(owner),
        |_, _, _| true,
    )
    .unwrap()
    .export("desk", TemplateId::new("support", "v1").unwrap())
    .unwrap();
    let body = StreamBody::new(stream::once(async move {
        revoked.store(true, Ordering::SeqCst);
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(CALL)))
    }));
    check(run(request(body), |r| service.handle(r)).await, 7).await;
}

#[tokio::test]
async fn grpc_round_trip_over_http2_with_real_data_and_trailers() {
    use hyper::{
        client::conn::http2 as client, server::conn::http2 as server_conn, service::service_fn,
    };
    use hyper_util::rt::{TokioExecutor, TokioIo};
    let (left, right) = tokio::io::duplex(4096);
    let service = service_fn(|incoming| async move {
        let rt = Runtime::new(Echo);
        let pool = pool(&rt);
        let mounted = server(&pool);
        Ok::<_, Infallible>(run(incoming, |r| mounted.handle(r)).await)
    });
    let serve = async move {
        server_conn::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(right), service)
            .await
            .unwrap();
    };
    let exchange = async move {
        let (mut sender, conn) = client::handshake(TokioExecutor::new(), TokioIo::new(left))
            .await
            .unwrap();
        let calls = async move {
            for (wire, status) in [(CALL, "0"), (&CALL[..4], "3")] {
                let response = sender.send_request(full(wire)).await.unwrap();
                assert_eq!(response.version(), Version::HTTP_2);
                assert_eq!(response.status(), 200);
                let body = response.into_body().collect().await.unwrap();
                assert_eq!(body.trailers().unwrap()["grpc-status"], status);
                if status == "0" {
                    assert_eq!(body.to_bytes().as_ref(), RESULT);
                } else {
                    assert!(body.to_bytes().is_empty());
                }
            }
        };
        tokio::select! {biased; _=calls=>{},result=conn=>panic!("client connection ended early: {result:?}")}
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {biased; _=exchange=>{},_=serve=>panic!("server stopped early")}
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn grpc_and_http_contend_for_the_same_slot_in_both_directions() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let service = server(&pool);
    let http = || {
        Request::post("/v1/runs")
            .header(header::AUTHORIZATION, "Bearer fixture")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(
                br#"{"agent":"desk","input":"hi"}"#,
            )))
            .unwrap()
    };
    let pending = || StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>());

    let mut slow = request(pending());
    slow.headers_mut()
        .insert("grpc-timeout", "2m".parse().unwrap());
    let (rpc, busy) = tokio::join!(biased;
        run(slow,|r| service.handle(r)),
        service.handle(http())
    );
    assert_eq!(busy.status(), 429);
    check(rpc, 4).await;
    assert_eq!(service.handle(http()).await.status(), 200);

    let (expired, rpc) = tokio::join!(biased;
        service.handle(http().map(|_| pending())),
        run(full(CALL),|r| service.handle(r))
    );
    assert_eq!(expired.status(), 408);
    check(rpc, 8).await;
    assert_eq!(
        check(run(full(CALL), |r| service.handle(r)).await, 0)
            .await
            .as_ref(),
        RESULT
    );
}

#[tokio::test]
async fn grpc_length_and_json_expansion_limits_are_enforced_before_execution() {
    let events = Arc::new(AtomicUsize::new(0));
    let seen = events.clone();
    let rt = Runtime::new(Echo).observe(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    });
    let pool = pool(&rt);
    let service = server(&pool);
    for lengths in [vec!["1"], vec!["16"], vec!["15", "15"], vec!["+15"]] {
        let mut req = full(CALL);
        for value in lengths {
            req.headers_mut()
                .append(header::CONTENT_LENGTH, value.parse().unwrap());
        }
        check(run(req, |r| service.handle(r)).await, 3).await;
    }
    // One NUL byte requires six bytes in the normalized JSON representation.
    let expanded = RunRequest {
        agent: "desk".to_string(),
        input: "\0".repeat(11_000),
    };
    check(
        run(full(&wire(&expanded.encode_to_vec())), |r| {
            service.handle(r)
        })
        .await,
        8,
    )
    .await;
    assert_eq!(events.load(Ordering::Relaxed), 0);
    let mut valid = full(CALL);
    valid
        .headers_mut()
        .insert(header::CONTENT_LENGTH, CALL.len().into());
    check(run(valid, |r| service.handle(r)).await, 0).await;
}

#[path = "unary/mailbox.rs"]
mod mailbox_rpc;
