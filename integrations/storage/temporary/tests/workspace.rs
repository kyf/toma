use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use toma::{
    ArtifactAccess as Access, ArtifactFile, ArtifactStorage, Cancellation, Error, Result, Scope,
    Workspace,
};
use toma_storage_temporary::TemporaryFiles;

fn scope(who: &str) -> Scope {
    Scope::new("acme", who, "task-1").unwrap()
}
fn permits(s: &Scope, _: &str, action: Access) -> bool {
    matches!(
        (s.subject.as_str(), action),
        ("author", Access::Stage) | ("reviewer", Access::Review) | ("recipient", Access::Deliver)
    )
}
fn make() -> Result<Workspace> {
    Workspace::new(
        scope("owner"),
        Cancellation::default(),
        2,
        64,
        TemporaryFiles,
        permits,
    )
}

#[test]
fn files_are_private_authorized_and_bound_to_the_exact_workspace() -> Result<()> {
    let w = make()?;
    let a = scope("author");
    let r = scope("reviewer");
    let d = scope("recipient");
    let reference = w.stage(&a, "fix.patch", None, b"first")?;
    assert_eq!(reference.bytes(), 5);
    assert_eq!(reference.revision(), 1);
    assert_eq!(w.deliver(&d, &reference), Err(Error::Denied));
    assert!(matches!(
        w.stage(&r, "fix.patch", Some(&reference), b"bad"),
        Err(Error::Denied)
    ));
    assert_eq!(w.review(&a, &reference, |_| panic!()), Err(Error::Denied));
    w.review(&r, &reference, |bytes| bytes == b"first")?;
    assert_eq!(w.deliver(&d, &reference)?, b"first");
    assert_eq!(w.deliver(&d, &reference)?, b"first");
    let foreign = make()?;
    let duplicate = foreign.stage(&a, "fix.patch", None, b"first")?;
    assert_eq!(duplicate.sha256(), reference.sha256());
    assert_eq!(foreign.deliver(&d, &reference), Err(Error::Conflict));
    assert_eq!(w.deliver(&d, &duplicate), Err(Error::Conflict));
    for stranger in [
        Scope::new("acme", "recipient", "task-2")?,
        Scope::new("other", "recipient", "task-1")?,
        r,
    ] {
        assert_eq!(w.deliver(&stranger, &reference), Err(Error::Denied));
    }
    Ok(())
}

#[test]
fn a_permissive_hook_cannot_enable_self_approval_or_cross_tenant_access() -> Result<()> {
    let w = Workspace::new(
        scope("owner"),
        Cancellation::default(),
        1,
        8,
        TemporaryFiles,
        |_, _, _| true,
    )?;
    let a = scope("author");
    let reference = w.stage(&a, "fix", None, b"x")?;
    assert_eq!(w.review(&a, &reference, |_| panic!()), Err(Error::Denied));
    let other = Scope::new("other", "reviewer", "task-1")?;
    assert_eq!(
        w.review(&other, &reference, |_| panic!()),
        Err(Error::Denied)
    );
    assert!(matches!(
        w.stage(&other, "fix", Some(&reference), b"y"),
        Err(Error::Denied)
    ));
    Ok(())
}

#[test]
fn replacement_invalidates_approval_and_rejected_revision_cannot_be_reconsidered() -> Result<()> {
    let w = make()?;
    let a = scope("author");
    let r = scope("reviewer");
    let d = scope("recipient");
    let old = w.stage(&a, "fix", None, b"old")?;
    w.review(&r, &old, |_| true)?;
    let next = w.stage(&a, "fix", Some(&old), b"new")?;
    assert_eq!(next.revision(), 2);
    assert_ne!(next.sha256(), old.sha256());
    assert_eq!(w.deliver(&d, &old), Err(Error::Conflict));
    assert_eq!(w.deliver(&d, &next), Err(Error::Denied));
    w.review(&r, &next, |_| false)?;
    assert_eq!(w.review(&r, &next, |_| panic!()), Err(Error::Conflict));
    assert_eq!(w.deliver(&d, &next), Err(Error::Denied));
    assert!(matches!(
        w.stage(&a, "fix", Some(&old), b"rollback"),
        Err(Error::Conflict)
    ));
    let third = w.stage(&a, "fix", Some(&next), b"fixed")?;
    w.review(&r, &third, |bytes| bytes == b"fixed")?;
    assert_eq!(w.deliver(&d, &third)?, b"fixed");
    Ok(())
}

