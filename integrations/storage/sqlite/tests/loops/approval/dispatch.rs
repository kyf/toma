use super::*;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use toma::storage::TemplateBytes;

// A create-only file stands in for the independent business system. Even if
// the process dies before SQLite acknowledges the result, the receipt remains.
struct Ledger {
    path: PathBuf,
    writes: AtomicUsize,
    reads: AtomicUsize,
    allowed: AtomicBool,
    stop_after_write: bool,
}

impl Ledger {
    fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("order.receipt"),
            writes: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            allowed: AtomicBool::new(true),
            stop_after_write: false,
        }
    }
    fn counts(&self) -> (usize, usize) {
        (
            self.writes.load(Ordering::SeqCst),
            self.reads.load(Ordering::SeqCst),
        )
    }
    fn check(ctx: WriteContext<'_>, order: Order) {
        assert_eq!(ctx.scope, &scope());
        assert_eq!(order.units, 7);
        assert_eq!(
            ctx.operation_id,
            r#"["org","operator","desk","ticket","place","order-42"]"#
        );
    }
}

#[async_trait]
impl WriteTool for Ledger {
    type Input = Order;
    fn name(&self) -> &str {
        "place"
    }
    fn version(&self) -> &str {
        "orders-v1"
    }
    fn authorize(&self, who: &Scope, order: &Order) -> bool {
        who == &scope() && order.units == 7 && self.allowed.load(Ordering::SeqCst)
    }
    async fn write(&self, ctx: WriteContext<'_>, order: Order) -> Result<String> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Self::check(ctx, order);
        let mut file = fs::File::create_new(&self.path).unwrap();
        file.write_all(b"private-receipt").unwrap();
        file.sync_all().unwrap();
        if self.stop_after_write {
            std::process::exit(82);
        }
        Ok("private-receipt".into())
    }
    async fn lookup(&self, ctx: WriteContext<'_>, order: Order) -> Result<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Self::check(ctx, order);
        Ok(fs::read_to_string(&self.path).ok())
    }
}

fn runtime() -> Runtime {
    proposes(json!({"units":7}))
}

async fn approve(db: &dyn LoopStore, p: &InstancePool<'_>, tool: &Ledger) -> Result<LoopState> {
    let pending = waiting(db, p, tool).await?;
    p.loop_approval(db, &key(), &pending, tool, &Cancellation::default())
        .await?
        .decide(&reviewer(), ApprovalDecision::Approve, |_, _, _, _| true)
        .await?;
    let state = db.load_loop(&key()).await?.unwrap();
    assert_eq!(state.revision(), 5);
    assert_eq!(state.pending_write().unwrap().phase(), RunPhase::Approved);
    Ok(state)
}

async fn resume(
    db: &dyn LoopStore,
    p: &InstancePool<'_>,
    tool: &Ledger,
    state: &LoopState,
) -> Result<RunState> {
    p.loop_approval(db, &key(), state, tool, &Cancellation::default())
        .await?
        .resume()
        .await
}

struct After<'a> {
    db: &'a dyn LoopStore,
    hook: &'a (dyn Fn(LoopState) -> Result<LoopState> + Send + Sync),
}

#[async_trait]
impl TemplateStore for After<'_> {
    async fn pin_template(&self, id: &TemplateId, t: TemplateBytes) -> Result<()> {
        self.db.pin_template(id, t).await
    }
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>> {
        self.db.load_template(id).await
    }
}

#[async_trait]
impl LoopStore for After<'_> {
    async fn load_loop(&self, k: &RunKey) -> Result<Option<LoopState>> {
        self.db.load_loop(k).await
    }
    async fn change_loop(
        &self,
        k: &RunKey,
        s: Option<&LoopState>,
        c: LoopChange,
    ) -> Result<LoopState> {
        (self.hook)(self.db.change_loop(k, s, c).await?)
    }
}

