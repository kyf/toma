use super::*;
use storage::MAX_EVENT_IDS;
use tokio::sync::Notify;

#[tokio::test]
async fn stable_ids_backpressure_and_terminal_receipts() {
    let dir = tempdir().unwrap();
    mailbox::inbox(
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

#[tokio::test]
async fn reopening_oversized_sleeping_or_queued_records_fails_without_writes_or_dispatch()
-> Result<()> {
    for (queued, reserve) in [(false, 64), (true, 256)] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("capacity.db");
        let k = key("org");
        let token = Cancellation::default();
        let runtime = Runtime::new(Echo);
        let creator = pool(&runtime, limits());
        let db = SqliteStore::open(&path).await?;
        creator.create_sleeping(&db, &k, "chat", "v1").await?;
        creator.wake(&db, &k, 1, "direct", &token).await?;
        creator
            .stage_event(&db, &k, "staged", "next", u64::MAX)
            .await?;
        if queued {
            creator.enqueue_event(&db, &k, 3, "event", "data").await?;
        }
        let outbox = db.load_outbox(&k).await?.unwrap().encode()?;
        let state = db.load_instance(&k).await?.unwrap();
        drop(db);

        let mut doc: serde_json::Value = serde_json::from_slice(&state.encode()?).unwrap();
        doc["history"][0]["answer"] = json!("");
        let max = storage::MAX_CHECKPOINT_BYTES - reserve;
        let padding = max + 1 - serde_json::to_vec(&doc).unwrap().len();
        doc["history"][0]["answer"] = json!("x".repeat(padding));
        let invalid = serde_json::to_vec(&doc).unwrap();
        assert_eq!(invalid.len(), max + 1);
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute("UPDATE toma_instances_v1 SET checkpoint=?1", [&invalid])
            .unwrap();

        let reopened = SqliteStore::open(&path).await?;
        let calls = Arc::new(AtomicUsize::new(0));
        let rt = Runtime::new(Count(calls.clone()));
        let worker = pool(&rt, limits());
        assert!(matches!(
            reopened.load_instance(&k).await,
            Err(Error::Storage)
        ));
        let revision = state.revision();
        let result = if queued {
            worker
                .deliver_event(&reopened, &k, revision, "event", &token)
                .await
        } else {
            worker.wake(&reopened, &k, revision, "direct", &token).await
        };
        assert!(matches!(result, Err(Error::Storage)));
        assert_eq!(
            worker.flush_event(&reopened, &k, "staged").await,
            Err(Error::Storage)
        );
        assert!(matches!(
            reopened
                .change_instance(&k, revision, InstanceCommand::Close)
                .await,
            Err(Error::Storage)
        ));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(reopened.load_outbox(&k).await?.unwrap().encode()?, outbox);
        let stored: Vec<u8> = raw
            .query_row("SELECT checkpoint FROM toma_instances_v1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(stored == invalid);
    }
    Ok(())
}
