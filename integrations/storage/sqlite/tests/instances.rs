use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::{
    storage::{InstanceCommand, MAX_CHECKPOINT_BYTES},
    *,
};
use toma_mock::Echo;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn key(tenant: &str) -> InstanceKey {
    InstanceKey::new(
        Scope::new(tenant, "user", "conversation").unwrap(),
        "assistant",
    )
    .unwrap()
}
fn limits() -> InstanceLimits {
    InstanceLimits {
        max_live_per_tenant: 1,
        max_depth: 0,
        max_pairs: 2,
        tree_steps: 10,
        lifetime: Duration::from_secs(300),
    }
}
fn pool(runtime: &Runtime, limits: InstanceLimits) -> InstancePool<'_> {
    let template = AgentTemplate::new(
        Agent::builder("chat").build().unwrap(),
        "v1",
        |scope, parent| scope.tenant == "org" && parent.is_none(),
    )
    .unwrap();
    InstancePool::new(runtime, limits)
        .unwrap()
        .register(template)
        .unwrap()
}

#[derive(Default)]
struct Count(Arc<AtomicUsize>);
#[async_trait]
impl ModelProvider for Count {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if let Some(Turn::User(s)) = req.history.last() {
            if s == "fail" {
                return Err(Error::Model);
            }
            if s == "huge" {
                return Ok(Reply::Final(json!("x".repeat(MAX_CHECKPOINT_BYTES))));
            }
        }
        Ok(Reply::Final(json!(req.history.len())))
    }
}