#[tokio::test]
async fn only_the_winner_writes_and_the_receipt_stays_out_of_history() -> Result<()> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("write.db");
    let (a, b) = (
        SqliteStore::open(&file).await?,
        SqliteStore::open(&file).await?,
    );
    let (rt, rt2) = (runtime(), runtime());
    let (p, q) = (pool(&rt, orders()?, 4), pool(&rt2, orders()?, 4));
    let tool = Ledger::new(dir.path());
    let approved = approve(&a, &p, &tool).await?;
    let (k, token) = (key(), Cancellation::default());
    let x = p.loop_approval(&a, &k, &approved, &tool, &token).await?;
    let y = q.loop_approval(&b, &k, &approved, &tool, &token).await?;
    let result = match tokio::join!(x.resume(), y.resume()) {
        (Ok(r), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(r)) => r,
        _ => panic!("exactly one reservation must win"),
    };
    assert_eq!(result.receipt(), Some("private-receipt"));
    let saved = b.load_loop(&k).await?.unwrap();
    assert_eq!(saved.revision(), 7);
    assert_eq!(saved.steps(), 1);
    assert_eq!(saved.phase(), LoopPhase::WaitingWrite);
    assert_eq!(saved.history(), approved.history());
    assert_eq!(saved.output(), None);
    assert_eq!(
        saved
            .pending_write()
            .unwrap()
            .changes_since(0)
            .map(|c| c.phase)
            .collect::<Vec<_>>(),
        [
            RunPhase::WaitingApproval,
            RunPhase::Approved,
            RunPhase::Reconciling,
            RunPhase::Completed
        ]
    );
    assert_eq!(
        resume(&a, &p, &tool, &saved).await.unwrap_err(),
        Error::InvalidTransition
    );
    assert!(matches!(
        p.advance_loop(&a, &k, 7, &token).await,
        Err(Error::InvalidTransition)
    ));
    assert!(a.load(&key()).await?.is_none());
    assert_eq!(tool.counts(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn revoke_cancel_lose_or_substitute_the_reservation_before_dispatch() -> Result<()> {
    for case in ["template", "tool", "policy", "cancel", "lost", "substitute"] {
        let db = MemoryStore::default();
        let dir = tempdir().unwrap();
        let tool = Ledger::new(dir.path());
        let permitted = Arc::new(AtomicBool::new(true));
        let live = permitted.clone();
        let raw = Arc::new(AtomicBool::new(true));
        let proposed = raw.clone();
        let rt = runtime().policy(move |_: &Scope, a: &Action| {
            !matches!(a,Action::CallTool(c) if c.id=="model-call")
                || proposed.load(Ordering::SeqCst)
        });
        let t = AgentTemplate::new(
            Agent::builder("support").write_tool("place").build()?,
            "v1",
            move |_, _| live.load(Ordering::SeqCst),
        )?;
        let p = pool(&rt, t, 4);
        let approved = approve(&db, &p, &tool).await?;
        let cancel = Cancellation::default();
        let hook = |s: LoopState| {
            assert_eq!(s.pending_write().unwrap().phase(), RunPhase::Reconciling);
            match case {
                "template" => permitted.store(false, Ordering::SeqCst),
                "tool" => tool.allowed.store(false, Ordering::SeqCst),
                "policy" => raw.store(false, Ordering::SeqCst),
                "cancel" => cancel.cancel(),
                "lost" => return Err(Error::Storage),
                "substitute" => {
                    let text = String::from_utf8(s.encode()?)
                        .unwrap()
                        .replace("private-ticket", "altered");
                    return LoopState::decode(&key(), text.as_bytes());
                }
                _ => unreachable!(),
            }
            Ok(s)
        };
        let store = After {
            db: &db,
            hook: &hook,
        };
        let err = p
            .loop_approval(&store, &key(), &approved, &tool, &cancel)
            .await?
            .resume()
            .await
            .unwrap_err();
        assert_eq!(
            err,
            match case {
                "cancel" => Error::Cancelled,
                "lost" | "substitute" => Error::Storage,
                _ => Error::Denied,
            }
        );
        assert_eq!(tool.counts(), (0, 0));
        let pending = db.load_loop(&key()).await?.unwrap();
        assert_eq!(pending.revision(), 6);
        permitted.store(true, Ordering::SeqCst);
        tool.allowed.store(true, Ordering::SeqCst);
        raw.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            assert_eq!(
                resume(&db, &p, &tool, &pending).await?.phase(),
                RunPhase::Reconciling
            );
        }
        assert_eq!(tool.counts(), (0, 2));
        assert!(db.load_loop(&key()).await?.unwrap() == pending);
    }
    Ok(())
}

#[tokio::test]
async fn stale_waiting_rejected_and_withdrawn_handles_never_write() -> Result<()> {
    for rejected in [true, false] {
        let db = MemoryStore::default();
        let rt = runtime();
        let p = pool(&rt, orders()?, 4);
        let dir = tempdir().unwrap();
        let tool = Ledger::new(dir.path());
        let (k, token) = (key(), Cancellation::default());
        let pending = waiting(&db, &p, &tool).await?;
        assert_eq!(
            resume(&db, &p, &tool, &pending).await.unwrap_err(),
            Error::InvalidTransition
        );
        let decision = if rejected {
            ApprovalDecision::Reject
        } else {
            ApprovalDecision::Approve
        };
        p.loop_approval(&db, &k, &pending, &tool, &token)
            .await?
            .decide(&reviewer(), decision, |_, _, _, _| true)
            .await?;
        if !rejected {
            let approved = db.load_loop(&k).await?.unwrap();
            let stale = p.loop_approval(&db, &k, &approved, &tool, &token).await?;
            p.loop_approval(&db, &k, &approved, &tool, &token)
                .await?
                .withdraw()
                .await?;
            assert_eq!(stale.resume().await.unwrap_err(), Error::Conflict);
        }
        let state = db.load_loop(&k).await?.unwrap();
        assert_eq!(
            resume(&db, &p, &tool, &state).await.unwrap_err(),
            Error::InvalidTransition
        );
        assert_eq!(tool.counts(), (0, 0));
    }
    Ok(())
}

#[tokio::test]
async fn process_exit_after_reservation_business_write_and_receipt_commit() -> Result<()> {
    const FLAG: &str = "TOMA_WRITE_LOOP_TEST_EXIT";
    let rt = runtime();
    let p = pool(&rt, orders()?, 4);
    if let Some(stage) = std::env::var_os(FLAG) {
        assert_eq!(fs::read("test.marker").unwrap(), b"write-loop");
        let db = SqliteStore::open("write.db").await?;
        let mut tool = Ledger::new(Path::new("."));
        tool.stop_after_write = stage == "business";
        let approved = approve(&db, &p, &tool).await?;
        let hook = |state: LoopState| {
            if stage == "reserve" && state.revision() == 6 {
                std::process::exit(81);
            }
            if stage == "confirm" && state.revision() == 7 {
                std::process::exit(83);
            }
            Ok(state)
        };
        resume(
            &After {
                db: &db,
                hook: &hook,
            },
            &p,
            &tool,
            &approved,
        )
        .await?;
        panic!("fixture did not exit at the requested boundary");
    }
    for (stage, code) in [("reserve", 81), ("business", 82), ("confirm", 83)] {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("test.marker"), b"write-loop").unwrap();
        let status=Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path()).env(FLAG,stage)
            .args(["--exact","approval::dispatch::process_exit_after_reservation_business_write_and_receipt_commit"])
            .status().unwrap();
        assert_eq!(status.code(), Some(code));
        let db = SqliteStore::open(dir.path().join("write.db")).await?;
        let tool = Ledger::new(dir.path());
        assert_eq!(tool.path.exists(), stage != "reserve");
        let saved = db.load_loop(&key()).await?.unwrap();
        if stage == "confirm" {
            assert_eq!(
                saved.pending_write().unwrap().receipt(),
                Some("private-receipt")
            );
            assert_eq!(
                resume(&db, &p, &tool, &saved).await.unwrap_err(),
                Error::InvalidTransition
            );
            assert_eq!(tool.counts(), (0, 0));
        } else {
            assert_eq!(
                saved.pending_write().unwrap().phase(),
                RunPhase::Reconciling
            );
            let result = resume(&db, &p, &tool, &saved).await?;
            assert_eq!(
                result.receipt(),
                (stage == "business").then_some("private-receipt")
            );
            assert_eq!(tool.counts(), (0, 1));
        }
        let latest = db.load_loop(&key()).await?.unwrap();
        assert_eq!(latest.revision(), if stage == "reserve" { 6 } else { 7 });
    }
    Ok(())
}

