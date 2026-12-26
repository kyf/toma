use bytes::Bytes;
use http::{Request, Response, header};
use http_body::{Body, Frame};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use toma::*;
use toma_mock::Echo;
use toma_server::Server;

const VALID: &str = r#"{"agent":"help","input":"ticket-7"}"#;

fn registry(rt: &Runtime, steps: u32) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: steps,
            lifetime: Duration::from_secs(20),
        },
    )?
    .register(AgentTemplate::new(
        Agent::builder("internal").build()?,
        "v1",
        |s, p| s.tenant == "org" && s.subject == "operator" && s.session == "s" && p.is_none(),
    )?)
}

fn scope() -> Scope {
    Scope::new("org", "operator", "s").unwrap()
}

fn resolve(token: &str) -> Option<Scope> {
    match token {
        "fixture" => Some(scope()),
        "other" => Scope::new("other", "operator", "s").ok(),
        _ => None,
    }
}

fn export<'a>(pool: &'a InstancePool<'_>) -> Result<Server<'a>> {
    Server::new(pool, 1, resolve, |_, name, template| {
        name == "help" && template.version == "v1"
    })?
    .export("help", TemplateId::new("internal", "v1")?)
}

fn request(data: &str) -> Request<Full<Bytes>> {
    Request::post("/v1/runs")
        .header(header::AUTHORIZATION, "Bearer fixture")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::copy_from_slice(data.as_bytes())))
        .unwrap()
}

