use super::*;

fn reviewer() -> Scope {
    Scope::new("org", "auditor", "review-session").unwrap()
}

async fn interrupted(
    pool: &InstancePool<'_>,
    store: &dyn InstanceStore,
    k: &InstanceKey,
) -> InstanceState {
    pool.create_sleeping(store, k, "chat", "v1").await.unwrap();
    pool.wake(store, k, 1, "previous", &Cancellation::default())
        .await
        .unwrap();
    pool.enqueue_event(store, k, 3, "event-1", "pending body")
        .await
        .unwrap();
    store
        .change_instance(
            k,
            4,
            InstanceCommand::ClaimEvent {
                id: "event-1".into(),
            },
        )
        .await
        .unwrap()
}

fn confirm(actor: &Scope, k: &InstanceKey, state: &InstanceState, evidence: &str) -> bool {
    actor == &reviewer()
        && k == &key("org")
        && state.revision() == 5
        && state.delivery_status("event-1") == Some(DeliveryStatus::Processing)
        && evidence == "case-42"
}

#[tokio::test]
async fn requires_authorized_same_tenant_review_of_the_exact_checkpoint() {
    let count = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(count.clone()));
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let original = interrupted(&worker, &store, &k).await;
    let actor = reviewer();
    let outsider = Scope::new("other", "auditor", "review-session").unwrap();
    let mut forged: serde_json::Value =
        serde_json::from_slice(&original.encode().unwrap()).unwrap();
    forged["pending"]["input"] = json!("substituted");
    let modified = InstanceState::decode(&k, &serde_json::to_vec(&forged).unwrap()).unwrap();
    for (who, snapshot, evidence, err) in [
        (&outsider, &original, "case-42", Error::Denied),
        (&actor, &modified, "case-42", Error::Conflict),
        (&actor, &original, "bad\nref", Error::InvalidInput),
        (&actor, &original, " ", Error::InvalidInput),
    ] {
        assert_eq!(
            worker
                .close_interrupted(&store, &k, snapshot, who, evidence, |_, _, _, _| panic!(
                    "should reject before callback"
                ))
                .await
                .unwrap_err(),
            err
        );
    }
    let revoked = InstancePool::new(&rt, limits())
        .unwrap()
        .register(
            AgentTemplate::new(Agent::builder("chat").build().unwrap(), "v1", |_, _| false)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        revoked
            .close_interrupted(&store, &k, &original, &actor, "case-42", confirm)
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        worker
            .close_interrupted(&store, &k, &original, &actor, "unconfirmed", confirm)
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(store.load_instance(&k).await.unwrap().unwrap(), original);
    let closed = worker
        .close_interrupted(&store, &k, &original, &actor, "case-42", confirm)
        .await
        .unwrap();
    assert_eq!(closed.phase(), InstancePhase::Closed);
    assert_eq!(closed.revision(), 6);
    assert_eq!(
        closed.delivery_status("event-1"),
        Some(DeliveryStatus::Interrupted)
    );
    assert_eq!(closed.remaining(), 0);
    assert!(closed.history().is_empty() && closed.pending_event().is_none());
    assert_eq!(count.load(Ordering::Relaxed), 1);
    let audit = closed.interruption_review().unwrap();
    assert_eq!(audit.claimed_revision, 5);
    assert_eq!(audit.actor, "auditor");
    assert_eq!(audit.evidence, "case-42");
    assert_eq!(audit.event_id.as_deref(), Some("event-1"));
    assert!(audit.reviewed_at_ms > 0);
    let debug = format!("{closed:?}");
    for private in ["auditor", "case-42", "event-1", "previous", "pending body"] {
        assert!(!debug.contains(private));
    }
    let bytes = String::from_utf8(closed.encode().unwrap()).unwrap();
    for removed in ["pending body", "previous", "review-session"] {
        assert!(!bytes.contains(removed));
    }
    assert_eq!(
        worker
            .close_interrupted(&store, &k, &original, &actor, "case-42", confirm)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        worker
            .close_interrupted(&store, &k, &closed, &actor, "case-42", confirm)
            .await
            .unwrap_err(),
        Error::InvalidTransition
    );
    assert!(matches!(
        worker
            .deliver_event(&store, &k, 6, "event-1", &Cancellation::default())
            .await,
        Err(Error::InvalidTransition)
    ));
}

