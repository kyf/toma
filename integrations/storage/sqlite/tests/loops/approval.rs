use super::*;
use toma::storage::Transition;
use toma_mock::Scripted;

#[derive(serde::Serialize, serde::Deserialize)]
struct Order {
    units: u32,
}

struct PlaceOrder {
    permitted: AtomicBool,
    version: &'static str,
    writes: AtomicUsize,
    lookups: AtomicUsize,
}

impl PlaceOrder {
    fn new() -> Self {
        Self {
            permitted: AtomicBool::new(true),
            version: "orders-v1",
            writes: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
        }
    }
    fn assert_idle(&self) {
        assert_eq!(self.writes.load(Ordering::SeqCst), 0);
        assert_eq!(self.lookups.load(Ordering::SeqCst), 0);
    }
}

#[async_trait]
impl WriteTool for PlaceOrder {
    type Input = Order;
    fn name(&self) -> &str {
        "place"
    }
    fn version(&self) -> &str {
        self.version
    }
    fn authorize(&self, who: &Scope, input: &Order) -> bool {
        self.permitted.load(Ordering::SeqCst) && who == &scope() && input.units == 7
    }
    async fn write(&self, _: WriteContext<'_>, _: Order) -> Result<String> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Err(Error::Tool)
    }
    async fn lookup(&self, _: WriteContext<'_>, _: Order) -> Result<Option<String>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Err(Error::Tool)
    }
}

fn orders() -> Result<AgentTemplate> {
    AgentTemplate::new(
        Agent::builder("support").write_tool("place").build()?,
        "v1",
        |s, parent| s == &scope() && parent.is_none(),
    )
}

fn proposes(arguments: Value) -> Runtime {
    Runtime::new(Scripted(vec![Reply::Call(ToolCall {
        id: "model-call".into(),
        name: "place".into(),
        arguments,
    })]))
}

fn reviewer() -> Scope {
    Scope::new("org", "lead", "review").unwrap()
}

async fn proposal(db: &dyn LoopStore, p: &InstancePool<'_>) -> Result<LoopState> {
    orders()?.pin(db).await?;
    start(db, p).await?;
    let token = Cancellation::default();
    p.advance_loop(db, &key(), 1, &token).await?;
    let proposed = db.load_loop(&key()).await?.unwrap();
    assert_eq!(proposed.revision(), 3);
    assert_eq!(proposed.next_action(), Some(ActionKind::Tool));
    Ok(proposed)
}

async fn waiting(
    db: &dyn LoopStore,
    p: &InstancePool<'_>,
    tool: &impl WriteTool<Input = Order>,
) -> Result<LoopState> {
    let proposed = proposal(db, p).await?;
    let wait = p
        .loop_approval(db, &key(), &proposed, tool, &Cancellation::default())
        .await?
        .submit("order-42", proposed.expires_at_ms())
        .await?;
    assert_eq!(wait.phase(), RunPhase::WaitingApproval);
    assert_eq!(wait.intent().call.id, "order-42");
    assert_eq!(wait.intent().call.arguments, json!({"units":7}));
    assert_eq!(wait.intent().tool_version, "orders-v1");
    let state = db.load_loop(&key()).await?.unwrap();
    assert_eq!(state.phase(), LoopPhase::WaitingWrite);
    assert_eq!(state.revision(), 4);
    assert_eq!(state.next_action(), None);
    assert_eq!(state.steps(), 1);
    assert!(state.pending_write().unwrap().intent() == wait.intent());
    assert!(
        matches!(state.history().last(), Some(Turn::Assistant(Reply::Call(c))) if c.id=="model-call")
    );
    Ok(state)
}