async fn decode(response: Response<Full<Bytes>>, expected: u16) -> Value {
    assert_eq!(response.status().as_u16(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap();
    if expected != 200 {
        assert_eq!(value, json!({"error":expected}));
    }
    value
}

#[tokio::test]
async fn same_pool_same_policy_same_steps_and_results() -> Result<()> {
    let rt = Runtime::new(Echo).policy(|s: &Scope, action: &Action| {
        s == &scope() && !matches!(action,Action::Complete(v) if v=="forbidden")
    });
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    let embedded = pool
        .spawn(scope(), "internal", "v1")?
        .run_once("ticket-7")
        .await;
    let body = decode(endpoint.handle(request(VALID)).await, 200).await;
    assert_eq!(
        body,
        json!({"output":embedded.output?,"steps":embedded.steps})
    );
    let rejected = pool
        .spawn(scope(), "internal", "v1")?
        .run_once("forbidden")
        .await;
    assert_eq!(rejected.output, Err(Error::Denied));
    decode(
        endpoint
            .handle(request(&VALID.replace("ticket-7", "forbidden")))
            .await,
        403,
    )
    .await;
    let capped = registry(&rt, 1)?;
    assert_eq!(
        capped
            .spawn(scope(), "internal", "v1")?
            .run_once("x")
            .await
            .output,
        Err(Error::StepLimit)
    );
    decode(export(&capped)?.handle(request(VALID)).await, 502).await;
    Ok(())
}

#[tokio::test]
async fn identity_fields_unknown_aliases_bad_bearers_and_cross_tenant_never_run() -> Result<()> {
    let runs = Arc::new(AtomicUsize::new(0));
    let count = runs.clone();
    let rt = Runtime::new(Echo).observe(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
    });
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    for token in [
        "",
        "Bearer stranger",
        "Bearer fixture,other",
        "Basic fixture",
        "Bearer  fixture",
    ] {
        let mut req = request(VALID);
        req.headers_mut()
            .insert(header::AUTHORIZATION, token.parse().unwrap());
        decode(endpoint.handle(req).await, 401).await;
    }
    let mut req = request(VALID);
    req.headers_mut()
        .append(header::AUTHORIZATION, "Bearer fixture".parse().unwrap());
    decode(endpoint.handle(req).await, 401).await;
    let mut req = request(VALID);
    req.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer other".parse().unwrap());
    decode(endpoint.handle(req).await, 403).await;
    for field in [
        "tenant", "session", "subject", "template", "version", "input",
    ] {
        let data = format!(r#"{{"agent":"help","input":"private","{field}":"org"}}"#);
        decode(endpoint.handle(request(&data)).await, 400).await;
    }
    for alias in ["unknown", "internal"] {
        decode(
            endpoint
                .handle(request(&VALID.replace("help", alias)))
                .await,
            403,
        )
        .await;
    }
    let hidden = Server::new(&pool, 1, resolve, |_, _, _| false)?
        .export("help", TemplateId::new("internal", "v1")?)?;
    decode(hidden.handle(request(VALID)).await, 403).await;
    assert_eq!(runs.load(Ordering::Relaxed), 0);
    Ok(())
}

#[tokio::test]
async fn strict_route_content_headers_and_body_limits() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    let mut req = request(VALID);
    *req.uri_mut() = "/v1/runs?tenant=other".parse().unwrap();
    decode(endpoint.handle(req).await, 404).await;
    let mut req = request(VALID);
    *req.method_mut() = http::Method::GET;
    decode(endpoint.handle(req).await, 405).await;
    for (name, value, code) in [
        (header::CONTENT_TYPE, "text/plain", 415),
        (header::CONTENT_ENCODING, "gzip", 415),
        (header::CONTENT_LENGTH, "2", 400),
        (header::CONTENT_LENGTH, "65537", 413),
    ] {
        let mut req = request(VALID);
        req.headers_mut().append(name, value.parse().unwrap());
        decode(endpoint.handle(req).await, code).await;
    }
    let mut req = request(VALID);
    req.headers_mut()
        .insert(header::CONTENT_LENGTH, VALID.len().into());
    req.headers_mut()
        .insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
    decode(endpoint.handle(req).await, 400).await;
    decode(endpoint.handle(request(&"x".repeat(65537))).await, 413).await;
    decode(
        endpoint
            .handle(request(&VALID.replace("ticket-7", " ")))
            .await,
        400,
    )
    .await;
    Ok(())
}

struct Frames(std::collections::VecDeque<Frame<Bytes>>, bool);
impl Body for Frames {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Infallible>>> {
        if self.1 {
            Poll::Pending
        } else {
            Poll::Ready(self.0.pop_front().map(Ok))
        }
    }
}

#[tokio::test(start_paused = true)]
async fn frame_boundaries_trailers_timeout_and_concurrent_admission() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    let frames = |values: Vec<_>| request("").map(|_| Frames(values.into(), false));
    let (first, second) = VALID.split_at(10);
    let split = frames(vec![
        Frame::data(Bytes::from_static(first.as_bytes())),
        Frame::data(Bytes::from_static(second.as_bytes())),
    ]);
    decode(endpoint.handle(split).await, 200).await;
    let too_big = frames(vec![
        Frame::data(Bytes::from(vec![0; 65536])),
        Frame::data(Bytes::from_static(b"x")),
    ]);
    decode(endpoint.handle(too_big).await, 413).await;
    let trailers = frames(vec![
        Frame::data(Bytes::from_static(VALID.as_bytes())),
        Frame::trailers(http::HeaderMap::new()),
    ]);
    decode(endpoint.handle(trailers).await, 400).await;
    let slow = request("").map(|_| Frames(Default::default(), true));
    let (timeout, busy) =
        tokio::join!(biased;endpoint.handle(slow),endpoint.handle(request(VALID)));
    decode(timeout, 408).await;
    decode(busy, 429).await;
    decode(endpoint.handle(request(VALID)).await, 200).await;
    Ok(())
}

struct Count(Arc<AtomicUsize>);
#[async_trait]
impl ModelProvider for Count {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Reply::Final(json!("private-output")))
    }
}

#[tokio::test]
async fn revoked_after_proposal_never_calls_model_and_revoked_after_end_never_delivers()
-> Result<()> {
    for after_end in [false, true] {
        let active = Arc::new(AtomicBool::new(true));
        let revoke = active.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let rt = Runtime::new(Count(calls.clone())).observe(move |event| {
            if matches!(
                (&event.kind, after_end),
                (EventKind::Proposed(_), false) | (EventKind::Ended(_), true)
            ) {
                revoke.store(false, Ordering::Relaxed);
            }
        });
        let pool = registry(&rt, 2)?;
        let endpoint = Server::new(
            &pool,
            1,
            move |token| resolve(token).filter(|_| active.load(Ordering::Relaxed)),
            |_, _, _| true,
        )?
        .export("help", TemplateId::new("internal", "v1")?)?;
        decode(endpoint.handle(request(VALID)).await, 403).await;
        assert_eq!(calls.load(Ordering::Relaxed), usize::from(after_end));
    }
    Ok(())
}

