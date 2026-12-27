//! Replay the embedded sales fixture through the opt-in HTTP handler.
#[path = "../../../examples/sales-assistant/crm.rs"]
mod crm;
use bytes::Bytes;
use crm::{FollowUp, Orders};
use http::{Request, Response, header};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::{storage::Transition, *};
use toma_mock::Echo;
use toma_server::Server;
use toma_storage_sqlite::SqliteStore;

const DATA: &str = r#"{"agent":"desk","operation":"ticket-7"}"#;

fn owner() -> Scope {
    Scope::new("demo", "sales", "dialog").unwrap()
}
fn key() -> RunKey {
    RunKey::new(owner(), "internal-desk", "task-7", "private-run").unwrap()
}
fn sales() -> Agent {
    Agent::builder("sales")
        .write_tool("follow_up")
        .build()
        .unwrap()
}

fn pool(rt: &Runtime) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 3,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 1,
            lifetime: Duration::from_secs(20),
        },
    )?
    .register(AgentTemplate::new(sales(), "v1", |s, p| {
        *s == owner() && p.is_none()
    })?)
}
fn server<'a>(pool: &'a InstancePool<'_>) -> Result<Server<'a>> {
    Server::new(
        pool,
        3,
        |token| (token == "fixture").then(owner),
        |s, alias, id| *s == owner() && alias == "desk" && id.name == "sales" && id.version == "v1",
    )?
    .export("desk", TemplateId::new("sales", "v1")?)
}
fn resolve(scope: &Scope, alias: &str, id: &str) -> Option<RunKey> {
    (*scope == owner() && alias == "desk" && id == "ticket-7").then(key)
}
fn request(body: &str) -> Request<Full<Bytes>> {
    Request::post("/v1/writes/resume")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, "Bearer fixture")
        .body(Full::new(Bytes::copy_from_slice(body.as_bytes())))
        .unwrap()
}
async fn expect(response: Response<Full<Bytes>>, code: u16, expected: Value) {
    assert_eq!(response.status().as_u16(), code);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
}
fn rows(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))
        .unwrap()
}
async fn prepare(rt: &Runtime, db: &SqliteStore, orders: &Orders, approve: bool) -> Result<()> {
    let agent = sales();
    let run = rt.write_run(&agent, "v1", db, orders)?;
    let pending = run
        .submit(&key(), "create-7", FollowUp { customer_id: 7 }, u64::MAX)
        .await?;
    if approve {
        run.decide(
            &key(),
            &pending,
            &Scope::new("demo", "lead", "review")?,
            ApprovalDecision::Approve,
            |actor, _, intent, _| {
                actor.subject == "lead" && intent.call.arguments["customer_id"] == 7
            },
        )
        .await?;
    }
    Ok(())
}

struct Boundary<F> {
    db: SqliteStore,
    hook: F,
}
#[async_trait]
impl<F: Fn(&str) + Send + Sync> RunStore for Boundary<F> {
    async fn load(&self, k: &RunKey) -> Result<Option<RunState>> {
        let state = self.db.load(k).await?;
        (self.hook)("loaded");
        Ok(state)
    }
    async fn commit(&self, k: &RunKey, expected: u64, change: Transition) -> Result<RunState> {
        if matches!(change, Transition::Complete { .. }) {
            (self.hook)("written");
        }
        let state = self.db.commit(k, expected, change).await?;
        if state.phase() == RunPhase::Reconciling {
            (self.hook)("reserved");
        }
        if state.phase() == RunPhase::Completed {
            (self.hook)("completed");
        }
        Ok(state)
    }
}