#[test]
fn no_user_paths_or_over_commit_and_failed_stage_preserves_current_bytes() -> Result<()> {
    let w = make()?;
    let a = scope("author");
    for path in [
        "",
        "..",
        "/tmp/file",
        "a/b",
        "a\\b",
        ".env",
        "file\nname",
        "a:b",
    ] {
        assert!(matches!(
            w.stage(&a, path, None, b"x"),
            Err(Error::InvalidInput)
        ));
    }
    let id = w.stage(&a, "a", None, &[0; 63])?;
    let b = w.stage(&a, "b", None, &[1])?;
    assert!(matches!(w.stage(&a, "c", None, b"x"), Err(Error::Full)));
    assert!(matches!(
        w.stage(&a, "b", Some(&id), b"x"),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        w.stage(&a, "b", Some(&b), b"xx"),
        Err(Error::Full)
    ));
    w.review(&scope("reviewer"), &b, |data| data == [1])?;
    assert_eq!(w.deliver(&scope("recipient"), &b)?, [1]);
    let _smaller = w.stage(&a, "a", Some(&id), b"x")?;
    w.stage(&a, "b", Some(&b), &[0; 63])?;
    Ok(())
}

#[test]
fn replacing_while_reviewing_does_not_commit_a_stale_decision() -> Result<()> {
    let w = make()?;
    let a = scope("author");
    let old = w.stage(&a, "fix", None, b"old")?;
    let mut replacement = None;
    let decision = w.review(&scope("reviewer"), &old, |bytes| {
        assert_eq!(bytes, b"old");
        replacement = Some(w.stage(&a, "fix", Some(&old), b"new").unwrap());
        true
    });
    assert_eq!(decision, Err(Error::Conflict));
    assert_eq!(
        w.deliver(&scope("recipient"), &replacement.unwrap()),
        Err(Error::Denied)
    );
    Ok(())
}

#[test]
fn two_simultaneous_reviewers_can_record_only_one_decision() -> Result<()> {
    let w = make()?;
    let reference = w.stage(&scope("author"), "fix", None, b"new")?;
    let both = Barrier::new(2);
    std::thread::scope(|s| {
        let run = |decision| {
            w.review(&scope("reviewer"), &reference, |_| {
                both.wait();
                decision
            })
        };
        let one = s.spawn(move || run(true));
        let two = s.spawn(move || run(false));
        let outcomes = [one.join().unwrap(), two.join().unwrap()];
        assert!(outcomes.contains(&Err(Error::Conflict)));
        assert!(outcomes.contains(&Ok(())));
        assert_eq!(
            w.deliver(&scope("recipient"), &reference).is_ok(),
            outcomes[0].is_ok()
        );
    });
    Ok(())
}

#[test]
fn concurrent_writers_have_one_winner_and_one_revision() -> Result<()> {
    let w = make()?;
    let reference = w.stage(&scope("author"), "fix", None, b"old")?;
    let both = Barrier::new(2);
    std::thread::scope(|s| {
        let run = || {
            both.wait();
            w.stage(&scope("author"), "fix", Some(&reference), b"new")
        };
        let one = s.spawn(run);
        let two = s.spawn(run);
        let outcomes = [one.join().unwrap(), two.join().unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .filter(|r| matches!(r, Err(Error::Conflict)))
                .count(),
            1
        );
        assert_eq!(outcomes.into_iter().flatten().next().unwrap().revision(), 2);
    });
    Ok(())
}

#[test]
fn author_and_reviewer_authority_must_still_hold_at_delivery() -> Result<()> {
    let grantee = Arc::new(AtomicUsize::new(0));
    let deny = grantee.clone();
    let w = Workspace::new(
        scope("owner"),
        Cancellation::default(),
        2,
        64,
        TemporaryFiles,
        move |s, n, action| {
            let code = match action {
                Access::Stage => 1,
                Access::Review => 2,
                Access::Deliver => 3,
            };
            permits(s, n, action) && deny.load(Ordering::Relaxed) != code
        },
    )?;
    let reference = w.stage(&scope("author"), "fix", None, b"new")?;
    assert_eq!(
        w.review(&scope("reviewer"), &reference, |_| {
            grantee.store(2, Ordering::Relaxed);
            true
        }),
        Err(Error::Denied)
    );
    grantee.store(0, Ordering::Relaxed);
    w.review(&scope("reviewer"), &reference, |_| true)?;
    for code in 1..=3 {
        grantee.store(code, Ordering::Relaxed);
        assert_eq!(
            w.deliver(&scope("recipient"), &reference),
            Err(Error::Denied)
        );
    }
    Ok(())
}

