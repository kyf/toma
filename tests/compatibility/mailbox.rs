//! Backend-neutral contracts. Supply fresh handles to the same logical store.
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use toma::{
    storage::{InstanceCommand, MAX_CHECKPOINT_BYTES, MAX_EVENT_BYTES, OutboxCommand, OutboxState},
    *,
};

pub fn key(tenant: &str) -> InstanceKey {
    InstanceKey::new(
        Scope::new(tenant, "user", "conversation").unwrap(),
        "assistant",
    )
    .unwrap()
}
pub fn limits() -> InstanceLimits {
    InstanceLimits {
        max_live_per_tenant: 1,
        max_depth: 0,
        max_pairs: 2,
        tree_steps: 10,
        lifetime: Duration::from_secs(300),
    }
}
pub fn pool(runtime: &Runtime, limits: InstanceLimits) -> InstancePool<'_> {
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
pub struct Count(pub Arc<AtomicUsize>);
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

pub async fn inbox(store: &dyn InstanceStore) {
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

pub async fn outbox(store: &dyn OutboxStore, peer: &dyn OutboxStore) -> Result<()> {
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

pub async fn isolate(db: &dyn OutboxStore, peer: &dyn OutboxStore) -> Result<()> {
    let rt = Runtime::new(Count::default());
    let gate = Arc::new(AtomicBool::new(true));
    let live = gate.clone();
    let template = AgentTemplate::new(Agent::builder("chat").build()?, "v1", move |_, _| {
        live.load(Ordering::SeqCst)
    })?;
    let p = InstancePool::new(&rt, limits())?.register(template)?;
    let k = key("org");
    let s = p.create_sleeping(db, &k, "chat", "v1").await?;
    p.stage_event(db, &k, "a", "one", u64::MAX).await?;
    for other in [
        key("else"),
        InstanceKey::new(Scope::new("org", "a", "conversation")?, k.id())?,
        InstanceKey::new(Scope::new("org", "user", "new")?, k.id())?,
        InstanceKey::new(k.scope().clone(), "different")?,
    ] {
        p.create_sleeping(db, &other, "chat", "v1").await?;
        p.stage_event(db, &other, "a", "two", u64::MAX).await?;
        let foreign = OutboxCommand::transfer(&k, &s, "a", Box::new(|_| true))?;
        assert!(matches!(
            peer.change_outbox(&other, foreign).await,
            Err(Error::Denied)
        ));
        assert_eq!(db.load_instance(&other).await?.unwrap().revision(), 1);
        assert_eq!(
            p.flush_event(peer, &other, "a").await?,
            OutboxStatus::Enqueued { revision: 2 }
        );
        assert_eq!(
            db.load_instance(&other).await?.unwrap().pending_event(),
            Some(("a", "two"))
        );
        assert_eq!(peer.load_instance(&k).await?.unwrap().revision(), 1);
        assert_eq!(
            p.outbox_status(peer, &k, "a").await?,
            Some(OutboxStatus::Pending)
        );
    }
    gate.store(false, Ordering::SeqCst);
    assert_eq!(p.pending_outbox(db, &k).await, Err(Error::Denied));
    assert_eq!(
        p.stage_event(db, &k, "b", "two", u64::MAX).await,
        Err(Error::Denied)
    );
    assert_eq!(p.flush_event(db, &k, "a").await, Err(Error::Denied));
    assert_eq!(
        p.withdraw_staged_event(db, &k, "a").await,
        Err(Error::Denied)
    );
    gate.store(true, Ordering::SeqCst);
    assert_eq!(
        p.flush_event(db, &k, "a").await?,
        OutboxStatus::Enqueued { revision: 2 }
    );
    assert_eq!(
        peer.load_instance(&k).await?.unwrap().pending_event(),
        Some(("a", "one"))
    );
    gate.store(false, Ordering::SeqCst);
    assert_eq!(p.flush_event(peer, &k, "a").await, Err(Error::Denied));
    Ok(())
}

pub async fn revoke_in_transaction(db: &dyn OutboxStore) -> Result<()> {
    let k = key("org");
    let runtime = Runtime::new(Count::default());
    let original = pool(&runtime, limits());
    original.create_sleeping(db, &k, "chat", "v1").await?;
    original
        .stage_event(db, &k, "staged", "pending", u64::MAX)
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
            "stage" => pool.stage_event(db, &k, "second", "new", u64::MAX).await,
            "flush" => pool.flush_event(db, &k, "staged").await,
            _ => pool.withdraw_staged_event(db, &k, "staged").await,
        };
        assert_eq!(outcome, Err(Error::Denied));
        assert_eq!(original.outbox_status(db, &k, "second").await?, None);
        assert_eq!(
            original.outbox_status(db, &k, "staged").await?,
            Some(OutboxStatus::Pending)
        );
        assert_eq!(db.load_instance(&k).await?.unwrap().revision(), 1);
    }
    Ok(())
}

// Inject a fault after the real store commits, before the caller gets a receipt.
pub(crate) struct AfterCommit<'a, S: ?Sized> {
    pub(crate) store: &'a S,
    pub(crate) hook: &'a (dyn Fn() -> Result<()> + Send + Sync),
}

