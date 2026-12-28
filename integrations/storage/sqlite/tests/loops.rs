use serde_json::{Value, json};
use std::{
    num::NonZeroU32,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::{
    storage::{LoopChange, MAX_CHECKPOINT_BYTES},
    *,
};
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn scope() -> Scope {
    Scope::new("org", "operator", "queue").unwrap()
}
fn key() -> RunKey {
    RunKey::new(scope(), "desk", "ticket", "attempt-1").unwrap()
}
fn id() -> TemplateId {
    TemplateId::new("support", "v1").unwrap()
}
fn agent() -> Agent {
    Agent::builder("support")
        .tool("lookup")
        .max_steps(8)
        .build()
        .unwrap()
}
fn template() -> AgentTemplate {
    AgentTemplate::new(agent(), "v1", |s, p| s == &scope() && p.is_none()).unwrap()
}
fn pool(rt: &Runtime, t: AgentTemplate, steps: u32) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_pairs: 2,
            max_depth: 0,
            lifetime: Duration::from_secs(180),
            tree_steps: steps,
        },
    )
    .unwrap()
    .register(t)
    .unwrap()
}

#[derive(Default, Clone)]
struct Counts {
    models: Arc<AtomicUsize>,
    tools: Arc<AtomicUsize>,
}
impl Counts {
    fn totals(&self) -> (usize, usize) {
        (
            self.models.load(Ordering::SeqCst),
            self.tools.load(Ordering::SeqCst),
        )
    }
    fn runtime(&self) -> Runtime {
        Runtime::new(self.clone()).tool(self.clone()).unwrap()
    }
}

