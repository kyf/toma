#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use tokio::time::timeout;
use toma::*;
use toma_local::{Notification, UnixWakeReceiver, UnixWakeSender};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

fn directory() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn fifo(path: &Path) {
    assert!(
        Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

fn scope() -> Scope {
    Scope::new("shop", "sales", "orders").unwrap()
}

fn key() -> InstanceKey {
    InstanceKey::new(scope(), "desk-7").unwrap()
}

fn pool(rt: &Runtime) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: 8,
            lifetime: Duration::from_secs(120),
        },
    )
    .unwrap()
    .register(
        AgentTemplate::new(
            Agent::builder("track").build().unwrap(),
            "v1",
            |_, parent| parent.is_none(),
        )
        .unwrap(),
    )
    .unwrap()
}

async fn database(dir: &Path) -> SqliteStore {
    SqliteStore::open(dir.join("events.db")).await.unwrap()
}

async fn next(worker: &mut EventWorker<'_>) -> BatchReport {
    timeout(
        Duration::from_secs(5),
        worker.next_batch(&Cancellation::default()),
    )
    .await
    .expect("missing scan")
    .unwrap()
    .unwrap()
}

async fn idle(worker: &mut EventWorker<'_>) {
    let token = Cancellation::default();
    tokio::select! {
        biased;
        _=worker.next_batch(&token)=>panic!("unexpected scan"),
        _=std::future::ready(())=>{},
    }
}

async fn receive(rx: &UnixWakeReceiver<'_>) -> Result<bool> {
    timeout(Duration::from_secs(5), rx.receive_one())
        .await
        .expect("missing signal")
}