#[tokio::test]
async fn restart_at_approved_reserved_and_written_boundaries() -> Result<()> {
    const MODE: &str = "TOMA_TEST_HTTP_WRITE_EXIT";
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    if let Ok(boundary) = std::env::var(MODE) {
        assert_eq!(std::fs::read("fixture").unwrap(), b"sales-recovery");
        let orders = Orders::open("crm.db")?;
        let db = SqliteStore::open("runs.db").await?;
        prepare(&rt, &db, &orders, true).await?;
        let store = Boundary {
            db,
            hook: move |point: &str| {
                if boundary == point {
                    std::process::exit(74)
                }
            },
        };
        let _ = server
            .handle_write_resume(request(DATA), &store, &orders, resolve)
            .await;
        panic!("worker did not stop at selected boundary");
    }
    for (mode, before, after, phase) in [
        ("loaded", 0, 1, "Completed"),
        ("reserved", 0, 0, "Reconciling"),
        ("written", 1, 1, "Completed"),
    ] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("fixture"), b"sales-recovery").unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env(MODE, mode)
            .args([
                "--exact",
                "restart_at_approved_reserved_and_written_boundaries",
            ])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(74));
        let path = dir.path().join("crm.db");
        assert_eq!(rows(&path), before);
        for _ in 0..3 {
            let db = SqliteStore::open(dir.path().join("runs.db")).await?;
            let orders = Orders::open(&path)?;
            let response = server
                .handle_write_resume(request(DATA), &db, &orders, resolve)
                .await;
            expect(response, 200, json!({"phase":phase})).await;
            assert_eq!(rows(&path), after);
            assert_eq!(
                db.load(&key()).await?.unwrap().receipt(),
                (after == 1).then_some("order-1")
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn http_cannot_submit_approve_redirect_or_read_receipts() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("runs.db")).await?;
    let path = dir.path().join("crm.db");
    let orders = Orders::open(&path)?;
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    expect(
        server.handle(request(DATA)).await,
        404,
        json!({"error":404}),
    )
    .await;
    expect(
        server
            .handle_write_resume(request(DATA), &db, &orders, resolve)
            .await,
        403,
        json!({"error":403}),
    )
    .await;
    assert!(db.load(&key()).await?.is_none());
    prepare(&rt, &db, &orders, false).await?;
    for (body, status) in [
        (
            r#"{"agent":"desk","operation":"ticket-7","approve":true}"#,
            400,
        ),
        (
            r#"{"agent":"desk","operation":"ticket-7","customer_id":8}"#,
            400,
        ),
        (
            r#"{"agent":"desk","operation":"ticket-7","tenant":"demo"}"#,
            400,
        ),
        (
            r#"{"agent":"desk","operation":"a","operation":"ticket-7"}"#,
            400,
        ),
        (r#"{"agent":"desk","operation":"../run"}"#, 400),
        (r#"{"agent":"desk","operation":"ticket-9"}"#, 403),
        (r#"{"agent":"unknown","operation":"ticket-7"}"#, 403),
    ] {
        expect(
            server
                .handle_write_resume(request(body), &db, &orders, resolve)
                .await,
            status,
            json!({"error":status}),
        )
        .await;
    }
    let mut missing = request(DATA);
    missing.headers_mut().remove(header::AUTHORIZATION);
    expect(
        server
            .handle_write_resume(missing, &db, &orders, resolve)
            .await,
        401,
        json!({"error":401}),
    )
    .await;
    expect(
        server
            .handle_write_resume(request(DATA), &db, &orders, resolve)
            .await,
        200,
        json!({"phase":"WaitingApproval"}),
    )
    .await;
    assert_eq!(rows(&path), 0);
    assert_eq!(
        db.load(&key()).await?.unwrap().phase(),
        RunPhase::WaitingApproval
    );
    Ok(())
}

#[tokio::test]
async fn revoked_operation_blocks_write_lookup_and_delivery() -> Result<()> {
    for (point, phase, count) in [
        ("loaded", RunPhase::Approved, 0),
        ("reserved", RunPhase::Reconciling, 0),
        ("completed", RunPhase::Completed, 1),
    ] {
        let dir = tempdir().unwrap();
        let db = SqliteStore::open(dir.path().join("runs.db")).await?;
        let path = dir.path().join("crm.db");
        let orders = Orders::open(&path)?;
        let rt = Runtime::new(Echo);
        let pool = pool(&rt)?;
        let server = server(&pool)?;
        prepare(&rt, &db, &orders, true).await?;
        let allowed = AtomicBool::new(true);
        let store = Boundary {
            db,
            hook: |event: &str| {
                if event == point {
                    allowed.store(false, Ordering::SeqCst)
                }
            },
        };
        let response = server
            .handle_write_resume(request(DATA), &store, &orders, |s, a, id| {
                resolve(s, a, id).filter(|_| allowed.load(Ordering::SeqCst))
            })
            .await;
        expect(response, 403, json!({"error":403})).await;
        assert_eq!(store.db.load(&key()).await?.unwrap().phase(), phase);
        assert_eq!(rows(&path), count);
        if phase == RunPhase::Reconciling {
            let response = server
                .handle_write_resume(request(DATA), &store.db, &orders, resolve)
                .await;
            expect(response, 200, json!({"phase":"Reconciling"})).await;
            assert_eq!(rows(&path), 0);
        }
    }
    Ok(())
}

#[tokio::test]
async fn cross_scope_resolution_and_changed_binding_fail_closed() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("runs.db")).await?;
    let path = dir.path().join("crm.db");
    let orders = Orders::open(&path)?;
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    prepare(&rt, &db, &orders, true).await?;
    for scope in [
        Scope::new("x", "sales", "dialog")?,
        Scope::new("demo", "x", "dialog")?,
        Scope::new("demo", "sales", "x")?,
    ] {
        let wrong = RunKey::new(scope, "internal-desk", "task-7", "private-run")?;
        let response = server
            .handle_write_resume(request(DATA), &db, &orders, |_, _, _| Some(wrong.clone()))
            .await;
        expect(response, 403, json!({"error":403})).await;
    }
    let changed = Arc::new(AtomicBool::new(false));
    let store = Boundary {
        db,
        hook: |_: &str| changed.store(true, Ordering::SeqCst),
    };
    let response = server
        .handle_write_resume(request(DATA), &store, &orders, |_, _, _| {
            if changed.load(Ordering::SeqCst) {
                RunKey::new(owner(), "internal-desk", "task-7", "new").ok()
            } else {
                Some(key())
            }
        })
        .await;
    expect(response, 403, json!({"error":403})).await;
    assert_eq!(
        store.db.load(&key()).await?.unwrap().phase(),
        RunPhase::Approved
    );
    assert_eq!(rows(&path), 0);
    Ok(())
}

#[tokio::test]
async fn concurrent_http_recovery_produces_one_order() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("crm.db");
    let checkpoint = dir.path().join("runs.db");
    let first = SqliteStore::open(&checkpoint).await?;
    let second = SqliteStore::open(&checkpoint).await?;
    let rt = Runtime::new(Echo);
    let orders = Orders::open(&path)?;
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    prepare(&rt, &first, &orders, true).await?;
    let (left, right) = tokio::join!(
        server.handle_write_resume(request(DATA), &first, &orders, resolve),
        server.handle_write_resume(request(DATA), &second, &orders, resolve)
    );
    for r in [left, right] {
        assert!(matches!(r.status().as_u16(), 200 | 409));
    }
    expect(
        server
            .handle_write_resume(request(DATA), &first, &orders, resolve)
            .await,
        200,
        json!({"phase":"Completed"}),
    )
    .await;
    assert_eq!(rows(&path), 1);
    Ok(())
}

