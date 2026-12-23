use super::*;
use storage::{InstanceRange, MAX_ENCODED_KEY_BYTES, MAX_SCAN_LIMIT};

fn scope() -> Scope {
    Scope::new("org", "user_\"%\\", "会话,]\"").unwrap()
}

async fn queue(
    store: &dyn InstanceStore,
    scope: &Scope,
    id: &str,
    version: &str,
    expires_at_ms: u64,
) -> InstanceKey {
    let k = InstanceKey::new(scope.clone(), id).unwrap();
    store
        .change_instance(
            &k,
            0,
            InstanceCommand::Create {
                name: "chat".into(),
                version: version.into(),
                expires_at_ms,
                steps: 10,
                max_pairs: 1,
            },
        )
        .await
        .unwrap();
    store
        .change_instance(
            &k,
            1,
            InstanceCommand::enqueue(&format!("event-{id}"), "private").unwrap(),
        )
        .await
        .unwrap();
    k
}

async fn contract(store: &dyn InstanceIndex) {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let worker = pool(&rt, limits());
    let scope = scope();
    let deadline = 4_000_000_000_000;
    let other_scopes = [
        Scope {
            tenant: "other".into(),
            ..scope.clone()
        },
        Scope {
            subject: "user_123".into(),
            ..scope.clone()
        },
        Scope {
            session: format!("{}+", scope.session),
            ..scope.clone()
        },
    ];
    for other in &other_scopes {
        queue(store, other, "a", "v1", deadline).await;
    }
    for limit in [0, MAX_SCAN_LIMIT + 1, usize::MAX] {
        assert!(matches!(
            worker.queued_events(store, &scope, None, limit).await,
            Err(Error::InvalidInput)
        ));
    }
    let empty = worker.queued_events(store, &scope, None, 1).await.unwrap();
    assert!(empty.events.is_empty() && empty.next.is_none());
    let sleeping = InstanceKey::new(scope.clone(), "a").unwrap();
    worker
        .create_sleeping(store, &sleeping, "chat", "v1")
        .await
        .unwrap();
    queue(store, &scope, "b", "v2", deadline).await;
    queue(store, &scope, "c", "v1", 1).await;
    let active = queue(store, &scope, "d", "v1", deadline).await;
    store
        .change_instance(
            &active,
            2,
            InstanceCommand::ClaimEvent {
                id: "event-d".into(),
            },
        )
        .await
        .unwrap();
    let closed = queue(store, &scope, "e", "v1", deadline).await;
    worker.close_sleeping(store, &closed, 2).await.unwrap();
    for id in ["工单", "f", "g"] {
        queue(store, &scope, id, "v1", deadline).await;
    }
    let mut cursor = None;
    let mut ids = Vec::new();
    for expected_size in [0, 0, 1, 2] {
        let page = worker
            .queued_events(store, &scope, cursor.as_ref(), 2)
            .await
            .unwrap();
        assert_eq!(page.events.len(), expected_size);
        for event in page.events {
            assert_eq!(event.key.scope(), &scope);
            assert_eq!(event.event_id, format!("event-{}", event.key.id()));
            assert_eq!(event.revision, 2);
            ids.push(event.key.id().to_owned());
        }
        if page.next.is_some() {
            for other in &other_scopes {
                assert!(matches!(
                    worker
                        .queued_events(store, other, page.next.as_ref(), 2)
                        .await,
                    Err(Error::Denied)
                ));
            }
        }
        cursor = page.next;
    }
    assert!(cursor.is_none());
    assert_eq!(ids, ["f", "g", "工单"]);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    // A new pass observes an enqueue behind the previous cursor.
    worker
        .enqueue_event(store, &sleeping, 1, "later", "second")
        .await
        .unwrap();
    let next = worker
        .queued_events(store, &scope, None, MAX_SCAN_LIMIT)
        .await
        .unwrap();
    assert_eq!(next.events.len(), 4);
    assert_eq!(next.events[0].event_id, "later");
    assert!(next.next.is_none());
}

