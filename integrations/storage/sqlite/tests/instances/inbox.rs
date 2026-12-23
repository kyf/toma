use super::*;
use storage::{MAX_EVENT_BYTES, MAX_EVENT_IDS};
use tokio::sync::Notify;

async fn contract(store: &dyn InstanceStore) {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let pool = pool(&rt, limits());
    let k = key("org");
    let token = Cancellation::default();
    let first = pool.create_sleeping(store, &k, "chat", "v1").await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(&first.encode().unwrap()).unwrap();
    assert_eq!(v1["format"], 1);
    assert!(v1.get("pending").is_none() && v1.get("receipts").is_none());
    assert_eq!(
        pool.enqueue_event(store, &key("other"), 1, "id", "body")
            .await
            .unwrap_err(),
        Error::Denied
    );
    for (id, body) in [
        (" ", "a"),
        ("bad\nkey", "a"),
        ("id", &"a".repeat(MAX_EVENT_BYTES + 1)[..]),
    ] {
        assert_eq!(
            pool.enqueue_event(store, &k, 1, id, body)
                .await
                .unwrap_err(),
            Error::InvalidInput
        );
    }
    let queued = pool
        .enqueue_event(store, &k, 1, "private-id", "private-text")
        .await
        .unwrap();
    assert_eq!(queued.phase(), InstancePhase::Queued);
    assert_eq!(queued.revision(), 2);
    assert_eq!(queued.remaining(), first.remaining());
    assert_eq!(queued.pending_event(), Some(("private-id", "private-text")));
    assert_eq!(
        queued.delivery_status("private-id"),
        Some(DeliveryStatus::Queued)
    );
    assert!(!format!("{queued:?}").contains("private"));
    for (id, body, error) in [
        ("private-id", "private-text", Error::Conflict),
        ("private-id", "changed", Error::Conflict),
        ("other", "body", Error::Full),
    ] {
        assert_eq!(
            pool.enqueue_event(store, &k, 2, id, body)
                .await
                .unwrap_err(),
            error
        );
    }
    assert!(matches!(
        pool.wake(store, &k, 2, "skip", &token).await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        pool.deliver_event(store, &k, 2, "other", &token).await,
        Err(Error::Conflict)
    ));
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        pool.deliver_event(store, &k, 2, "private-id", &cancelled)
            .await,
        Err(Error::Cancelled)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let done = pool
        .deliver_event(store, &k, 2, "private-id", &token)
        .await
        .unwrap();
    assert_eq!(done.report.output, Ok(json!(1)));
    assert_eq!(done.state.revision(), 4);
    assert_eq!(done.state.phase(), InstancePhase::Sleeping);
    assert_eq!(
        done.state.delivery_status("private-id"),
        Some(DeliveryStatus::Completed)
    );
    assert_eq!(done.state.history()[0].user, "private-text");
    assert_eq!(done.state.pending_event(), None);
    pool.enqueue_event(store, &k, 4, "bad", "fail")
        .await
        .unwrap();
    let failed = pool
        .deliver_event(store, &k, 5, "bad", &token)
        .await
        .unwrap();
    assert_eq!(failed.report.output, Err(Error::Model));
    assert_eq!(
        failed.state.delivery_status("bad"),
        Some(DeliveryStatus::Failed)
    );
    assert_eq!(failed.state.history().len(), 1);
    assert_eq!(failed.state.remaining(), 7);
    assert!(failed.state.pending_event().is_none());
    let direct = pool.wake(store, &k, 7, "direct", &token).await.unwrap();
    assert_eq!(direct.report.output, Ok(json!(3)));
    for id in ["private-id", "bad"] {
        assert_eq!(
            pool.enqueue_event(store, &k, 9, id, "retry")
                .await
                .unwrap_err(),
            Error::Conflict
        );
    }
    pool.enqueue_event(store, &k, 9, "cancel", "removed")
        .await
        .unwrap();
    let closed = pool.close_sleeping(store, &k, 10).await.unwrap();
    assert_eq!(closed.phase(), InstancePhase::Closed);
    assert_eq!(
        closed.delivery_status("cancel"),
        Some(DeliveryStatus::Withdrawn)
    );
    assert_eq!(
        closed.delivery_status("private-id"),
        Some(DeliveryStatus::Completed)
    );
    assert_eq!(closed.delivery_status("other"), None);
    assert!(closed.pending_event().is_none() && closed.history().is_empty());
    assert!(
        !String::from_utf8(closed.encode().unwrap())
            .unwrap()
            .contains("removed")
    );
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn both_stores_enforce_stable_ids_backpressure_and_terminal_receipts() {
    contract(&MemoryStore::default()).await;
    let dir = tempdir().unwrap();
    contract(
        &SqliteStore::open(dir.path().join("inbox.db"))
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn reopening_and_racing_two_consumers_runs_the_stored_input_once() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("race.db");
    let k = key("org");
    {
        let rt = Runtime::new(Echo);
        let creator = pool(&rt, limits());
        let store = SqliteStore::open(&path).await.unwrap();
        creator
            .create_sleeping(&store, &k, "chat", "v1")
            .await
            .unwrap();
        creator
            .enqueue_event(&store, &k, 1, "e1", "stored")
            .await
            .unwrap();
    }
    let a = SqliteStore::open(&path).await.unwrap();
    let b = SqliteStore::open(&path).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let (left, right) = (pool(&rt, limits()), pool(&rt, limits()));
    let token = Cancellation::default();
    let results = tokio::join!(
        left.deliver_event(&a, &k, 2, "e1", &token),
        right.deliver_event(&b, &k, 2, "e1", &token)
    );
    assert!(matches!(
        results,
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    let saved = SqliteStore::open(&path).await.unwrap();
    let state = saved.load_instance(&k).await.unwrap().unwrap();
    assert_eq!(state.revision(), 4);
    assert_eq!(state.history()[0].user, "stored");
    assert_eq!(state.delivery_status("e1"), Some(DeliveryStatus::Completed));
    assert_eq!(
        left.enqueue_event(&saved, &k, 4, "e1", "replayed")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

struct Blocked(Arc<Notify>);
#[async_trait]
impl ModelProvider for Blocked {
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn dropping_delivery_inside_model_leaves_processing_without_replay() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("interrupted.db");
    let k = key("org");
    let token = Cancellation::default();
    {
        let started = Arc::new(Notify::new());
        let rt = Runtime::new(Blocked(started.clone()));
        let worker = pool(&rt, limits());
        let store = SqliteStore::open(&path).await.unwrap();
        worker
            .create_sleeping(&store, &k, "chat", "v1")
            .await
            .unwrap();
        worker
            .enqueue_event(&store, &k, 1, "e1", "once")
            .await
            .unwrap();
        tokio::select! {
            _ = worker.deliver_event(&store,&k,2,"e1",&token) => panic!("model returned"),
            _ = started.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("model never started"),
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let worker = pool(&rt, limits());
    let store = SqliteStore::open(&path).await.unwrap();
    let stuck = store.load_instance(&k).await.unwrap().unwrap();
    assert_eq!(
        stuck.delivery_status("e1"),
        Some(DeliveryStatus::Processing)
    );
    assert_eq!(stuck.revision(), 3);
    assert!(matches!(
        worker.deliver_event(&store, &k, 3, "e1", &token).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(
        worker
            .enqueue_event(&store, &k, 3, "e1", "retry")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        worker.close_sleeping(&store, &k, 3).await.unwrap_err(),
        Error::InvalidTransition
    );
    // The blocked task was dropped before this store reopened. This mock never
    // reached an external service, so the fixture can attest to both facts.
    let reviewer = Scope::new("org", "operator", "review").unwrap();
    let closed = worker
        .close_interrupted(
            &store,
            &k,
            &stuck,
            &reviewer,
            "incident-1",
            |actor, target, state, evidence| {
                actor == &reviewer && target == &k && state == &stuck && evidence == "incident-1"
            },
        )
        .await
        .unwrap();
    assert_eq!(
        closed.delivery_status("e1"),
        Some(DeliveryStatus::Interrupted)
    );
    assert_eq!(closed.interruption_review().unwrap().claimed_revision, 3);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn delivery_rechecks_scope_template_expiration_and_output_limit() {
    let rt = Runtime::new(Count::default());
    let allowed = pool(&rt, limits());
    let k = key("org");
    let token = Cancellation::default();
    let store = MemoryStore::default();
    allowed
        .create_sleeping(&store, &k, "chat", "v1")
        .await
        .unwrap();
    for (version, auth) in [("v1", false), ("v2", true)] {
        let denied = InstancePool::new(&rt, limits())
            .unwrap()
            .register(
                AgentTemplate::new(
                    Agent::builder("chat").build().unwrap(),
                    version,
                    move |_, _| auth,
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            denied
                .enqueue_event(&store, &k, 1, "e1", "huge")
                .await
                .unwrap_err(),
            Error::Denied
        );
    }
    allowed
        .enqueue_event(&store, &k, 1, "e1", "huge")
        .await
        .unwrap();
    let revoked = InstancePool::new(&rt, limits())
        .unwrap()
        .register(
            AgentTemplate::new(Agent::builder("chat").build().unwrap(), "v1", |_, _| false)
                .unwrap(),
        )
        .unwrap();
    assert!(matches!(
        revoked.deliver_event(&store, &k, 2, "e1", &token).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        allowed.deliver_event(&store, &k, 2, "e1", &token).await,
        Err(Error::ContextLimit)
    ));
    let state = store.load_instance(&k).await.unwrap().unwrap();
    assert_eq!(state.delivery_status("e1"), Some(DeliveryStatus::Failed));
    assert_eq!(state.remaining(), 8);
    assert!(state.history().is_empty());
    let expired = InstanceKey::new(k.scope().clone(), "expired").unwrap();
    store
        .change_instance(
            &expired,
            0,
            InstanceCommand::Create {
                name: "chat".into(),
                version: "v1".into(),
                expires_at_ms: 1,
                steps: 5,
                max_pairs: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        allowed
            .enqueue_event(&store, &expired, 1, "e", "late")
            .await
            .unwrap_err(),
        Error::Timeout
    );
    store
        .change_instance(&expired, 1, InstanceCommand::enqueue("e", "late").unwrap())
        .await
        .unwrap();
    assert!(matches!(
        allowed
            .deliver_event(&store, &expired, 2, "e", &token)
            .await,
        Err(Error::Timeout)
    ));
    assert_eq!(
        store
            .load_instance(&expired)
            .await
            .unwrap()
            .unwrap()
            .revision(),
        2
    );
}
fn legacy_snapshot(k: &InstanceKey) -> serde_json::Value {
    json!({
        "format":1, "key":k.encoded().unwrap(), "name":"chat", "version":"v1",
        "expires_at_ms":1000, "remaining":9, "revision":3, "max_pairs":2,
        "phase":"Sleeping", "history":[{"user":"first","answer":"ok"}]
    })
}

#[test]
fn upgrades_v1_on_first_enqueue_and_rejects_forged_v2_transitions() {
    let k = key("org");
    let decode =
        |doc: &serde_json::Value| InstanceState::decode(&k, &serde_json::to_vec(doc).unwrap());
    let legacy = legacy_snapshot(&k);
    let first = decode(&legacy).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&first.encode().unwrap()).unwrap(),
        legacy
    );
    let queued = InstanceState::advance(
        &k,
        Some(&first),
        3,
        InstanceCommand::enqueue("e1", "true input").unwrap(),
    )
    .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&queued.encode().unwrap()).unwrap();
    assert_eq!(doc["format"], 2);
    for (field, forged) in [
        ("format", json!(1)),
        ("revision", json!(1)),
        ("revision", json!(2)),
        ("pending", json!(null)),
        ("pending", json!({"id":"","input":"other"})),
        ("phase", json!("Sleeping")),
        ("future", json!(true)),
    ] {
        let mut bad = doc.clone();
        bad[field] = forged;
        assert_eq!(decode(&bad).unwrap_err(), Error::Storage);
    }
    let processing = InstanceState::advance(
        &k,
        Some(&queued),
        4,
        InstanceCommand::ClaimEvent { id: "e1".into() },
    )
    .unwrap();
    let swapped = InstanceCommand::Park {
        remaining: 7,
        max_pairs: 2,
        exchange: Some(storage::Exchange {
            user: "other".into(),
            answer: json!("ok"),
        }),
    };
    assert_eq!(
        InstanceState::advance(&k, Some(&processing), 5, swapped).unwrap_err(),
        Error::InvalidTransition
    );
    let mut substituted = doc.clone();
    substituted["pending"]["input"] = json!("changed");
    assert!(!processing.is_claim_of(&decode(&substituted).unwrap()));
    for receipts in [
        json!([{"id":"e1","status":"Failed"}]),
        json!([{"id":"old","status":"Queued"}]),
        json!([{"id":"old","status":"Withdrawn"}]),
        json!([{"id":"old","status":"Completed"},{"id":"old","status":"Failed"}]),
    ] {
        let mut bad = doc.clone();
        bad["revision"] = json!(4 + 3 * receipts.as_array().unwrap().len());
        bad["receipts"] = receipts;
        assert_eq!(decode(&bad).unwrap_err(), Error::Storage);
    }
}

#[test]
fn receipt_capacity_rejects_new_ids_without_evicting_old_ones() {
    let k = key("org");
    let mut doc = legacy_snapshot(&k);
    doc["format"] = json!(2);
    doc["revision"] = json!(3 + 3 * MAX_EVENT_IDS);
    doc["receipts"] = json!(
        (0..MAX_EVENT_IDS)
            .map(|n| json!({"id":n.to_string(),"status":"Failed"}))
            .collect::<Vec<_>>()
    );
    let full = InstanceState::decode(&k, &serde_json::to_vec(&doc).unwrap()).unwrap();
    for (id, error) in [("new", Error::Full), ("0", Error::Conflict)] {
        assert_eq!(
            InstanceState::advance(
                &k,
                Some(&full),
                full.revision(),
                InstanceCommand::enqueue(id, "body").unwrap()
            )
            .unwrap_err(),
            error
        );
    }
    assert_eq!(full.delivery_status("0"), Some(DeliveryStatus::Failed));
    doc["receipts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"extra","status":"Failed"}));
    doc["revision"] = json!(6 + 3 * MAX_EVENT_IDS);
    assert_eq!(
        InstanceState::decode(&k, &serde_json::to_vec(&doc).unwrap()).unwrap_err(),
        Error::Storage
    );
}