struct HeldRead<'a> {
    db: &'a SqliteStore,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl RunStore for HeldRead<'_> {
    async fn load(&self, k: &RunKey) -> Result<Option<RunState>> {
        let state = self.db.load(k).await?;
        self.reached.notify_one();
        self.release.notified().await;
        Ok(state)
    }
    async fn commit(&self, k: &RunKey, expected: u64, change: Transition) -> Result<RunState> {
        self.db.commit(k, expected, change).await
    }
}

#[tokio::test]
async fn held_lookup_shares_the_request_limit_and_rechecks_credentials() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("crm.db");
    let db = SqliteStore::open(dir.path().join("runs.db")).await?;
    let rt = Runtime::new(Echo);
    let orders = Orders::open(&path)?;
    let pool = pool(&rt)?;
    let valid = Arc::new(AtomicBool::new(true));
    let active = valid.clone();
    let server = Server::new(
        &pool,
        1,
        move |token| (token == "fixture" && active.load(Ordering::SeqCst)).then(owner),
        |s, _, _| *s == owner(),
    )?
    .export("desk", TemplateId::new("sales", "v1")?)?;
    prepare(&rt, &db, &orders, true).await?;
    let held = HeldRead {
        db: &db,
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    };
    let check_limits = async {
        tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
            .await
            .unwrap();
        let mut normal = request(r#"{"agent":"desk","input":"ticket"}"#);
        *normal.uri_mut() = "/v1/runs".parse().unwrap();
        expect(server.handle(normal).await, 429, json!({"error":429})).await;
        expect(
            server
                .handle_write_resume(request(DATA), &db, &orders, resolve)
                .await,
            429,
            json!({"error":429}),
        )
        .await;
        valid.store(false, Ordering::SeqCst);
        held.release.notify_one();
    };
    let (outcome, ()) = tokio::join!(
        server.handle_write_resume(request(DATA), &held, &orders, resolve),
        check_limits
    );
    expect(outcome, 403, json!({"error":403})).await;
    assert_eq!(rows(&path), 0);
    assert_eq!(db.load(&key()).await?.unwrap().phase(), RunPhase::Approved);
    valid.store(true, Ordering::SeqCst);
    expect(
        server
            .handle_write_resume(request(DATA), &db, &orders, resolve)
            .await,
        200,
        json!({"phase":"Completed"}),
    )
    .await;
    assert_eq!(rows(&path), 1);
    Ok(())
}