#[tokio::test]
async fn both_indexes_bound_pages_even_when_entire_pages_are_filtered() {
    contract(&MemoryStore::default()).await;
    let dir = tempdir().unwrap();
    contract(
        &SqliteStore::open(dir.path().join("pages.db"))
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn discovery_does_not_grant_authority_or_reserve_work_after_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cold.db");
    let scope = scope();
    {
        let store = SqliteStore::open(&path).await.unwrap();
        queue(&store, &scope, "assistant", "v1", 4_000_000_000_000).await;
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let flag = Arc::new(AtomicBool::new(true));
    let allowed = flag.clone();
    let worker = InstancePool::new(&rt, limits())
        .unwrap()
        .register(
            AgentTemplate::new(
                Agent::builder("chat").build().unwrap(),
                "v1",
                move |_, _| allowed.load(Ordering::Relaxed),
            )
            .unwrap(),
        )
        .unwrap();
    let store = SqliteStore::open(&path).await.unwrap();
    let peer = SqliteStore::open(&path).await.unwrap();
    let other = pool(&rt, limits());
    let a = worker
        .queued_events(&store, &scope, None, 8)
        .await
        .unwrap()
        .events
        .pop()
        .unwrap();
    let b = other
        .queued_events(&peer, &scope, None, 8)
        .await
        .unwrap()
        .events
        .pop()
        .unwrap();
    assert!(a.key == b.key);
    let token = Cancellation::default();
    flag.store(false, Ordering::Relaxed);
    assert!(
        worker
            .queued_events(&store, &scope, None, 8)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    assert!(matches!(
        worker
            .deliver_event(&store, &a.key, a.revision, &a.event_id, &token)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    other
        .deliver_event(&peer, &b.key, b.revision, &b.event_id, &token)
        .await
        .unwrap();
    flag.store(true, Ordering::Relaxed);
    assert!(matches!(
        worker
            .deliver_event(&store, &a.key, a.revision, &a.event_id, &token)
            .await,
        Err(Error::Conflict)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(
        worker
            .queued_events(&store, &scope, None, 8)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[test]
fn index_rejects_inconsistent_scope_order_size_or_json_encoding() {
    let s = scope();
    let range = InstanceRange::new(&s, None, 1).unwrap();
    let encoded = |name| {
        InstanceKey::new(s.clone(), name)
            .unwrap()
            .encoded()
            .unwrap()
    };
    let a = encoded("a");
    let b = encoded("b");
    let external = key("another").encoded().unwrap();
    let (start, _) = range.bounds();
    for invalid in [
        vec![b.clone(), a.clone()],
        vec![a.clone(), a.clone()],
        vec![a.clone(), b.clone(), encoded("c")],
        vec![external],
        vec![format!("{start} \"a\"]")],
        vec![format!("{start}bad")],
        vec![format!("{start}{}", "z".repeat(MAX_ENCODED_KEY_BYTES))],
    ] {
        assert!(matches!(range.decode(invalid), Err(Error::Storage)));
    }
    let wide = "\\".repeat(256);
    let exact = InstanceKey::new(Scope::new(&wide, &wide, &wide).unwrap(), &wide).unwrap();
    let raw = exact.encoded().unwrap();
    assert_eq!(raw.len(), MAX_ENCODED_KEY_BYTES);
    let bound = InstanceRange::new(exact.scope(), None, 1).unwrap();
    assert_eq!(bound.decode(vec![raw]).unwrap().len(), 1);
}

#[tokio::test]
async fn sqlite_lookahead_does_not_read_the_next_checkpoint_until_requested() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("lookahead.db");
    let db = SqliteStore::open(&path).await.unwrap();
    let s = scope();
    queue(&db, &s, "a", "v1", 4_000_000_000_000).await;
    let b = queue(&db, &s, "b", "v1", 4_000_000_000_000).await;
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE toma_instances_v1 SET checkpoint=?1 WHERE instance_key=?2",
        rusqlite::params![b"broken", b.encoded().unwrap()],
    )
    .unwrap();
    let rt = Runtime::new(Echo);
    let worker = pool(&rt, limits());
    let page = worker.queued_events(&db, &s, None, 1).await.unwrap();
    assert_eq!(page.events.len(), 1);
    assert!(page.next.is_some());
    assert!(matches!(
        worker.queued_events(&db, &s, page.next.as_ref(), 1).await,
        Err(Error::Storage)
    ));
}