#[tokio::test]
async fn two_connections_can_only_close_once_and_a_late_park_cannot_overwrite() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("review.db");
    let rt = Runtime::new(Echo);
    let k = key("org");
    let actor = reviewer();
    let (one, two) = (pool(&rt, limits()), pool(&rt, limits()));
    let a = SqliteStore::open(&path).await.unwrap();
    let b = SqliteStore::open(&path).await.unwrap();
    let pending = interrupted(&one, &a, &k).await;
    let (x, y) = tokio::join!(
        one.close_interrupted(&a, &k, &pending, &actor, "case-42", confirm),
        two.close_interrupted(&b, &k, &pending, &actor, "case-42", confirm),
    );
    let closed = match (x, y) {
        (Ok(s), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(s)) => s,
        other => panic!("unexpected outcome {other:?}"),
    };
    assert_eq!(
        a.change_instance(
            &k,
            pending.revision(),
            InstanceCommand::Park {
                remaining: 6,
                max_pairs: 2,
                exchange: None
            }
        )
        .await
        .unwrap_err(),
        Error::Conflict
    );
    drop((a, b));
    let db = SqliteStore::open(&path).await.unwrap();
    assert_eq!(db.load_instance(&k).await.unwrap().unwrap(), closed);
    assert_eq!(closed.interruption_review().unwrap().claimed_revision, 5);
    assert_eq!(
        closed.delivery_status("event-1"),
        Some(DeliveryStatus::Interrupted)
    );
}

#[tokio::test]
async fn a_completed_turn_wins_over_a_stale_review() {
    let rt = Runtime::new(Echo);
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let original = interrupted(&worker, &store, &k).await;
    let saved = store
        .change_instance(
            &k,
            5,
            InstanceCommand::Park {
                remaining: 6,
                max_pairs: 2,
                exchange: Some(storage::Exchange {
                    user: "pending body".into(),
                    answer: json!("finished"),
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        worker
            .close_interrupted(&store, &k, &original, &reviewer(), "case-42", confirm)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(store.load_instance(&k).await.unwrap().unwrap(), saved);
    assert_eq!(
        saved.delivery_status("event-1"),
        Some(DeliveryStatus::Completed)
    );
    assert!(saved.interruption_review().is_none());
}

#[tokio::test]
async fn direct_turn_can_be_closed_after_expiry_without_creating_an_event() {
    let rt = Runtime::new(Echo);
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    store
        .change_instance(
            &k,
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
    let claimed = store
        .change_instance(&k, 1, InstanceCommand::Claim)
        .await
        .unwrap();
    let closed = worker
        .close_interrupted(&store, &k, &claimed, &reviewer(), "case-1", |_, _, _, _| {
            true
        })
        .await
        .unwrap();
    assert_eq!(closed.revision(), 3);
    assert_eq!(closed.interruption_review().unwrap().event_id, None);
    assert_eq!(closed.phase(), InstancePhase::Closed);
    assert_eq!(closed.remaining(), 0);
}

#[tokio::test]
async fn corrupted_interruption_metadata_cannot_reopen_or_relabel_a_turn() {
    let rt = Runtime::new(Echo);
    let worker = pool(&rt, limits());
    let store = MemoryStore::default();
    let k = key("org");
    let pending = interrupted(&worker, &store, &k).await;
    let closed = worker
        .close_interrupted(&store, &k, &pending, &reviewer(), "case-42", confirm)
        .await
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&closed.encode().unwrap()).unwrap();
    assert_eq!(doc["format"], 3);
    for (pointer, value) in [
        ("/interruption", json!(null)),
        ("/interruption/claimed_revision", json!(3)),
        ("/interruption/reviewed_at_ms", json!(0)),
        ("/interruption/actor", json!("")),
        ("/interruption/evidence", json!("bad\nref")),
        ("/interruption/event_id", json!("different")),
        ("/receipts/0/status", json!("Completed")),
        ("/phase", json!("Sleeping")),
        ("/format", json!(2)),
    ] {
        let mut bad = doc.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            InstanceState::decode(&k, &serde_json::to_vec(&bad).unwrap()).unwrap_err(),
            Error::Storage
        );
    }
}