#[derive(Clone, Default)]
struct Probe {
    modified: Arc<AtomicBool>,
    dropped: Arc<AtomicUsize>,
}
struct Tracked(Arc<dyn ArtifactFile>, Probe);
impl ArtifactStorage for Probe {
    fn create(&self, data: &[u8]) -> Result<Arc<dyn ArtifactFile>> {
        Ok(Arc::new(Tracked(
            TemporaryFiles.create(data)?,
            self.clone(),
        )))
    }
}
impl ArtifactFile for Tracked {
    fn read(&self, n: usize) -> Result<Vec<u8>> {
        let mut data = self.0.read(n)?;
        if self.1.modified.load(Ordering::Relaxed) {
            data[0] ^= 1;
        }
        Ok(data)
    }
}
impl Drop for Tracked {
    fn drop(&mut self) {
        self.1.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn corrupted_data_is_never_reviewed_or_delivered_and_cancellation_closes_files() -> Result<()>
{
    let probe = Probe::default();
    let stop = Cancellation::default();
    let w = Workspace::new(scope("owner"), stop.clone(), 2, 64, probe.clone(), permits)?;
    let id = w.stage(&scope("author"), "fix", None, b"abc")?;
    probe.modified.store(true, Ordering::Relaxed);
    assert_eq!(
        w.review(&scope("reviewer"), &id, |_| panic!()),
        Err(Error::Storage)
    );
    probe.modified.store(false, Ordering::Relaxed);
    w.review(&scope("reviewer"), &id, |_| true)?;
    probe.modified.store(true, Ordering::Relaxed);
    assert_eq!(w.deliver(&scope("recipient"), &id), Err(Error::Storage));
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 0);
    let (cleaned, ()) = tokio::join!(biased;w.cleanup_on_cancel(),async {stop.cancel()});
    cleaned?;
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 1);
    assert_eq!(w.deliver(&scope("recipient"), &id), Err(Error::Cancelled));
    assert!(matches!(
        w.stage(&scope("author"), "a", None, b"y"),
        Err(Error::Cancelled)
    ));
    Ok(())
}

#[test]
fn cancel_in_review_drops_the_file_without_issuing_a_decision() -> Result<()> {
    let probe = Probe::default();
    let stop = Cancellation::default();
    let w = Workspace::new(scope("owner"), stop.clone(), 2, 64, probe.clone(), permits)?;
    let id = w.stage(&scope("author"), "fix", None, b"abc")?;
    assert_eq!(
        w.review(&scope("reviewer"), &id, |_| {
            stop.cancel();
            true
        }),
        Err(Error::Cancelled)
    );
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test]
async fn a_failed_or_dropped_reviewer_cannot_deliver_and_may_be_replaced() -> Result<()> {
    let w = make()?;
    let id = w.stage(&scope("author"), "fix", None, b"v1")?;
    let r = scope("reviewer");
    let d = scope("recipient");
    assert_eq!(
        w.review_async(&r, &id, async |_| Err(Error::Model)).await,
        Err(Error::Model)
    );
    tokio::select! {
        biased;
        _=w.review_async(&r,&id,async |_|std::future::pending().await)=>panic!(),
        _=std::future::ready(())=>{}
    }
    assert_eq!(w.deliver(&d, &id), Err(Error::Denied));
    w.review_async(&r, &id, async |bytes| Ok(bytes == b"v1"))
        .await?;
    assert_eq!(w.deliver(&d, &id)?, b"v1");
    Ok(())
}

#[tokio::test]
async fn cancelling_parent_interrupts_waiting_reviewer_and_releases_handles() -> Result<()> {
    let probe = Probe::default();
    let stop = Cancellation::default();
    let w = Workspace::new(scope("owner"), stop.clone(), 2, 64, probe.clone(), permits)?;
    let id = w.stage(&scope("author"), "fix", None, b"v1")?;
    let r = scope("reviewer");
    let (result, ()) = tokio::join!(biased;
        w.review_async(&r,&id,async |_|std::future::pending().await),
        async {stop.cancel()}
    );
    assert_eq!(result, Err(Error::Cancelled));
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 1);
    Ok(())
}