#[async_trait]
impl<S: OutboxStore + ?Sized> InstanceStore for AfterCommit<'_, S> {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        self.store.load_instance(key).await
    }

    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        self.store.change_instance(key, expected, change).await
    }
}

#[async_trait]
impl<S: OutboxStore + ?Sized> OutboxStore for AfterCommit<'_, S> {
    async fn load_outbox(&self, key: &InstanceKey) -> Result<Option<OutboxState>> {
        self.store.load_outbox(key).await
    }

    async fn change_outbox(&self, key: &InstanceKey, change: OutboxCommand) -> Result<OutboxState> {
        let committed = self.store.change_outbox(key, change).await?;
        (self.hook)()?;
        Ok(committed)
    }
}

#[async_trait]
impl<S: OutboxStore + InstanceIndex> InstanceIndex for AfterCommit<'_, S> {
    async fn instance_keys(&self, range: &storage::InstanceRange) -> Result<Vec<String>> {
        self.store.instance_keys(range).await
    }
}

pub async fn lost_reply(db: &dyn OutboxStore, peer: &dyn OutboxStore) -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let p = pool(&rt, limits());
    let k = key("org");
    let lost = AfterCommit {
        store: db,
        hook: &|| Err(Error::Storage),
    };
    p.create_sleeping(db, &k, "chat", "v1").await?;
    assert_eq!(
        p.stage_event(&lost, &k, "one", "first", u64::MAX).await,
        Err(Error::Storage)
    );
    assert_eq!(
        p.outbox_status(peer, &k, "one").await?,
        Some(OutboxStatus::Pending)
    );
    assert_eq!(
        p.stage_event(peer, &k, "one", "substitute", u64::MAX).await,
        Err(Error::Conflict)
    );
    assert_eq!(p.flush_event(&lost, &k, "one").await, Err(Error::Storage));
    let ack = OutboxStatus::Enqueued { revision: 2 };
    let queued = peer.load_instance(&k).await?.unwrap();
    assert_eq!(queued.pending_event(), Some(("one", "first")));
    assert_eq!(p.outbox_status(peer, &k, "one").await?, Some(ack));
    let (a, b) = tokio::join!(p.flush_event(peer, &k, "one"), p.flush_event(db, &k, "one"));
    assert_eq!((a?, b?), (ack, ack));
    assert_eq!(db.load_outbox(&k).await?.unwrap().revision(), 2);
    assert_eq!(db.load_instance(&k).await?.unwrap(), queued);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let cancel = Cancellation::default();
    let result = p.deliver_event(peer, &k, 2, "one", &cancel).await?;
    assert_eq!(result.report.output?, json!(1));
    p.stage_event(db, &k, "two", "next", u64::MAX).await?;
    assert_eq!(
        p.flush_event(peer, &k, "two").await?,
        OutboxStatus::Enqueued { revision: 5 }
    );

    // A slow retry of the first transfer cannot disturb a different queued event.
    assert_eq!(p.flush_event(db, &k, "one").await?, ack);
    assert!(matches!(
        p.deliver_event(db, &k, 2, "one", &cancel).await,
        Err(Error::Conflict)
    ));
    let current = peer.load_instance(&k).await?.unwrap();
    assert_eq!(current.revision(), 5);
    assert_eq!(current.pending_event(), Some(("two", "next")));
    assert_eq!(
        current.delivery_status("one"),
        Some(DeliveryStatus::Completed)
    );
    assert_eq!(peer.load_outbox(&k).await?.unwrap().revision(), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

pub async fn failed_transfer_is_atomic(db: &dyn OutboxStore, peer: &dyn OutboxStore) -> Result<()> {
    let rt = Runtime::new(Count::default());
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(db, &k, "chat", "v1").await?;
    db.change_instance(&k, 1, InstanceCommand::Claim).await?;
    let state = db
        .change_instance(
            &k,
            2,
            InstanceCommand::Park {
                remaining: 8,
                max_pairs: 2,
                exchange: Some(storage::Exchange {
                    user: "question".into(),
                    answer: json!("x".repeat(MAX_CHECKPOINT_BYTES * 3 / 4)),
                }),
            },
        )
        .await?;
    // Each snapshot fits separately, but the escaped payload will not fit
    // alongside the existing conversation. Neither record may advance.
    p.stage_event(peer, &k, "large", &"\0".repeat(MAX_EVENT_BYTES), u64::MAX)
        .await?;
    let before = db.load_outbox(&k).await?.unwrap().encode()?;
    assert_eq!(
        p.flush_event(db, &k, "large").await,
        Err(Error::ContextLimit)
    );
    assert_eq!(peer.load_instance(&k).await?.unwrap(), state);
    let after = peer.load_outbox(&k).await?.unwrap();
    assert!(after.encode()? == before);
    assert_eq!(after.status("large"), Some(OutboxStatus::Pending));

    p.withdraw_staged_event(db, &k, "large").await?;
    p.stage_event(db, &k, "small", "ok", u64::MAX).await?;
    assert_eq!(
        p.flush_event(peer, &k, "small").await?,
        OutboxStatus::Enqueued { revision: 4 }
    );
    assert_eq!(
        db.load_instance(&k).await?.unwrap().pending_event(),
        Some(("small", "ok"))
    );
    Ok(())
}

#[path = "discovery.rs"]
pub mod discovery;

#[path = "flush.rs"]
pub mod flush;