#[async_trait]
impl ModelProvider for Counts {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        self.models.fetch_add(1, Ordering::SeqCst);
        match request.history {
            [Turn::User(s)] if s == "private-ticket" => Ok(Reply::Call(ToolCall {
                id: "call-1".into(),
                name: "lookup".into(),
                arguments: json!({"ticket":7}),
            })),
            [
                Turn::User(_),
                Turn::Assistant(Reply::Call(call)),
                Turn::ToolResult { call_id, output },
            ] if call.id == *call_id && *output == json!("private-reply") => {
                Ok(Reply::Final(json!("approved")))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    ticket: u64,
}

#[async_trait]
impl DynTool for Counts {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: "lookup".into(),
            description: "Read a ticket".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    async fn call(&self, who: &Scope, input: Value) -> Result<Value> {
        let q: Query = serde_json::from_value(input).map_err(|_| Error::InvalidInput)?;
        assert_eq!(who, &scope());
        assert_eq!(q.ticket, 7);
        self.tools.fetch_add(1, Ordering::SeqCst);
        Ok(json!("private-reply"))
    }
}

async fn start(db: &dyn LoopStore, p: &InstancePool<'_>) -> Result<u64> {
    p.create_loop(
        db,
        &key(),
        &id(),
        "private-ticket",
        &Cancellation::default(),
    )
    .await
}

async fn roundtrip(db: &dyn LoopStore) -> Result<()> {
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    let cancel = Cancellation::default();
    assert_eq!(start(db, &p).await, Err(Error::Denied));
    template().pin(db).await?;
    let mut revision = start(db, &p).await?;
    assert_eq!(revision, 1);
    assert_eq!(start(db, &p).await, Err(Error::Conflict));
    assert_eq!(calls.totals(), (0, 0));
    for (index, (kind, next, counts)) in [
        (ActionKind::Model, Some(ActionKind::Tool), (1, 0)),
        (ActionKind::Tool, Some(ActionKind::Model), (1, 1)),
        (ActionKind::Model, Some(ActionKind::Complete), (2, 1)),
        (ActionKind::Complete, None, (2, 1)),
    ]
    .into_iter()
    .enumerate()
    {
        let before = db.load_loop(&key()).await?.unwrap();
        assert_eq!(before.next_action(), Some(kind));
        let report = p.advance_loop(db, &key(), revision, &cancel).await?;
        assert_eq!(report.steps, index as u32 + 1);
        assert_eq!(report.revision, revision + 2);
        assert_eq!(report.next_action, next);
        assert_eq!(report.output, next.is_none().then(|| json!("approved")));
        let status = if next.is_some() {
            RunStatus::Paused
        } else {
            RunStatus::Completed
        };
        assert_eq!(report.events.last().unwrap().kind, EventKind::Ended(status));
        assert!(report.events.iter().all(|e| e.run_id == report.run_id));
        assert!(
            report
                .events
                .iter()
                .any(|e| e.step == report.steps && e.kind == EventKind::Proposed(kind))
        );
        assert!(!format!("{:?}", report.events).contains("private-"));
        assert!(matches!(
            p.advance_loop(db, &key(), revision, &cancel).await,
            Err(Error::Conflict)
        ));
        assert_eq!(calls.totals(), counts);
        revision = report.revision;
    }
    let terminal = db.load_loop(&key()).await?.unwrap();
    assert_eq!(terminal.phase(), LoopPhase::Completed);
    assert_eq!(terminal.output(), Some(&json!("approved")));
    assert_eq!(
        p.read_loop_output(db, &key(), revision, &cancel).await?,
        json!("approved")
    );
    assert!(db.load_loop(&key()).await?.unwrap() == terminal);
    assert!(matches!(
        p.advance_loop(db, &key(), revision, &cancel).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(calls.totals(), (2, 1));
    Ok(())
}

#[tokio::test]
async fn memory_and_sqlite_commit_one_action_before_exposing_progress() -> Result<()> {
    roundtrip(&MemoryStore::default()).await?;
    let dir = tempdir().unwrap();
    roundtrip(&SqliteStore::open(dir.path().join("loops.db")).await?).await
}

#[tokio::test]
async fn two_connections_claim_the_same_pending_tool_only_once() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("race.db");
    let db = SqliteStore::open(&path).await?;
    let other = SqliteStore::open(&path).await?;
    template().pin(&db).await?;
    let calls = Counts::default();
    let (rt, rt2) = (calls.runtime(), calls.runtime());
    let (a, b) = (pool(&rt, template(), 8), pool(&rt2, template(), 8));
    let (key, cancel) = (key(), Cancellation::default());
    let rev = start(&db, &a).await?;
    let ready = a.advance_loop(&db, &key, rev, &cancel).await?.revision;
    let (left, right) = tokio::join!(
        a.advance_loop(&db, &key, ready, &cancel),
        b.advance_loop(&other, &key, ready, &cancel)
    );
    assert!(matches!(
        (left, right),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(calls.totals(), (1, 1));
    assert_eq!(db.load_loop(&key).await?.unwrap().revision(), 5);
    Ok(())
}

#[tokio::test]
async fn process_exit_before_tool_after_tool_and_before_receipt() -> Result<()> {
    const FLAG: &str = "TOMA_LOOP_CRASH_FIXTURE";
    if let Some(at) = std::env::var_os(FLAG) {
        assert_eq!(std::fs::read("fixture.marker").unwrap(), b"test-loop");
        let store = SqliteStore::open("restart.db").await?;
        template().pin(&store).await?;
        let calls = Counts::default();
        let crash = at == "unconfirmed";
        let rt = calls.runtime().observe(move |e| {
            if crash && matches!(e.kind, EventKind::ToolFinished { .. }) {
                std::process::exit(73);
            }
        });
        // Ended is before storage commit. The final policy check happens
        // *after* commit and before advance_loop hands the answer to the host.
        let rt = if at == "completed" {
            let ended = Arc::new(AtomicBool::new(false));
            let seen = ended.clone();
            rt.observe(move |e| {
                if matches!(e.kind, EventKind::Ended(RunStatus::Completed)) {
                    seen.store(true, Ordering::SeqCst);
                }
            })
            .policy(move |_: &Scope, action: &Action| {
                if matches!(action, Action::Complete(_)) && ended.load(Ordering::SeqCst) {
                    std::process::exit(74);
                }
                true
            })
        } else {
            rt
        };
        let p = pool(&rt, template(), 8);
        let first = start(&store, &p).await?;
        let token = Cancellation::default();
        let pending = p.advance_loop(&store, &key(), first, &token).await?;
        assert_eq!(calls.totals(), (1, 0));
        if at == "pending" {
            std::process::exit(71);
        }
        p.advance_loop(&store, &key(), pending.revision, &token)
            .await?;
        assert_eq!(calls.totals(), (1, 1));
        if at == "completed" {
            p.advance_loop(&store, &key(), 5, &token).await?;
            p.advance_loop(&store, &key(), 7, &token).await?;
            panic!("expected exit before output delivery");
        }
        std::process::exit(72);
    }
    for (at, code) in [
        ("pending", 71),
        ("recorded", 72),
        ("unconfirmed", 73),
        ("completed", 74),
    ] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("fixture.marker"), b"test-loop").unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env(FLAG, at)
            .args([
                "--exact",
                "process_exit_before_tool_after_tool_and_before_receipt",
            ])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        let store = SqliteStore::open(dir.path().join("restart.db")).await?;
        let restored = AgentTemplate::restore(
            &store,
            &id(),
            |d, c| d == agent().definition() && c.is_empty(),
            |s, p| s == &scope() && p.is_none(),
        )
        .await?;
        let calls = Counts::default();
        let rt = if at == "completed" {
            calls
                .runtime()
                .policy(|s: &Scope, _: &Action| s == &scope())
        } else {
            calls.runtime()
        };
        let p = pool(&rt, restored, 8);
        let state = store.load_loop(&key()).await?.unwrap();
        let token = Cancellation::default();
        if at == "completed" {
            assert_eq!(state.phase(), LoopPhase::Completed);
            assert_eq!(state.revision(), 9);
            assert_eq!(
                p.read_loop_output(&store, &key(), 9, &token).await?,
                json!("approved")
            );
            assert!(store.load_loop(&key()).await?.unwrap() == state);
            assert_eq!(calls.totals(), (0, 0));
        } else if at == "unconfirmed" {
            assert_eq!(state.phase(), LoopPhase::InFlight);
            assert_eq!(state.next_action(), Some(ActionKind::Tool));
            assert!(matches!(
                p.advance_loop(&store, &key(), state.revision(), &token)
                    .await,
                Err(Error::InvalidTransition)
            ));
            // wait() has confirmed that the old worker is dead. This fixture
            // deliberately exits at ToolFinished, before Append can commit.
            let reviewer = Scope::new("org", "lead", "review")?;
            let closed = p
                .close_interrupted_loop(
                    &store,
                    &key(),
                    &state,
                    &reviewer,
                    "exit-73",
                    |who, target, checked, evidence| {
                        who == &reviewer
                            && target == &key()
                            && checked == &state
                            && evidence == "exit-73"
                            && status.code() == Some(73)
                    },
                )
                .await?;
            assert_eq!(closed.phase(), LoopPhase::Interrupted);
            assert_eq!(closed.interruption_review().unwrap().claimed_revision, 4);
            assert!(closed.output().is_none());
            assert_eq!(
                p.read_loop_output(&store, &key(), closed.revision(), &token)
                    .await,
                Err(Error::InvalidTransition)
            );
            assert_eq!(calls.totals(), (0, 0));
        } else {
            let mut rev = state.revision();
            assert_eq!(rev, if at == "pending" { 3 } else { 5 });
            loop {
                let report = p.advance_loop(&store, &key(), rev, &token).await?;
                if let Some(output) = report.output {
                    assert_eq!(output, json!("approved"));
                    break;
                }
                rev = report.revision;
            }
            assert_eq!(calls.totals(), (1, usize::from(at == "pending")));
        }
    }
    Ok(())
}

#[tokio::test]
async fn wrong_scope_changed_template_policy_revocation_and_cancel_preserve_pending_action()
-> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let permitted = Arc::new(AtomicBool::new(true));
    let live = permitted.clone();
    let rt = calls.runtime().policy(move |_: &Scope, a: &Action| {
        !matches!(a, Action::CallTool(_)) || live.load(Ordering::SeqCst)
    });
    let p = pool(&rt, template(), 8);
    let first = start(&db, &p).await?;
    let token = Cancellation::default();
    let rev = p.advance_loop(&db, &key(), first, &token).await?.revision;
    for who in [
        Scope::new("org", "other", "queue")?,
        Scope::new("other", "operator", "queue")?,
        Scope::new("org", "operator", "other")?,
    ] {
        let foreign = RunKey::new(who, "desk", "ticket", "attempt-1")?;
        assert!(matches!(
            p.advance_loop(&db, &foreign, rev, &token).await,
            Err(Error::Denied)
        ));
    }
    let blocked = AgentTemplate::new(agent(), "v1", |_, _| false)?;
    let drifted = AgentTemplate::new(
        Agent::builder("support")
            .tool("lookup")
            .max_steps(9)
            .build()?,
        "v1",
        |_, _| true,
    )?;
    for t in [blocked, drifted] {
        assert!(matches!(
            pool(&rt, t, 8).advance_loop(&db, &key(), rev, &token).await,
            Err(Error::Denied)
        ));
    }
    let stopped = Cancellation::default();
    stopped.cancel();
    assert!(matches!(
        p.advance_loop(&db, &key(), rev, &stopped).await,
        Err(Error::Cancelled)
    ));
    permitted.store(false, Ordering::SeqCst);
    assert!(matches!(
        p.advance_loop(&db, &key(), rev, &token).await,
        Err(Error::Denied)
    ));
    assert_eq!(db.load_loop(&key()).await?.unwrap().revision(), rev);
    assert_eq!(calls.totals(), (1, 0));
    permitted.store(true, Ordering::SeqCst);
    p.advance_loop(&db, &key(), rev, &token).await?;
    assert_eq!(calls.totals(), (1, 1));
    Ok(())
}

#[tokio::test]
async fn tighter_pool_limits_survive_a_later_larger_pool() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let calls = Counts::default();
    let rt = calls.runtime();
    let original = pool(&rt, template(), 8);
    let first = start(&db, &original).await?;
    let token = Cancellation::default();
    let rev = original
        .advance_loop(&db, &key(), first, &token)
        .await?
        .revision;
    let small = pool(&rt, template(), 2);
    let next = small.advance_loop(&db, &key(), rev, &token).await?;
    assert_eq!(db.load_loop(&key()).await?.unwrap().max_steps(), 2);
    assert!(matches!(
        original
            .advance_loop(&db, &key(), next.revision, &token)
            .await,
        Err(Error::StepLimit)
    ));
    assert_eq!(calls.totals(), (1, 1));
    Ok(())
}

#[tokio::test]
async fn stored_reservations_and_cumulative_step_numbers_survive_reopen() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let budget = BudgetKey::new(scope(), "month")?;
    let initial = ModelBudget {
        tokens: 21,
        cost_units: 78,
    };
    let limited = || {
        AgentTemplate::new(
            Agent::builder("support")
                .tool("lookup")
                .run_budget(13, 52)
                .build()?,
            "v1",
            |_, _| true,
        )
    };
    let calls = Counts::default();
    let priced = |db: SqliteStore, rate: u64| {
        let b = budget.clone();
        calls
            .runtime()
            .token_counter("default", 100, 5, |_| Ok(3))?
            .stored_model_meter(
                "default",
                TokenRates {
                    input: rate,
                    output: 5,
                },
                db,
                move |_, _, step| Some((b.clone(), format!("ticket-1/{step}"))),
            )
    };
    let token = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        db.change_budget(&budget, BudgetChange::Open(initial))
            .await?;
        limited()?.pin(&db).await?;
        let rt = priced(db.clone(), 2)?;
        let p = pool(&rt, limited()?, 8);
        let first = start(&db, &p).await?;
        p.advance_loop(&db, &key(), first, &token).await?;
    }
    let db = SqliteStore::open(&path).await?;
    let state = db.load_loop(&key()).await?.unwrap();
    assert_eq!(
        state.remaining_budget(),
        Some(ModelBudget {
            tokens: 6,
            cost_units: 26
        })
    );
    let changed = priced(db.clone(), 1)?;
    assert!(matches!(
        pool(&changed, limited()?, 8)
            .advance_loop(&db, &key(), 3, &token)
            .await,
        Err(Error::Denied)
    ));
    let rt = priced(db.clone(), 2)?;
    let p = pool(&rt, limited()?, 8);
    p.advance_loop(&db, &key(), 3, &token).await?;
    assert!(matches!(
        p.advance_loop(&db, &key(), 5, &token).await,
        Err(Error::BudgetExceeded)
    ));
    let account = db.load_budget(&budget).await?.unwrap();
    assert_eq!(account.reservations().len(), 1);
    assert!(account.find("ticket-1/1").is_some());
    assert_eq!(
        account.remaining(),
        ModelBudget {
            tokens: 14,
            cost_units: 52
        }
    );
    assert_eq!(calls.totals(), (1, 1));
    Ok(())
}

