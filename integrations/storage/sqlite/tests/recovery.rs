//! Restart tests execute this test binary in a fresh directory with two separate databases.
#[path = "../../../../examples/sales-assistant/crm.rs"]
mod crm;

use crm::{FollowUp, Orders};
use std::{
    path::Path,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use tempfile::tempdir;
use toma::*;
use toma_mock::{Echo, Scripted};
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn key(run: &str) -> RunKey {
    RunKey::new(
        Scope::new("demo", "sales", "s").unwrap(),
        "desk",
        "task-1",
        run,
    )
    .unwrap()
}
fn agent() -> Agent {
    Agent::from_toml("[agent]\nname='sales'\nwrite_tools=['follow_up']").unwrap()
}
fn reviewer() -> Scope {
    Scope::new("demo", "lead", "review").unwrap()
}
fn input() -> FollowUp {
    FollowUp { customer_id: 7 }
}

async fn approve<T: WriteTool<Input = FollowUp>>(run: &WriteRun<'_, T>, key: &RunKey) -> RunState {
    let pending = run.submit(key, "create", input(), u64::MAX).await.unwrap();
    run.decide(
        key,
        &pending,
        &reviewer(),
        ApprovalDecision::Approve,
        |actor, _, intent, _| actor.subject == "lead" && intent.call.arguments["customer_id"] == 7,
    )
    .await
    .unwrap()
}

struct Interrupt {
    orders: Orders,
    point: String,
}
#[async_trait]
impl WriteTool for Interrupt {
    type Input = FollowUp;
    fn name(&self) -> &str {
        self.orders.name()
    }
    fn version(&self) -> &str {
        self.orders.version()
    }
    fn authorize(&self, scope: &Scope, input: &FollowUp) -> bool {
        self.orders.authorize(scope, input)
    }
    async fn write(&self, context: WriteContext<'_>, input: FollowUp) -> Result<String> {
        if self.point == "reserved" {
            std::process::exit(42);
        }
        let _receipt = self.orders.write(context, input).await?;
        std::process::exit(43);
    }
    async fn lookup(&self, _: WriteContext<'_>, _: FollowUp) -> Result<Option<String>> {
        panic!("no lookup on initial submission")
    }
}

fn rows(dir: &Path) -> i64 {
    rusqlite::Connection::open(dir.join("orders.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM orders", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn process_restart_at_three_write_boundaries() {
    const ENV: &str = "TOMA_TEST_WRITE_BOUNDARY";
    let agent = agent();
    let key = key("r1");
    let rt = Runtime::new(Echo);
    if let Ok(point) = std::env::var(ENV) {
        assert!(Path::new("fixture.marker").exists());
        let store = SqliteStore::open("runs.db").await.unwrap();
        let tool = Interrupt {
            orders: Orders::open("orders.db").unwrap(),
            point,
        };
        let run = rt.write_run(&agent, "v1", &store, &tool).unwrap();
        approve(&run, &key).await;
        if tool.point == "approved" {
            std::process::exit(41);
        }
        run.resume(&key, &Cancellation::default()).await.unwrap();
        panic!("child did not exit at selected boundary");
    }
    for (point, code, initial) in [
        ("approved", 41, 0),
        ("reserved", 42, 0),
        ("committed", 43, 1),
    ] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("fixture.marker"), b"test").unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .arg("--exact")
            .arg("process_restart_at_three_write_boundaries")
            .env(ENV, point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        assert_eq!(rows(dir.path()), initial);
        let store = SqliteStore::open(dir.path().join("runs.db")).await.unwrap();
        let orders = Orders::open(dir.path().join("orders.db")).unwrap();
        let run = rt.write_run(&agent, "v1", &store, &orders).unwrap();
        for _ in 0..3 {
            let restored = run.resume(&key, &Cancellation::default()).await.unwrap();
            if point == "reserved" {
                // A lost reservation is not proof that the external operation was never sent.
                assert_eq!(restored.phase(), RunPhase::Reconciling);
                assert_eq!(restored.receipt(), None);
                assert_eq!(rows(dir.path()), 0);
            } else {
                assert_eq!(restored.phase(), RunPhase::Completed);
                assert_eq!(restored.receipt(), Some("order-1"));
                assert_eq!(rows(dir.path()), 1);
            }
        }
    }
}

#[tokio::test]
async fn identical_business_key_reuses_receipt_but_cannot_change_customer() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("runs.db")).await.unwrap();
    let orders = Orders::open(dir.path().join("orders.db")).unwrap();
    let runtime = Runtime::new(Echo);
    let agent = agent();
    let run = runtime.write_run(&agent, "v1", &store, &orders).unwrap();
    for attempt in ["first", "retry"] {
        let k = key(attempt);
        approve(&run, &k).await;
        assert_eq!(
            run.resume(&k, &Cancellation::default())
                .await
                .unwrap()
                .receipt(),
            Some("order-1")
        );
    }
    let k = key("changed");
    let changed = run
        .submit(&k, "create", FollowUp { customer_id: 8 }, u64::MAX)
        .await
        .unwrap();
    run.decide(
        &k,
        &changed,
        &reviewer(),
        ApprovalDecision::Approve,
        |_, _, _, _| true,
    )
    .await
    .unwrap();
    assert_eq!(
        run.resume(&k, &Cancellation::default()).await.unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        run.resume(&k, &Cancellation::default()).await.unwrap_err(),
        Error::Conflict
    );
    assert_eq!(rows(dir.path()), 1);
}

#[derive(Default)]
struct Count {
    writes: AtomicUsize,
    lookups: AtomicUsize,
    stall: bool,
}
#[async_trait]
impl WriteTool for Count {
    type Input = FollowUp;
    fn name(&self) -> &str {
        "follow_up"
    }
    fn version(&self) -> &str {
        "v1"
    }
    fn authorize(&self, scope: &Scope, input: &FollowUp) -> bool {
        scope.subject == "sales" && input.customer_id == 7
    }
    async fn write(&self, _: WriteContext<'_>, _: FollowUp) -> Result<String> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.stall {
            return std::future::pending().await;
        }
        tokio::task::yield_now().await;
        Ok("verified".into())
    }
    async fn lookup(&self, _: WriteContext<'_>, _: FollowUp) -> Result<Option<String>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
}

#[tokio::test]
async fn independent_runtimes_cannot_dispatch_twice() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("race.db");
    let store1 = SqliteStore::open(&path).await.unwrap();
    let store2 = SqliteStore::open(&path).await.unwrap();
    let (a, b) = (Runtime::new(Echo), Runtime::new(Echo));
    let agent = agent();
    let tool = Count::default();
    let (x, y) = (
        a.write_run(&agent, "v1", &store1, &tool).unwrap(),
        b.write_run(&agent, "v1", &store2, &tool).unwrap(),
    );
    let k = key("r1");
    approve(&x, &k).await;
    let token = Cancellation::default();
    let (first, second) = tokio::join!(x.resume(&k, &token), y.resume(&k, &token));
    for result in [first, second] {
        assert!(matches!(result, Ok(_) | Err(Error::Conflict)));
    }
    assert_eq!(tool.writes.load(Ordering::SeqCst), 1);
    assert_eq!(
        store2.load(&k).await.unwrap().unwrap().receipt(),
        Some("verified")
    );
}

