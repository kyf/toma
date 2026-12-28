use super::*;

async fn staged(p: &InstancePool<'_>, db: &SqliteStore, s: Scope, id: &str) -> Result<InstanceKey> {
    let k = InstanceKey::new(s, id)?;
    p.create_sleeping(db, &k, "track", "v1").await?;
    p.stage_event(db, &k, "changed", "private body", u64::MAX)
        .await?;
    Ok(k)
}

fn child(dir: &Path, test: &str, mode: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .current_dir(dir)
        .env("TOMA_BATCH_WAKE_CHILD", mode)
        .output()
        .unwrap()
}

#[tokio::test]
async fn a_child_signals_once_for_two_transfers_and_duplicate_scans_claim_once() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let token = Cancellation::default();
    if std::env::var_os("TOMA_BATCH_WAKE_CHILD").is_some() {
        assert_eq!(fs::read("marker").unwrap(), b"notify");
        let dir = std::env::current_dir().unwrap();
        let db = database(&dir).await;
        let tx = UnixWakeSender::new(scope(), dir.join("wake"))?;
        let page = tx.flush_batch(&p, &db, None, 8, &token).await?;
        assert_eq!(page.notification, Some(Notification::Sent));
        assert_eq!(page.report.items.len(), 2);
        assert!(
            page.report
                .items
                .iter()
                .all(|i| i.result == Ok(OutboxStatus::Enqueued { revision: 2 }))
        );
        let empty = tx.flush_batch(&p, &db, None, 8, &token).await?;
        assert!(empty.notification.is_none() && empty.report.items.is_empty());
        return Ok(());
    }
    let dir = directory();
    fs::write(dir.path().join("marker"), b"notify").unwrap();
    let db = database(dir.path()).await;
    let peer = database(dir.path()).await;
    let other = pool(&rt);
    let a = staged(&p, &db, scope(), "a").await?;
    let b = staged(&p, &db, scope(), "b").await?;
    let foreign = staged(&p, &db, Scope::new("other", "sales", "orders")?, "a").await?;
    let (i1, mut w1) = p.event_worker(&db, scope(), 8, 1)?;
    let (i2, mut w2) = other.event_worker(&peer, scope(), 8, 1)?;
    let path = dir.path().join("wake");
    fifo(&path);
    let rx = UnixWakeReceiver::open(&path, i1)?;
    assert!(next(&mut w1).await.items.is_empty() && next(&mut w2).await.items.is_empty());
    let result = child(
        dir.path(),
        "flush::a_child_signals_once_for_two_transfers_and_duplicate_scans_claim_once",
        "notify",
    );
    assert!(result.status.success(), "{result:?}");
    assert!(receive(&rx).await?);
    // Closing the child leaves exactly one consumed byte. The FIFO is empty now.
    let mut reader = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    assert_eq!(
        reader.read(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(reader);
    assert_eq!(
        UnixWakeSender::new(scope(), &path)?.request_scan(),
        Notification::Sent
    );
    assert!(receive(&rx).await?);
    i2.request_scan()?;
    let (left, right) = tokio::join!(next(&mut w1), next(&mut w2));
    let mut completed = 0;
    for item in left.items.into_iter().chain(right.items) {
        match item.result {
            Ok(done) => {
                done.run_result?;
                completed += 1;
            }
            Err(Error::Conflict) => {}
            Err(e) => return Err(e),
        }
    }
    assert_eq!(completed, 2);
    for k in [a, b] {
        let state = db.load_instance(&k).await?.unwrap();
        assert_eq!(state.revision(), 4);
        assert_eq!(state.history().len(), 1);
        assert_eq!(
            state.delivery_status("changed"),
            Some(DeliveryStatus::Completed)
        );
    }
    assert_eq!(
        p.outbox_status(&db, &foreign, "changed").await?,
        Some(OutboxStatus::Pending)
    );
    idle(&mut w1).await;
    idle(&mut w2).await;
    Ok(())
}

#[tokio::test]
async fn startup_recovers_when_the_sender_exits_before_notification() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let token = Cancellation::default();
    if std::env::var_os("TOMA_BATCH_WAKE_CHILD").is_some() {
        assert_eq!(fs::read("marker").unwrap(), b"exit");
        let dir = std::env::current_dir().unwrap();
        let db = database(&dir).await;
        // Stop at the boundary between durable transfer and the optional FIFO hint.
        let page = p.flush_batch(&db, &scope(), None, 8, &token).await?;
        assert_eq!(page.items.len(), 2);
        assert_eq!(
            page.items[0].result,
            Ok(OutboxStatus::Enqueued { revision: 2 })
        );
        assert_eq!(
            page.items[1].result,
            Ok(OutboxStatus::Enqueued { revision: 2 })
        );
        std::process::exit(73);
    }
    let dir = directory();
    fs::write(dir.path().join("marker"), b"exit").unwrap();
    let path = dir.path().join("wake");
    fifo(&path);
    {
        let db = database(dir.path()).await;
        for id in ["a", "b"] {
            staged(&p, &db, scope(), id).await?;
        }
        let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
        let _rx = UnixWakeReceiver::open(&path, inbox)?;
        assert!(next(&mut worker).await.items.is_empty());
        let result = child(
            dir.path(),
            "flush::startup_recovers_when_the_sender_exits_before_notification",
            "exit",
        );
        assert_eq!(result.status.code(), Some(73));
        idle(&mut worker).await;
    }
    let db = database(dir.path()).await;
    let (inbox, mut worker) = p.event_worker(&db, scope(), 1, 1)?;
    let _rx = UnixWakeReceiver::open(path, inbox)?;
    for id in ["a", "b"] {
        let mut batch = next(&mut worker).await;
        assert_eq!(batch.items.len(), 1);
        let item = batch.items.pop().unwrap();
        assert_eq!(item.event.key.id(), id);
        assert_eq!(item.result?.revision, 4);
    }
    idle(&mut worker).await;
    Ok(())
}

