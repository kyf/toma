use super::*;
use rusqlite::Connection;
use std::{
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
use storage::{OutboxCommand, OutboxState};

async fn contract(store: &dyn OutboxStore, peer: &dyn OutboxStore) -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let p = pool(&rt, limits());
    let k = key("org");
    let state = p.create_sleeping(store, &k, "chat", "v1").await?;
    for id in ["one", "two"] {
        assert_eq!(
            p.stage_event(store, &k, id, id, u64::MAX).await?,
            OutboxStatus::Pending
        );
    }
    assert_eq!(
        p.pending_outbox(peer, &k).await?,
        vec![
            ("one".to_string(), state.expires_at_ms()),
            ("two".to_string(), state.expires_at_ms())
        ]
    );
    assert_eq!(
        p.stage_event(peer, &k, "one", "changed", u64::MAX).await,
        Err(Error::Conflict)
    );
    assert_eq!(p.flush_event(peer, &k, "unknown").await, Err(Error::Denied));
    let ack = OutboxStatus::Enqueued { revision: 2 };
    let (left, right) = tokio::join!(
        p.flush_event(store, &k, "one"),
        p.flush_event(peer, &k, "one")
    );
    assert_eq!(left?, ack);
    assert_eq!(right?, ack);
    assert_eq!(p.flush_event(peer, &k, "two").await, Err(Error::Full));
    assert_eq!(
        p.withdraw_staged_event(store, &k, "one").await,
        Err(Error::Conflict)
    );
    let queued = peer.load_instance(&k).await?.unwrap();
    assert_eq!(queued.revision(), 2);
    assert_eq!(queued.pending_event(), Some(("one", "one")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let result = p
        .deliver_event(store, &k, 2, "one", &Cancellation::default())
        .await?;
    assert_eq!(result.report.output?, json!(1));
    assert_eq!(p.flush_event(peer, &k, "one").await?, ack);
    assert_eq!(
        p.flush_event(peer, &k, "two").await?,
        OutboxStatus::Enqueued { revision: 5 }
    );
    assert_eq!(p.outbox_status(store, &k, "one").await?, Some(ack));
    assert!(p.pending_outbox(store, &k).await?.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        peer.load_instance(&k).await?.unwrap().pending_event(),
        Some(("two", "two"))
    );
    Ok(())
}

#[tokio::test]
async fn same_contract_in_memory_and_two_sqlite_connections() -> Result<()> {
    let mem = MemoryStore::default();
    contract(&mem, &mem.clone()).await?;
    let dir = tempdir().unwrap();
    let file = dir.path().join("events.db");
    contract(
        &SqliteStore::open(&file).await?,
        &SqliteStore::open(&file).await?,
    )
    .await
}

#[tokio::test]
async fn withdrawal_and_transfer_have_only_one_winner() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("race.db");
    let store = SqliteStore::open(&file).await?;
    let peer = SqliteStore::open(&file).await?;
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&store, &k, "chat", "v1").await?;
    p.stage_event(&store, &k, "x", "secret-body", u64::MAX)
        .await?;
    let (flush, withdraw) = tokio::join!(
        p.flush_event(&store, &k, "x"),
        p.withdraw_staged_event(&peer, &k, "x")
    );
    let original = flush?;
    let reopened = SqliteStore::open(&file).await?;
    let recipient = reopened.load_instance(&k).await?.unwrap();
    match original {
        OutboxStatus::Enqueued { revision: 2 } => {
            assert_eq!(withdraw, Err(Error::Conflict));
            assert_eq!(recipient.pending_event(), Some(("x", "secret-body")));
        }
        OutboxStatus::Withdrawn => {
            assert_eq!(withdraw?, OutboxStatus::Withdrawn);
            assert_eq!(recipient.revision(), 1);
            assert_eq!(
                p.withdraw_staged_event(&reopened, &k, "x").await?,
                OutboxStatus::Withdrawn
            );
        }
        _ => panic!("unexpected settlement"),
    }
    assert_eq!(p.flush_event(&reopened, &k, "x").await?, original);
    let bytes = reopened.load_outbox(&k).await?.unwrap().encode()?;
    assert!(!String::from_utf8_lossy(&bytes).contains("secret-body"));
    Ok(())
}

