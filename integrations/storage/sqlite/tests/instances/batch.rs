use super::*;
use tokio::{sync::Semaphore, time::timeout};

async fn seed(
    pool: &InstancePool<'_>,
    store: &dyn InstanceStore,
    inputs: &[&str],
) -> Vec<InstanceKey> {
    let mut keys = vec![];
    for (i, input) in inputs.iter().enumerate() {
        let k = InstanceKey::new(key("org").scope().clone(), &format!("agent-{i}")).unwrap();
        pool.create_sleeping(store, &k, "chat", "v1").await.unwrap();
        pool.enqueue_event(store, &k, 1, "e", input).await.unwrap();
        keys.push(k);
    }
    keys
}

#[tokio::test]
async fn a_batch_is_one_bounded_page_and_failures_are_independent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let keys = seed(&worker, &store, &["fail", "huge", "ok", "last"]).await;
    let scope = keys[0].scope();
    let token = Cancellation::default();
    for (scan, parallel) in [(0, 1), (1, 0), (1, 65), (65, 1)] {
        assert!(matches!(
            worker
                .dispatch_batch(&store, scope, None, scan, parallel, &token)
                .await,
            Err(Error::InvalidInput)
        ));
    }
    let stop = Cancellation::default();
    stop.cancel();
    assert!(matches!(
        worker
            .dispatch_batch(&store, scope, None, 3, 1, &stop)
            .await,
        Err(Error::Cancelled)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let first = worker
        .dispatch_batch(&store, scope, None, 3, 1, &token)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 3);
    assert!(!first.cancelled && first.next.is_some());
    assert_eq!(
        first.items[0].result.as_ref().unwrap().run_result,
        Err(Error::Model)
    );
    assert!(matches!(first.items[1].result, Err(Error::ContextLimit)));
    assert_eq!(first.items[2].result.as_ref().unwrap().run_result, Ok(()));
    assert_eq!(first.items[2].result.as_ref().unwrap().revision, 4);
    for (k, expected) in keys.iter().zip([
        DeliveryStatus::Failed,
        DeliveryStatus::Failed,
        DeliveryStatus::Completed,
        DeliveryStatus::Queued,
    ]) {
        assert_eq!(
            store
                .load_instance(k)
                .await
                .unwrap()
                .unwrap()
                .delivery_status("e"),
            Some(expected)
        );
    }
    let next = worker
        .dispatch_batch(&store, scope, first.next.as_ref(), 3, 1, &token)
        .await
        .unwrap();
    assert!(next.next.is_none());
    assert_eq!(next.items.len(), 1);
    assert!(next.items[0].event.key == keys[3]);
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

struct Gate {
    started: Arc<Semaphore>,
    release: Arc<Semaphore>,
}
#[async_trait]
impl ModelProvider for Gate {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        self.started.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        Ok(Reply::Final(json!("done")))
    }
}

#[tokio::test]
async fn parallel_limit_is_capped_by_the_pool_and_cancellation_drains_claims() {
    for (quota, parallel) in [(2, 4), (4, 2)] {
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let rt = Runtime::new(Gate {
            started: started.clone(),
            release: release.clone(),
        });
        let worker = pool(
            &rt,
            InstanceLimits {
                max_live_per_tenant: quota,
                ..limits()
            },
        );
        let store = MemoryStore::default();
        let keys = seed(&worker, &store, &["a", "b", "c", "d"]).await;
        let scope = keys[0].scope();
        let stop = Cancellation::default();
        let batch = worker.dispatch_batch(&store, scope, None, 3, parallel, &stop);
        fn require_send<T: Send>(_: &T) {}
        require_send(&batch);
        let (report, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(batch, async {
                started.acquire_many(2).await.unwrap().forget();
                assert_eq!(started.available_permits(), 0);
                stop.cancel();
            })
        })
        .await
        .unwrap();
        let report = report.unwrap();
        assert!(report.cancelled && report.next.is_none());
        assert_eq!(report.items.len(), 2);
        for item in report.items {
            assert_eq!(item.result.unwrap().run_result, Err(Error::Cancelled));
        }
        let mut statuses = vec![];
        for k in &keys {
            statuses.push(
                store
                    .load_instance(k)
                    .await
                    .unwrap()
                    .unwrap()
                    .delivery_status("e")
                    .unwrap(),
            );
        }
        assert_eq!(
            statuses
                .iter()
                .filter(|s| **s == DeliveryStatus::Failed)
                .count(),
            2
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|s| **s == DeliveryStatus::Queued)
                .count(),
            2
        );
        let handles: Vec<_> = (0..quota)
            .map(|_| worker.spawn(scope.clone(), "chat", "v1").unwrap())
            .collect();
        drop(handles);
        release.add_permits(2);
        let resumed = worker
            .dispatch_batch(&store, scope, None, 4, parallel, &Cancellation::default())
            .await
            .unwrap();
        assert_eq!(resumed.items.len(), 2);
        assert!(
            resumed
                .items
                .into_iter()
                .all(|item| item.result.unwrap().run_result.is_ok())
        );
    }
}

