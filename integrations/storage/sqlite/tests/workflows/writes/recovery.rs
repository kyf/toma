use super::*;
use crate::recovery::FaultStore;
use std::{fs, io::Write as _, path::PathBuf, process::Command};

#[tokio::test]
async fn two_connections_can_only_reserve_once_and_share_once() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("race.db");
    let a = SqliteStore::open(&file).await?;
    let b = SqliteStore::open(&file).await?;
    let rt = Runtime::new(Echo);
    let p = setup(&a, &rt, vec![fixed()]).await?;
    let t = Orders::new();
    submit(&a, &p, &t, "operation").await?;
    decide(&a, &p, &t, ApprovalDecision::Approve).await?;
    let snapshot = current(&a).await?;
    let key = key();
    let token = Cancellation::default();
    let l = p.workflow_approval(&a, &key, &snapshot, &t, &token).await?;
    let r = p.workflow_approval(&b, &key, &snapshot, &t, &token).await?;
    let result = tokio::join!(l.resume(), r.resume());
    assert!(matches!(
        result,
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(t.writes.load(SeqCst), 1);
    let saved = current(&b).await?;
    let l = p.workflow_approval(&a, &key, &saved, &t, &token).await?;
    let r = p.workflow_approval(&b, &key, &saved, &t, &token).await?;
    let result = tokio::join!(
        l.share_status(|_, _, _| true),
        r.share_status(|_, _, _| true)
    );
    assert!(matches!(
        result,
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(current(&b).await?.revision(), 6);
    assert_eq!(current(&a).await?.settled_writes().count(), 1);
    Ok(())
}

#[tokio::test]
async fn loss_of_reservation_or_receipt_or_share_ack_never_grants_another_write() -> Result<()> {
    for rev in [4, 5, 6] {
        let db = FaultStore::default();
        db.lost.store(rev, SeqCst);
        let t = Orders::new();
        let rt = Runtime::new(Echo);
        let p = setup(&db, &rt, vec![fixed()]).await?;
        submit(&db, &p, &t, "operation").await?;
        decide(&db, &p, &t, ApprovalDecision::Approve).await?;
        let first = dispatch(&db, &p, &t).await;
        match rev {
            4 => {
                assert!(matches!(first, Err(Error::Storage)));
                for _ in 0..2 {
                    assert_eq!(dispatch(&db, &p, &t).await?.phase(), RunPhase::Reconciling);
                }
                assert_eq!(t.lookups.load(SeqCst), 2);
            }
            5 => {
                assert!(matches!(first, Err(Error::Storage)));
                assert_eq!(
                    current(&db).await?.pending_write().unwrap().receipt(),
                    Some("secret-receipt")
                );
                assert!(matches!(
                    dispatch(&db, &p, &t).await,
                    Err(Error::InvalidTransition)
                ));
            }
            _ => {
                first?;
                assert!(matches!(share(&db, &p, &t).await, Err(Error::Storage)));
                assert_eq!(current(&db).await?.phase(), WorkflowPhase::Ready);
                assert!(matches!(
                    share(&db, &p, &t).await,
                    Err(Error::InvalidTransition)
                ));
            }
        }
        assert_eq!(current(&db).await?.revision(), rev as u64);
        assert_eq!(t.writes.load(SeqCst), usize::from(rev != 4));
    }
    Ok(())
}

#[tokio::test]
async fn revocation_after_reservation_allows_only_later_reconciliation() -> Result<()> {
    let db = Arc::new(FaultStore::default());
    let gate = db.clone();
    let rt = Runtime::new(Echo).policy(move |_: &Scope, _: &Action| !gate.after_claim.load(SeqCst));
    let db = db.as_ref();
    let t = Orders::new();
    let p = setup(db, &rt, vec![fixed()]).await?;
    submit(db, &p, &t, "operation").await?;
    decide(db, &p, &t, ApprovalDecision::Approve).await?;
    assert!(matches!(dispatch(db, &p, &t).await, Err(Error::Denied)));
    assert_eq!(
        current(db).await?.pending_write().unwrap().phase(),
        RunPhase::Reconciling
    );
    db.after_claim.store(false, SeqCst);
    dispatch(db, &p, &t).await?;
    assert_eq!((t.writes.load(SeqCst), t.lookups.load(SeqCst)), (0, 1));
    Ok(())
}

// The create-only record stands in for a separate business database.
struct External {
    path: PathBuf,
    exit_after_write: bool,
}
#[async_trait]
impl WriteTool for External {
    type Input = Order;
    fn name(&self) -> &str {
        "order"
    }
    fn version(&self) -> &str {
        "v2"
    }
    fn authorize(&self, who: &Scope, input: &Order) -> bool {
        who == &scope() && input.units == 7
    }
    async fn write(&self, c: WriteContext<'_>, _: Order) -> Result<String> {
        let mut out = fs::File::create_new(&self.path).unwrap();
        out.write_all(c.operation_id.as_bytes()).unwrap();
        out.sync_all().unwrap();
        if self.exit_after_write {
            std::process::exit(72);
        }
        Ok("receipt".into())
    }
    async fn lookup(&self, c: WriteContext<'_>, _: Order) -> Result<Option<String>> {
        assert_eq!(fs::read_to_string(&self.path).unwrap(), c.operation_id);
        Ok(Some("receipt".into()))
    }
}

#[tokio::test]
async fn real_exit_before_dispatch_after_business_commit_and_before_handoff() -> Result<()> {
    const FLAG: &str = "TOMA_WORKFLOW_WRITE_EXIT_TEST";
    let rt = Runtime::new(Echo);
    if let Some(point) = std::env::var_os(FLAG) {
        assert_eq!(fs::read("marker").unwrap(), b"write");
        let db = SqliteStore::open("orders.db").await?;
        let t = External {
            path: "external".into(),
            exit_after_write: point == "committed",
        };
        let p = setup(&db, &rt, vec![fixed()]).await?;
        submit(&db, &p, &t, "operation").await?;
        decide(&db, &p, &t, ApprovalDecision::Approve).await?;
        if point == "approved" {
            std::process::exit(71);
        }
        dispatch(&db, &p, &t).await?;
        std::process::exit(73);
    }
    for (point, code) in [("approved", 71), ("committed", 72), ("saved", 73)] {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("marker"), b"write").unwrap();
        let output=Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path()).env(FLAG,point)
            .args(["--exact","writes::recovery::real_exit_before_dispatch_after_business_commit_and_before_handoff"])
            .output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let db = SqliteStore::open(dir.path().join("orders.db")).await?;
        let p = pool(&rt, build(vec![fixed()])?, 6);
        let t = External {
            path: dir.path().join("external"),
            exit_after_write: false,
        };
        let state = current(&db).await?.pending_write().unwrap();
        match point {
            "approved" => {
                assert_eq!(state.phase(), RunPhase::Approved);
                assert!(!t.path.exists());
            }
            "committed" => {
                assert_eq!(state.phase(), RunPhase::Reconciling);
                assert!(t.path.exists());
            }
            _ => assert_eq!(state.phase(), RunPhase::Completed),
        }
        if code != 73 {
            assert_eq!(dispatch(&db, &p, &t).await?.receipt(), Some("receipt"));
        }
        assert!(matches!(
            dispatch(&db, &p, &t).await,
            Err(Error::InvalidTransition)
        ));
        let next = share(&db, &p, &t).await?;
        assert_eq!(
            p.advance_workflow(&db, &key(), next.revision, &Cancellation::default())
                .await?
                .output,
            Some(json!({"completed":true,"status":"completed"}))
        );
        assert!(t.path.exists());
    }
    Ok(())
}
