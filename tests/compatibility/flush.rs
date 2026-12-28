//! Each scenario starts with two handles to a single empty indexed store.
use super::*;

async fn seed(
    p: &InstancePool<'_>,
    db: &dyn OutboxStore,
    scope: &Scope,
) -> Result<Vec<InstanceKey>> {
    let mut keys = Vec::new();
    for id in ["a", "b", "c"] {
        let k = InstanceKey::new(scope.clone(), id)?;
        p.create_sleeping(db, &k, "chat", "v1").await?;
        p.stage_event(db, &k, "first", "private", u64::MAX).await?;
        keys.push(k);
    }
    Ok(keys)
}

pub async fn pages<S: OutboxStore + InstanceIndex>(db: &S, peer: &S) -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = Runtime::new(Count(calls.clone()));
    let p = pool(&rt, limits());
    let scope = discovery::scope();
    let keys = seed(&p, db, &scope).await?;
    p.enqueue_event(db, &keys[0], 1, "busy", "occupied").await?;
    p.stage_event(db, &keys[1], "second", "later", u64::MAX)
        .await?;
    let token = Cancellation::default();
    for limit in [0, storage::MAX_SCAN_LIMIT + 1] {
        assert!(matches!(
            p.flush_batch(db, &scope, None, limit, &token).await,
            Err(Error::InvalidInput)
        ));
    }
    let page: FlushReport = p.flush_batch(db, &scope, None, 2, &token).await?;
    assert!(page.next.is_some() && !page.cancelled);
    assert_eq!(page.denied, 0);
    assert_eq!(page.items.len(), 2);
    assert!(page.items[0].event.key == keys[0]);
    assert_eq!(page.items[0].result, Err(Error::Full));
    let item: &FlushItem = &page.items[1];
    assert!(item.event.key == keys[1]);
    assert_eq!(item.event.event_id, "first");
    let receipt = OutboxStatus::Enqueued { revision: 2 };
    assert_eq!(item.result, Ok(receipt));
    assert_eq!(
        p.outbox_status(peer, &keys[1], "second").await?,
        Some(OutboxStatus::Pending)
    );
    let other = Scope {
        session: "other".into(),
        ..scope.clone()
    };
    assert!(matches!(
        p.flush_batch(peer, &other, page.next.as_ref(), 2, &token)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(peer.load_instance(&keys[2]).await?.unwrap().revision(), 1);
    let rest = p
        .flush_batch(peer, &scope, page.next.as_ref(), 2, &token)
        .await?;
    assert!(rest.next.is_none() && !rest.cancelled);
    assert_eq!(rest.items.len(), 1);
    assert!(rest.items[0].event.key == keys[2]);
    assert_eq!(rest.items[0].result, Ok(receipt));
    let again = p.flush_batch(db, &scope, None, 3, &token).await?;
    assert_eq!(again.items.len(), 2);
    assert!(again.items.iter().all(|i| i.result == Err(Error::Full)));
    assert_eq!(p.flush_event(peer, &keys[1], "first").await?, receipt);
    assert_eq!(
        db.load_instance(&keys[0]).await?.unwrap().pending_event(),
        Some(("busy", "occupied"))
    );
    assert_eq!(db.load_instance(&keys[1]).await?.unwrap().revision(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

pub async fn cancel<S: OutboxStore + InstanceIndex>(db: &S, peer: &S) -> Result<()> {
    let rt = Runtime::new(Count::default());
    let p = pool(&rt, limits());
    let scope = discovery::scope();
    let keys = seed(&p, db, &scope).await?;
    let stopped = Cancellation::default();
    stopped.cancel();
    assert!(matches!(
        p.flush_batch(db, &scope, None, 2, &stopped).await,
        Err(Error::Cancelled)
    ));
    let token = Cancellation::default();
    let hook = || {
        token.cancel();
        Err(Error::Storage)
    };
    let interrupted = AfterCommit {
        store: db,
        hook: &hook,
    };
    let partial = p.flush_batch(&interrupted, &scope, None, 2, &token).await?;
    assert!(partial.cancelled && partial.next.is_none());
    assert_eq!(partial.items.len(), 1);
    assert_eq!(partial.items[0].result, Err(Error::Storage));
    assert!(partial.items[0].event.key == keys[0]);
    let ack = OutboxStatus::Enqueued { revision: 2 };
    assert_eq!(p.outbox_status(peer, &keys[0], "first").await?, Some(ack));
    assert_eq!(p.flush_event(peer, &keys[0], "first").await?, ack);
    for k in &keys[1..] {
        assert_eq!(peer.load_instance(k).await?.unwrap().revision(), 1);
    }
    let resumed = p
        .flush_batch(peer, &scope, None, 3, &Cancellation::default())
        .await?;
    assert_eq!(resumed.items.len(), 2);
    for (item, key) in resumed.items.iter().zip(&keys[1..]) {
        assert!(&item.event.key == key);
        assert_eq!(item.result, Ok(ack));
    }
    assert_eq!(db.load_instance(&keys[0]).await?.unwrap().revision(), 2);
    Ok(())
}

pub async fn revoke<S: OutboxStore + InstanceIndex>(db: &S, peer: &S) -> Result<()> {
    let gate = Arc::new(AtomicBool::new(true));
    let allowed = gate.clone();
    let rt = Runtime::new(Count::default());
    let p = InstancePool::new(&rt, limits())?.register(AgentTemplate::new(
        Agent::builder("chat").build()?,
        "v1",
        move |_, _| allowed.load(Ordering::SeqCst),
    )?)?;
    let scope = discovery::scope();
    let keys = seed(&p, db, &scope).await?;
    let count = AtomicUsize::new(0);
    let hook = || {
        if count.fetch_add(1, Ordering::SeqCst) == 1 {
            gate.store(false, Ordering::SeqCst);
        }
        Ok(())
    };
    let revoking = AfterCommit {
        store: db,
        hook: &hook,
    };
    let report = p
        .flush_batch(&revoking, &scope, None, 3, &Cancellation::default())
        .await?;
    assert!(report.items.is_empty());
    assert_eq!(report.denied, 3);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    gate.store(true, Ordering::SeqCst);
    for k in &keys[..2] {
        assert_eq!(
            p.outbox_status(peer, k, "first").await?,
            Some(OutboxStatus::Enqueued { revision: 2 })
        );
    }
    assert_eq!(
        p.outbox_status(peer, &keys[2], "first").await?,
        Some(OutboxStatus::Pending)
    );
    Ok(())
}
