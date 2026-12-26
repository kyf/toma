use super::*;
use std::process::Command;

#[tokio::test]
async fn process_exit_never_repeats_an_ambiguous_call_or_a_committed_answer() -> Result<()> {
    const FLAG: &str = "TOMA_WORKFLOW_EXIT_FIXTURE";
    if let Some(point) = std::env::var_os(FLAG) {
        assert_eq!(std::fs::read("fixture.marker").unwrap(), b"workflow");
        let db = SqliteStore::open("restart.db").await?;
        template().pin(&db).await?;
        let end = Arc::new(AtomicBool::new(false));
        let seen = end.clone();
        let ambiguous = point == "ambiguous";
        let on_delivery = point == "delivery";
        let rt = Probe::default()
            .runtime()
            .observe(move |event| {
                if ambiguous && matches!(event.kind, EventKind::ToolFinished { .. }) {
                    std::process::exit(82);
                }
                if matches!(event.kind, EventKind::Ended(RunStatus::Completed)) {
                    seen.store(true, SeqCst);
                }
            })
            .policy(move |_: &Scope, action: &Action| {
                if on_delivery && matches!(action, Action::Complete(_)) && end.load(SeqCst) {
                    std::process::exit(84);
                }
                true
            });
        let p = pool(&rt, template(), 5);
        start(&db, &p).await?;
        if point == "ready" {
            std::process::exit(81);
        }
        let token = Cancellation::default();
        p.advance_workflow(&db, &key(), 1, &token).await?;
        if point == "committed" {
            std::process::exit(83);
        }
        for rev in [3, 5, 7, 9] {
            p.advance_workflow(&db, &key(), rev, &token).await?;
        }
        panic!("expected exit before delivery");
    }
    for (point, code) in [
        ("ready", 81),
        ("ambiguous", 82),
        ("committed", 83),
        ("delivery", 84),
    ] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("fixture.marker"), b"workflow").unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env(FLAG, point)
            .args([
                "--exact",
                "recovery::process_exit_never_repeats_an_ambiguous_call_or_a_committed_answer",
            ])
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let db = SqliteStore::open(dir.path().join("restart.db")).await?;
        let rebound = AgentTemplate::restore_workflow(
            &db,
            &id(),
            plan(),
            |d, c| d == agent().definition() && c.is_empty(),
            |s, p| s == &scope() && p.is_none(),
        )
        .await?;
        let probe = Probe::default();
        let rt = probe.runtime().policy(|_: &Scope, _: &Action| true);
        let p = pool(&rt, rebound, 5);
        let token = Cancellation::default();
        let state = db.load_workflow(&key()).await?.unwrap();
        let mut rev = state.revision();
        match point {
            "ambiguous" => {
                assert_eq!(
                    (rev, state.steps(), state.phase()),
                    (2, 0, WorkflowPhase::InFlight)
                );
                assert!(matches!(
                    p.advance_workflow(&db, &key(), rev, &token).await,
                    Err(Error::InvalidTransition)
                ));
                assert!(probe.calls().is_empty());
                let reviewer = Scope::new("org", "reviewer", "review")?;
                let closed = p
                    .close_interrupted_workflow(
                        &db,
                        &key(),
                        &state,
                        &reviewer,
                        "review-1",
                        |_, _, s, _| s == &state,
                    )
                    .await?;
                assert_eq!(closed.phase(), WorkflowPhase::Interrupted);
                assert_eq!(closed.interruption_review().unwrap().claimed_revision, 2);
                assert!(closed.history().is_empty());
                assert!(closed.plan().bindings.is_empty());
                assert_eq!(closed.next_action(), None);
                assert!(matches!(
                    db.change_workflow(&key(), Some(&state), WorkflowChange::Complete(json!(7)))
                        .await,
                    Err(Error::Conflict)
                ));
                assert!(matches!(
                    p.advance_workflow(&db, &key(), 3, &token).await,
                    Err(Error::InvalidTransition)
                ));
                assert!(probe.calls().is_empty());
                continue;
            }
            "ready" => assert_eq!(rev, 1),
            "committed" => assert_eq!(rev, 3),
            "delivery" => assert_eq!(rev, 11),
            _ => unreachable!(),
        }
        while rev < 11 {
            rev = p.advance_workflow(&db, &key(), rev, &token).await?.revision;
        }
        assert_eq!(
            p.read_workflow_output(&db, &key(), rev, &token).await?,
            json!({"state":"accepted"})
        );
        let expected: &[&str] = match point {
            "ready" => &["private-ticket", "review", "model", "approved"],
            "committed" => &["review", "model", "approved"],
            _ => &[],
        };
        assert_eq!(probe.calls(), expected);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct FaultStore {
    inner: MemoryStore,
    pub(super) after_claim: AtomicBool,
    pub(super) lost: AtomicUsize,
}

