use bytes::Bytes;
use http::{Request, header};
use http_body_util::{BodyExt, Full};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use toma::*;
use toma_mock::{Echo, Scripted};
use toma_server::{HttpTrace, Server, TraceRoute, TraceSeed, propagate_trace};

const PARENT: &str = "00-000000000000000000000000000000ab-00000000000000cd-ff";

fn owner(token: &str) -> Scope {
    Scope::new("org", token, "demo").unwrap()
}
fn pool(rt: &Runtime, agent: Agent) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 5,
            lifetime: Duration::from_secs(10),
        },
    )?
    .register(AgentTemplate::new(agent, "v1", |s, p| {
        s.tenant == "org" && p.is_none()
    })?)
}
fn server<'a>(pool: &'a InstancePool<'_>) -> Result<Server<'a>> {
    Server::new(
        pool,
        4,
        |token| matches!(token, "alpha" | "beta").then(|| owner(token)),
        |_, alias, _| alias == "desk",
    )?
    .export("desk", TemplateId::new("handler", "v1")?)
}
fn request(token: &str) -> Request<Full<Bytes>> {
    Request::post("https://internal.invalid/v1/runs")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Full::new(Bytes::from_static(
            br#"{"agent":"desk","input":"test"}"#,
        )))
        .unwrap()
}
fn tagged(token: &str, parent: &str) -> Request<Full<Bytes>> {
    let mut req = request(token);
    req.headers_mut()
        .insert("traceparent", parent.parse().unwrap());
    req
}
fn seed() -> TraceSeed {
    TraceSeed::new(17, 33, false).unwrap()
}

#[tokio::test]
async fn disabled_default_untrusted_restart_and_no_public_headers() -> Result<()> {
    assert!(TraceSeed::new(0, 1, true).is_err());
    assert!(TraceSeed::new(1, 0, true).is_err());
    let rt = Runtime::new(Echo);
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let plain = server(&p)?.handle(tagged("alpha", PARENT)).await;
    assert!(plain.extensions().get::<HttpTrace>().is_none());
    let traced = server(&p)?
        .with_tracing(|_, _| Some(seed()))
        .handle(tagged("alpha", PARENT))
        .await;
    let meta = traced.extensions().get::<HttpTrace>().unwrap();
    assert_eq!(meta.trace_id.get(), 17);
    assert_eq!(meta.span_id.get(), 33);
    assert_eq!(meta.parent_span_id, None);
    assert_eq!(meta.route, TraceRoute::Run);
    assert!(meta.run_id.is_some());
    assert_eq!(plain.headers(), traced.headers());
    assert_eq!(
        plain.into_body().collect().await.unwrap().to_bytes(),
        traced.into_body().collect().await.unwrap().to_bytes()
    );
    Ok(())
}

#[tokio::test]
async fn trusted_parent_requires_one_canonical_nonzero_v00_header() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let srv = server(&p)?.with_tracing(|_, _| Some(seed().accept_trusted_parent()));
    let reply = srv.handle(tagged("alpha", PARENT)).await;
    let meta = reply.extensions().get::<HttpTrace>().unwrap();
    assert_eq!(meta.trace_id.get(), 0xab);
    assert_eq!(meta.parent_span_id.unwrap().get(), 0xcd);
    assert!(!meta.sampled);
    let mut duplicate = tagged("alpha", PARENT);
    duplicate
        .headers_mut()
        .append("TraceParent", PARENT.parse().unwrap());
    let mut invalid = vec![request("alpha"), duplicate];
    for bad in [
        PARENT.replace("ab", "00"),
        PARENT.replace("cd", "00"),
        PARENT.replace("cd", "21"),
        PARENT.to_uppercase(),
        PARENT.replacen("00-", "ff-", 1),
        PARENT.replacen("00-", "01-", 1),
        PARENT.replacen("00-", "00+", 1),
        PARENT.replace("ff", "0g"),
        PARENT[..54].to_owned(),
        format!("{PARENT}-extra"),
        format!("{PARENT},{PARENT}"),
    ] {
        invalid.push(tagged("alpha", &bad));
    }
    for req in invalid {
        let response = srv.handle(req).await;
        assert_eq!(response.status(), 200);
        let trace = response.extensions().get::<HttpTrace>().unwrap();
        assert_eq!(trace.trace_id.get(), 17);
        assert_eq!(trace.parent_span_id, None);
    }
    Ok(())
}

