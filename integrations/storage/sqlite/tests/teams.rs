use serde_json::{Value, json};
use std::{
    num::NonZeroU32,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::tempdir;
use tokio::sync::Notify;
use toma::*;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

const TTL: Duration = Duration::from_secs(30);
const RATES: TokenRates = TokenRates {
    input: 2,
    output: 5,
};
const TWO: ModelBudget = ModelBudget {
    tokens: 14,
    cost_units: 52,
};
const ONE: ModelBudget = ModelBudget {
    tokens: 7,
    cost_units: 26,
};
fn scope() -> Scope {
    Scope::new("org", "operator", "ticket-7").unwrap()
}
fn key() -> BudgetKey {
    BudgetKey::new(scope(), "root-42").unwrap()
}
fn worker() -> TemplateId {
    TemplateId::new("worker", "v2").unwrap()
}
fn limits() -> TeamLimits {
    TeamLimits {
        manager: TemplateId::new("desk", "v1").unwrap(),
        model: "default".into(),
        rates: RATES,
        steps: 4,
        max_tasks: 5,
        max_active: 2,
        expires_at_ms: (SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + TTL).as_millis()
            as u64,
    }
}
async fn open(db: &dyn BudgetStore) -> Result<()> {
    db.change_budget(&key(), BudgetChange::OpenTeam(TWO, limits()))
        .await
}
async fn load(db: &dyn BudgetStore) -> Result<BudgetState> {
    db.load_budget(&key()).await?.ok_or(Error::Storage)
}
fn claim(id: &str) -> BudgetChange {
    TaskUpdate::Claim {
        manager: limits().manager,
        member: worker(),
        task_id: id.into(),
        expires_at_ms: u64::MAX,
    }
    .for_account(&key())
}
fn end(id: &str, phase: TaskPhase) -> BudgetChange {
    TaskUpdate::End {
        task_id: id.into(),
        phase,
    }
    .for_account(&key())
}
fn charge(id: &str, step: u32) -> BudgetChange {
    TaskUpdate::Charge {
        task_id: id.into(),
        step,
    }
    .for_account(&key())
}
fn reservation(id: &str) -> ModelReservation {
    ModelReservation {
        id: id.into(),
        model: "default".into(),
        rates: RATES,
        input: 3,
        output_cap: 4,
    }
}
fn reserve(id: &str, item: ModelReservation) -> BudgetChange {
    TaskUpdate::Reserve {
        task_id: id.into(),
        step: 1,
        item,
    }
    .for_account(&key())
}

async fn contract(db: &dyn BudgetStore, peer: &dyn BudgetStore) -> Result<()> {
    let k = key();
    open(db).await?;
    assert_eq!(open(peer).await, Err(Error::Conflict));
    assert_eq!(
        db.change_budget(&k, BudgetChange::Reserve(reservation("x")))
            .await,
        Err(Error::Denied)
    );
    db.change_budget(&k, claim("a")).await?;
    assert_eq!(
        peer.change_budget(&k, claim("a")).await,
        Err(Error::Conflict)
    );
    db.change_budget(&k, claim("b")).await?;
    assert_eq!(peer.change_budget(&k, claim("c")).await, Err(Error::Full));
    assert_eq!(
        db.change_budget(&k, charge("a", 2)).await,
        Err(Error::Conflict)
    );
    db.change_budget(&k, charge("a", 1)).await?;
    assert_eq!(
        peer.change_budget(&k, charge("a", 1)).await,
        Err(Error::Conflict)
    );
    let mut cheaper = reservation("fake");
    cheaper.rates.output = 0;
    assert_eq!(
        db.change_budget(&k, reserve("a", cheaper)).await,
        Err(Error::Denied)
    );
    db.change_budget(&k, reserve("a", reservation("a-1")))
        .await?;
    assert_eq!(
        peer.change_budget(&k, reserve("a", reservation("a-2")))
            .await,
        Err(Error::Conflict)
    );
    peer.change_budget(&k, end("a", TaskPhase::Cancelled))
        .await?;
    assert_eq!(
        db.change_budget(&k, charge("a", 2)).await,
        Err(Error::Cancelled)
    );
    assert_eq!(
        db.change_budget(&k, end("a", TaskPhase::Completed)).await,
        Err(Error::Cancelled)
    );
    peer.change_budget(&k, claim("c")).await?;
    peer.change_budget(&k, charge("b", 1)).await?;
    assert_eq!(
        db.change_budget(&k, reserve("b", reservation("a-1"))).await,
        Err(Error::Conflict)
    );
    let before = load(db).await?;
    assert_eq!(before.remaining(), ONE);
    let ledger = before.team().unwrap();
    assert_eq!(ledger.remaining_steps(), 2);
    assert_eq!(ledger.find("a").unwrap().calls(), &[(1, "a-1".to_owned())]);
    assert!(ledger.find("b").unwrap().calls().is_empty());
    // A verified late bill adjusts only the original debit, never a cancelled outcome.
    let usage = ModelUsage::new(8, 4, 4)?;
    peer.change_budget(&k, before.reconcile("a-1", usage)?)
        .await?;
    db.change_budget(&k, before.reconcile("a-1", usage)?)
        .await?;
    assert_eq!(
        db.change_budget(&k, reserve("b", reservation("b-1"))).await,
        Err(Error::BudgetExceeded)
    );
    let after = load(peer).await?;
    assert_eq!(
        after.remaining(),
        ModelBudget {
            tokens: 6,
            cost_units: 24
        }
    );
    assert_eq!(after.usage("a-1"), Some(usage));
    assert_eq!(
        after.team().unwrap().find("a").unwrap().phase(),
        TaskPhase::Cancelled
    );
    assert!(after.team().unwrap().find("b").unwrap().calls().is_empty());
    peer.change_budget(&k, TaskUpdate::Close.for_account(&k))
        .await?;
    assert_eq!(
        db.change_budget(&k, claim("d")).await,
        Err(Error::Cancelled)
    );
    let closed = load(db).await?;
    assert!(closed.team().unwrap().closed());
    assert_eq!(closed.team().unwrap().active(), 0);
    Ok(())
}

#[tokio::test]
async fn memory_and_independent_connections_share_task_accounting() -> Result<()> {
    let memory = MemoryStore::default();
    contract(&memory, &memory.clone()).await?;
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    contract(
        &SqliteStore::open(&path).await?,
        &SqliteStore::open(&path).await?,
    )
    .await
}

#[tokio::test]
async fn commands_cannot_be_applied_to_another_session_subject_or_account() -> Result<()> {
    let db = MemoryStore::default();
    open(&db).await?;
    for other in [
        BudgetKey::new(scope(), "other")?,
        BudgetKey::new(Scope::new("other", "operator", "ticket-7")?, "root-42")?,
        BudgetKey::new(Scope::new("org", "other", "ticket-7")?, "root-42")?,
        BudgetKey::new(Scope::new("org", "operator", "other")?, "root-42")?,
    ] {
        db.change_budget(&other, BudgetChange::OpenTeam(TWO, limits()))
            .await?;
        assert_eq!(
            db.change_budget(&other, claim("a")).await,
            Err(Error::Denied)
        );
        assert_eq!(
            db.change_budget(&other, TaskUpdate::Close.for_account(&key()))
                .await,
            Err(Error::Denied)
        );
        assert!(
            db.load_budget(&other)
                .await?
                .unwrap()
                .team()
                .unwrap()
                .tasks()
                .is_empty()
        );
    }
    Ok(())
}

#[derive(Clone, Default)]
struct Provider {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
}

#[async_trait]
impl ModelProvider for Provider {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        match req.history.last() {
            Some(Turn::User(v)) if v == "wait" => std::future::pending().await,
            Some(Turn::User(v)) if v == "exit" => std::process::exit(72),
            Some(Turn::User(_)) => Ok(Reply::Final(json!("ok"))),
            _ => Err(Error::Protocol),
        }
    }
}

