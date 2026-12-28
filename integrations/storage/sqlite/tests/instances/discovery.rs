use super::*;
use mailbox::discovery::{self, queue, scope};
use storage::{InstanceRange, MAX_ENCODED_KEY_BYTES};

#[tokio::test]
async fn bounded_pages_can_be_empty_after_filtering() {
    let dir = tempdir().unwrap();
    discovery::filtered(
        &SqliteStore::open(dir.path().join("pages.db"))
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn discoveries_across_connections() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cursors.db");
    discovery::changes(
        &SqliteStore::open(&path).await?,
        &SqliteStore::open(&path).await?,
    )
    .await
}

#[tokio::test]
async fn outbox_access_across_connections() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("gate.db");
    discovery::access(
        &SqliteStore::open(&path).await?,
        &SqliteStore::open(&path).await?,
    )
    .await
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

#[tokio::test]
async fn reopened_scan_skips_ungranted_outboxes_and_keeps_the_cursor() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("revoked.db");
    let rt = Runtime::new(Echo);
    let s = scope();
    let first = InstanceKey::new(s.clone(), "a")?;
    let second = InstanceKey::new(s.clone(), "b")?;
    let granted = Arc::new(AtomicBool::new(true));
    let gate = granted.clone();
    let both = pool(&rt, limits()).register(AgentTemplate::new(
        Agent::builder("chat").build()?,
        "v2",
        move |_, _| gate.load(Ordering::SeqCst),
    )?)?;
    {
        let db = SqliteStore::open(&path).await?;
        for (k, version) in [(&first, "v2"), (&second, "v1")] {
            both.create_sleeping(&db, k, "chat", version).await?;
            both.stage_event(&db, k, "id", "private", u64::MAX).await?;
        }
    }
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE toma_outboxes_v1 SET checkpoint=?1 WHERE instance_key=?2",
        rusqlite::params![b"damaged", first.encoded()?],
    )
    .unwrap();
    granted.store(false, Ordering::SeqCst);
    let reopened = SqliteStore::open(&path).await?;
    let page = both.staged_events(&reopened, &s, None, 1).await?;
    assert!(page.events.is_empty() && page.next.is_some());
    let next = both
        .staged_events(&reopened, &s, page.next.as_ref(), 1)
        .await?;
    assert!(next.next.is_none());
    assert_eq!(next.events.len(), 1);
    assert!(next.events[0].key == second);
    assert_eq!(
        both.outbox_status(&reopened, &first, "id").await,
        Err(Error::Denied)
    );
    granted.store(true, Ordering::SeqCst);
    assert!(matches!(
        both.staged_events(&reopened, &s, None, 1).await,
        Err(Error::Storage)
    ));
    assert_eq!(
        both.outbox_status(&reopened, &first, "id").await,
        Err(Error::Storage)
    );
    let saved: Vec<u8> = raw
        .query_row(
            "SELECT checkpoint FROM toma_outboxes_v1 WHERE instance_key=?1",
            [first.encoded()?],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, b"damaged");
    Ok(())
}
