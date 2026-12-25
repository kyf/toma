#![cfg(target_os = "linux")]

use std::{
    fs::{self, File},
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::Path,
    process::Command,
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::{TempDir, tempdir};
use toma::*;
use toma_local::LinuxInstanceQuota;
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

fn slots(n: usize) -> TempDir {
    let dir = tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    for i in 0..n {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join(i.to_string()))
            .unwrap();
    }
    dir
}

fn quota(path: &Path) -> LinuxInstanceQuota {
    LinuxInstanceQuota::default().bind("shop", path).unwrap()
}

fn scope(tenant: &str) -> Scope {
    Scope::new(tenant, "desk", "order").unwrap()
}

fn pool(rt: &Runtime, local: usize) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: local,
            max_depth: 1,
            max_pairs: 2,
            tree_steps: 8,
            lifetime: Duration::from_secs(30),
        },
    )
    .unwrap()
    .register(
        AgentTemplate::new(
            Agent::builder("root").build().unwrap(),
            "v1",
            |_, parent| parent.is_none(),
        )
        .unwrap()
        .allow_child("child", "v1")
        .unwrap(),
    )
    .unwrap()
    .register(
        AgentTemplate::new(
            Agent::builder("child").build().unwrap(),
            "v1",
            |_, parent| parent.is_some(),
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn second_process_sees_parent_and_exit_without_drop_releases_its_own_slot() -> Result<()> {
    const FLAG: &str = "TOMA_QUOTA_TEST_CHILD";
    let rt = Runtime::new(Echo);
    if std::env::var_os(FLAG).is_some() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(fs::read(here.join("marker")).unwrap(), b"quota-test");
        let p = pool(&rt, 8).shared_quota(quota(&here.join("slots")))?;
        let _held = p.spawn(scope("shop"), "root", "v1")?;
        assert!(matches!(
            p.spawn(scope("shop"), "root", "v1"),
            Err(Error::Full)
        ));
        std::process::exit(73);
    }
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("marker"), b"quota-test").unwrap();
    let parent = slots(2);
    let path = dir.path().join("slots");
    fs::rename(parent.path(), &path).unwrap();
    let p = pool(&rt, 8).shared_quota(quota(&path))?;
    let first = p.spawn(scope("shop"), "root", "v1")?;
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "second_process_sees_parent_and_exit_without_drop_releases_its_own_slot",
        ])
        .current_dir(dir.path())
        .env(FLAG, "1")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(73), "{result:?}");
    let second = p.spawn(scope("shop"), "root", "v1")?;
    assert!(matches!(
        p.spawn(scope("shop"), "root", "v1"),
        Err(Error::Full)
    ));
    drop((first, second));
    let _again = p.spawn(scope("shop"), "root", "v1")?;
    Ok(())
}

#[test]
fn children_and_independent_pools_share_slots_without_merging_tenants() -> Result<()> {
    let a = slots(2);
    let b = slots(1);
    let rt = Runtime::new(Echo);
    let p = pool(&rt, 8).shared_quota(quota(a.path()).bind("other", b.path())?)?;
    let q = pool(&rt, 8).shared_quota(quota(a.path()))?;
    let first = p.spawn(scope("shop"), "root", "v1")?;
    let child = first.child("child", "v1")?;
    let other_user = Scope::new("shop", "different", "other")?;
    assert!(matches!(
        q.spawn(other_user.clone(), "root", "v1"),
        Err(Error::Full)
    ));
    let _other = p.spawn(scope("other"), "root", "v1")?;
    assert!(matches!(
        q.spawn(scope("other"), "root", "v1"),
        Err(Error::Denied)
    ));
    first.cancellation().cancel();
    assert!(matches!(
        q.spawn(other_user.clone(), "root", "v1"),
        Err(Error::Full)
    ));
    drop(child);
    let _reclaimed = q.spawn(other_user, "root", "v1")?;
    Ok(())
}

