use super::*;
use tokio::time::timeout;

async fn next(worker: &mut EventWorker<'_>) -> BatchReport {
    let token = Cancellation::default();
    timeout(Duration::from_secs(5), worker.next_batch(&token))
        .await
        .expect("worker missed a notification")
        .unwrap()
        .unwrap()
}

// Poll exactly once while idle, without relying on sleeps or wall-clock races.
async fn assert_idle(worker: &mut EventWorker<'_>) {
    let token = Cancellation::default();
    tokio::select! {
        biased;
        _ = worker.next_batch(&token) => panic!("unexpected scan"),
        _ = std::future::ready(()) => {}
    }
}

async fn contract(store: &dyn InstanceIndex) {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let pool = pool(&rt, limits());
    let k = key("org");
    let scope = k.scope().clone();
    let (inbox, mut worker) = pool.event_worker(store, scope.clone(), 8, 1).unwrap();
    let other = InstanceKey::new(scope.clone(), "other").unwrap();
    let foreign = InstanceKey::new(
        Scope::new("org", "peer", "conversation").unwrap(),
        "assistant",
    )
    .unwrap();
    for other_scope in [
        key("other"),
        foreign,
        InstanceKey::new(Scope::new("org", "user", "different").unwrap(), "assistant").unwrap(),
    ] {
        assert_eq!(
            inbox.load_instance(&other_scope).await.unwrap_err(),
            Error::Denied
        );
        assert_eq!(
            pool.create_sleeping(&inbox, &other_scope, "chat", "v1")
                .await
                .unwrap_err(),
            Error::Denied
        );
        assert!(store.load_instance(&other_scope).await.unwrap().is_none());
    }
    assert!(next(&mut worker).await.items.is_empty());
    pool.create_sleeping(&inbox, &k, "chat", "v1")
        .await
        .unwrap();
    pool.create_sleeping(&inbox, &other, "chat", "v1")
        .await
        .unwrap();
    assert_eq!(
        pool.enqueue_event(&inbox, &k, 9, "e", "wrong")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_idle(&mut worker).await;
    let producer = inbox.clone();
    pool.enqueue_event(&inbox, &k, 1, "e", "first")
        .await
        .unwrap();
    pool.enqueue_event(&producer, &other, 1, "e", "second")
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let report = next(&mut worker).await;
    assert_eq!(report.items.len(), 2);
    assert!(
        report
            .items
            .into_iter()
            .all(|v| v.result.unwrap().run_result.is_ok())
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        pool.enqueue_event(&inbox, &k, 4, "e", "again")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_idle(&mut worker).await;
    drop(inbox);
    pool.enqueue_event(&producer, &k, 4, "e2", "third")
        .await
        .unwrap();
    drop(producer);
    assert_eq!(next(&mut worker).await.items.len(), 1);
    assert!(
        worker
            .next_batch(&Cancellation::default())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn committed_writes_wake_one_scoped_scan_and_shutdown_drains_producers() {
    contract(&MemoryStore::default()).await;
    let dir = tempdir().unwrap();
    contract(&SqliteStore::open(dir.path().join("wake.db")).await.unwrap()).await;
}

#[tokio::test]
async fn insertion_behind_a_live_cursor_is_picked_up_in_the_next_pass() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let z = InstanceKey::new(k.scope().clone(), "z").unwrap();
    pool.create_sleeping(&store, &k, "chat", "v1")
        .await
        .unwrap();
    pool.create_sleeping(&store, &z, "chat", "v1")
        .await
        .unwrap();
    pool.enqueue_event(&store, &z, 1, "late", "z")
        .await
        .unwrap();
    let (inbox, mut worker) = pool.event_worker(&store, k.scope().clone(), 1, 1).unwrap();
    let empty = next(&mut worker).await;
    assert!(empty.items.is_empty() && empty.next.is_some());
    pool.enqueue_event(&inbox, &k, 1, "early", "a")
        .await
        .unwrap();
    let end = next(&mut worker).await;
    assert_eq!(end.items[0].event.event_id, "late");
    assert!(end.next.is_none());
    let restart = next(&mut worker).await;
    assert_eq!(restart.items[0].event.event_id, "early");
    assert!(restart.next.is_some());
    assert!(next(&mut worker).await.items.is_empty());
    assert_idle(&mut worker).await;
}

#[tokio::test]
async fn offline_consumer_does_not_change_commit_outcome_and_reopen_finds_the_event() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("offline.db");
    let k = key("org");
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    {
        let store = SqliteStore::open(&path).await.unwrap();
        let (inbox, worker) = pool.event_worker(&store, k.scope().clone(), 1, 1).unwrap();
        pool.create_sleeping(&inbox, &k, "chat", "v1")
            .await
            .unwrap();
        drop(worker);
        assert!(inbox.is_closed());
        assert_eq!(inbox.request_scan(), Err(Error::Unavailable));
        let saved = pool
            .enqueue_event(&inbox, &k, 1, "e", "hello")
            .await
            .unwrap();
        assert_eq!(saved.delivery_status("e"), Some(DeliveryStatus::Queued));
    }
    let store = SqliteStore::open(&path).await.unwrap();
    let (_inbox, mut worker) = pool.event_worker(&store, k.scope().clone(), 1, 1).unwrap();
    let report = next(&mut worker).await;
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].result.as_ref().unwrap().revision, 4);
    assert_eq!(
        store
            .load_instance(&k)
            .await
            .unwrap()
            .unwrap()
            .delivery_status("e"),
        Some(DeliveryStatus::Completed)
    );
    assert_idle(&mut worker).await;
}