#[tokio::test]
async fn live_embedded_instance_holds_real_quota_and_credential_cannot_change_scope() -> Result<()>
{
    let rt = Runtime::new(Echo);
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    let active = pool.spawn(scope(), "internal", "v1")?;
    decode(endpoint.handle(request(VALID)).await, 429).await;
    drop(active);
    decode(endpoint.handle(request(VALID)).await, 200).await;
    let count = AtomicUsize::new(0);
    let endpoint = Server::new(
        &pool,
        1,
        move |_| {
            if count.fetch_add(1, Ordering::Relaxed) == 0 {
                resolve("fixture")
            } else {
                resolve("other")
            }
        },
        |_, _, _| true,
    )?
    .export("help", TemplateId::new("internal", "v1")?)?;
    decode(endpoint.handle(request(VALID)).await, 403).await;
    Ok(())
}

#[test]
fn no_implicit_exports_or_unbounded_configuration() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = registry(&rt, 2)?;
    assert!(matches!(
        Server::new(&pool, 0, resolve, |_, _, _| true),
        Err(Error::InvalidInput)
    ));
    for name in ["help", "bad alias", ""] {
        assert!(
            export(&pool)?
                .export(name, TemplateId::new("internal", "v2")?)
                .is_err()
        );
    }
    Ok(())
}

struct Oversize;
#[async_trait]
impl ModelProvider for Oversize {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Ok(Reply::Final(Value::String("x".repeat(1 << 20))))
    }
}

#[tokio::test]
async fn oversized_output_returns_only_a_generic_error_and_releases_slots() -> Result<()> {
    let rt = Runtime::new(Oversize);
    let pool = registry(&rt, 2)?;
    let endpoint = export(&pool)?;
    decode(endpoint.handle(request(VALID)).await, 502).await;
    assert!(pool.spawn(scope(), "internal", "v1").is_ok());
    Ok(())
}

#[tokio::test]
async fn requests_and_embedded_runs_use_the_same_redacted_audit_sink() -> Result<()> {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = events.clone();
    let runtime = Runtime::new(Echo).audit(
        |s, id| {
            if s == &scope() {
                AuditContext::new(1, 2, 3, 4, id).ok()
            } else {
                None
            }
        },
        move |event| log.lock().unwrap().push(event),
    );
    let pool = registry(&runtime, 2)?;
    let endpoint = export(&pool)?;
    decode(endpoint.handle(request(VALID)).await, 200).await;
    let http = std::mem::take(&mut *events.lock().unwrap());
    pool.spawn(scope(), "internal", "v1")?
        .run_once("ticket-7")
        .await
        .output?;
    let embedded = events.lock().unwrap();
    assert!(!http.is_empty());
    assert_eq!(
        http.iter().map(|e| &e.kind).collect::<Vec<_>>(),
        embedded.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    let audit = serde_json::to_string(&http).unwrap();
    for text in ["fixture", "ticket-7", "operator", "internal", "Bearer"] {
        assert!(!audit.contains(text));
    }
    Ok(())
}

struct Quota(Arc<AtomicBool>);
struct Permit(Arc<AtomicBool>);
impl InstanceQuota for Quota {
    fn try_acquire(&self, _: &str) -> Result<Box<dyn Send + Sync>> {
        Ok(Box::new(Permit(self.0.clone())))
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn rechecks_template_authority_after_host_permit_release() -> Result<()> {
    let rt = Runtime::new(Echo);
    let permitted = Arc::new(AtomicBool::new(true));
    let grant = permitted.clone();
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(5),
        },
    )?
    .shared_quota(Quota(permitted))?
    .register(AgentTemplate::new(
        Agent::builder("internal").build()?,
        "v1",
        move |_, _| grant.load(Ordering::Relaxed),
    )?)?;
    decode(export(&pool)?.handle(request(VALID)).await, 403).await;
    Ok(())
}