#[tokio::test]
async fn submitted_rejected_approved_and_withdrawn_never_dispatch_as_normal_tools() -> Result<()> {
    for decision in [ApprovalDecision::Reject, ApprovalDecision::Approve] {
        let db = MemoryStore::default();
        let rt = proposes(json!({"units":7}));
        let p = pool(&rt, orders()?, 4);
        let tool = PlaceOrder::new();
        let token = Cancellation::default();
        let state = waiting(&db, &p, &tool).await?;
        assert!(db.load(&key()).await?.is_none());
        assert!(matches!(
            p.advance_loop(&db, &key(), 4, &token).await,
            Err(Error::InvalidTransition)
        ));
        let decided = p
            .loop_approval(&db, &key(), &state, &tool, &token)
            .await?
            .decide(&reviewer(), decision, |who, k, intent, d| {
                who == &reviewer()
                    && k == &key()
                    && d == decision
                    && intent == state.pending_write().unwrap().intent()
            })
            .await?;
        assert_eq!(decided.actor(), Some("lead"));
        let saved = db.load_loop(&key()).await?.unwrap();
        assert_eq!(saved.revision(), 5);
        assert_eq!(saved.steps(), 1);
        assert!(matches!(
            p.advance_loop(&db, &key(), 5, &token).await,
            Err(Error::InvalidTransition)
        ));
        assert_eq!(
            p.read_loop_output(&db, &key(), 5, &token).await,
            Err(Error::InvalidTransition)
        );
        let withdraw = p
            .loop_approval(&db, &key(), &saved, &tool, &token)
            .await?
            .withdraw()
            .await;
        if decision == ApprovalDecision::Approve {
            assert_eq!(decided.phase(), RunPhase::Approved);
            assert_eq!(withdraw?.phase(), RunPhase::Cancelled);
        } else {
            assert_eq!(decided.phase(), RunPhase::Rejected);
            assert_eq!(withdraw.unwrap_err(), Error::InvalidTransition);
        }
        tool.assert_idle();
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_racing_submit_and_opposite_reviews_persist_only_one_of_each() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("approval.db");
    let rt = proposes(json!({"units":7}));
    let p = pool(&rt, orders()?, 4);
    let tool = PlaceOrder::new();
    let (k, token) = (key(), Cancellation::default());
    let (a, b) = (
        SqliteStore::open(&path).await?,
        SqliteStore::open(&path).await?,
    );
    let proposed = proposal(&a, &p).await?;
    let left = p.loop_approval(&a, &k, &proposed, &tool, &token).await?;
    let right = p.loop_approval(&b, &k, &proposed, &tool, &token).await?;
    let (x, y) = tokio::join!(
        left.submit("case-a", proposed.expires_at_ms()),
        right.submit("case-b", proposed.expires_at_ms())
    );
    let winner = match (x, y) {
        (Ok(ok), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(ok)) => ok,
        _ => panic!("expected exactly one committed submission"),
    };
    let submitted = b.load_loop(&k).await?.unwrap();
    assert!(submitted.pending_write().unwrap().intent() == winner.intent());
    let left = p.loop_approval(&a, &k, &submitted, &tool, &token).await?;
    let right = p.loop_approval(&b, &k, &submitted, &tool, &token).await?;
    let lead = reviewer();
    let other = Scope::new("org", "other", "queue")?;
    let (x, y) = tokio::join!(
        left.decide(&lead, ApprovalDecision::Approve, |_, _, _, _| true),
        right.decide(&other, ApprovalDecision::Reject, |_, _, _, _| true),
    );
    let review = match (x, y) {
        (Ok(ok), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(ok)) => ok,
        _ => panic!("expected exactly one committed decision"),
    };
    drop((a, b));
    let reopened = SqliteStore::open(&path).await?;
    let state = reopened.load_loop(&k).await?.unwrap();
    let write = state.pending_write().unwrap();
    assert_eq!(state.revision(), 5);
    assert_eq!(write.phase(), review.phase());
    assert_eq!(write.actor(), review.actor());
    assert!(write.intent() == winner.intent());
    assert!(reopened.load(&k).await?.is_none());
    assert!(matches!(
        p.loop_approval(&reopened, &k, &submitted, &tool, &token)
            .await,
        Err(Error::Conflict)
    ));
    tool.assert_idle();
    Ok(())
}

#[tokio::test]
async fn submission_requires_lossless_arguments_host_deadline_step_and_both_policy_checks()
-> Result<()> {
    let tool = PlaceOrder::new();
    let token = Cancellation::default();
    for (args, blocked, err) in [
        (json!({"units":7,"secret":1}), "", Error::InvalidInput),
        (json!({"units":"7"}), "", Error::InvalidInput),
        (json!({"units":9}), "", Error::Denied),
        (json!({"units":7}), "model-call", Error::Denied),
        (json!({"units":7}), "order-42", Error::Denied),
    ] {
        let db = MemoryStore::default();
        let rt = proposes(args)
            .policy(move |_: &Scope, a: &Action| !matches!(a,Action::CallTool(c) if c.id==blocked));
        let p = pool(&rt, orders()?, 4);
        let proposed = proposal(&db, &p).await?;
        let k = key();
        let small = pool(&rt, orders()?, 1);
        assert!(matches!(
            small.loop_approval(&db, &k, &proposed, &tool, &token).await,
            Err(Error::StepLimit)
        ));
        let result = match p.loop_approval(&db, &k, &proposed, &tool, &token).await {
            Ok(slot) => slot.submit("order-42", proposed.expires_at_ms()).await,
            Err(e) => Err(e),
        };
        assert_eq!(result.unwrap_err(), err);
        assert!(db.load_loop(&k).await?.unwrap() == proposed);
    }
    let db = MemoryStore::default();
    let rt = proposes(json!({"units":7}));
    let p = pool(&rt, orders()?, 4);
    let proposed = proposal(&db, &p).await?;
    let k = key();
    for limit in [1, proposed.expires_at_ms() + 1] {
        let slot = p.loop_approval(&db, &k, &proposed, &tool, &token).await?;
        assert_eq!(
            slot.submit("order-42", limit).await.unwrap_err(),
            Error::Denied
        );
    }
    assert!(db.load_loop(&key()).await?.unwrap() == proposed);
    tool.assert_idle();
    Ok(())
}

#[tokio::test]
async fn tenant_tool_version_and_late_revocation_protect_the_exact_approval() -> Result<()> {
    let db = MemoryStore::default();
    let rt = proposes(json!({"units":7}));
    let p = pool(&rt, orders()?, 4);
    let tool = PlaceOrder::new();
    let k = key();
    let waiting = waiting(&db, &p, &tool).await?;
    let token = Cancellation::default();
    let stranger = Scope::new("elsewhere", "lead", "review")?;
    let other = RunKey::new(stranger.clone(), "desk", "ticket", "attempt-1")?;
    assert!(matches!(
        p.loop_approval(&db, &other, &waiting, &tool, &token).await,
        Err(Error::Denied)
    ));
    let diff = PlaceOrder {
        version: "orders-v2",
        ..PlaceOrder::new()
    };
    assert!(matches!(
        p.loop_approval(&db, &k, &waiting, &diff, &token).await,
        Err(Error::Denied)
    ));
    for mode in ["tenant", "callback", "tool", "cancel"] {
        let token = Cancellation::default();
        let slot = p.loop_approval(&db, &k, &waiting, &tool, &token).await?;
        let who = if mode == "tenant" {
            stranger.clone()
        } else {
            reviewer()
        };
        let result = slot
            .decide(&who, ApprovalDecision::Approve, |_, _, _, _| {
                if mode == "tool" {
                    tool.permitted.store(false, Ordering::SeqCst);
                }
                if mode == "cancel" {
                    token.cancel();
                }
                mode != "callback"
            })
            .await;
        assert_eq!(
            result.unwrap_err(),
            if mode == "cancel" {
                Error::Cancelled
            } else {
                Error::Denied
            }
        );
        tool.permitted.store(true, Ordering::SeqCst);
        assert!(db.load_loop(&k).await?.unwrap() == waiting);
    }
    tool.assert_idle();
    Ok(())
}

#[tokio::test]
async fn format_three_rejects_substituted_intent_or_unapproved_reservation() -> Result<()> {
    let db = MemoryStore::default();
    let rt = proposes(json!({"units":7}));
    let p = pool(&rt, orders()?, 4);
    let tool = PlaceOrder::new();
    let state = waiting(&db, &p, &tool).await?;
    let bytes = state.encode()?;
    assert!(LoopState::decode(&key(), &bytes)? == state);
    let raw = String::from_utf8(bytes).unwrap();
    for changed in [
        raw.replacen("\"format\":3", "\"format\":1", 1),
        raw.replace("WaitingWrite", "Ready"),
        raw.replacen("\"units\":7", "\"units\":6", 1),
        raw.replace(
            "\"definition_version\":\"v1\"",
            "\"definition_version\":\"v2\"",
        ),
        raw.replace("\"id\":\"order-42\"", "\"id\":\"\""),
        raw.replace("\"revision\":4", "\"revision\":5"),
    ] {
        assert_ne!(raw, changed);
        assert!(matches!(
            LoopState::decode(&key(), changed.as_bytes()),
            Err(Error::Storage)
        ));
    }
    let approved = db
        .change_loop(
            &key(),
            Some(&state),
            LoopChange::WriteApproval {
                transition: Transition::Approve {
                    actor: "lead".into(),
                },
                max_steps: 4,
                expires_at_ms: state.expires_at_ms(),
            },
        )
        .await?;
    assert!(matches!(
        db.change_loop(
            &key(),
            Some(&approved),
            LoopChange::WriteApproval {
                transition: Transition::ReserveWrite,
                max_steps: 4,
                expires_at_ms: approved.expires_at_ms()
            }
        )
        .await,
        Err(Error::InvalidTransition)
    ));
    assert!(db.load_loop(&key()).await?.unwrap() == approved);
    tool.assert_idle();
    Ok(())
}

#[tokio::test]
async fn a_matching_tool_name_does_not_grant_write_access_or_replace_a_reviewed_snapshot()
-> Result<()> {
    let rt = proposes(json!({"units":7}));
    let db = MemoryStore::default();
    let tool = PlaceOrder::new();
    let token = Cancellation::default();
    let k = key();
    let unlisted = AgentTemplate::new(Agent::builder("support").build()?, "v1", |_, _| true)?;
    unlisted.pin(&db).await?;
    let p = pool(&rt, unlisted, 4);
    start(&db, &p).await?;
    p.advance_loop(&db, &k, 1, &token).await?;
    let proposed = db.load_loop(&k).await?.unwrap();
    assert!(matches!(
        p.loop_approval(&db, &k, &proposed, &tool, &token).await,
        Err(Error::Denied)
    ));

    let db = MemoryStore::default();
    let live = Arc::new(AtomicBool::new(true));
    let access = live.clone();
    let t = AgentTemplate::new(
        Agent::builder("support").write_tool("place").build()?,
        "v1",
        move |_, _| access.load(Ordering::SeqCst),
    )?;
    let rt = proposes(json!({"units":7}));
    let p = pool(&rt, t, 4);
    let state = waiting(&db, &p, &tool).await?;
    let changed = String::from_utf8(state.encode()?)
        .unwrap()
        .replace("order-42", "order-43");
    let forged = LoopState::decode(&k, changed.as_bytes())?;
    assert!(matches!(
        p.loop_approval(&db, &k, &forged, &tool, &token).await,
        Err(Error::Conflict)
    ));
    let approval = p.loop_approval(&db, &k, &state, &tool, &token).await?;
    let result = approval
        .decide(&reviewer(), ApprovalDecision::Approve, |_, _, _, _| {
            live.store(false, Ordering::SeqCst);
            true
        })
        .await;
    assert_eq!(result.unwrap_err(), Error::Denied);
    assert!(db.load_loop(&k).await?.unwrap() == state);
    tool.assert_idle();
    Ok(())
}

#[path = "approval/dispatch.rs"]
mod dispatch;