#[tokio::test]
async fn cancellation_preserves_work_and_capacity_failures_do_not_spin() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let scope = k.scope().clone();
    for (scan, parallel) in [(0, 1), (1, 0), (65, 1), (1, 65)] {
        assert!(matches!(
            pool.event_worker(&store, scope.clone(), scan, parallel),
            Err(Error::InvalidInput)
        ));
    }
    let (inbox, mut worker) = pool.event_worker(&store, scope.clone(), 1, 1).unwrap();
    pool.create_sleeping(&inbox, &k, "chat", "v1")
        .await
        .unwrap();
    pool.enqueue_event(&inbox, &k, 1, "e", "pending")
        .await
        .unwrap();
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        worker.next_batch(&cancelled).await,
        Err(Error::Cancelled)
    ));
    let occupant = pool.spawn(scope, "chat", "v1").unwrap();
    assert!(matches!(
        next(&mut worker).await.items[0].result,
        Err(Error::Full)
    ));
    drop(occupant);
    assert_idle(&mut worker).await;
    assert_eq!(
        store.load_instance(&k).await.unwrap().unwrap().phase(),
        InstancePhase::Queued
    );
    inbox.request_scan().unwrap();
    assert!(next(&mut worker).await.items[0].result.is_ok());
    assert_idle(&mut worker).await;
}

#[tokio::test]
async fn a_waiting_worker_wakes_on_commit_and_can_stop_without_polling() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let (inbox, mut worker) = pool.event_worker(&store, k.scope().clone(), 4, 1).unwrap();
    pool.create_sleeping(&inbox, &k, "chat", "v1")
        .await
        .unwrap();
    assert!(next(&mut worker).await.items.is_empty());
    let token = Cancellation::default();
    let (report, ()) = tokio::join!(biased;
        next(&mut worker),
        async {
            tokio::task::yield_now().await;
            pool.enqueue_event(&inbox,&k,1,"e","new").await.unwrap();
        }
    );
    assert_eq!(report.items[0].result.as_ref().unwrap().run_result, Ok(()));
    let (stopped, ()) = tokio::join!(biased; worker.next_batch(&token), async { token.cancel(); });
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert_idle(&mut worker).await;
}

struct BlockFirst(Arc<tokio::sync::Notify>);
#[async_trait]
impl ModelProvider for BlockFirst {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        if matches!(req.history.last(),Some(Turn::User(input)) if input=="block") {
            self.0.notify_one();
            return std::future::pending().await;
        }
        Ok(Reply::Final(json!("ok")))
    }
}

#[tokio::test]
async fn cancellation_mid_page_rescans_unclaimed_events_with_a_new_token() {
    let started = Arc::new(tokio::sync::Notify::new());
    let rt = Runtime::new(BlockFirst(started.clone()));
    let pool = pool(&rt, limits());
    let store = MemoryStore::default();
    let scope = key("org").scope().clone();
    let (inbox, mut worker) = pool.event_worker(&store, scope.clone(), 2, 1).unwrap();
    for (id, body) in [("a", "block"), ("b", "later")] {
        let k = InstanceKey::new(scope.clone(), id).unwrap();
        pool.create_sleeping(&inbox, &k, "chat", "v1")
            .await
            .unwrap();
        pool.enqueue_event(&inbox, &k, 1, id, body).await.unwrap();
    }
    let stop = Cancellation::default();
    let (report, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(worker.next_batch(&stop), async {
            started.notified().await;
            stop.cancel();
        })
    })
    .await
    .unwrap();
    let report = report.unwrap().unwrap();
    assert!(report.cancelled);
    assert_eq!(report.items.len(), 1);
    assert_eq!(
        report.items[0].result.as_ref().unwrap().run_result,
        Err(Error::Cancelled)
    );
    let resumed = next(&mut worker).await;
    assert_eq!(resumed.items.len(), 1);
    assert_eq!(resumed.items[0].event.event_id, "b");
    assert!(resumed.items[0].result.as_ref().unwrap().run_result.is_ok());
    assert_idle(&mut worker).await;
}

#[tokio::test]
async fn raw_store_changes_need_a_signal_and_never_skip_current_authorization() {
    let allowed = Arc::new(AtomicBool::new(true));
    let flag = allowed.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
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
    let dir = tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let store = SqliteStore::open(&path).await.unwrap();
    let writer = SqliteStore::open(&path).await.unwrap();
    let k = key("org");
    let (inbox, mut worker) = pool.event_worker(&store, k.scope().clone(), 2, 1).unwrap();
    assert!(next(&mut worker).await.items.is_empty());
    pool.create_sleeping(&writer, &k, "chat", "v1")
        .await
        .unwrap();
    pool.enqueue_event(&writer, &k, 1, "e", "new")
        .await
        .unwrap();
    assert_idle(&mut worker).await;
    allowed.store(false, Ordering::Relaxed);
    inbox.request_scan().unwrap();
    assert!(next(&mut worker).await.items.is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    allowed.store(true, Ordering::Relaxed);
    inbox.request_scan().unwrap();
    assert_eq!(next(&mut worker).await.items.len(), 1);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