#[tokio::test]
async fn storage_rejects_modified_claim_wrong_tool_and_history_corruption() -> Result<()> {
    let db = MemoryStore::default();
    template().pin(&db).await?;
    let rt = Counts::default().runtime();
    let p = pool(&rt, template(), 8);
    let first = start(&db, &p).await?;
    p.advance_loop(&db, &key(), first, &Cancellation::default())
        .await?;
    let state = db.load_loop(&key()).await?.unwrap();
    let bytes = state.encode()?;
    let wrong = RunKey::new(scope(), "desk", "other", "attempt-1")?;
    assert!(matches!(
        LoopState::decode(&wrong, &bytes),
        Err(Error::Storage)
    ));
    let raw = String::from_utf8(bytes).unwrap();
    for forged in [
        raw.replace(
            "private-ticket",
            "private-ticket\",\"extra\":true,\"u\":\"text",
        ),
        raw.replace("\"revision\":3", "\"revision\":2"),
        raw.replace("\"format\":1", "\"format\":9"),
        raw.replace("\"id\":\"call-1\"", "\"id\":\"\""),
        raw.replace(
            "\"remaining\":null",
            "\"remaining\":{\"tokens\":100,\"cost_units\":100}",
        ),
    ] {
        assert_ne!(forged, raw);
        assert!(matches!(
            LoopState::decode(&key(), forged.as_bytes()),
            Err(Error::Storage)
        ));
    }
    let swapped = LoopState::decode(
        &key(),
        raw.replace("private-ticket", "other-ticket").as_bytes(),
    )?;
    let claim = || LoopChange::Claim {
        max_steps: state.max_steps(),
        expires_at_ms: state.expires_at_ms(),
    };
    assert!(matches!(
        db.change_loop(&key(), Some(&swapped), claim()).await,
        Err(Error::Conflict)
    ));
    let busy = db.change_loop(&key(), Some(&state), claim()).await?;
    let wrong = LoopChange::Append {
        turn: Turn::ToolResult {
            call_id: "other".into(),
            output: Value::Null,
        },
        metered_input: None,
    };
    assert!(matches!(
        db.change_loop(&key(), Some(&busy), wrong).await,
        Err(Error::Protocol)
    ));
    assert!(matches!(
        db.change_loop(&key(), Some(&busy), LoopChange::Complete(Value::Null))
            .await,
        Err(Error::InvalidTransition)
    ));
    let huge = LoopChange::Append {
        turn: Turn::ToolResult {
            call_id: "call-1".into(),
            output: json!("x".repeat(MAX_CHECKPOINT_BYTES)),
        },
        metered_input: None,
    };
    assert!(matches!(
        db.change_loop(&key(), Some(&busy), huge).await,
        Err(Error::InvalidInput)
    ));
    assert!(db.load_loop(&key()).await?.unwrap() == busy);
    Ok(())
}