#[tokio::test]
async fn failure_between_inbox_and_receipt_rolls_back_both() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("fault.db");
    let store = SqliteStore::open(&file).await?;
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&store, &k, "chat", "v1").await?;
    p.stage_event(&store, &k, "x", "body", u64::MAX).await?;
    let db = Connection::open(&file).unwrap();
    db.execute_batch("CREATE TRIGGER fail_transfer BEFORE UPDATE ON toma_outboxes_v1 BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert_eq!(p.flush_event(&store, &k, "x").await, Err(Error::Storage));
    let reopened = SqliteStore::open(&file).await?;
    let saved = reopened.load_instance(&k).await?.unwrap();
    assert_eq!(saved.revision(), 1);
    assert_eq!(saved.pending_event(), None);
    assert_eq!(
        p.outbox_status(&reopened, &k, "x").await?,
        Some(OutboxStatus::Pending)
    );
    db.execute_batch("DROP TRIGGER fail_transfer").unwrap();
    assert_eq!(
        p.flush_event(&reopened, &k, "x").await?,
        OutboxStatus::Enqueued { revision: 2 }
    );
    Ok(())
}

#[tokio::test]
async fn restart_before_and_after_delivery_reuses_the_original_id() -> Result<()> {
    const MODE: &str = "TOMA_TEST_OUTBOX_STEP";
    let k = key("org");
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let p = pool(&rt, limits());
    if let Ok(mode) = std::env::var(MODE) {
        assert_eq!(std::fs::read("fixture").unwrap(), b"durable-outbox");
        let db = SqliteStore::open("box.db").await?;
        match mode.as_str() {
            "stage" => assert_eq!(
                p.stage_event(&db, &k, "id-7", "order-42", u64::MAX).await?,
                OutboxStatus::Pending
            ),
            "send" => assert_eq!(
                p.flush_event(&db, &k, "id-7").await?,
                OutboxStatus::Enqueued { revision: 2 }
            ),
            _ => panic!("unknown worker"),
        }
        std::process::exit(76);
    }
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("fixture"), b"durable-outbox").unwrap();
    let file = dir.path().join("box.db");
    p.create_sleeping(&SqliteStore::open(&file).await?, &k, "chat", "v1")
        .await?;
    for mode in ["stage", "send"] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "outbox::restart_before_and_after_delivery_reuses_the_original_id",
            ])
            .current_dir(dir.path())
            .env(MODE, mode)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(76));
        if mode == "stage" {
            let pending = p
                .pending_outbox(&SqliteStore::open(&file).await?, &k)
                .await?;
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].0, "id-7");
        }
    }
    let store = SqliteStore::open(&file).await?;
    let ack = OutboxStatus::Enqueued { revision: 2 };
    assert_eq!(p.flush_event(&store, &k, "id-7").await?, ack);
    let report = p
        .deliver_event(&store, &k, 2, "id-7", &Cancellation::default())
        .await?;
    assert_eq!(report.report.output?, json!(1));
    assert_eq!(
        p.flush_event(&SqliteStore::open(&file).await?, &k, "id-7")
            .await?,
        ack
    );
    assert_eq!(store.load_instance(&k).await?.unwrap().revision(), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn expired_and_conflicting_direct_messages_never_override_the_inbox() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    assert_eq!(
        p.stage_event(&db, &k, "late", "expired", 1).await,
        Err(Error::Timeout)
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    p.stage_event(&db, &k, "late", "expired", now + 100).await?;
    tokio::time::sleep(Duration::from_millis(125)).await;
    assert_eq!(p.flush_event(&db, &k, "late").await?, OutboxStatus::Expired);
    assert_eq!(p.flush_event(&db, &k, "late").await?, OutboxStatus::Expired);
    p.stage_event(&db, &k, "same", "staged", u64::MAX).await?;
    p.enqueue_event(&db, &k, 1, "same", "external").await?;
    assert_eq!(p.flush_event(&db, &k, "same").await, Err(Error::Conflict));
    assert_eq!(
        db.load_instance(&k).await?.unwrap().pending_event(),
        Some(("same", "external"))
    );
    assert_eq!(
        p.outbox_status(&db, &k, "same").await?,
        Some(OutboxStatus::Pending)
    );
    Ok(())
}

#[tokio::test]
async fn scope_binding_and_revocation_block_transfers_and_inspection() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(Echo);
    let gate = Arc::new(AtomicBool::new(true));
    let live = gate.clone();
    let template = AgentTemplate::new(Agent::builder("chat").build()?, "v1", move |_, _| {
        live.load(Ordering::SeqCst)
    })?;
    let p = InstancePool::new(&rt, limits())?.register(template)?;
    let k = key("org");
    let s = p.create_sleeping(&db, &k, "chat", "v1").await?;
    p.stage_event(&db, &k, "a", "one", u64::MAX).await?;
    for other in [
        key("else"),
        InstanceKey::new(Scope::new("org", "a", "conversation")?, k.id())?,
        InstanceKey::new(Scope::new("org", "user", "new")?, k.id())?,
        InstanceKey::new(k.scope().clone(), "different")?,
    ] {
        p.create_sleeping(&db, &other, "chat", "v1").await?;
        p.stage_event(&db, &other, "a", "two", u64::MAX).await?;
        let foreign = OutboxCommand::transfer(&k, &s, "a", Box::new(|_| true))?;
        assert!(matches!(
            db.change_outbox(&other, foreign).await,
            Err(Error::Denied)
        ));
        assert_eq!(db.load_instance(&other).await?.unwrap().revision(), 1);
    }
    gate.store(false, Ordering::SeqCst);
    assert_eq!(p.pending_outbox(&db, &k).await, Err(Error::Denied));
    assert_eq!(
        p.stage_event(&db, &k, "b", "two", u64::MAX).await,
        Err(Error::Denied)
    );
    assert_eq!(p.flush_event(&db, &k, "a").await, Err(Error::Denied));
    assert_eq!(
        p.withdraw_staged_event(&db, &k, "a").await,
        Err(Error::Denied)
    );
    gate.store(true, Ordering::SeqCst);
    assert_eq!(
        p.flush_event(&db, &k, "a").await?,
        OutboxStatus::Enqueued { revision: 2 }
    );
    Ok(())
}