#[tokio::test]
async fn child_commit_wakes_a_different_process_and_duplicate_hints_coalesce() -> Result<()> {
    const FLAG: &str = "TOMA_LOCAL_WAKE_TEST_CHILD";
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    if std::env::var_os(FLAG).is_some() {
        assert_eq!(fs::read("test.marker").unwrap(), b"toma-local");
        let dir = std::env::current_dir().unwrap();
        let db = database(&dir).await;
        let sender = UnixWakeSender::new(scope(), dir.join("wake"))?;
        let queued = sender
            .enqueue(&pool, &db, &key(), 1, "private-id", "private-message")
            .await?;
        assert_eq!(queued.notification, Notification::Sent);
        assert_eq!(
            queued.state.delivery_status("private-id"),
            Some(DeliveryStatus::Queued)
        );
        assert_eq!(sender.request_scan(), Notification::Sent);
        return Ok(());
    }
    let dir = directory();
    fs::write(dir.path().join("test.marker"), b"toma-local").unwrap();
    let db = database(dir.path()).await;
    pool.create_sleeping(&db, &key(), "track", "v1").await?;
    let (inbox, mut worker) = pool.event_worker(&db, scope(), 8, 1)?;
    fifo(&dir.path().join("wake"));
    let rx = UnixWakeReceiver::open(dir.path().join("wake"), inbox)?;
    assert!(next(&mut worker).await.items.is_empty());
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_commit_wakes_a_different_process_and_duplicate_hints_coalesce",
        ])
        .current_dir(dir.path())
        .env(FLAG, "yes")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    let pending = db.load_instance(&key()).await?.unwrap();
    assert_eq!(
        pending.pending_event(),
        Some(("private-id", "private-message"))
    );
    idle(&mut worker).await;
    assert!(receive(&rx).await?);
    assert!(receive(&rx).await?);
    let mut batch = next(&mut worker).await;
    assert_eq!(batch.items.len(), 1);
    batch.items.pop().unwrap().result?.run_result?;
    let saved = db.load_instance(&key()).await?.unwrap();
    assert_eq!(
        saved.delivery_status("private-id"),
        Some(DeliveryStatus::Completed)
    );
    assert_eq!(saved.history().len(), 1);
    assert_eq!(saved.revision(), 4);
    idle(&mut worker).await;
    drop(rx);
    assert!(worker.next_batch(&Cancellation::default()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn only_a_successful_scoped_enqueue_emits_one_fixed_byte() -> Result<()> {
    let dir = directory();
    let db = database(dir.path()).await;
    let path = dir.path().join("wake");
    fifo(&path);
    let mut server = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    let _writer = fs::File::options().write(true).open(&path).unwrap();
    let sender = UnixWakeSender::new(scope(), &path)?;
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    p.create_sleeping(&db, &key(), "track", "v1").await?;
    for different in [
        Scope::new("other", "sales", "orders")?,
        Scope::new("shop", "other", "orders")?,
        Scope::new("shop", "sales", "other")?,
    ] {
        let foreign = InstanceKey::new(different, "desk-7")?;
        p.create_sleeping(&db, &foreign, "track", "v1").await?;
        assert!(matches!(
            sender.enqueue(&p, &db, &foreign, 1, "e", "text").await,
            Err(Error::Denied)
        ));
        assert_eq!(db.load_instance(&foreign).await?.unwrap().revision(), 1);
    }
    assert!(matches!(
        sender.enqueue(&p, &db, &key(), 9, "e", "text").await,
        Err(Error::Conflict)
    ));
    let mut buf = [0; 1024];
    assert_eq!(
        server.read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let saved = sender
        .enqueue(&p, &db, &key(), 1, "private-id", "private-message")
        .await?;
    assert_eq!(saved.notification, Notification::Sent);
    let size = server.read(&mut buf).unwrap();
    assert_eq!(&buf[..size], &[1]);
    assert_eq!(
        server.read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(UnixWakeSender::new(scope(), "relative").is_err());
    Ok(())
}

#[tokio::test]
async fn an_offline_receiver_does_not_undo_enqueue_and_startup_recovers_it() -> Result<()> {
    let dir = directory();
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let path = dir.path().join("offline");
    let sender = UnixWakeSender::new(scope(), &path)?;
    assert_eq!(sender.request_scan(), Notification::Unavailable);
    // No process has ever opened this FIFO, so no concurrent child can
    // still hold an inherited read descriptor between fork and exec.
    fifo(&path);
    {
        let db = database(dir.path()).await;
        p.create_sleeping(&db, &key(), "track", "v1").await?;
        let result = sender.enqueue(&p, &db, &key(), 1, "e", "stored").await?;
        assert_eq!(result.notification, Notification::Unavailable);
        assert_eq!(result.state.revision(), 2);
    }
    let db = database(dir.path()).await;
    let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
    let rx = UnixWakeReceiver::open(&path, inbox)?;
    let mut batch = next(&mut worker).await;
    batch.items.pop().unwrap().result?.run_result?;
    assert_eq!(sender.request_scan(), Notification::Sent);
    assert!(receive(&rx).await?);
    assert!(next(&mut worker).await.items.is_empty());
    assert_eq!(db.load_instance(&key()).await?.unwrap().revision(), 4);
    Ok(())
}

#[tokio::test]
async fn unknown_bytes_do_not_schedule_and_valid_hints_cannot_select_a_tenant() -> Result<()> {
    let dir = directory();
    let db = database(dir.path()).await;
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
    let path = dir.path().join("wake");
    fifo(&path);
    let rx = UnixWakeReceiver::open(&path, inbox)?;
    let mut sender = fs::File::options().write(true).open(&path).unwrap();
    let foreign = InstanceKey::new(Scope::new("other", "sales", "orders")?, "desk-7")?;
    p.create_sleeping(&db, &foreign, "track", "v1").await?;
    p.enqueue_event(&db, &foreign, 1, "e", "secret").await?;
    assert!(next(&mut worker).await.items.is_empty());
    tokio::select! {
        biased;
        _=rx.receive_one()=>panic!("unexpected signal"),
        _=std::future::ready(())=>{},
    }
    for bytes in [&[0][..], &[2], &[128], b"x"] {
        sender.write_all(bytes).unwrap();
        assert!(!receive(&rx).await?);
        idle(&mut worker).await;
    }
    sender.write_all(&[1]).unwrap();
    assert!(receive(&rx).await?);
    assert!(next(&mut worker).await.items.is_empty());
    assert_eq!(
        db.load_instance(&foreign)
            .await?
            .unwrap()
            .delivery_status("e"),
        Some(DeliveryStatus::Queued)
    );
    drop(worker);
    sender.write_all(&[1]).unwrap();
    assert_eq!(receive(&rx).await, Err(Error::Unavailable));
    Ok(())
}

#[tokio::test]
async fn full_pipe_preserves_committed_event_and_allows_hint_only_retry() -> Result<()> {
    let dir = directory();
    let path = dir.path().join("wake");
    fifo(&path);
    let db = database(dir.path()).await;
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    p.create_sleeping(&db, &key(), "track", "v1").await?;
    let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
    assert!(next(&mut worker).await.items.is_empty());
    let mut reader = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    let mut filler = fs::File::options()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    // Fill without assuming a fixed pipe capacity or blocking the runtime.
    let mut total = 0;
    for chunk in [&[1u8; 4096][..], &[1u8]] {
        loop {
            match filler.write(chunk) {
                Ok(n) if n > 0 => {
                    total += n;
                    assert!(total < 16 * 1024 * 1024);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                other => panic!("unexpected FIFO write {other:?}"),
            }
        }
    }
    let tx = UnixWakeSender::new(scope(), &path)?;
    let result = tx.enqueue(&p, &db, &key(), 1, "update", "body").await?;
    assert_eq!(result.notification, Notification::Backpressure);
    assert_eq!(
        result.state.delivery_status("update"),
        Some(DeliveryStatus::Queued)
    );
    // The same saturated pipe must not affect an independent outbox commit.
    let second = InstanceKey::new(scope(), "desk-8")?;
    p.create_sleeping(&db, &second, "track", "v1").await?;
    p.stage_event(&db, &second, "next", "private", u64::MAX)
        .await?;
    let page = tx
        .flush_batch(&p, &db, None, 8, &Cancellation::default())
        .await?;
    assert_eq!(page.notification, Some(Notification::Backpressure));
    assert_eq!(page.report.items.len(), 1);
    assert_eq!(
        page.report.items[0].result,
        Ok(OutboxStatus::Enqueued { revision: 2 })
    );
    idle(&mut worker).await;
    reader.read_exact(&mut vec![0; total]).unwrap();
    drop((reader, filler));
    let rx = UnixWakeReceiver::open(&path, inbox)?;
    assert_eq!(tx.request_scan(), Notification::Sent);
    assert!(receive(&rx).await?);
    let report = next(&mut worker).await;
    assert_eq!(report.items.len(), 2);
    for item in report.items {
        item.result?.run_result?;
    }
    assert_eq!(db.load_instance(&second).await?.unwrap().revision(), 4);
    assert_eq!(db.load_instance(&key()).await?.unwrap().revision(), 4);
    Ok(())
}

#[tokio::test]
async fn regular_files_and_symlinks_are_never_used_as_endpoints() -> Result<()> {
    let dir = directory();
    let db = database(dir.path()).await;
    let rt = Runtime::new(Echo);
    let p = pool(&rt);
    let (inbox, mut worker) = p.event_worker(&db, scope(), 8, 1)?;
    let plain = dir.path().join("plain");
    let pipe = dir.path().join("pipe");
    let link = dir.path().join("link");
    fs::write(&plain, b"unchanged").unwrap();
    fifo(&pipe);
    std::os::unix::fs::symlink(&pipe, &link).unwrap();
    let _rx = UnixWakeReceiver::open(&pipe, inbox.clone())?;
    for path in [&plain, &link] {
        assert!(matches!(
            UnixWakeReceiver::open(path, inbox.clone()),
            Err(Error::Unavailable)
        ));
        assert_eq!(
            UnixWakeSender::new(scope(), path)?.request_scan(),
            Notification::Unavailable
        );
    }
    assert_eq!(fs::read(&plain).unwrap(), b"unchanged");
    assert!(next(&mut worker).await.items.is_empty());
    idle(&mut worker).await;
    Ok(())
}

#[tokio::test]
async fn concurrent_scans_of_one_scope_claim_each_event_only_once() -> Result<()> {
    let dir = directory();
    let (a, b) = (database(dir.path()).await, database(dir.path()).await);
    let (left, right) = (Runtime::new(Echo), Runtime::new(Echo));
    let (p, q) = (pool(&left), pool(&right));
    let (tx1, mut w1) = p.event_worker(&a, scope(), 8, 1)?;
    let (tx2, mut w2) = q.event_worker(&b, scope(), 8, 1)?;
    let (x, y) = (dir.path().join("a"), dir.path().join("b"));
    fifo(&x);
    fifo(&y);
    let rx1 = UnixWakeReceiver::open(&x, tx1)?;
    let rx2 = UnixWakeReceiver::open(&y, tx2)?;
    assert!(next(&mut w1).await.items.is_empty());
    assert!(next(&mut w2).await.items.is_empty());
    p.create_sleeping(&a, &key(), "track", "v1").await?;
    let tx = UnixWakeSender::new(scope(), x)?;
    assert_eq!(
        tx.enqueue(&p, &a, &key(), 1, "ev", "hello")
            .await?
            .notification,
        Notification::Sent
    );
    assert_eq!(
        UnixWakeSender::new(scope(), y)?.request_scan(),
        Notification::Sent
    );
    assert!(receive(&rx1).await? && receive(&rx2).await?);
    let (one, two) = tokio::join!(next(&mut w1), next(&mut w2));
    let mut successes = 0;
    for item in one.items.into_iter().chain(two.items) {
        match item.result {
            Ok(delivery) => {
                delivery.run_result?;
                successes += 1;
            }
            Err(Error::Conflict) => {}
            Err(e) => return Err(e),
        }
    }
    assert_eq!(successes, 1);
    let state = b.load_instance(&key()).await?.unwrap();
    assert_eq!(state.revision(), 4);
    assert_eq!(state.history().len(), 1);
    Ok(())
}

#[path = "wake/flush.rs"]
mod flush;
