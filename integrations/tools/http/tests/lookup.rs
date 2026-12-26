use reqwest::{Request, Response, ResponseBuilderExt, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use toma::{
    Action, Agent, DynTool, Error, ModelCapabilities, ModelProvider, ModelRequest, Reply, Result,
    Runtime, Scope, ToolCall, Turn, async_trait,
};
use toma_http::{HttpLookup, Transport};
use toma_mock::Scripted;

const ENDPOINT: &str = "https://orders.invalid/read";
const URL: &str = "https://orders.invalid/read?id=A7";
const RECORD: &str = r#"{"account":"sales","id":"A7","status":"ready"}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    id: String,
    account: String,
    status: String,
}

fn scope() -> Scope {
    Scope::new("org", "sales", "case").unwrap()
}
fn args() -> Value {
    json!({"id":"A7"})
}
fn authorize(s: &Scope, id: &str) -> bool {
    s == &scope() && id == "A7"
}
fn project(s: &Scope, id: &str, order: Order) -> Option<Value> {
    (order.account == s.subject && order.id == id).then(|| json!({"state":order.status}))
}
fn reply(body: impl Into<String>) -> Response {
    http::Response::builder()
        .url(URL.parse().unwrap())
        .header("content-type", "application/json; charset=utf-8")
        .body(body.into())
        .unwrap()
        .into()
}

struct Wire<F>(F);
#[async_trait]
impl<F> Transport for Wire<F>
where
    F: Fn(Request) -> Result<Response> + Send + Sync,
{
    async fn get(&self, s: &Scope, request: Request) -> Result<Response> {
        assert_eq!(s, &scope());
        (self.0)(request)
    }
}

fn lookup(send: impl Fn(Request) -> Result<Response> + Send + Sync + 'static) -> HttpLookup<Order> {
    HttpLookup::with_transport(
        "order",
        "Read status",
        ENDPOINT,
        authorize,
        project,
        Wire(send),
    )
    .unwrap()
}

fn model_call() -> Reply {
    Reply::Call(ToolCall {
        id: "call-1".into(),
        name: "order".into(),
        arguments: args(),
    })
}