async fn lifecycle(store: &dyn InstanceStore) {
    let rt = Runtime::new(Count::default());
    let pool = pool(&rt, limits());
    let k = key("org");
    let token = Cancellation::default();
    let initial = pool.create_sleeping(store, &k, "chat", "v1").await.unwrap();
    assert_eq!(initial.phase(), InstancePhase::Sleeping);
    assert_eq!(initial.revision(), 1);
    assert_eq!(
        pool.create_sleeping(store, &k, "chat", "v1")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert!(store.load_instance(&key("other")).await.unwrap().is_none());
    assert!(matches!(
        pool.wake(store, &key("other"), 1, "x", &token).await,
        Err(Error::Denied)
    ));
    let mut revision = 1;
    for (question, result, remaining) in [
        ("PRIVATE", Ok(json!(1)), 8),
        ("fail", Err(Error::Model), 7),
        ("b", Ok(json!(3)), 5),
        ("c", Ok(json!(5)), 3),
        ("d", Ok(json!(5)), 1),
    ] {
        let wake: WakeReport = pool
            .wake(store, &k, revision, question, &token)
            .await
            .unwrap();
        assert_eq!(wake.report.output, result);
        assert_eq!(wake.state.remaining(), remaining);
        assert_eq!(wake.state.expires_at_ms(), initial.expires_at_ms());
        assert!(!format!("{:?}", wake.state).contains("PRIVATE"));
        assert!(matches!(
            pool.wake(store, &k, revision, "duplicate", &token).await,
            Err(Error::Conflict)
        ));
        revision += 2;
        assert_eq!(wake.state.revision(), revision);
    }
    let last = pool
        .wake(store, &k, revision, "over", &token)
        .await
        .unwrap();
    assert_eq!(last.report.output, Err(Error::StepLimit));
    assert_eq!(last.state.remaining(), 0);
    assert_eq!(
        last.state
            .history()
            .iter()
            .map(|p| p.user.as_str())
            .collect::<Vec<_>>(),
        ["c", "d"]
    );
    let revision = last.state.revision();
    assert!(matches!(
        pool.wake(store, &k, revision, "no", &token).await,
        Err(Error::StepLimit)
    ));
    let closed = pool.close_sleeping(store, &k, revision).await.unwrap();
    assert_eq!(closed.phase(), InstancePhase::Closed);
    assert!(closed.history().is_empty());
    assert!(matches!(
        pool.wake(store, &k, closed.revision(), "no", &token).await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        pool.create_sleeping(store, &k, "chat", "v1").await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
async fn both_stores_preserve_budget_bound_history_and_reject_replays() {
    lifecycle(&MemoryStore::default()).await;
    let dir = tempdir().unwrap();
    lifecycle(
        &SqliteStore::open(dir.path().join("instances.db"))
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn restart_restores_pinned_version_and_does_not_expand_budget() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("restart.db");
    let k = key("org");
    let token = Cancellation::default();
    {
        let rt = Runtime::new(Count::default());
        let pool = pool(&rt, limits());
        let store = SqliteStore::open(&path).await.unwrap();
        pool.create_sleeping(&store, &k, "chat", "v1")
            .await
            .unwrap();
        pool.wake(&store, &k, 1, "first", &token).await.unwrap();
    }
    let rt = Runtime::new(Count::default());
    let store = SqliteStore::open(&path).await.unwrap();
    let wrong = InstancePool::new(&rt, limits())
        .unwrap()
        .register(
            AgentTemplate::new(Agent::builder("chat").build().unwrap(), "v2", |_, _| true).unwrap(),
        )
        .unwrap();
    assert!(matches!(
        wrong.wake(&store, &k, 3, "second", &token).await,
        Err(Error::Denied)
    ));
    let strict = pool(
        &rt,
        InstanceLimits {
            max_pairs: 1,
            tree_steps: 5,
            ..limits()
        },
    );
    let second = strict.wake(&store, &k, 3, "second", &token).await.unwrap();
    assert_eq!(second.report.output, Ok(json!(3)));
    assert_eq!(second.state.remaining(), 3);
    let next = pool(&rt, limits())
        .wake(&store, &k, 5, "third", &token)
        .await
        .unwrap();
    assert_eq!(next.report.output, Ok(json!(3)));
    assert_eq!(next.state.max_pairs(), 1);
    assert_eq!(next.state.remaining(), 1);
}

#[tokio::test]
async fn two_connections_can_only_dispatch_one_turn_for_a_revision() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("race.db");
    let first = SqliteStore::open(&path).await.unwrap();
    let second = SqliteStore::open(&path).await.unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(count.clone()));
    let (a, b) = (pool(&rt, limits()), pool(&rt, limits()));
    let k = key("org");
    a.create_sleeping(&first, &k, "chat", "v1").await.unwrap();
    let token = Cancellation::default();
    let (x, y) = tokio::join!(
        a.wake(&first, &k, 1, "a", &token),
        b.wake(&second, &k, 1, "b", &token)
    );
    assert!(matches!(
        (x, y),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(
        first.load_instance(&k).await.unwrap().unwrap().revision(),
        3
    );
}

#[tokio::test]
async fn revocation_cancellation_and_absolute_expiry_prevent_claim() {
    let rt = Runtime::new(Echo);
    let allow = Arc::new(AtomicBool::new(true));
    let flag = allow.clone();
    let pool = InstancePool::new(&rt, limits())
        .unwrap()
        .register(
            AgentTemplate::new(
                Agent::builder("chat").build().unwrap(),
                "v1",
                move |_, _| flag.load(Ordering::Relaxed),
            )
            .unwrap(),
        )
        .unwrap();
    let store = MemoryStore::default();
    let k = key("org");
    pool.create_sleeping(&store, &k, "chat", "v1")
        .await
        .unwrap();
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        pool.wake(&store, &k, 1, "stop", &cancelled).await,
        Err(Error::Cancelled)
    ));
    let token = Cancellation::default();
    allow.store(false, Ordering::Relaxed);
    assert!(matches!(
        pool.wake(&store, &k, 1, "no", &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(
        store.load_instance(&k).await.unwrap().unwrap().revision(),
        1
    );
    allow.store(true, Ordering::Relaxed);
    let expired = key("expired");
    store
        .change_instance(
            &expired,
            0,
            InstanceCommand::Create {
                name: "chat".into(),
                version: "v1".into(),
                expires_at_ms: 1,
                steps: 4,
                max_pairs: 1,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        pool.wake(&store, &expired, 1, "late", &token).await,
        Err(Error::Timeout)
    ));
}

#[tokio::test]
async fn interrupted_claim_is_never_stolen_or_silently_replayed() {
    let k = key("org");
    let dir = tempdir().unwrap();
    let path = dir.path().join("interrupted.db");
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    {
        let store = SqliteStore::open(&path).await.unwrap();
        pool.create_sleeping(&store, &k, "chat", "v1")
            .await
            .unwrap();
        store
            .change_instance(&k, 1, InstanceCommand::Claim)
            .await
            .unwrap();
    }
    let store = SqliteStore::open(&path).await.unwrap();
    assert!(matches!(
        pool.wake(&store, &k, 2, "retry", &Cancellation::default())
            .await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(
        pool.close_sleeping(&store, &k, 2).await.unwrap_err(),
        Error::InvalidTransition
    );
    let state = store.load_instance(&k).await.unwrap().unwrap();
    assert_eq!(state.phase(), InstancePhase::Processing);
    assert_eq!(state.revision(), 2);
}

#[tokio::test]
async fn oversized_success_is_not_delivered_but_steps_are_accounted() {
    let rt = Runtime::new(Count::default());
    let pool = pool(&rt, limits());
    let k = key("org");
    let store = MemoryStore::default();
    pool.create_sleeping(&store, &k, "chat", "v1")
        .await
        .unwrap();
    assert!(matches!(
        pool.wake(&store, &k, 1, "huge", &Cancellation::default())
            .await,
        Err(Error::ContextLimit)
    ));
    let state = store.load_instance(&k).await.unwrap().unwrap();
    assert_eq!(state.remaining(), 8);
    assert!(state.history().is_empty());
    assert_eq!(state.phase(), InstancePhase::Sleeping);
}

#[path = "instances/inbox.rs"]
mod inbox;

#[path = "instances/review.rs"]
mod review;

#[path = "instances/discovery.rs"]
mod discovery;

#[path = "instances/batch.rs"]
mod batch;

#[path = "instances/worker.rs"]
mod worker;

#[path = "instances/outbox.rs"]
mod outbox;