fn runtime(
    store: impl BudgetStore + 'static,
    provider: Provider,
    account: BudgetKey,
    producer: &'static str,
) -> Result<Runtime> {
    Runtime::new(provider)
        .token_counter("default", 64, 8, |_| Ok(3))?
        .stored_model_meter("default", RATES, store, move |_, run, step| {
            Some((account.clone(), format!("{producer}-{run}-{step}")))
        })
}

fn pool(rt: &Runtime) -> Result<InstancePool<'_>> {
    let desk = AgentTemplate::new(Agent::builder("desk").build()?, "v1", |s, p| {
        s == &scope() && p.is_none()
    })?
    .allow_child("worker", "v2")?;
    let worker = AgentTemplate::new(
        Agent::builder("worker").run_budget(7, 26).build()?,
        "v2",
        |s, p| s == &scope() && p.is_some_and(|id| id.name == "desk" && id.version == "v1"),
    )?;
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 5,
            max_depth: 1,
            max_pairs: 1,
            tree_steps: 10,
            lifetime: TTL,
        },
    )?
    .register(desk)?
    .register(worker)
}
async fn team<'a>(pool: &'a InstancePool<'_>) -> Result<StoredTeam<'a>> {
    pool.spawn(scope(), "desk", "v1")?
        .into_stored_team(key())
        .await
}
fn accept(s: &Scope, m: &TemplateId, v: &Value) -> bool {
    s == &scope() && m == &worker() && v == "ok"
}