struct Inspect;
#[async_trait]
impl ModelProvider for Inspect {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        assert_eq!(request.tools.len(), 1);
        let spec = &request.tools[0];
        assert_eq!(spec.input_schema["additionalProperties"], false);
        assert_eq!(spec.input_schema["required"], json!(["id"]));
        assert!(
            !serde_json::to_string(spec)
                .unwrap()
                .contains("orders.invalid")
        );
        match request.history {
            [Turn::User(_)] => Ok(model_call()),
            [
                Turn::User(_),
                Turn::Assistant(Reply::Call(c)),
                Turn::ToolResult { call_id, output },
            ] if c.id == *call_id && *output == json!({"state":"ready"}) => {
                Ok(Reply::Final(output.clone()))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::test]
async fn runtime_round_trip_sends_one_fixed_get_and_releases_only_approved_fields() {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let tool = lookup(move |req| {
        count.fetch_add(1, SeqCst);
        assert_eq!(req.url().as_str(), URL);
        assert_eq!(req.method(), "GET");
        assert!(req.body().is_none());
        assert_eq!(req.headers().len(), 1);
        assert_eq!(req.headers()["accept"], "application/json");
        Ok(reply(RECORD))
    });
    let rt = Runtime::new(Inspect).tool(tool).unwrap();
    let agent = Agent::from_toml("[agent]\nname='orders'\ntools=['order']").unwrap();
    let report = rt.run(&agent, &scope(), "read").await;
    assert_eq!(report.output, Ok(json!({"state":"ready"})));
    assert_eq!(sent.load(SeqCst), 1);
    let journal = serde_json::to_string(&report.events).unwrap();
    for private in ["A7", "orders.invalid", "sales", "ready"] {
        assert!(!journal.contains(private));
    }
}

#[test]
fn direct_client_rejects_ambiguous_or_untrusted_configuration_without_sending() {
    let build = |url| HttpLookup::new("order", "Read status", url, authorize, project);
    assert!(build(ENDPOINT).is_ok());
    for endpoint in [
        "http://orders.invalid",
        "https:///x",
        "https://user:pw@orders.invalid",
        "https://@orders.invalid",
        "https://orders.invalid/x?access=private",
        "https://orders.invalid/#",
        "https://orders.invalid/\n",
        r"https://orders.invalid\alternate",
    ] {
        assert!(matches!(build(endpoint), Err(Error::Denied)));
    }
    for (url, body) in [(0, 16), (16, 0), (4097, 100), (100, 1024 * 1024 + 1)] {
        assert!(build(ENDPOINT).unwrap().limits(url, body).is_err());
    }
}

#[tokio::test]
async fn only_a_single_record_id_is_accepted_and_all_scope_dimensions_are_required() {
    let tool = lookup(|_| panic!("must not send"));
    for input in [
        Value::Null,
        json!(["A7"]),
        json!({}),
        json!({"id":7}),
        json!({"id":""}),
        json!({"id":"A7&admin=1"}),
        json!({"id":"A7\r\n"}),
        json!({"id":"x".repeat(129)}),
        json!({"id":"A7","url":"https://other.invalid"}),
        json!({"id":"A7","method":"POST"}),
        json!({"id":"A7","Authorization":"secret"}),
    ] {
        assert_eq!(tool.call(&scope(), input).await, Err(Error::InvalidInput));
    }
    for s in [
        Scope::new("other", "sales", "case"),
        Scope::new("org", "guest", "case"),
        Scope::new("org", "sales", "other"),
    ] {
        assert_eq!(tool.call(&s.unwrap(), args()).await, Err(Error::Denied));
    }
    assert_eq!(
        tool.call(&scope(), json!({"id":"A8"})).await,
        Err(Error::Denied)
    );
}

#[tokio::test]
async fn checked_url_raw_body_and_projection_have_independent_boundaries() {
    let tool = lookup(|_| Ok(reply(RECORD)))
        .limits(URL.len(), RECORD.len())
        .unwrap();
    assert_eq!(
        tool.call(&scope(), args()).await,
        Ok(json!({"state":"ready"}))
    );
    let short = lookup(|_| panic!("must not send"))
        .limits(URL.len() - 1, RECORD.len())
        .unwrap();
    assert_eq!(short.call(&scope(), args()).await, Err(Error::InvalidInput));
    let small = lookup(|_| Ok(reply(RECORD)))
        .limits(URL.len(), RECORD.len() - 1)
        .unwrap();
    assert_eq!(small.call(&scope(), args()).await, Err(Error::Protocol));
    let expanded = HttpLookup::with_transport(
        "order",
        "Read",
        ENDPOINT,
        authorize,
        |_, _, _: Order| Some(json!("x".repeat(100))),
        Wire(|_: Request| Ok(reply(RECORD))),
    )
    .unwrap()
    .limits(URL.len(), RECORD.len())
    .unwrap();
    assert_eq!(
        expanded.call(&scope(), args()).await,
        Err(Error::InvalidOutput)
    );
}

#[tokio::test]
async fn rejects_redirects_changed_targets_and_invalid_framing_or_media() {
    for (status, target, header, value) in [
        (302, URL, "location", "https://elsewhere.invalid"),
        (401, URL, "x-error", "sensitive"),
        (200, ENDPOINT, "x-header", "ok"),
        (200, URL, "content-type", "application/json"),
        (200, URL, "content-encoding", "gzip"),
        (200, URL, "content-length", "12"),
        (200, URL, "content-length", "-5"),
        (200, URL, "content-length", "1048577"),
    ] {
        let tool = lookup(move |_| {
            Ok(http::Response::builder()
                .status(status)
                .url(target.parse::<Url>().unwrap())
                .header("content-type", "application/json")
                .header(header, value)
                .body(RECORD)
                .unwrap()
                .into())
        });
        assert_eq!(tool.call(&scope(), args()).await, Err(Error::Protocol));
    }
    for mime in [
        "text/html",
        "application/json; charset=utf-16",
        "application/jsonp",
    ] {
        let tool = lookup(move |_| {
            Ok(http::Response::builder()
                .url(URL.parse().unwrap())
                .header("content-type", mime)
                .body(RECORD)
                .unwrap()
                .into())
        });
        assert_eq!(tool.call(&scope(), args()).await, Err(Error::Protocol));
    }
}

#[tokio::test]
async fn response_requires_a_typed_object_and_an_exact_account_and_id_match() {
    for (body, expected) in [
        (r#"["A7","sales","ready"]"#, Error::Protocol),
        (
            r#"{"id":"A7","account":"sales","status":"ok","other":1}"#,
            Error::InvalidOutput,
        ),
        (
            r#"{"id":"A7","id":"A8","account":"sales","status":"ok"}"#,
            Error::InvalidOutput,
        ),
        ("{", Error::InvalidOutput),
        ("{}", Error::InvalidOutput),
        (
            r#"{"id":"A8","account":"sales","status":"ok"}"#,
            Error::Denied,
        ),
        (
            r#"{"id":"A7","account":"guest","status":"ok"}"#,
            Error::Denied,
        ),
    ] {
        assert_eq!(
            lookup(move |_| Ok(reply(body)))
                .call(&scope(), args())
                .await,
            Err(expected)
        );
    }
}

#[tokio::test]
async fn permission_loss_during_transfer_or_projection_blocks_delivery() {
    for during_response in [true, false] {
        let flag = Arc::new(AtomicBool::new(true));
        let permit = flag.clone();
        let revoke = flag.clone();
        let tool = HttpLookup::with_transport(
            "order",
            "Read",
            ENDPOINT,
            move |_, _| permit.load(SeqCst),
            move |s, id, order: Order| {
                assert!(!during_response, "must not project after revocation");
                revoke.store(false, SeqCst);
                project(s, id, order)
            },
            Wire(move |_: Request| {
                if during_response {
                    flag.store(false, SeqCst);
                }
                Ok(reply(RECORD))
            }),
        )
        .unwrap();
        assert_eq!(tool.call(&scope(), args()).await, Err(Error::Denied));
    }
}

#[tokio::test]
async fn runtime_policy_isolation_and_write_only_binding_never_dispatch_the_read() {
    let rt = Runtime::new(Scripted(vec![model_call()]))
        .tool(lookup(|_| panic!("must not send")))
        .unwrap()
        .policy(|_: &Scope, a: &Action| !matches!(a, Action::CallTool(_)));
    let a = Agent::builder("a").tool("order").build().unwrap();
    assert_eq!(
        rt.run(&a, &scope(), "read").await.output,
        Err(Error::Denied)
    );
    let rt = Runtime::new(Scripted(vec![model_call()]))
        .tool(lookup(|_| panic!("must not send")))
        .unwrap();
    for b in [
        Agent::builder("none"),
        Agent::builder("write").write_tool("order"),
        Agent::builder("isolated").isolated_tool("order"),
    ] {
        assert_eq!(
            rt.run(&b.build().unwrap(), &scope(), "read").await.output,
            Err(Error::Denied)
        );
    }
}

#[tokio::test]
async fn transport_errors_are_sanitized_and_not_retried() {
    let count = Arc::new(AtomicUsize::new(0));
    let sent = count.clone();
    let tool = lookup(move |_| {
        sent.fetch_add(1, SeqCst);
        Err(Error::Config("private detail".into()))
    });
    assert_eq!(tool.call(&scope(), args()).await, Err(Error::Tool));
    assert_eq!(count.load(SeqCst), 1);
    let tool = lookup(|_| Err(Error::Timeout));
    assert_eq!(tool.call(&scope(), args()).await, Err(Error::Timeout));
}

#[tokio::test(start_paused = true)]
async fn deadline_drops_a_pending_request_without_delivering_a_result() {
    struct Waiting(Arc<AtomicBool>);
    struct Pending(Arc<AtomicBool>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }
    #[async_trait]
    impl Transport for Waiting {
        async fn get(&self, _: &Scope, _: Request) -> Result<Response> {
            let _guard = Pending(self.0.clone());
            std::future::pending().await
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let tool = HttpLookup::with_transport(
        "order",
        "Read",
        ENDPOINT,
        authorize,
        project,
        Waiting(dropped.clone()),
    )
    .unwrap();
    let rt = Runtime::new(Scripted(vec![model_call()]))
        .tool(tool)
        .unwrap();
    let a = Agent::builder("a")
        .tool("order")
        .timeout_ms(50)
        .build()
        .unwrap();
    assert_eq!(
        rt.run(&a, &scope(), "read").await.output,
        Err(Error::Timeout)
    );
    assert!(dropped.load(SeqCst));
}

#[tokio::test]
async fn accumulates_chunks_through_utf8_boundaries_and_never_accepts_a_partial_stream() {
    use http_body::Frame;
    use http_body_util::StreamBody;

    const BODY: &str = r#"{"account":"sales","id":"A7","status":"已发货"}"#;
    let split = BODY.find('已').unwrap() + 1;
    let (left, right) = BODY.as_bytes().split_at(split);
    for (cap, broken, expected) in [
        (BODY.len(), false, Ok(json!({"state":"已发货"}))),
        (BODY.len() - 1, false, Err(Error::Protocol)),
        (BODY.len(), true, Err(Error::Tool)),
    ] {
        let tool = lookup(move |_| {
            let mut parts = vec![Ok(Frame::data(left)), Ok(Frame::data(right))];
            if broken {
                parts.push(Err(std::io::Error::other("private cause")));
            }
            let stream = StreamBody::new(futures_util::stream::iter(parts));
            Ok(http::Response::builder()
                .url(URL.parse().unwrap())
                .header("content-type", "application/json")
                .body(reqwest::Body::wrap(stream))
                .unwrap()
                .into())
        })
        .limits(URL.len(), cap)
        .unwrap();
        assert_eq!(tool.call(&scope(), args()).await, expected);
    }
}