#[tokio::test]
async fn no_trace_for_bad_auth_or_revocation_during_trace_setup() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let live = Arc::new(AtomicBool::new(true));
    let gate = live.clone();
    let starts = Arc::new(AtomicUsize::new(0));
    let count = starts.clone();
    let srv = Server::new(
        &p,
        1,
        |t| (t == "alpha").then(|| owner(t)),
        move |_, _, _| gate.load(Ordering::SeqCst),
    )?
    .export("desk", TemplateId::new("handler", "v1")?)?
    .with_tracing(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        live.store(false, Ordering::SeqCst);
        Some(seed().accept_trusted_parent())
    });
    for (token, status) in [("invalid", 401), ("alpha", 403), ("alpha", 403)] {
        let reply = srv.handle(tagged(token, PARENT)).await;
        assert_eq!(reply.status().as_u16(), status);
        assert!(reply.extensions().get::<HttpTrace>().is_none());
    }
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    Ok(())
}

fn probe(scope: &Scope) -> Result<Option<String>> {
    let mut req = request("beta");
    let attached = propagate_trace(scope, &mut req, |_, uri| {
        uri.host() == Some("internal.invalid")
    })?;
    Ok(attached.then(|| req.headers()["traceparent"].to_str().unwrap().to_owned()))
}

struct Bridge {
    seen: Arc<Mutex<Vec<(String, HttpTrace)>>>,
}
#[async_trait]
impl Tool for Bridge {
    type Input = BTreeMap<String, String>;
    type Output = bool;
    fn name(&self) -> &str {
        "bridge"
    }
    fn description(&self) -> &str {
        "Run a local downstream handler"
    }
    async fn execute(&self, scope: &Scope, _: Self::Input) -> Result<bool> {
        let before = probe(scope)?.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(probe(scope)?.as_ref(), Some(&before));
        assert_eq!(probe(&owner("unrelated")), Err(Error::Denied));
        let detached = scope.clone();
        assert_eq!(
            tokio::spawn(async move { probe(&detached) })
                .await
                .unwrap()?,
            None
        );
        let mut downstream = request("beta");
        assert_eq!(
            propagate_trace(scope, &mut downstream, |_, _| false),
            Err(Error::Denied)
        );
        assert!(!downstream.headers().contains_key("traceparent"));
        for label in ["traceparent", "tracestate", "baggage"] {
            let mut reused = request("beta");
            reused.headers_mut().insert(label, "old".parse().unwrap());
            assert_eq!(
                propagate_trace(scope, &mut reused, |_, _| true),
                Err(Error::Conflict)
            );
        }
        assert!(propagate_trace(scope, &mut downstream, |_, uri| uri
            .host()
            == Some("internal.invalid"))?);
        assert_eq!(downstream.headers()["traceparent"], before);
        assert!(downstream.headers()["traceparent"].is_sensitive());
        assert_eq!(downstream.headers()[header::AUTHORIZATION], "Bearer beta");
        assert!(!downstream.headers().contains_key("tracestate"));
        assert!(!downstream.headers().contains_key("baggage"));
        // An untraced nested service must not inherit this service's context.
        let nested = Runtime::new(NoAmbient(scope.clone()));
        let nested_pool = pool(&nested, Agent::builder("handler").build()?)?;
        let plain = server(&nested_pool)?.handle(request("beta")).await;
        assert_eq!(plain.status(), 200);
        let number = if scope.subject == "alpha" { 101 } else { 102 };
        let echo = Runtime::new(Echo);
        let inner = pool(&echo, Agent::builder("handler").build()?)?;
        let reply = server(&inner)?
            .with_tracing(move |_, _| {
                Some(
                    TraceSeed::new(88, number, false)
                        .unwrap()
                        .accept_trusted_parent(),
                )
            })
            .handle(downstream)
            .await;
        let info = *reply.extensions().get::<HttpTrace>().unwrap();
        assert_eq!(probe(scope)?.as_ref(), Some(&before));
        self.seen
            .lock()
            .unwrap()
            .push((scope.subject.clone(), info));
        Ok(true)
    }
}
struct NoAmbient(Scope);
#[async_trait]
impl ModelProvider for NoAmbient {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        assert_eq!(probe(&self.0)?, None);
        Ok(Reply::Final(json!("nested")))
    }
}
#[tokio::test]
async fn concurrent_nested_calls_forward_only_the_explicit_current_hop() -> Result<()> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rt = Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "q".into(),
            name: "bridge".into(),
            arguments: json!({}),
        }),
        Reply::Final(json!("done")),
    ]))
    .tool(Bridge { seen: seen.clone() })?;
    let p = pool(&rt, Agent::builder("handler").tool("bridge").build()?)?;
    let srv = server(&p)?.with_tracing(|s, _| {
        let span = if s.subject == "alpha" { 11 } else { 12 };
        Some(
            TraceSeed::new(55, span, true)
                .unwrap()
                .accept_trusted_parent(),
        )
    });
    let mut a = tagged("alpha", PARENT);
    a.headers_mut()
        .insert("baggage", "private".parse().unwrap());
    a.headers_mut()
        .insert("tracestate", "private=external".parse().unwrap());
    let b = tagged("beta", &PARENT.replace("ab", "ef"));
    let (a, b) = tokio::join!(srv.handle(a), srv.handle(b));
    let observed = seen.lock().unwrap();
    assert_eq!(observed.len(), 2);
    for (reply, who, trace, span, child) in
        [(a, "alpha", 0xab, 11, 101), (b, "beta", 0xef, 12, 102)]
    {
        let local = reply.extensions().get::<HttpTrace>().unwrap();
        let remote = observed.iter().find(|(s, _)| s == who).unwrap().1;
        assert_eq!(local.trace_id.get(), trace);
        assert_eq!(remote.trace_id, local.trace_id);
        assert_eq!(local.span_id.get(), span);
        assert_eq!(remote.span_id.get(), child);
        assert_eq!(remote.parent_span_id, Some(local.span_id));
        assert_ne!(remote.run_id, local.run_id);
    }
    assert_eq!(probe(&owner("alpha"))?, None);
    Ok(())
}