#[tokio::test]
async fn independent_managers_racing_one_id_dispatch_once_and_cannot_reset_steps() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("state");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    open(&a).await?;
    let count = Provider::default();
    let rt_a = runtime(a.clone(), count.clone(), key(), "left")?;
    let rt_b = runtime(b.clone(), count.clone(), key(), "right")?;
    let (p, q) = (pool(&rt_a)?, pool(&rt_b)?);
    let (one, two) = (team(&p).await?, team(&q).await?);
    let target = worker();
    let (x, y) = tokio::join!(
        one.delegate("same", &target, "first", TTL, accept),
        two.delegate("same", &target, "second", TTL, accept)
    );
    assert!(matches!(
        (x, y),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(count.calls.load(Ordering::SeqCst), 1);
    let saved = two.snapshot().await?;
    let receipt = saved.team().unwrap().find("same").unwrap();
    assert_eq!(receipt.member(), &target);
    assert_eq!(receipt.steps(), 2);
    assert_eq!(receipt.phase(), TaskPhase::Completed);
    assert_eq!(receipt.calls()[0].1, saved.reservations()[0].id);
    assert_eq!(saved.remaining(), ONE);
    assert_eq!(
        two.delegate("next", &target, "again", TTL, accept)
            .await?
            .value,
        json!("ok")
    );
    let reopened = team(&p).await?;
    assert!(matches!(
        reopened.delegate("more", &target, "x", TTL, accept).await,
        Err(Error::StepLimit)
    ));
    assert_eq!(load(&b).await?.team().unwrap().remaining_steps(), 0);
    assert_eq!(count.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn peer_cancellation_wakes_a_waiting_worker_and_keeps_the_hold() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("state");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    open(&a).await?;
    let provider = Provider::default();
    let rt_a = runtime(a, provider.clone(), key(), "a")?;
    let rt_b = runtime(b.clone(), provider.clone(), key(), "b")?;
    let (p, q) = (pool(&rt_a)?, pool(&rt_b)?);
    let (one, two) = (team(&p).await?, team(&q).await?);
    let target = worker();
    let (result, cancelled) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            one.delegate("slow", &target, "wait", TTL, |_, _, _| panic!()),
            async {
                provider.started.notified().await;
                two.cancel("slow").await
            }
        )
    })
    .await
    .unwrap();
    cancelled?;
    assert!(matches!(result, Err(Error::Cancelled)));
    let state = load(&b).await?;
    assert_eq!(state.remaining(), ONE);
    assert_eq!(state.team().unwrap().remaining_steps(), 3);
    assert_eq!(
        state.team().unwrap().find("slow").unwrap().phase(),
        TaskPhase::Cancelled
    );
    assert!(matches!(
        two.delegate("slow", &target, "again", TTL, accept).await,
        Err(Error::Conflict)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn worker_exit_after_precharge_keeps_claim_until_explicit_closure() -> Result<()> {
    const MARKER: &str = "TOMA_TEST_TEAM_ABORT";
    if std::env::var_os(MARKER).is_some() {
        assert_eq!(std::fs::read("fixture.marker").unwrap(), b"task-exit");
        let db = SqliteStore::open("team.db").await?;
        let rt = runtime(db, Provider::default(), key(), "stopped-worker")?;
        let p = pool(&rt)?;
        team(&p)
            .await?
            .delegate("crash", &worker(), "exit", TTL, accept)
            .await?;
        panic!("expected exit while awaiting the model")
    }
    let dir = tempdir().unwrap();
    let path = dir.path().join("team.db");
    std::fs::write(dir.path().join("fixture.marker"), b"task-exit").unwrap();
    open(&SqliteStore::open(&path).await?).await?;
    let status = Command::new(std::env::current_exe().unwrap())
        .current_dir(dir.path())
        .env(MARKER, "1")
        .stdout(std::process::Stdio::null())
        .args([
            "--exact",
            "worker_exit_after_precharge_keeps_claim_until_explicit_closure",
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(72));
    let store = SqliteStore::open(&path).await?;
    let provider = Provider::default();
    let rt = runtime(store.clone(), provider.clone(), key(), "recovery")?;
    let p = pool(&rt)?;
    let next = team(&p).await?;
    let saved = next.snapshot().await?;
    let receipt = saved.team().unwrap().find("crash").unwrap();
    assert_eq!(receipt.phase(), TaskPhase::Running);
    assert_eq!(receipt.steps(), 1);
    assert_eq!(saved.remaining(), ONE);
    let call = &receipt.calls()[0].1;
    assert!(matches!(
        next.delegate("crash", &worker(), "retry", TTL, accept)
            .await,
        Err(Error::Conflict)
    ));
    store
        .change_budget(&key(), end("crash", TaskPhase::Interrupted))
        .await?;
    assert_eq!(
        store
            .change_budget(&key(), end("crash", TaskPhase::Completed))
            .await,
        Err(Error::Conflict)
    );
    let late = ModelUsage::new(42, 3, 1)?;
    for _ in 0..2 {
        store
            .change_budget(&key(), saved.reconcile(call, late)?)
            .await?;
    }
    assert!(matches!(
        next.delegate("crash", &worker(), "retry", TTL, accept)
            .await,
        Err(Error::Conflict)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let state = next.snapshot().await?;
    assert_eq!(
        state.team().unwrap().find("crash").unwrap().phase(),
        TaskPhase::Interrupted
    );
    assert_eq!(state.usage(call), Some(late));
    assert_eq!(state.remaining(), ONE);
    next.delegate("new-id", &worker(), "x", TTL, accept).await?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn process_race_only_one_dispatch() -> Result<()> {
    const MARKER: &str = "TOMA_TEST_TEAM_RACE";
    if let Ok(side) = std::env::var(MARKER) {
        assert!(matches!(side.as_str(), "left" | "right"));
        assert_eq!(std::fs::read("fixture.marker").unwrap(), b"task-race");
        let db = SqliteStore::open("team.db").await?;
        let provider = Provider::default();
        let producer = if side == "left" { "left" } else { "right" };
        let rt = runtime(db, provider.clone(), key(), producer)?;
        let pool = pool(&rt)?;
        let manager = team(&pool).await?;
        std::fs::write(&side, b"ready").unwrap();
        let other = if side == "left" { "right" } else { "left" };
        let start = std::time::Instant::now();
        while !std::path::Path::new(other).exists() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        let result = manager.delegate("one", &worker(), "x", TTL, accept).await;
        if matches!(result, Err(Error::Conflict)) {
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
            std::process::exit(73);
        }
        assert_eq!(result?.value, json!("ok"));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        return Ok(());
    }
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("fixture.marker"), b"task-race").unwrap();
    let path = dir.path().join("team.db");
    open(&SqliteStore::open(&path).await?).await?;
    let start = |side: &str| {
        Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env(MARKER, side)
            .stdout(std::process::Stdio::null())
            .args(["--exact", "process_race_only_one_dispatch"])
            .spawn()
            .unwrap()
    };
    let mut a = start("left");
    let mut b = start("right");
    let mut codes = [a.wait().unwrap().code(), b.wait().unwrap().code()];
    codes.sort();
    assert_eq!(codes, [Some(0), Some(73)]);
    let snapshot = load(&SqliteStore::open(&path).await?).await?;
    assert_eq!(snapshot.reservations().len(), 1);
    assert_eq!(snapshot.team().unwrap().remaining_steps(), 2);
    assert_eq!(
        snapshot.team().unwrap().find("one").unwrap().phase(),
        TaskPhase::Completed
    );
    Ok(())
}

#[tokio::test]
async fn wrong_meter_account_cannot_debit_a_different_balance_or_call_the_model() -> Result<()> {
    let db = MemoryStore::default();
    open(&db).await?;
    let other = BudgetKey::new(scope(), "wrong")?;
    db.change_budget(&other, BudgetChange::Open(ONE)).await?;
    let provider = Provider::default();
    let rt = runtime(db.clone(), provider.clone(), other.clone(), "wrong")?;
    let p = pool(&rt)?;
    let manager = team(&p).await?;
    assert!(matches!(
        manager
            .delegate("mismatch", &worker(), "x", TTL, accept)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(db.load_budget(&other).await?.unwrap().remaining(), ONE);
    assert_eq!(load(&db).await?.remaining(), TWO);
    assert!(matches!(
        p.spawn(scope(), "desk", "v1")?
            .into_stored_team(other)
            .await,
        Err(Error::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn scope_rates_manager_and_requested_member_are_checked_before_dispatch() -> Result<()> {
    let db = MemoryStore::default();
    let provider = Provider::default();
    let rt = runtime(db.clone(), provider.clone(), key(), "worker")?;
    let p = pool(&rt)?;
    open(&db).await?;
    let stranger = BudgetKey::new(Scope::new("other", "operator", "ticket-7")?, "root-42")?;
    assert!(matches!(
        p.spawn(scope(), "desk", "v1")?
            .into_stored_team(stranger)
            .await,
        Err(Error::Denied)
    ));
    for (name, limits) in [
        (
            "other-rate",
            TeamLimits {
                rates: TokenRates { input: 3, ..RATES },
                ..limits()
            },
        ),
        (
            "other-template",
            TeamLimits {
                manager: TemplateId::new("desk", "v2")?,
                ..limits()
            },
        ),
        (
            "other-model",
            TeamLimits {
                model: "missing".into(),
                ..limits()
            },
        ),
    ] {
        let k = BudgetKey::new(scope(), name)?;
        db.change_budget(&k, BudgetChange::OpenTeam(TWO, limits))
            .await?;
        assert!(matches!(
            p.spawn(scope(), "desk", "v1")?.into_stored_team(k).await,
            Err(Error::Denied)
        ));
    }
    let manager = team(&p).await?;
    let wrong = TemplateId::new("worker", "v1")?;
    assert!(matches!(
        manager.delegate("x", &wrong, "input", TTL, accept).await,
        Err(Error::Denied)
    ));
    assert!(load(&db).await?.team().unwrap().tasks().is_empty());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn close_blocks_late_work_and_duplicate_delivery() -> Result<()> {
    let db = MemoryStore::default();
    let rt = runtime(db.clone(), Provider::default(), key(), "owner")?;
    open(&db).await?;
    let p = pool(&rt)?;
    let left = team(&p).await?;
    let right = team(&p).await?;
    assert!(matches!(
        left.delegate("x", &worker(), "a", TTL, |_, _, _| false)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(
        load(&db).await?.team().unwrap().find("x").unwrap().phase(),
        TaskPhase::Failed
    );
    right.close().await?;
    assert!(matches!(
        left.delegate("next", &worker(), "a", TTL, accept).await,
        Err(Error::Cancelled)
    ));
    assert!(matches!(team(&p).await, Err(Error::Cancelled)));
    Ok(())
}

#[tokio::test]
async fn expired_claim_and_late_completion_cannot_grant_a_dispatch() -> Result<()> {
    let db = MemoryStore::default();
    open(&db).await?;
    let expired = TaskUpdate::Claim {
        manager: limits().manager,
        member: worker(),
        task_id: "expired".into(),
        expires_at_ms: 1,
    };
    assert_eq!(
        db.change_budget(&key(), expired.for_account(&key())).await,
        Err(Error::Timeout)
    );
    let provider = Provider::default();
    let rt = runtime(db.clone(), provider.clone(), key(), "timer")?;
    let p = pool(&rt)?;
    let manager = team(&p).await?;
    let short = Duration::from_millis(40);
    assert!(matches!(
        manager
            .delegate("late", &worker(), "x", short, |_, _, _| {
                std::thread::sleep(short);
                true
            })
            .await,
        Err(Error::Timeout)
    ));
    let ledger = load(&db).await?;
    assert_eq!(
        ledger.team().unwrap().find("late").unwrap().phase(),
        TaskPhase::TimedOut
    );
    assert!(matches!(
        manager.delegate("late", &worker(), "x", TTL, accept).await,
        Err(Error::Conflict)
    ));
    Ok(())
}

#[tokio::test]
async fn damaged_accounting_records_are_rejected_on_decode() -> Result<()> {
    let db = MemoryStore::default();
    open(&db).await?;
    let rt = runtime(db.clone(), Provider::default(), key(), "account")?;
    team(&pool(&rt)?)
        .await?
        .delegate("a", &worker(), "private-input", TTL, accept)
        .await?;
    let bytes = load(&db).await?.encode()?;
    assert!(!String::from_utf8_lossy(&bytes).contains("private-input"));
    let original: Value = serde_json::from_slice(&bytes).unwrap();
    for (path, value) in [
        ("/team/admitted", json!(0)),
        ("/team/remaining_steps", json!(4)),
        ("/team/limits/rates/input", json!(0)),
        ("/team/tasks/0/calls/0/1", json!("unrelated")),
        ("/team/tasks/0/calls/0/0", json!(3)),
        ("/team/tasks/0/steps", json!(0)),
        ("/team/tasks/0/expires_at_ms", json!(0)),
        ("/team/tasks/0/phase", json!("Unknown")),
        ("/team/tasks", json!([])),
        ("/team", Value::Null),
        ("/format", json!(2)),
    ] {
        let mut raw = original.clone();
        *raw.pointer_mut(path).unwrap() = value;
        assert!(
            matches!(
                BudgetState::decode(&key(), &serde_json::to_vec(&raw).unwrap()),
                Err(Error::Storage)
            ),
            "{path}"
        );
    }
    Ok(())
}

// Lose the reply after SQLite commits. A caller cannot infer a safe retry from
// the storage error, even if it never received a successful result.
struct LostReply {
    db: SqliteStore,
    lose_at: usize,
    writes: AtomicUsize,
}

#[async_trait]
impl BudgetStore for LostReply {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>> {
        self.db.load_budget(key).await
    }
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()> {
        self.db.change_budget(key, change).await?;
        if self.writes.fetch_add(1, Ordering::SeqCst) + 1 == self.lose_at {
            return Err(Error::Storage);
        }
        Ok(())
    }
}

#[tokio::test]
async fn lost_claim_reservation_or_completion_receipt_never_grants_a_replay() -> Result<()> {
    // Claim, first step, model hold, final step, completion.
    for (lose_at, expected, steps, holds, dispatches) in [
        (1, TaskPhase::Running, 0, 0, 0),
        (3, TaskPhase::Failed, 1, 1, 0),
        (5, TaskPhase::Completed, 2, 1, 1),
    ] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("team.db");
        let db = SqliteStore::open(&path).await?;
        open(&db).await?;
        let provider = Provider::default();
        {
            let store = LostReply {
                db,
                lose_at,
                writes: AtomicUsize::new(0),
            };
            let rt = runtime(store, provider.clone(), key(), "original")?;
            let p = pool(&rt)?;
            assert!(matches!(
                team(&p)
                    .await?
                    .delegate("task", &worker(), "x", TTL, accept)
                    .await,
                Err(Error::Storage)
            ));
        }
        let db = SqliteStore::open(&path).await?;
        let rt = runtime(db, provider.clone(), key(), "replacement")?;
        let p = pool(&rt)?;
        let manager = team(&p).await?;
        assert!(matches!(
            manager.delegate("task", &worker(), "y", TTL, accept).await,
            Err(Error::Conflict)
        ));
        let state = manager.snapshot().await?;
        let task = state.team().unwrap().find("task").unwrap();
        assert_eq!(task.phase(), expected);
        assert_eq!(task.steps(), steps);
        assert_eq!(state.reservations().len(), holds);
        assert_eq!(provider.calls.load(Ordering::SeqCst), dispatches);
    }
    Ok(())
}

#[test]
fn full_team_can_still_settle_every_bill_and_close() -> Result<()> {
    // Quotes and backslashes double in encoded JSON. Exercise the size limit
    // with the longest supported names, holds, evidence and task IDs.
    let name = "\\".repeat(256);
    let owner = Scope::new(&name, &name, &name)?;
    let k = BudgetKey::new(owner, &name)?;
    let limits = TeamLimits {
        manager: TemplateId::new(&name, &name)?,
        model: name.clone(),
        steps: u32::MAX,
        max_active: 128,
        max_tasks: 128,
        expires_at_ms: u64::MAX,
        ..limits()
    };
    let initial = ModelBudget {
        tokens: u64::MAX,
        cost_units: u64::MAX,
    };
    let mut state =
        BudgetState::advance(&k, None, BudgetChange::OpenTeam(initial, limits.clone()))?;
    for i in 0..128 {
        let id = format!("{i:0128}");
        let claim = TaskUpdate::Claim {
            manager: limits.manager.clone(),
            member: TemplateId::new(&"\"".repeat(256), &name)?,
            task_id: id.clone(),
            expires_at_ms: u64::MAX,
        };
        state = BudgetState::advance(&k, Some(state), claim.for_account(&k))?;
        for step in 1..=2 {
            let charge = TaskUpdate::Charge {
                task_id: id.clone(),
                step,
            };
            let mut item = reservation(&format!("{}{i:03}{step}", &name[..252]));
            item.model.clone_from(&name);
            item.output_cap = u32::MAX;
            item.input = 10_000_000_000_000;
            let reserve = TaskUpdate::Reserve {
                task_id: id.clone(),
                step,
                item,
            };
            state = BudgetState::advance(&k, Some(state), charge.for_account(&k))?;
            state = BudgetState::advance(&k, Some(state), reserve.for_account(&k))?;
        }
    }
    let id = format!("{:0128}", 0);
    let charge = TaskUpdate::Charge {
        task_id: id.clone(),
        step: 3,
    };
    state = BudgetState::advance(&k, Some(state), charge.for_account(&k))?;
    let mut item = reservation("new-id");
    item.model = name;
    let extra = TaskUpdate::Reserve {
        task_id: id,
        step: 3,
        item,
    };
    assert!(matches!(
        BudgetState::advance(&k, Some(state.clone()), extra.for_account(&k)),
        Err(Error::BudgetCapacity)
    ));
    for i in 0..256 {
        let usage = ModelUsage::new(u64::MAX - i, 20_000_000_000_000, 10_000_000_000)?;
        let review = state.reconcile(&state.reservations()[i as usize].id, usage)?;
        state = BudgetState::advance(&k, Some(state), review)?;
    }
    state = BudgetState::advance(&k, Some(state), TaskUpdate::Close.for_account(&k))?;
    let decoded = BudgetState::decode(&k, &state.encode()?)?;
    assert_eq!(decoded.team().unwrap().active(), 0);
    assert_eq!(decoded.reservations().len(), 256);
    Ok(())
}