#[async_trait]
impl TemplateStore for FaultStore {
    async fn pin_template(&self, id: &TemplateId, t: TemplateBytes) -> Result<()> {
        self.inner.pin_template(id, t).await
    }
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>> {
        self.inner.load_template(id).await
    }
}

#[async_trait]
impl WorkflowStore for FaultStore {
    async fn load_workflow(&self, key: &RunKey) -> Result<Option<WorkflowState>> {
        self.inner.load_workflow(key).await
    }
    async fn change_workflow(
        &self,
        key: &RunKey,
        old: Option<&WorkflowState>,
        change: WorkflowChange,
    ) -> Result<WorkflowState> {
        let state = self.inner.change_workflow(key, old, change).await?;
        if state.phase() == WorkflowPhase::InFlight
            || state
                .pending_write()
                .is_some_and(|w| w.phase() == RunPhase::Reconciling)
        {
            self.after_claim.store(true, SeqCst);
        }
        if self.lost.load(SeqCst) as u64 == state.revision() {
            return Err(Error::Storage);
        }
        Ok(state)
    }
}

#[tokio::test]
async fn lost_claim_does_not_dispatch_and_lost_result_advances_without_replay() -> Result<()> {
    for lost in [2, 3] {
        let db = FaultStore::default();
        db.lost.store(lost, SeqCst);
        template().pin(&db).await?;
        let probe = Probe::default();
        let rt = probe.runtime();
        let p = pool(&rt, template(), 5);
        let token = Cancellation::default();
        start(&db, &p).await?;
        assert!(matches!(
            p.advance_workflow(&db, &key(), 1, &token).await,
            Err(Error::Storage)
        ));
        let state = db.load_workflow(&key()).await?.unwrap();
        assert_eq!(state.revision(), lost as u64);
        assert!(matches!(
            p.advance_workflow(&db, &key(), 1, &token).await,
            Err(Error::Conflict)
        ));
        if lost == 2 {
            assert!(matches!(
                p.advance_workflow(&db, &key(), 2, &token).await,
                Err(Error::InvalidTransition)
            ));
            assert!(probe.calls().is_empty());
        } else {
            p.advance_workflow(&db, &key(), 3, &token).await?;
            assert_eq!(probe.calls(), ["private-ticket", "review"]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn authority_is_checked_after_claim_and_review_needs_same_tenant_and_confirmation()
-> Result<()> {
    let db = Arc::new(FaultStore::default());
    let gate = db.clone();
    let t = AgentTemplate::new(agent(), "v1", move |_, _| !gate.after_claim.load(SeqCst))?
        .with_workflow(plan())?;
    t.pin(db.as_ref()).await?;
    let probe = Probe::default();
    let rt = probe.runtime();
    let p = pool(&rt, t, 5);
    let db = db.as_ref();
    start(db, &p).await?;
    assert!(matches!(
        p.advance_workflow(db, &key(), 1, &Cancellation::default())
            .await,
        Err(Error::Denied)
    ));
    let claim = db.load_workflow(&key()).await?.unwrap();
    assert_eq!(claim.phase(), WorkflowPhase::InFlight);
    let reviewer = Scope::new("org", "admin", "session")?;
    assert!(matches!(
        p.close_interrupted_workflow(db, &key(), &claim, &reviewer, "case", |_, _, _, _| panic!(
            "revoked"
        ))
        .await,
        Err(Error::Denied)
    ));
    db.after_claim.store(false, SeqCst);
    let other = Scope::new("other", "admin", "session")?;
    assert!(matches!(
        p.close_interrupted_workflow(db, &key(), &claim, &other, "case", |_, _, _, _| panic!(
            "wrong tenant"
        ))
        .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        p.close_interrupted_workflow(db, &key(), &claim, &reviewer, "case", |_, _, _, _| false)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 2);
    assert!(probe.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn delivery_after_commit_and_later_reads_respect_fresh_policy_and_typed_contract()
-> Result<()> {
    let db = FaultStore::default();
    let template = || {
        AgentTemplate::new(
            Agent::builder("support").output("answer").build()?,
            "v1",
            |_, _| true,
        )?
        .with_workflow(Workflow::new(vec![Model])?)
    };
    template()?.pin(&db).await?;
    let flag = Arc::new(AtomicBool::new(true));
    let live = flag.clone();
    let rt = Runtime::new(Echo)
        .output::<String, _>("answer", |_, _| true)?
        .policy(move |_: &Scope, _: &Action| live.load(SeqCst));
    let p = pool(&rt, template()?, 2);
    let token = Cancellation::default();
    p.create_workflow(&db, &key(), &id(), r#""converted""#, &token)
        .await?;
    p.advance_workflow(&db, &key(), 1, &token).await?;
    db.lost.store(5, SeqCst);
    assert!(matches!(
        p.advance_workflow(&db, &key(), 3, &token).await,
        Err(Error::Storage)
    ));
    assert_eq!(
        db.load_workflow(&key()).await?.unwrap().phase(),
        WorkflowPhase::Completed
    );
    flag.store(false, SeqCst);
    assert_eq!(
        p.read_workflow_output(&db, &key(), 5, &token).await,
        Err(Error::Denied)
    );
    flag.store(true, SeqCst);
    assert_eq!(
        p.read_workflow_output(&db, &key(), 5, &token).await?,
        json!("converted")
    );
    let reject = Runtime::new(Echo)
        .output::<String, _>("answer", |_, _| false)?
        .policy(|_: &Scope, _: &Action| true);
    assert_eq!(
        pool(&reject, template()?, 2)
            .read_workflow_output(&db, &key(), 5, &token)
            .await,
        Err(Error::InvalidOutput)
    );
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 5);
    Ok(())
}

#[tokio::test]
async fn revocation_at_segment_end_prevents_delivery_even_when_completion_is_committed()
-> Result<()> {
    let db = MemoryStore::default();
    let t = AgentTemplate::new(Agent::builder("support").build()?, "v1", |_, _| true)?
        .with_workflow(Workflow::new(vec![Model])?)?;
    t.pin(&db).await?;
    let gate = Arc::new(AtomicBool::new(true));
    let policy = gate.clone();
    let observer = gate.clone();
    let rt = Runtime::new(Echo)
        .observe(move |event| {
            if matches!(event.kind, EventKind::Ended(RunStatus::Completed)) {
                observer.store(false, SeqCst);
            }
        })
        .policy(move |_: &Scope, _: &Action| policy.load(SeqCst));
    let p = pool(&rt, t, 2);
    let token = Cancellation::default();
    start(&db, &p).await?;
    p.advance_workflow(&db, &key(), 1, &token).await?;
    assert!(matches!(
        p.advance_workflow(&db, &key(), 3, &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(
        db.load_workflow(&key()).await?.unwrap().phase(),
        WorkflowPhase::Completed
    );
    gate.store(true, SeqCst);
    assert_eq!(
        p.read_workflow_output(&db, &key(), 5, &token).await,
        Err(Error::Denied)
    );
    assert_eq!(db.load_workflow(&key()).await?.unwrap().revision(), 5);
    Ok(())
}