#[tokio::test]
async fn missing_audit_binding_denies_dispatch_and_lookup_projects_no_payload() -> Result<()> {
    let db = MemoryStore::default();
    let dir = tempdir().unwrap();
    let tool = Ledger::new(dir.path());
    let mapped = Arc::new(AtomicBool::new(true));
    let live = mapped.clone();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let ctx = AuditContext::new(1, 2, 3, 4, 5)?;
    let rt = runtime().audit(
        move |s, _| (s == &scope() && live.load(Ordering::SeqCst)).then_some(ctx),
        move |e| sink.lock().unwrap().push(e),
    );
    let p = pool(&rt, orders()?, 4);
    let approved = approve(&db, &p, &tool).await?;
    events.lock().unwrap().clear();
    mapped.store(false, Ordering::SeqCst);
    assert_eq!(
        resume(&db, &p, &tool, &approved).await.unwrap_err(),
        Error::Denied
    );
    assert!(db.load_loop(&key()).await?.unwrap() == approved);
    assert!(events.lock().unwrap().is_empty());
    mapped.store(true, Ordering::SeqCst);
    let after = After {
        db: &db,
        hook: &|_| Err(Error::Storage),
    };
    assert_eq!(
        resume(&after, &p, &tool, &approved).await.unwrap_err(),
        Error::Storage
    );
    let ambiguous = db.load_loop(&key()).await?.unwrap();
    mapped.store(false, Ordering::SeqCst);
    assert_eq!(
        resume(&db, &p, &tool, &ambiguous).await.unwrap_err(),
        Error::Denied
    );
    assert_eq!(tool.counts(), (0, 0));
    mapped.store(true, Ordering::SeqCst);
    let result = resume(&db, &p, &tool, &ambiguous).await?;
    assert_eq!(result.phase(), RunPhase::Reconciling);
    assert_eq!(tool.counts(), (0, 1));
    let events = events.lock().unwrap();
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            AuditKind::Started,
            AuditKind::WriteRequested,
            AuditKind::Ended {
                status: RunStatus::Failed
            },
            AuditKind::Started,
            AuditKind::WriteLookupRequested,
            AuditKind::Ended {
                status: RunStatus::Paused
            }
        ]
    );
    assert_ne!(events[1].run_id, events[4].run_id);
    assert!(events.iter().all(|e| e.context == ctx));
    assert_eq!((events[1].step, events[4].step), (2, 2));
    let raw = serde_json::to_string(&*events).unwrap();
    for private in [
        "order-42",
        "private",
        "model-call",
        "units",
        "place",
        "operator",
        "lead",
    ] {
        assert!(!raw.contains(private));
    }
    Ok(())
}

