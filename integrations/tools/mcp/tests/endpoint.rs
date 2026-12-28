use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode, header};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use toma::{
    ActionKind, Agent, DynTool, Error, EventKind, ModelProvider, ModelRequest, Reply, Result,
    RunStatus, Runtime, Scope, async_trait,
};
use toma_mcp::{Http, HttpEndpoint, Server, VERSION};
use toma_mock::Echo;

const HOST: &str = "desk.invalid";
const LIMIT: usize = 1_048_576;

fn actor() -> Scope {
    Scope::new("tenant", "operator", "desk").unwrap()
}

fn other() -> Scope {
    Scope::new("other", "operator", "desk").unwrap()
}

fn catalog(runtime: Runtime) -> Arc<Server> {
    let agent = || Agent::builder("internal").build().unwrap();
    Arc::new(
        Server::new(|s, name| *s == actor() && name == "query")
            .export("query", "Query a ticket", runtime, agent())
            .unwrap()
            .export("hidden", "confidential", Runtime::new(Echo), agent())
            .unwrap(),
    )
}

fn mount(
    runtime: Runtime,
    auth: impl Fn(&str) -> Option<Scope> + Send + Sync + 'static,
) -> Arc<HttpEndpoint> {
    Arc::new(HttpEndpoint::new(HOST, catalog(runtime), 1, Duration::from_secs(2), auth).unwrap())
}

fn endpoint() -> Arc<HttpEndpoint> {
    mount(Runtime::new(Echo), |t| match t {
        "reader" => Some(actor()),
        "guest" => Some(other()),
        _ => None,
    })
}

fn call() -> String {
    json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{
        "_meta":{"io.modelcontextprotocol/protocolVersion":VERSION},
        "name":"query","arguments":{"input":"ticket-7"}
    }})
    .to_string()
}

fn post<B>(body: B) -> Request<B> {
    Request::post("/mcp")
        .header("host", HOST)
        .header("authorization", "Bearer reader")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "query")
        .header("mcp-protocol-version", VERSION)
        .body(body)
        .unwrap()
}

fn request() -> Request<Full<Bytes>> {
    post(Full::new(Bytes::from(call())))
}