#[tokio::test]
async fn malformed_records_and_oversized_events_are_not_accepted() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    for input in [" ", &"x".repeat(storage::MAX_EVENT_BYTES + 1)] {
        assert_eq!(
            p.stage_event(&db, &k, "a", input, u64::MAX).await,
            Err(Error::InvalidInput)
        );
    }
    let max = "\0".repeat(storage::MAX_EVENT_BYTES);
    p.stage_event(&db, &k, "a", &max, u64::MAX).await?;
    p.stage_event(&db, &k, "b", &max, u64::MAX).await?;
    assert_eq!(
        p.stage_event(&db, &k, "c", &max, u64::MAX).await,
        Err(Error::Full)
    );
    p.withdraw_staged_event(&db, &k, "a").await?;
    p.withdraw_staged_event(&db, &k, "b").await?;
    let encoded = db.load_outbox(&k).await?.unwrap().encode()?;
    let source: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    for (path, value) in [
        ("/format", json!(3)),
        ("/key", json!("other")),
        ("/revision", json!(0)),
        ("/entries/0/input", json!("private")),
        ("/entries/1/id", json!("a")),
        ("/entries/0/status", json!("Pending")),
        ("/entries/0/expires_at_ms", json!(0)),
    ] {
        let mut broken = source.clone();
        *broken.pointer_mut(path).unwrap() = value;
        assert!(matches!(
            OutboxState::decode(&k, &serde_json::to_vec(&broken).unwrap()),
            Err(Error::Storage)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn startup_scan_bounds_pages_and_discovers_only_the_first_staged_id_per_recipient()
-> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("recover.db");
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let scope = Scope::new("org", "a%", "private")?;
    let other = Scope::new("org", "a%", "private-2")?;
    let a = InstanceKey::new(scope.clone(), "a")?;
    let b = InstanceKey::new(scope.clone(), "b")?;
    let c = InstanceKey::new(scope.clone(), "c")?;
    let d = InstanceKey::new(other.clone(), "b")?;
    {
        let db = SqliteStore::open(&file).await?;
        for k in [&a, &b, &c, &d] {
            p.create_sleeping(&db, k, "chat", "v1").await?;
        }
        for (k, id) in [(&b, "one"), (&b, "two"), (&c, "three"), (&d, "private")] {
            p.stage_event(&db, k, id, "body", u64::MAX).await?;
        }
    }
    let db = SqliteStore::open(&file).await?;
    for limit in [0, 65] {
        assert!(matches!(
            p.staged_events(&db, &scope, None, limit).await,
            Err(Error::InvalidInput)
        ));
    }
    let first = p.staged_events(&db, &scope, None, 1).await?;
    assert!(first.events.is_empty());
    assert!(first.next.is_some());
    assert!(matches!(
        p.staged_events(&db, &other, first.next.as_ref(), 1).await,
        Err(Error::Denied)
    ));
    let page = p.staged_events(&db, &scope, first.next.as_ref(), 2).await?;
    assert!(page.next.is_none());
    assert_eq!(
        page.events
            .iter()
            .map(|e| (e.key.id(), e.event_id.as_str()))
            .collect::<Vec<_>>(),
        vec![("b", "one"), ("c", "three")]
    );
    assert_eq!(db.load_instance(&b).await?.unwrap().revision(), 1);
    p.withdraw_staged_event(&db, &b, "one").await?;
    assert_eq!(
        p.staged_events(&db, &scope, None, 64).await?.events[0].event_id,
        "two"
    );
    let denied = InstancePool::new(&rt, limits())?;
    assert!(
        denied
            .staged_events(&db, &scope, None, 64)
            .await?
            .events
            .is_empty()
    );
    assert_eq!(denied.flush_event(&db, &b, "two").await, Err(Error::Denied));
    Ok(())
}

#[tokio::test]
async fn closing_an_instance_never_reopens_or_executes_a_staged_message() -> Result<()> {
    let store = MemoryStore::default();
    let runtime = Runtime::new(Echo);
    let p = pool(&runtime, limits());
    let key = key("org");
    p.create_sleeping(&store, &key, "chat", "v1").await?;
    p.stage_event(&store, &key, "x", "input", u64::MAX).await?;
    p.close_sleeping(&store, &key, 1).await?;
    assert_eq!(
        p.flush_event(&store, &key, "x").await,
        Err(Error::InvalidTransition)
    );
    assert_eq!(
        p.stage_event(&store, &key, "y", "input", u64::MAX).await,
        Err(Error::InvalidTransition)
    );
    assert_eq!(
        p.withdraw_staged_event(&store, &key, "x").await?,
        OutboxStatus::Withdrawn
    );
    assert_eq!(
        store.load_instance(&key).await?.unwrap().phase(),
        InstancePhase::Closed
    );
    Ok(())
}

#[tokio::test]
async fn revocation_after_the_runtime_read_is_checked_again_in_the_transaction() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("auth.db")).await?;
    let k = key("org");
    let runtime = Runtime::new(Echo);
    let original = pool(&runtime, limits());
    original.create_sleeping(&db, &k, "chat", "v1").await?;
    original
        .stage_event(&db, &k, "staged", "pending", u64::MAX)
        .await?;
    // Grant only the initial authorization. A check solely after commit
    // would hide the receipt but leave the event queued.
    for operation in ["stage", "flush", "withdraw"] {
        let first = AtomicBool::new(true);
        let template = AgentTemplate::new(Agent::builder("chat").build()?, "v1", move |_, _| {
            first.swap(false, Ordering::SeqCst)
        })?;
        let pool = InstancePool::new(&runtime, limits())?.register(template)?;
        let outcome = match operation {
            "stage" => pool.stage_event(&db, &k, "second", "new", u64::MAX).await,
            "flush" => pool.flush_event(&db, &k, "staged").await,
            _ => pool.withdraw_staged_event(&db, &k, "staged").await,
        };
        assert_eq!(outcome, Err(Error::Denied));
        assert_eq!(original.outbox_status(&db, &k, "second").await?, None);
        assert_eq!(
            original.outbox_status(&db, &k, "staged").await?,
            Some(OutboxStatus::Pending)
        );
        assert_eq!(db.load_instance(&k).await?.unwrap().revision(), 1);
    }
    Ok(())
}
