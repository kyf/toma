//! Supply an empty index and a second handle to the same data.
use super::*;
use storage::{InstanceRange, MAX_SCAN_LIMIT};

pub fn scope() -> Scope {
    Scope::new("org", "user_\"%\\", "会话,]\"").unwrap()
}

pub async fn queue(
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

pub async fn filtered(store: &dyn InstanceIndex) {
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

enum OnRead<'a> {
    Pass,
    Revoke(&'a AtomicBool),
    RevokeAndFail(&'a AtomicBool),
    Flush(&'a dyn OutboxStore),
}

// Count actual snapshot reads independently of keys returned for lookahead.
struct Probe<'a, S> {
    store: &'a S,
    instances: AtomicUsize,
    outboxes: AtomicUsize,
    on_read: OnRead<'a>,
}
impl<'a, S> Probe<'a, S> {
    fn new(store: &'a S, on_read: OnRead<'a>) -> Self {
        Self {
            store,
            instances: AtomicUsize::new(0),
            outboxes: AtomicUsize::new(0),
            on_read,
        }
    }
    fn reads(&self) -> (usize, usize) {
        (
            self.instances.load(Ordering::SeqCst),
            self.outboxes.load(Ordering::SeqCst),
        )
    }
}

#[async_trait]
impl<S: InstanceIndex> InstanceStore for Probe<'_, S> {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        self.instances.fetch_add(1, Ordering::SeqCst);
        self.store.load_instance(key).await
    }
    async fn change_instance(
        &self,
        _: &InstanceKey,
        _: u64,
        _: InstanceCommand,
    ) -> Result<InstanceState> {
        panic!("discovery must not mutate the inbox")
    }
}

#[async_trait]
impl<S: InstanceIndex> InstanceIndex for Probe<'_, S> {
    async fn instance_keys(&self, range: &InstanceRange) -> Result<Vec<String>> {
        self.store.instance_keys(range).await
    }
}

#[async_trait]
impl<S: InstanceIndex + OutboxStore> OutboxStore for Probe<'_, S> {
    async fn load_outbox(&self, key: &InstanceKey) -> Result<Option<OutboxState>> {
        self.outboxes.fetch_add(1, Ordering::SeqCst);
        match self.on_read {
            OnRead::Pass => {}
            OnRead::Revoke(gate) => gate.store(false, Ordering::SeqCst),
            OnRead::RevokeAndFail(gate) => {
                gate.store(false, Ordering::SeqCst);
                return Err(Error::Storage);
            }
            OnRead::Flush(peer) => {
                let rt = Runtime::new(Count::default());
                pool(&rt, limits()).flush_event(peer, key, "first").await?;
            }
        }
        self.store.load_outbox(key).await
    }
    async fn change_outbox(&self, _: &InstanceKey, _: OutboxCommand) -> Result<OutboxState> {
        panic!("discovery must not mutate the outbox")
    }
}

pub async fn changes<S: InstanceIndex + OutboxStore>(db: &S, peer: &S) -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let p = pool(&rt, limits());
    let s = scope();
    let index = Probe::new(db, OnRead::Pass);
    let add = async |id: &str| -> Result<()> {
        let k = queue(peer, &s, id, "v1", 4_000_000_000_000).await;
        p.stage_event(peer, &k, id, "private", u64::MAX).await?;
        Ok(())
    };
    add("b").await?;
    add("d").await?;
    let inbox = p.queued_events(&index, &s, None, 1).await?;
    let outbox = p.staged_events(&index, &s, None, 1).await?;
    assert_eq!(inbox.events[0].key.id(), "b");
    assert_eq!(outbox.events[0].key.id(), "b");
    assert!(inbox.next.is_some() && outbox.next.is_some());
    assert_eq!(index.reads(), (2, 1));
    for other in [
        Scope {
            tenant: "other".into(),
            ..s.clone()
        },
        Scope {
            subject: "other".into(),
            ..s.clone()
        },
        Scope {
            session: "other".into(),
            ..s.clone()
        },
    ] {
        assert!(matches!(
            p.queued_events(&index, &other, inbox.next.as_ref(), 2)
                .await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            p.staged_events(&index, &other, outbox.next.as_ref(), 2)
                .await,
            Err(Error::Denied)
        ));
    }
    assert_eq!(index.reads(), (2, 1));
    add("a").await?;
    add("c").await?;
    for (restart, expected) in [(false, &["c", "d"][..]), (true, &["a", "b", "c", "d"][..])] {
        let q = p
            .queued_events(
                peer,
                &s,
                if restart { None } else { inbox.next.as_ref() },
                4,
            )
            .await?;
        let o = p
            .staged_events(
                peer,
                &s,
                if restart { None } else { outbox.next.as_ref() },
                4,
            )
            .await?;
        assert_eq!(
            q.events.iter().map(|e| e.key.id()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            o.events
                .iter()
                .map(|e| e.event_id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(q.next.is_none() && o.next.is_none());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

pub async fn access<S: InstanceIndex + OutboxStore>(db: &S, peer: &S) -> Result<()> {
    let gate = Arc::new(AtomicBool::new(true));
    let allowed = gate.clone();
    let rt = Runtime::new(Count::default());
    let p = InstancePool::new(&rt, limits())?.register(AgentTemplate::new(
        Agent::builder("chat").build()?,
        "v1",
        move |_, _| allowed.load(Ordering::SeqCst),
    )?)?;
    let k = key("org");
    p.create_sleeping(db, &k, "chat", "v1").await?;
    for id in ["first", "second"] {
        p.stage_event(db, &k, id, "private", u64::MAX).await?;
    }
    gate.store(false, Ordering::SeqCst);
    let denied = Probe::new(peer, OnRead::Pass);
    assert!(
        p.staged_events(&denied, k.scope(), None, 1)
            .await?
            .events
            .is_empty()
    );
    assert_eq!(p.pending_outbox(&denied, &k).await, Err(Error::Denied));
    assert_eq!(
        p.outbox_status(&denied, &k, "first").await,
        Err(Error::Denied)
    );
    assert_eq!(denied.reads().1, 0);

    for action in [OnRead::Revoke(&gate), OnRead::RevokeAndFail(&gate)] {
        let revoked = Probe::new(peer, action);
        gate.store(true, Ordering::SeqCst);
        assert!(
            p.staged_events(&revoked, k.scope(), None, 1)
                .await?
                .events
                .is_empty()
        );
        gate.store(true, Ordering::SeqCst);
        assert_eq!(
            p.outbox_status(&revoked, &k, "first").await,
            Err(Error::Denied)
        );
        assert_eq!(revoked.reads().1, 2);
    }

    // Transfer on another connection just before the outbox is read.
    gate.store(true, Ordering::SeqCst);
    let racing = Probe::new(db, OnRead::Flush(peer));
    let page = p.staged_events(&racing, k.scope(), None, 1).await?;
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].event_id, "second");
    assert_eq!(
        p.outbox_status(db, &k, "first").await?,
        Some(OutboxStatus::Enqueued { revision: 2 })
    );
    Ok(())
}