#[tokio::test]
async fn foreign_cursor_cancellation_backpressure_and_offline_receiver_keep_separate_results()
-> Result<()> {
    let dir = directory();
    let path = dir.path().join("wake");
    fifo(&path);
    let db = database(dir.path()).await;
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let cancel = Cancellation::default();
    let tx = UnixWakeSender::new(scope(), &path)?;
    let other = Scope::new("shop", "sales", "other")?;
    for id in ["a", "b"] {
        staged(&p, &db, other.clone(), id).await?;
    }
    let foreign = p.staged_events(&db, &other, None, 1).await?;
    assert!(foreign.next.is_some());
    let busy = staged(&p, &db, scope(), "a").await?;
    p.enqueue_event(&db, &busy, 1, "occupied", "body").await?;
    let ready = staged(&p, &db, scope(), "b").await?;
    assert!(matches!(
        tx.flush_batch(&p, &db, foreign.next.as_ref(), 1, &cancel)
            .await,
        Err(Error::Denied)
    ));
    let stopped = Cancellation::default();
    stopped.cancel();
    assert!(matches!(
        tx.flush_batch(&p, &db, None, 2, &stopped).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(db.load_instance(&ready).await?.unwrap().revision(), 1);
    let full = tx.flush_batch(&p, &db, None, 1, &cancel).await?;
    assert_eq!(full.notification, None);
    assert_eq!(full.report.items[0].result, Err(Error::Full));
    let mixed = tx.flush_batch(&p, &db, None, 2, &cancel).await?;
    assert_eq!(mixed.notification, Some(Notification::Unavailable));
    assert_eq!(mixed.report.items[0].result, Err(Error::Full));
    assert_eq!(
        mixed.report.items[1].result,
        Ok(OutboxStatus::Enqueued { revision: 2 })
    );
    assert_eq!(
        p.outbox_status(&db, &busy, "changed").await?,
        Some(OutboxStatus::Pending)
    );
    assert_eq!(
        db.load_instance(&ready)
            .await?
            .unwrap()
            .delivery_status("changed"),
        Some(DeliveryStatus::Queued)
    );
    let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
    let rx = UnixWakeReceiver::open(&path, inbox)?;
    assert_eq!(tx.request_scan(), Notification::Sent);
    assert!(receive(&rx).await?);
    let batch = next(&mut worker).await;
    assert_eq!(batch.items.len(), 2);
    for item in batch.items {
        item.result?.run_result?;
    }
    assert_eq!(db.load_instance(&ready).await?.unwrap().revision(), 4);
    assert_eq!(
        db.load_instance(&busy)
            .await?
            .unwrap()
            .delivery_status("changed"),
        None
    );
    idle(&mut worker).await;
    Ok(())
}