#[test]
fn independent_admissions_cannot_exceed_the_slot_count() -> Result<()> {
    let dir = slots(3);
    let rt = Runtime::new(Echo);
    let pools: Vec<_> = (0..12)
        .map(|_| pool(&rt, 12).shared_quota(quota(dir.path())).unwrap())
        .collect();
    let barrier = Barrier::new(pools.len());
    let held = std::thread::scope(|threads| {
        let attempts: Vec<_> = pools
            .iter()
            .map(|pool| {
                threads.spawn(|| {
                    barrier.wait();
                    pool.spawn(scope("shop"), "root", "v1")
                })
            })
            .collect();
        attempts
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(held.iter().filter(|r| r.is_ok()).count(), 3);
    assert_eq!(
        held.iter()
            .filter(|r| matches!(r, Err(Error::Full)))
            .count(),
        9
    );
    drop(held);
    let _again = pools[0].spawn(scope("shop"), "root", "v1")?;
    Ok(())
}

#[test]
fn failed_local_admission_never_leaks_a_shared_slot() -> Result<()> {
    let dir = slots(2);
    let rt = Runtime::new(Echo);
    let p = pool(&rt, 1).shared_quota(quota(dir.path()))?;
    let q = pool(&rt, 8).shared_quota(quota(dir.path()))?;
    let first = p.spawn(scope("shop"), "root", "v1")?;
    assert!(matches!(first.child("child", "v1"), Err(Error::Full)));
    let _second = q.spawn(scope("shop"), "root", "v1")?;
    drop(first);
    let _third = p.spawn(scope("shop"), "root", "v1")?;
    assert!(
        pool(&rt, 1)
            .shared_quota(quota(dir.path()))?
            .shared_quota(quota(dir.path()))
            .is_err()
    );
    let used = pool(&rt, 1);
    drop(used.spawn(scope("shop"), "root", "v1")?);
    assert!(used.shared_quota(quota(dir.path())).is_err());
    Ok(())
}

#[test]
fn invalid_or_replaced_host_paths_fail_closed() -> Result<()> {
    assert!(
        LinuxInstanceQuota::default()
            .bind("shop", "relative")
            .is_err()
    );
    for n in [0, 65] {
        let dir = slots(n);
        assert!(
            LinuxInstanceQuota::default()
                .bind("shop", dir.path())
                .is_err()
        );
    }
    let a = slots(1);
    let b = slots(1);
    assert!(quota(a.path()).bind("shop", b.path()).is_err());
    assert!(quota(a.path()).bind("other", a.path()).is_err());
    let guard = quota(a.path());
    let path = a.path().join("0");
    let old = a.path().join("old");
    fs::rename(&path, &old).unwrap();
    fs::rename(b.path().join("0"), &path).unwrap();
    assert!(matches!(guard.try_acquire("shop"), Err(Error::Unavailable)));
    fs::remove_file(&path).unwrap();
    symlink(&old, &path).unwrap();
    assert!(matches!(guard.try_acquire("shop"), Err(Error::Denied)));
    fs::remove_file(&path).unwrap();
    fs::hard_link(&old, &path).unwrap();
    assert!(matches!(guard.try_acquire("shop"), Err(Error::Denied)));
    fs::remove_file(&path).unwrap();
    assert!(matches!(guard.try_acquire("shop"), Err(Error::Unavailable)));
    fs::rename(&old, &path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(guard.try_acquire("shop"), Err(Error::Denied)));
    fs::set_permissions(a.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        LinuxInstanceQuota::default()
            .bind("shop", a.path())
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn full_quota_keeps_the_event_queued_until_readmission() -> Result<()> {
    let dir = slots(1);
    let db_dir = tempdir().unwrap();
    let db = SqliteStore::open(db_dir.path().join("events.db")).await?;
    let rt = Runtime::new(Echo);
    let p = pool(&rt, 8).shared_quota(quota(dir.path()))?;
    let q = pool(&rt, 8).shared_quota(quota(dir.path()))?;
    let k = InstanceKey::new(scope("shop"), "desk-1")?;
    p.create_sleeping(&db, &k, "root", "v1").await?;
    let held = p.spawn(scope("shop"), "root", "v1")?;
    let (inbox, mut worker) = q.event_worker(&db, scope("shop"), 8, 1)?;
    q.enqueue_event(&inbox, &k, 1, "e", "hello").await?;
    let cancel = Cancellation::default();
    let batch = worker.next_batch(&cancel).await?.unwrap();
    assert_eq!(batch.items.len(), 1);
    assert!(matches!(batch.items[0].result, Err(Error::Full)));
    let queued = db.load_instance(&k).await?.unwrap();
    assert_eq!(queued.revision(), 2);
    assert_eq!(queued.delivery_status("e"), Some(DeliveryStatus::Queued));
    drop(held);
    inbox.request_scan()?;
    let mut batch = worker.next_batch(&cancel).await?.unwrap();
    batch.items.pop().unwrap().result?.run_result?;
    let saved = db.load_instance(&k).await?.unwrap();
    assert_eq!(saved.revision(), 4);
    assert_eq!(saved.history().len(), 1);
    let _done = p.spawn(scope("shop"), "root", "v1")?;
    Ok(())
}

#[test]
fn admission_rechecks_authorization_and_drops_permit_on_revocation() -> Result<()> {
    struct Gate(Arc<AtomicBool>, LinuxInstanceQuota);
    impl InstanceQuota for Gate {
        fn try_acquire(&self, tenant: &str) -> Result<Box<dyn Send + Sync>> {
            let permit = self.1.try_acquire(tenant)?;
            self.0.store(false, Ordering::SeqCst);
            Ok(permit)
        }
    }
    let dir = slots(1);
    let rt = Runtime::new(Echo);
    let allowed = Arc::new(AtomicBool::new(true));
    let auth = allowed.clone();
    let p = pool(&rt, 1)
        .register(AgentTemplate::new(
            Agent::builder("guarded").build()?,
            "v1",
            move |_, _| auth.load(Ordering::SeqCst),
        )?)?
        .shared_quota(Gate(allowed, quota(dir.path())))?;
    assert!(matches!(
        p.spawn(scope("shop"), "guarded", "v1"),
        Err(Error::Denied)
    ));
    let _slot = quota(dir.path()).try_acquire("shop")?;
    Ok(())
}

#[tokio::test]
async fn exit_after_claim_frees_capacity_but_does_not_grant_event_replay() -> Result<()> {
    struct ExitInModel;
    #[async_trait]
    impl ModelProvider for ExitInModel {
        async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
            std::process::exit(71)
        }
    }
    const FLAG: &str = "TOMA_QUOTA_CRASH_CHILD";
    let k = InstanceKey::new(scope("shop"), "in-flight")?;
    if std::env::var_os(FLAG).is_some() {
        let dir = std::env::current_dir().unwrap();
        assert_eq!(fs::read(dir.join("marker")).unwrap(), b"crash-test");
        let rt = Runtime::new(ExitInModel);
        let p = pool(&rt, 1).shared_quota(quota(&dir.join("slots")))?;
        let db = SqliteStore::open(dir.join("events.db")).await?;
        p.deliver_event(&db, &k, 2, "e", &Cancellation::default())
            .await?;
        panic!("expected child exit during model dispatch");
    }
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("marker"), b"crash-test").unwrap();
    let path = dir.path().join("slots");
    let locks = slots(1);
    fs::rename(locks.path(), &path).unwrap();
    let rt = Runtime::new(Echo);
    let p = pool(&rt, 1).shared_quota(quota(&path))?;
    let db = SqliteStore::open(dir.path().join("events.db")).await?;
    p.create_sleeping(&db, &k, "root", "v1").await?;
    p.enqueue_event(&db, &k, 1, "e", "hello").await?;
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "exit_after_claim_frees_capacity_but_does_not_grant_event_replay",
        ])
        .current_dir(dir.path())
        .env(FLAG, "1")
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(71), "{child:?}");
    let state = db.load_instance(&k).await?.unwrap();
    assert_eq!(state.revision(), 3);
    assert_eq!(state.delivery_status("e"), Some(DeliveryStatus::Processing));
    let cancel = Cancellation::default();
    assert!(
        p.dispatch_batch(&db, k.scope(), None, 8, 1, &cancel)
            .await?
            .items
            .is_empty()
    );
    assert!(matches!(
        p.deliver_event(&db, &k, 3, "e", &cancel).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(db.load_instance(&k).await?.unwrap().revision(), 3);
    p.spawn(scope("shop"), "root", "v1")?
        .run_once("unrelated")
        .await
        .output?;
    Ok(())
}