#[tokio::test]
async fn pool_capacity_and_template_version_remain_mandatory() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("crm.db");
    let db = SqliteStore::open(dir.path().join("runs.db")).await?;
    let rt = Runtime::new(Echo);
    let orders = Orders::open(&path)?;
    let pool = pool(&rt)?.register(AgentTemplate::new(sales(), "v2", |s, _| *s == owner())?)?;
    prepare(&rt, &db, &orders, true).await?;
    let server = server(&pool)?;
    let mut active = Vec::new();
    for _ in 0..3 {
        active.push(pool.spawn(owner(), "sales", "v1")?);
    }
    expect(
        server
            .handle_write_resume(request(DATA), &db, &orders, resolve)
            .await,
        429,
        json!({"error":429}),
    )
    .await;
    drop(active);
    let changed = Server::new(&pool, 1, |_| Some(owner()), |_, _, _| true)?
        .export("desk", TemplateId::new("sales", "v2")?)?;
    expect(
        changed
            .handle_write_resume(request(DATA), &db, &orders, resolve)
            .await,
        403,
        json!({"error":403}),
    )
    .await;
    assert_eq!(rows(&path), 0);
    assert_eq!(db.load(&key()).await?.unwrap().phase(), RunPhase::Approved);
    Ok(())
}

// Simulate a store adapter returning another run's snapshot after the write
// committed. No phase may be delivered on that response.
struct WrongCompletion(SqliteStore);
#[async_trait]
impl RunStore for WrongCompletion {
    async fn load(&self, k: &RunKey) -> Result<Option<RunState>> {
        self.0.load(k).await
    }
    async fn commit(&self, k: &RunKey, expected: u64, change: Transition) -> Result<RunState> {
        let saved = self.0.commit(k, expected, change).await?;
        if saved.phase() == RunPhase::Completed {
            let other = RunKey::new(owner(), "other", "task-7", "other")?;
            RunState::advance(&other, None, 0, Transition::Submit(saved.intent().clone()))
        } else {
            Ok(saved)
        }
    }
}