async fn reject<B: http_body::Body<Data = Bytes>>(
    api: &HttpEndpoint,
    req: Request<B>,
    status: u16,
) {
    let res = api.handle(req).await;
    assert_eq!(res.status(), status);
    assert_eq!(res.headers()["cache-control"], "no-store");
    assert!(
        res.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
}

#[tokio::test]
async fn existing_client_discovers_and_invokes_only_its_scoped_export() -> Result<()> {
    let api = endpoint();
    let reader = api.client("desk", "reader")?;
    let mut tools = reader.discover().await?;
    assert_eq!(tools.len(), 1);
    let tool = tools.pop().unwrap();
    assert_eq!(tool.spec()?.name, "desk__query");
    let args = json!({"input":"工单 7"});
    let result = tool.call(&actor(), args.clone()).await?;
    assert_eq!(result["structuredContent"]["output"], "工单 7");
    assert_eq!(result["content"][0]["text"], "工单 7");
    assert_eq!(tool.call(&other(), args).await, Err(Error::Denied));
    assert!(api.client("desk", "guest")?.discover().await?.is_empty());
    assert!(matches!(api.client("desk", "bad"), Err(Error::Denied)));
    Ok(())
}

#[tokio::test]
async fn reassigned_credential_cannot_reuse_an_existing_catalog() -> Result<()> {
    let switched = Arc::new(AtomicBool::new(false));
    let flag = switched.clone();
    let api = mount(Runtime::new(Echo), move |_| {
        Some(if flag.load(SeqCst) { other() } else { actor() })
    });
    let reader = api.client("desk", "reader")?;
    let tool = reader.discover().await?.pop().unwrap();
    switched.store(true, SeqCst);
    // Before a new scan the server rejects the reassigned token. After a
    // failed scan the handle itself is revoked, even if the token comes back.
    assert_eq!(
        tool.call(&actor(), json!({"input":"t"})).await,
        Err(Error::Protocol)
    );
    assert!(matches!(reader.discover().await, Err(Error::Protocol)));
    switched.store(false, SeqCst);
    assert_eq!(
        tool.call(&actor(), json!({"input":"t"})).await,
        Err(Error::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn rejects_invalid_configuration_and_ambiguous_bearers() -> Result<()> {
    for host in [
        "",
        "host/path",
        "host,other",
        "host:0",
        "host:65536",
        "user@host",
        "host?query",
        "host#f",
        "https://host",
    ] {
        assert!(
            HttpEndpoint::new(
                host,
                catalog(Runtime::new(Echo)),
                1,
                Duration::from_secs(2),
                |_| None
            )
            .is_err()
        );
    }
    for (slots, secs) in [(0, 1), (1025, 1), (1, 0), (1, 301)] {
        assert!(
            HttpEndpoint::new(
                HOST,
                catalog(Runtime::new(Echo)),
                slots,
                Duration::from_secs(secs),
                |_| None
            )
            .is_err()
        );
    }
    for token in ["", "=", "a=b", "a b", "a,b", "a\r\nb", &"x".repeat(4097)] {
        assert!(
            Http::new("https://desk.invalid/mcp")?
                .authenticated("desk", actor(), token)
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn failures_before_body_poll_never_consume_input() {
    let api = endpoint();
    let unread = || {
        Full::new(Bytes::from_static(b"secret"))
            .map_frame(|_| -> http_body::Frame<Bytes> { panic!("body must not be polled") })
    };
    for (h, value, status) in [
        ("authorization", "Bearer missing", 401),
        ("authorization", "Bearer reader,guest", 401),
        ("host", "other.invalid", 403),
        ("origin", "null", 403),
        ("content-type", "text/plain", 415),
        ("content-encoding", "gzip", 415),
        ("accept", "application/json", 406),
        ("mcp-protocol-version", "legacy", 400),
        ("mcp-method", "initialize", 400),
        ("content-length", "+1", 400),
        ("content-length", "1048577", 413),
        ("transfer-encoding", "chunked", 400),
    ] {
        let mut req = post(unread());
        req.headers_mut().insert(h, HeaderValue::from_static(value));
        reject(&api, req, status).await;
    }
    for (h, status) in [
        ("authorization", 401),
        ("host", 403),
        ("content-type", 415),
        ("accept", 406),
        ("mcp-method", 400),
        ("mcp-protocol-version", 400),
    ] {
        let mut req = post(unread());
        let duplicate = req.headers()[h].clone();
        req.headers_mut().append(h, duplicate);
        reject(&api, req, status).await;
    }
    for (uri, code) in [
        ("/mcp?token=reader", 404),
        ("/other", 404),
        ("https://other.invalid/mcp", 403),
        ("http://desk.invalid/mcp", 403),
    ] {
        let mut req = post(unread());
        *req.uri_mut() = uri.parse().unwrap();
        reject(&api, req, code).await;
    }
    let mut req = post(unread());
    *req.method_mut() = http::Method::GET;
    reject(&api, req, 405).await;
}

#[tokio::test]
async fn mismatched_headers_or_duplicate_fields_cannot_start_a_run() {
    let api = mount(
        Runtime::new(Echo).observe(|_| panic!("unexpected execution")),
        |_| Some(actor()),
    );
    for body in [
        call().replace(VERSION, "old"),
        call().replace("tools/call", "tools/list"),
        call().replace("query", "hidden"),
        call().replace("\"id\":9", "\"id\":8,\"id\":9"),
        call().replace("\"input\":", "\"in\\u0070ut\":\"different\",\"input\":"),
        call().replace("\"name\":", "\"name\":\"hidden\",\"name\":"),
        format!("[{}]", call()),
        format!("{}{}", call(), call()),
        "{}".to_owned(),
    ] {
        reject(&api, post(Full::new(Bytes::from(body))), 400).await;
    }
    let mut duplicate = request();
    duplicate
        .headers_mut()
        .append("mcp-name", "query".parse().unwrap());
    reject(&api, duplicate, 400).await;
    let mut list = post(Full::new(Bytes::from(
        call().replace("tools/call", "tools/list"),
    )));
    list.headers_mut()
        .insert("mcp-method", "tools/list".parse().unwrap());
    reject(&api, list, 400).await;
}

#[tokio::test]
async fn identity_in_json_cannot_replace_the_host_grant() {
    let api = endpoint();
    let mut payload: Value = serde_json::from_str(&call()).unwrap();
    payload["params"]["_meta"]["tenant"] = json!("tenant");
    let mut req = post(Full::new(Bytes::from(payload.to_string())));
    req.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer guest".parse().unwrap());
    let res = api.handle(req).await;
    assert_eq!(res.status(), 200);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["code"], -32602);
    assert!(!value.to_string().contains("ticket-7"));
}

#[tokio::test]
async fn enforces_actual_and_declared_message_bounds_across_frames() {
    let api = endpoint();
    let mut raw = call().into_bytes();
    raw.resize(LIMIT, b' ');
    let frames = |bytes: Vec<u8>| {
        let bytes = Bytes::from(bytes);
        http_body_util::StreamBody::new(futures_util::stream::iter(
            [bytes.slice(..9), bytes.slice(9..)]
                .map(|data| Ok::<_, std::convert::Infallible>(http_body::Frame::data(data))),
        ))
    };
    let mut exact = post(frames(raw.clone()));
    exact
        .headers_mut()
        .insert(header::CONTENT_LENGTH, LIMIT.into());
    let res = api.handle(exact).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "application/json");
    raw.push(b' ');
    reject(&api, post(frames(raw)), 413).await;
    let mut short = request();
    short.headers_mut().insert(header::CONTENT_LENGTH, 1.into());
    reject(&api, short, 400).await;
    let mut trailer = request();
    trailer
        .headers_mut()
        .insert(header::TRAILER, "digest".parse().unwrap());
    reject(&api, trailer, 400).await;
}

#[tokio::test(start_paused = true)]
async fn body_deadline_errors_trailers_and_empty_frame_flood_release_the_slot() {
    use futures_util::stream;
    use http_body::Frame;
    use http_body_util::StreamBody;
    let api = endpoint();
    let stalled = stream::pending::<std::result::Result<Frame<Bytes>, ()>>();
    reject(&api, post(StreamBody::new(stalled)), 408).await;
    let broken = stream::iter([Err::<Frame<Bytes>, _>(())]);
    reject(&api, post(StreamBody::new(broken)), 400).await;
    let trailers = stream::iter([Ok::<_, ()>(
        Frame::<Bytes>::trailers(http::HeaderMap::new()),
    )]);
    reject(&api, post(StreamBody::new(trailers)), 400).await;
    let empty = stream::iter((0..4097).map(|_| Ok::<_, ()>(Frame::data(Bytes::new()))));
    reject(&api, post(StreamBody::new(empty)), 413).await;
    assert_eq!(api.handle(request()).await.status(), 200);
}

struct Counter(Arc<AtomicUsize>);

#[async_trait]
impl ModelProvider for Counter {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, SeqCst);
        Ok(Reply::Final(json!("internal")))
    }
}

#[tokio::test]
async fn revocation_before_dispatch_and_after_completion_suppresses_delivery() {
    for late in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let allowed = Arc::new(AtomicBool::new(true));
        let live = allowed.clone();
        let runtime = Runtime::new(Counter(calls.clone())).observe(move |event| {
            if matches!(
                (late, &event.kind),
                (false, EventKind::Proposed(ActionKind::Model))
                    | (true, EventKind::Ended(RunStatus::Completed))
            ) {
                live.store(false, SeqCst);
            }
        });
        let api = mount(runtime, move |_| allowed.load(SeqCst).then(actor));
        reject(&api, request(), 401).await;
        assert_eq!(calls.load(SeqCst), usize::from(late));
    }
}

#[tokio::test]
async fn credential_is_rechecked_after_body_read() {
    let allowed = Arc::new(AtomicBool::new(true));
    let live = allowed.clone();
    let api = mount(
        Runtime::new(Echo).observe(|_| panic!("unexpected execution")),
        move |_| live.load(SeqCst).then(actor),
    );
    let req = request().map(|body| {
        body.map_frame(move |frame| {
            allowed.store(false, SeqCst);
            frame
        })
    });
    reject(&api, req, 401).await;
}

struct Stalled(Arc<AtomicBool>);

impl Drop for Stalled {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

#[async_trait]
impl ModelProvider for Stalled {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        let _guard = Self(self.0.clone());
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_and_deadline_drop_work_and_release_capacity() -> Result<()> {
    let dropped = Arc::new(AtomicBool::new(false));
    let api = mount(Runtime::new(Stalled(dropped.clone())), |_| Some(actor()));
    let client = api.client("desk", "reader")?;
    let tool = client.discover().await?.pop().unwrap();
    let s = actor();
    let mut pending = Box::pin(tool.call(&s, json!({"input":"hello"})));
    tokio::select! {
        biased;
        _ = &mut pending => panic!("expected a suspended provider"),
        _ = tokio::task::yield_now() => {}
    }
    reject(&api, request(), 429).await;
    assert!(!dropped.load(SeqCst));
    drop(pending);
    assert!(dropped.swap(false, SeqCst));
    assert_eq!(client.discover().await?.len(), 1);
    reject(&api, request(), 408).await;
    assert!(dropped.load(SeqCst));
    assert_eq!(client.discover().await?.len(), 1);
    Ok(())
}