#[tokio::test]
async fn occupied_quota_leaves_candidates_queued_for_an_explicit_retry() {
    let rt = Runtime::new(Echo);
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let keys = seed(&worker, &store, &["a"]).await;
    let scope = keys[0].scope();
    let token = Cancellation::default();
    let occupied = worker.spawn(scope.clone(), "chat", "v1").unwrap();
    let busy = worker
        .dispatch_batch(&store, scope, None, 4, 1, &token)
        .await
        .unwrap();
    assert!(matches!(busy.items[0].result, Err(Error::Full)));
    assert_eq!(
        store
            .load_instance(&keys[0])
            .await
            .unwrap()
            .unwrap()
            .revision(),
        2
    );
    drop(occupied);
    let retry = worker
        .dispatch_batch(&store, scope, None, 4, 1, &token)
        .await
        .unwrap();
    assert_eq!(retry.items[0].result.as_ref().unwrap().run_result, Ok(()));
}

#[tokio::test]
async fn overlapping_sqlite_batches_cannot_dispatch_any_event_twice() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("batch.db");
    let left = SqliteStore::open(&path).await.unwrap();
    let right = SqliteStore::open(&path).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let (a, b) = (pool(&rt, limits()), pool(&rt, limits()));
    let keys = seed(&a, &left, &["one", "two", "three"]).await;
    let scope = keys[0].scope();
    let token = Cancellation::default();
    let (x, y) = tokio::join!(
        a.dispatch_batch(&left, scope, None, 3, 1, &token),
        b.dispatch_batch(&right, scope, None, 3, 1, &token)
    );
    let mut delivered = 0;
    for item in x.unwrap().items.into_iter().chain(y.unwrap().items) {
        match item.result {
            Ok(saved) => {
                assert_eq!(saved.run_result, Ok(()));
                delivered += 1;
            }
            Err(Error::Conflict) => {}
            Err(e) => panic!("unexpected delivery failure {e:?}"),
        }
    }
    assert_eq!(delivered, 3);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let db = SqliteStore::open(&path).await.unwrap();
    assert!(
        a.dispatch_batch(&db, scope, None, 3, 1, &token)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    for k in &keys {
        let state = db.load_instance(k).await.unwrap().unwrap();
        assert_eq!(state.revision(), 4);
        assert_eq!(state.delivery_status("e"), Some(DeliveryStatus::Completed));
    }
}

#[tokio::test]
async fn worker_correlates_redacted_runs_without_exposing_the_durable_event_key() {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let records = events.clone();
    let rt = Runtime::new(Count::default()).audit(
        |scope, run_id| {
            assert_eq!(scope.tenant, "org");
            AuditContext::new(12, 13, 14, 15, run_id).ok()
        },
        move |audit| records.lock().unwrap().push(audit),
    );
    let pool = pool(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 2,
            ..limits()
        },
    );
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("audit.db"))
        .await
        .unwrap();
    let scope = key("org").scope().clone();
    let (inbox, mut worker) = pool.event_worker(&db, scope.clone(), 8, 2).unwrap();
    for (id, question) in [
        ("private-instance-1", "private-prompt"),
        ("private-instance-2", "fail"),
    ] {
        let k = InstanceKey::new(scope.clone(), id).unwrap();
        pool.create_sleeping(&inbox, &k, "chat", "v1")
            .await
            .unwrap();
        pool.enqueue_event(&inbox, &k, 1, "private-notification", question)
            .await
            .unwrap();
    }
    let batch = worker
        .next_batch(&Cancellation::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.items.len(), 2);
    let audit = events.lock().unwrap();
    let mut ids = std::collections::HashSet::new();
    for item in batch.items {
        let saved = item.result.unwrap();
        assert!(ids.insert(saved.run_id));
        let expected = if item.event.key.id() == "private-instance-1" {
            RunStatus::Completed
        } else {
            RunStatus::Failed
        };
        assert_eq!(saved.run_result.is_ok(), expected == RunStatus::Completed);
        let run = audit
            .iter()
            .filter(|e| e.run_id == saved.run_id)
            .collect::<Vec<_>>();
        assert_eq!(run.first().unwrap().kind, AuditKind::Started);
        assert_eq!(
            run.last().unwrap().kind,
            AuditKind::Ended { status: expected }
        );
        for (i, record) in run.iter().enumerate() {
            assert_eq!(record.context.operation.get(), saved.run_id);
            assert_eq!(record.sequence, i as u64);
        }
    }
    assert!(!serde_json::to_string(&*audit).unwrap().contains("private-"));
}