#[tokio::test]
async fn wrong_commit_response_is_not_delivered_and_reopen_preserves_the_order() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("crm.db");
    let file = dir.path().join("runs.db");
    let db = SqliteStore::open(&file).await?;
    let rt = Runtime::new(Echo);
    let orders = Orders::open(&path)?;
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    prepare(&rt, &db, &orders, true).await?;
    let failed = server
        .handle_write_resume(request(DATA), &WrongCompletion(db), &orders, resolve)
        .await;
    expect(failed, 502, json!({"error":502})).await;
    let reopened = SqliteStore::open(&file).await?;
    expect(
        server
            .handle_write_resume(request(DATA), &reopened, &orders, resolve)
            .await,
        200,
        json!({"phase":"Completed"}),
    )
    .await;
    assert_eq!(rows(&path), 1);
    Ok(())
}

#[tokio::test]
async fn traced_recovery_has_no_model_run_or_public_correlation_metadata() -> Result<()> {
    use toma_server::{HttpTrace, TraceRoute, TraceSeed};
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("runs.db")).await?;
    let rt = Runtime::new(Echo);
    let orders = Orders::open(dir.path().join("crm.db"))?;
    prepare(&rt, &db, &orders, true).await?;
    let pool = pool(&rt)?;
    let server = server(&pool)?.with_tracing(|_, route| {
        assert_eq!(route, TraceRoute::ResumeWrite);
        Some(TraceSeed::new(5, 7, true).unwrap().accept_trusted_parent())
    });
    let mut req = request(DATA);
    req.headers_mut().insert(
        "traceparent",
        "00-00000000000000000000000000000009-0000000000000008-01"
            .parse()
            .unwrap(),
    );
    let response = server.handle_write_resume(req, &db, &orders, resolve).await;
    let meta = response.extensions().get::<HttpTrace>().unwrap();
    assert_eq!(meta.route, TraceRoute::ResumeWrite);
    assert_eq!(meta.run_id, None);
    assert_eq!(meta.trace_id.get(), 9);
    assert_eq!(meta.span_id.get(), 7);
    assert_eq!(meta.parent_span_id.unwrap().get(), 8);
    assert!(!response.headers().contains_key("traceparent"));
    expect(response, 200, json!({"phase":"Completed"})).await;
    Ok(())
}

#[tokio::test]
async fn http1_only_resumes_an_explicitly_mounted_authorized_operation() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
    use toma_server::Http1;

    let dir = tempdir().unwrap();
    let path = dir.path().join("crm.db");
    let orders = Orders::open(&path)?;
    let store = SqliteStore::open(dir.path().join("runs.db")).await?;
    let rt = Runtime::new(Echo);
    prepare(&rt, &store, &orders, true).await?;
    let pool = pool(&rt)?;
    let server = server(&pool)?;
    let endpoint = Http1::new("app.invalid", 1, Duration::from_secs(5)).unwrap();
    for (mounted, auth, expected, count) in [
        (false, "fixture", 404, 0),
        (true, "wrong", 401, 0),
        (true, "fixture", 200, 1),
        (true, "fixture", 200, 1),
    ] {
        let (mut client, stream) = duplex(8192);
        let raw = format!(
            "POST /v1/writes/resume HTTP/1.1\r\nHost: app.invalid\r\nAuthorization: Bearer {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{DATA}",
            DATA.len()
        );
        client.write_all(raw.as_bytes()).await.unwrap();
        endpoint
            .serve_one(stream, |req| async {
                if mounted {
                    server
                        .handle_write_resume(req, &store, &orders, resolve)
                        .await
                } else {
                    server.handle(req).await
                }
            })
            .await
            .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with(&format!("HTTP/1.1 {expected} ")));
        if expected == 200 {
            assert!(reply.ends_with("\r\n\r\n{\"phase\":\"Completed\"}"));
        }
        assert!(!reply.contains("ticket-7"));
        assert!(!reply.contains("private-run"));
        assert_eq!(rows(&path), count);
    }
    Ok(())
}