struct Hanging;
#[async_trait]
impl ModelProvider for Hanging {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        assert!(probe(&owner("alpha"))?.is_some());
        std::future::pending().await
    }
}
#[tokio::test(start_paused = true)]
async fn cancelled_request_does_not_leak_into_unrelated_operations() -> Result<()> {
    let rt = Runtime::new(Hanging);
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let server = server(&p)?.with_tracing(|_, _| Some(seed()));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.handle(request("alpha")))
            .await
            .is_err()
    );
    assert_eq!(probe(&owner("alpha"))?, None);
    Ok(())
}

#[tokio::test]
async fn per_scope_opt_out_ignores_a_remote_header() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let srv = server(&p)?.with_tracing(|s, _| (s.subject == "alpha").then(seed));
    let authorized = srv.handle(tagged("alpha", PARENT)).await;
    let untraced = srv.handle(tagged("beta", PARENT)).await;
    assert_eq!(authorized.status(), 200);
    assert_eq!(untraced.status(), 200);
    assert_eq!(
        authorized
            .extensions()
            .get::<HttpTrace>()
            .unwrap()
            .trace_id
            .get(),
        17
    );
    assert!(untraced.extensions().get::<HttpTrace>().is_none());
    Ok(())
}

#[tokio::test]
async fn model_failure_does_not_expose_trace_metadata() -> Result<()> {
    let rt = Runtime::new(Scripted(vec![]));
    let p = pool(&rt, Agent::builder("handler").build()?)?;
    let srv = server(&p)?.with_tracing(|_, _| Some(seed().accept_trusted_parent()));
    let response = srv.handle(tagged("alpha", PARENT)).await;
    assert_eq!(response.status(), 502);
    assert!(response.extensions().get::<HttpTrace>().is_none());
    assert!(!response.headers().contains_key("traceparent"));
    assert_eq!(probe(&owner("alpha"))?, None);
    Ok(())
}