#[tokio::test]
async fn authorization_is_bound_to_identity_versions_and_snapshot() {
    let store = MemoryStore::default();
    let tool = Count::default();
    let agent = agent();
    let rt = Runtime::new(Echo);
    let run = rt.write_run(&agent, "v1", &store, &tool).unwrap();
    let k = key("r1");
    assert_eq!(
        run.submit(&k, "create", input(), 1).await.unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        run.submit(&k, "create", FollowUp { customer_id: 8 }, u64::MAX)
            .await
            .unwrap_err(),
        Error::Denied
    );
    let pending = run.submit(&k, "create", input(), u64::MAX).await.unwrap();
    let other = run
        .submit(&key("r2"), "create", input(), u64::MAX)
        .await
        .unwrap();
    let foreign = Scope::new("other", "lead", "s").unwrap();
    for (snapshot, actor, allow) in [
        (&other, reviewer(), true),
        (&pending, foreign, true),
        (&pending, reviewer(), false),
    ] {
        assert_eq!(
            run.decide(
                &k,
                snapshot,
                &actor,
                ApprovalDecision::Approve,
                |_, _, _, _| allow
            )
            .await
            .unwrap_err(),
            Error::Denied
        );
    }
    let cancel = Cancellation::default();
    assert_eq!(
        run.resume(&k, &cancel).await.unwrap().phase(),
        RunPhase::WaitingApproval
    );
    let approved = run
        .decide(
            &k,
            &pending,
            &reviewer(),
            ApprovalDecision::Approve,
            |_, _, _, _| true,
        )
        .await
        .unwrap();
    assert_eq!(
        run.decide(
            &k,
            &pending,
            &reviewer(),
            ApprovalDecision::Approve,
            |_, _, _, _| true
        )
        .await
        .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        rt.write_run(&agent, "v2", &store, &tool)
            .unwrap()
            .resume(&k, &cancel)
            .await
            .unwrap_err(),
        Error::Denied
    );
    let denied = Runtime::new(Echo).policy(|_: &Scope, _: &Action| false);
    assert_eq!(
        denied
            .write_run(&agent, "v1", &store, &tool)
            .unwrap()
            .resume(&k, &cancel)
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        run.withdraw(&k, &approved).await.unwrap().phase(),
        RunPhase::Cancelled
    );
    assert_eq!(
        run.resume(&k, &cancel).await.unwrap().phase(),
        RunPhase::Cancelled
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn timeout_after_dispatch_only_allows_lookup() {
    let store = MemoryStore::default();
    let tool = Count {
        stall: true,
        ..Default::default()
    };
    let agent = Agent::builder("sales")
        .write_tool("follow_up")
        .timeout_ms(30)
        .build()
        .unwrap();
    let rt = Runtime::new(Echo);
    let run = rt.write_run(&agent, "v1", &store, &tool).unwrap();
    let k = key("r");
    approve(&run, &k).await;
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert_eq!(
        run.resume(&k, &cancelled).await.unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
    let token = Cancellation::default();
    assert_eq!(run.resume(&k, &token).await.unwrap_err(), Error::Timeout);
    assert_eq!(
        run.resume(&k, &token).await.unwrap().phase(),
        RunPhase::Reconciling
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 1);
    assert_eq!(tool.lookups.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn models_cannot_select_approval_tools_directly() {
    let tool = Count::default();
    let store = MemoryStore::default();
    assert!(
        Agent::builder("a")
            .tool("follow_up")
            .write_tool("follow_up")
            .build()
            .is_err()
    );
    let rt = Runtime::new(Scripted(vec![Reply::Call(ToolCall {
        name: "follow_up".into(),
        id: "c".into(),
        arguments: serde_json::json!({"customer_id":7}),
    })]));
    let k = key("r");
    assert_eq!(
        rt.run(&agent(), k.scope(), "create").await.output,
        Err(Error::Denied)
    );
    assert!(matches!(
        rt.write_run(&Agent::builder("x").build().unwrap(), "v1", &store, &tool),
        Err(Error::Denied)
    ));
}

#[tokio::test]
async fn changed_snapshot_expired_approval_and_rejection_never_dispatch() {
    use toma::storage::Transition;
    let store = MemoryStore::default();
    let tool = Count::default();
    let agent = agent();
    let rt = Runtime::new(Echo);
    let run = rt.write_run(&agent, "v1", &store, &tool).unwrap();
    let k = key("r");
    let pending = run.submit(&k, "create", input(), u64::MAX).await.unwrap();
    let mut changed = pending.intent().clone();
    changed.call.arguments["customer_id"] = serde_json::json!(8);
    let different = RunState::advance(&k, None, 0, Transition::Submit(changed)).unwrap();
    assert_eq!(
        run.decide(
            &k,
            &different,
            &reviewer(),
            ApprovalDecision::Approve,
            |_, _, _, _| true
        )
        .await
        .unwrap_err(),
        Error::Conflict
    );
    run.decide(
        &k,
        &pending,
        &reviewer(),
        ApprovalDecision::Reject,
        |_, _, _, _| true,
    )
    .await
    .unwrap();
    assert_eq!(
        run.resume(&k, &Cancellation::default())
            .await
            .unwrap()
            .phase(),
        RunPhase::Rejected
    );

    let mut intent = pending.intent().clone();
    intent.expires_at_ms = 1;
    let expired = key("expired");
    store
        .commit(&expired, 0, Transition::Submit(intent))
        .await
        .unwrap();
    store
        .commit(
            &expired,
            1,
            Transition::Approve {
                actor: "lead".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        run.resume(&expired, &Cancellation::default())
            .await
            .unwrap()
            .phase(),
        RunPhase::Expired
    );

    let mut changed = pending.intent().clone();
    changed.tool_version = "v2".into();
    let old = key("old");
    store
        .commit(&old, 0, Transition::Submit(changed))
        .await
        .unwrap();
    store
        .commit(
            &old,
            1,
            Transition::Approve {
                actor: "lead".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        run.resume(&old, &Cancellation::default())
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn revocation_after_reservation_suppresses_the_write() {
    let store = MemoryStore::default();
    let tool = Count::default();
    let agent = agent();
    let rt = Runtime::new(Echo);
    let run = rt.write_run(&agent, "v1", &store, &tool).unwrap();
    let k = key("r");
    approve(&run, &k).await;
    let checks = AtomicUsize::new(0);
    let revoked = Runtime::new(Echo)
        .policy(move |_: &Scope, _: &Action| checks.fetch_add(1, Ordering::SeqCst) == 0);
    let guarded = revoked.write_run(&agent, "v1", &store, &tool).unwrap();
    assert_eq!(
        guarded
            .resume(&k, &Cancellation::default())
            .await
            .unwrap_err(),
        Error::Denied
    );
    let state = run.resume(&k, &Cancellation::default()).await.unwrap();
    assert_eq!(state.phase(), RunPhase::Reconciling);
    assert_eq!(tool.lookups.load(Ordering::SeqCst), 1);
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
}

#[path = "recovery/receipts.rs"]
mod receipts;