struct MutableCap {
    changed: Arc<AtomicBool>,
    calls: Counts,
}
#[async_trait]
impl ModelProvider for MutableCap {
    fn capabilities(&self) -> ModelCapabilities {
        self.calls.capabilities()
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(if self.changed.load(Ordering::SeqCst) {
            8
        } else {
            4
        })
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.calls.generate(req).await
    }
}

#[tokio::test]
async fn a_cap_change_during_dispatch_never_spends_against_a_stale_quote() -> Result<()> {
    for after_reservation in [false, true] {
        let changed = Arc::new(AtomicBool::new(false));
        let calls = Counts::default();
        let provider = MutableCap {
            changed: changed.clone(),
            calls: calls.clone(),
        };
        let db = MemoryStore::default();
        let budget = BudgetKey::new(scope(), "period")?;
        db.change_budget(
            &budget,
            BudgetChange::Open(ModelBudget {
                tokens: 100,
                cost_units: 100,
            }),
        )
        .await?;
        let account = budget.clone();
        let rt = Runtime::new(provider)
            .tool(calls.clone())?
            .token_counter("default", 100, 5, |_| Ok(3))?
            .stored_model_meter(
                "default",
                TokenRates {
                    input: 2,
                    output: 5,
                },
                db.clone(),
                move |_, _, _| Some((account.clone(), "op".into())),
            )?
            .observe(move |e| {
                if matches!(
                    (&e.kind, after_reservation),
                    (EventKind::TokensEstimated { .. }, false)
                        | (EventKind::ModelReserved { .. }, true)
                ) {
                    changed.store(true, Ordering::SeqCst);
                }
            });
        template().pin(&db).await?;
        let p = pool(&rt, template(), 8);
        let rev = start(&db, &p).await?;
        let res = p
            .advance_loop(&db, &key(), rev, &Cancellation::default())
            .await;
        assert_eq!(calls.totals(), (0, 0));
        assert!(matches!(res, Err(Error::UnsupportedModel)));
        let saved = db.load_budget(&budget).await?.unwrap();
        assert_eq!(saved.reservations().len(), usize::from(after_reservation));
    }
    Ok(())
}

#[path = "loops/boundaries.rs"]
mod boundaries;

#[path = "loops/review.rs"]
mod review;

#[path = "loops/output.rs"]
mod output;

#[path = "loops/approval.rs"]
mod approval;

#[path = "loops/ack.rs"]
mod ack;