#[tokio::test]
async fn expired_approval_is_not_reserved_and_unconfirmed_calls_can_only_lookup() -> Result<()> {
    for reserve in [false, true] {
        let db = MemoryStore::default();
        let dir = tempdir().unwrap();
        let tool = Ledger::new(dir.path());
        let rt = runtime();
        let p = pool(&rt, orders()?, 4);
        let mut state = proposal(&db, &p).await?;
        // Populate the two possible historical snapshots without relying on
        // submitting and reviewing within a tiny real-time window.
        let intent = WriteIntent {
            agent: "support".into(),
            definition_version: "v1".into(),
            tool_version: "orders-v1".into(),
            call: ToolCall {
                id: "order-42".into(),
                name: "place".into(),
                arguments: json!({"units":7}),
            },
            expires_at_ms: state.started_at_ms() + 1,
        };
        for transition in [
            Transition::Submit(intent),
            Transition::Approve {
                actor: "lead".into(),
            },
        ] {
            state = db
                .change_loop(
                    &key(),
                    Some(&state),
                    LoopChange::WriteApproval {
                        transition,
                        max_steps: 4,
                        expires_at_ms: state.expires_at_ms(),
                    },
                )
                .await?;
        }
        if reserve {
            state = db
                .change_loop(
                    &key(),
                    Some(&state),
                    LoopChange::ReserveWrite {
                        max_steps: 4,
                        expires_at_ms: state.expires_at_ms(),
                    },
                )
                .await?;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
        let result = resume(&db, &p, &tool, &state).await?;
        assert_eq!(
            result.phase(),
            if reserve {
                RunPhase::Reconciling
            } else {
                RunPhase::Expired
            }
        );
        assert_eq!(tool.counts(), (0, usize::from(reserve)));
    }
    Ok(())
}

#[tokio::test]
async fn failed_writes_stay_fenced_after_lookup_errors_or_malformed_receipts() -> Result<()> {
    let db = MemoryStore::default();
    let rt = runtime();
    let p = pool(&rt, orders()?, 4);
    let tool = PlaceOrder::new();
    let token = Cancellation::default();
    let k = key();
    let submitted = waiting(&db, &p, &tool).await?;
    assert!(matches!(
        db.change_loop(
            &k,
            Some(&submitted),
            LoopChange::ReserveWrite {
                max_steps: 4,
                expires_at_ms: submitted.expires_at_ms()
            }
        )
        .await,
        Err(Error::InvalidTransition)
    ));
    p.loop_approval(&db, &k, &submitted, &tool, &token)
        .await?
        .decide(&reviewer(), ApprovalDecision::Approve, |_, _, _, _| true)
        .await?;
    let approved = db.load_loop(&k).await?.unwrap();
    assert_eq!(
        p.loop_approval(&db, &k, &approved, &tool, &token)
            .await?
            .resume()
            .await
            .unwrap_err(),
        Error::Tool
    );
    let current = db.load_loop(&k).await?.unwrap();
    assert_eq!(
        current.pending_write().unwrap().phase(),
        RunPhase::Reconciling
    );
    for _ in 0..2 {
        assert_eq!(
            p.loop_approval(&db, &k, &current, &tool, &token)
                .await?
                .resume()
                .await
                .unwrap_err(),
            Error::Tool
        );
        assert!(db.load_loop(&k).await?.unwrap() == current);
    }
    assert_eq!(tool.writes.load(Ordering::SeqCst), 1);
    assert_eq!(tool.lookups.load(Ordering::SeqCst), 2);
    for receipt in ["".into(), "bad\nref".into(), "x".repeat(257)] {
        assert!(matches!(
            db.change_loop(&k, Some(&current), LoopChange::ConfirmWrite { receipt })
                .await,
            Err(Error::InvalidTransition)
        ));
    }
    let saved = db
        .change_loop(
            &k,
            Some(&current),
            LoopChange::ConfirmWrite {
                receipt: "receipt-7".into(),
            },
        )
        .await?;
    assert_eq!(saved.pending_write().unwrap().receipt(), Some("receipt-7"));
    let raw = String::from_utf8(saved.encode()?).unwrap();
    for changed in [
        raw.replacen("\"format\":4", "\"format\":3", 1),
        raw.replace("receipt-7", ""),
        raw.replace("\"ReserveWrite\",", ""),
        raw.replace("\"revision\":7", "\"revision\":6"),
    ] {
        assert_ne!(raw, changed);
        assert!(matches!(
            LoopState::decode(&k, changed.as_bytes()),
            Err(Error::Storage)
        ));
    }
    Ok(())
}

#[path = "share.rs"]
mod share;
