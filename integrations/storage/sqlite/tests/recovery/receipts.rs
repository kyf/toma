//! Change only the reply, after the real transaction has been committed.
use super::*;
use toma::storage::Transition;

struct Mismatch<'a>(&'a dyn RunStore, u64);

#[async_trait]
impl RunStore for Mismatch<'_> {
    async fn load(&self, k: &RunKey) -> Result<Option<RunState>> {
        self.0.load(k).await
    }
    async fn commit(&self, k: &RunKey, rev: u64, change: Transition) -> Result<RunState> {
        let previous = self.0.load(k).await?;
        let actual = self.0.commit(k, rev, change.clone()).await?;
        if rev + 1 != self.1 {
            return Ok(actual);
        }
        let other = match change {
            Transition::Submit(mut i) => {
                i.call.id = "another".into();
                Transition::Submit(i)
            }
            Transition::Approve { .. } => Transition::Approve {
                actor: "other".into(),
            },
            Transition::Reject { .. } => Transition::Reject {
                actor: "other".into(),
            },
            Transition::Expire => Transition::Cancel,
            Transition::Cancel => Transition::Expire,
            Transition::ReserveWrite => return Ok(previous.unwrap()),
            Transition::Complete { .. } => Transition::Complete {
                receipt: "wrong-order".into(),
            },
        };
        RunState::advance(k, previous.as_ref(), rev, other)
    }
}

#[tokio::test]
async fn submission_and_all_review_transitions_require_the_exact_receipt() {
    let db = MemoryStore::default();
    let (rt, a, tool) = (Runtime::new(Echo), agent(), Count::default());
    let early = Mismatch(&db, 1);
    let run = rt.write_run(&a, "v1", &early, &tool).unwrap();
    assert_eq!(
        run.submit(&key("new"), "create", input(), u64::MAX)
            .await
            .unwrap_err(),
        Error::Storage
    );
    let late = Mismatch(&db, 2);
    let run = rt.write_run(&a, "v1", &late, &tool).unwrap();
    for id in ["approve", "reject", "cancel", "expire"] {
        let k = key(id);
        let outcome = if id == "expire" {
            let mut intent = db
                .load(&key("new"))
                .await
                .unwrap()
                .unwrap()
                .intent()
                .clone();
            intent.expires_at_ms = 1;
            db.commit(&k, 0, Transition::Submit(intent)).await.unwrap();
            run.resume(&k, &Cancellation::default()).await
        } else {
            let pending = run.submit(&k, "create", input(), u64::MAX).await.unwrap();
            if id == "cancel" {
                run.withdraw(&k, &pending).await
            } else {
                let decision = if id == "approve" {
                    ApprovalDecision::Approve
                } else {
                    ApprovalDecision::Reject
                };
                run.decide(&k, &pending, &reviewer(), decision, |_, _, _, _| true)
                    .await
            }
        };
        assert_eq!(outcome.unwrap_err(), Error::Storage);
        assert_eq!(db.load(&k).await.unwrap().unwrap().revision(), 2);
    }
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn uncertain_reservation_only_allows_lookup() {
    let db = MemoryStore::default();
    let (rt, a, tool) = (Runtime::new(Echo), agent(), Count::default());
    let fault = Mismatch(&db, 3);
    let run = rt.write_run(&a, "v1", &fault, &tool).unwrap();
    let k = key("reserve");
    approve(&run, &k).await;
    let cancel = Cancellation::default();
    assert_eq!(run.resume(&k, &cancel).await.unwrap_err(), Error::Storage);
    assert_eq!(
        run.resume(&k, &cancel).await.unwrap().phase(),
        RunPhase::Reconciling
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 0);
    assert_eq!(tool.lookups.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn changed_order_receipt_after_commit_never_reissues_the_write() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("runs.db");
    let tool = Orders::open(dir.path().join("orders.db")).unwrap();
    let (rt, a, k) = (Runtime::new(Echo), agent(), key("complete"));
    let cancel = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await.unwrap();
        let fault = Mismatch(&db, 4);
        let run = rt.write_run(&a, "v1", &fault, &tool).unwrap();
        approve(&run, &k).await;
        assert_eq!(run.resume(&k, &cancel).await.unwrap_err(), Error::Storage);
    }
    let db = SqliteStore::open(&path).await.unwrap();
    let restored = rt.write_run(&a, "v1", &db, &tool).unwrap();
    for _ in 0..2 {
        assert_eq!(
            restored.resume(&k, &cancel).await.unwrap().receipt(),
            Some("order-1")
        );
    }
    assert_eq!(rows(dir.path()), 1);
}

#[tokio::test]
async fn lookup_result_must_match_the_committed_receipt() {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("state.db"))
        .await
        .unwrap();
    let orders = Orders::open(dir.path().join("orders.db")).unwrap();
    let (rt, a, k) = (Runtime::new(Echo), agent(), key("lookup"));
    let fault = Mismatch(&db, 4);
    let run = rt.write_run(&a, "v1", &fault, &orders).unwrap();
    let approved = approve(&run, &k).await;
    // Simulate loss of the worker after the CRM transaction and before completion.
    db.commit(&k, approved.revision(), Transition::ReserveWrite)
        .await
        .unwrap();
    let id = k.operation_id(&approved.intent().call).unwrap();
    orders
        .write(
            WriteContext {
                scope: k.scope(),
                operation_id: &id,
            },
            input(),
        )
        .await
        .unwrap();
    let token = Cancellation::default();
    assert_eq!(run.resume(&k, &token).await.unwrap_err(), Error::Storage);
    assert_eq!(
        run.resume(&k, &token).await.unwrap().receipt(),
        Some("order-1")
    );
    assert_eq!(rows(dir.path()), 1);
}

#[tokio::test]
async fn permission_revoked_inside_completion_suppresses_delivery() {
    use std::sync::{Arc, atomic::AtomicBool};
    struct Revoke(MemoryStore, Arc<AtomicBool>);
    #[async_trait]
    impl RunStore for Revoke {
        async fn load(&self, k: &RunKey) -> Result<Option<RunState>> {
            self.0.load(k).await
        }
        async fn commit(&self, k: &RunKey, rev: u64, change: Transition) -> Result<RunState> {
            let saved = self.0.commit(k, rev, change).await?;
            if saved.phase() == RunPhase::Completed {
                self.1.store(false, Ordering::SeqCst);
            }
            Ok(saved)
        }
    }
    let enabled = Arc::new(AtomicBool::new(true));
    let db = Revoke(MemoryStore::default(), enabled.clone());
    let rt = Runtime::new(Echo).policy(move |_: &Scope, _: &Action| enabled.load(Ordering::SeqCst));
    let (a, k, tool) = (agent(), key("revoke"), Count::default());
    let run = rt.write_run(&a, "v1", &db, &tool).unwrap();
    approve(&run, &k).await;
    let token = Cancellation::default();
    assert_eq!(run.resume(&k, &token).await.unwrap_err(), Error::Denied);
    assert_eq!(
        db.load(&k).await.unwrap().unwrap().phase(),
        RunPhase::Completed
    );
    db.1.store(true, Ordering::SeqCst);
    assert_eq!(
        run.resume(&k, &token).await.unwrap().receipt(),
        Some("verified")
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 1);
}
