use serde_json::json;
use std::{
    num::NonZeroU32,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tempfile::tempdir;
use toma::*;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

const ONE: ModelBudget = ModelBudget {
    tokens: 7,
    cost_units: 26,
};
const TWO: ModelBudget = ModelBudget {
    tokens: 14,
    cost_units: 52,
};
const ZERO: ModelBudget = ModelBudget {
    tokens: 0,
    cost_units: 0,
};
const RATES: TokenRates = TokenRates {
    input: 2,
    output: 5,
};

fn scope() -> Scope {
    Scope::new("tenant", "owner", "session").unwrap()
}
fn key() -> BudgetKey {
    BudgetKey::new(scope(), "period-1").unwrap()
}
fn item(id: &str) -> ModelReservation {
    ModelReservation {
        id: id.into(),
        model: "default".into(),
        input: 3,
        output_cap: 4,
        rates: RATES,
    }
}

async fn contract(store: &dyn BudgetStore, reader: &dyn BudgetStore) -> Result<()> {
    use BudgetChange::*;
    let key = key();
    assert!(reader.load_budget(&key).await?.is_none());
    assert_eq!(
        store.change_budget(&key, Reserve(item("x"))).await,
        Err(Error::Denied)
    );
    store.change_budget(&key, Open(TWO)).await?;
    reader.change_budget(&key, Reserve(item("x"))).await?;
    assert_eq!(
        store.change_budget(&key, Open(TWO)).await,
        Err(Error::Conflict)
    );
    for changed in [
        item("x"),
        ModelReservation {
            input: 1,
            ..item("x")
        },
    ] {
        assert_eq!(
            store.change_budget(&key, Reserve(changed)).await,
            Err(Error::Conflict)
        );
    }
    for invalid in [
        item(""),
        item("x\n"),
        item(&"x".repeat(257)),
        ModelReservation {
            output_cap: 0,
            ..item("y")
        },
        ModelReservation {
            input: 0,
            ..item("z")
        },
    ] {
        assert_eq!(
            store.change_budget(&key, Reserve(invalid)).await,
            Err(Error::InvalidInput)
        );
    }
    let mut large = item("y");
    large.input = u64::MAX;
    assert_eq!(
        store.change_budget(&key, Reserve(large)).await,
        Err(Error::BudgetExceeded)
    );
    let state = reader.load_budget(&key).await?.unwrap();
    assert_eq!(state.initial(), TWO);
    assert_eq!(state.remaining(), ONE);
    assert_eq!(state.reservations().len(), 1);
    assert_eq!(state.find("x").unwrap().amount()?, ONE);
    for other in [
        BudgetKey::new(scope(), "period-2")?,
        BudgetKey::new(Scope::new("tenant", "owner", "other")?, "period-1")?,
    ] {
        assert!(reader.load_budget(&other).await?.is_none());
        assert_eq!(
            store.change_budget(&other, Reserve(item("x"))).await,
            Err(Error::Denied)
        );
    }
    store.change_budget(&key, Reserve(item("y"))).await?;
    assert_eq!(
        reader.change_budget(&key, Reserve(item("z"))).await,
        Err(Error::BudgetExceeded)
    );
    assert_eq!(store.load_budget(&key).await?.unwrap().remaining(), ZERO);
    Ok(())
}

#[tokio::test]
async fn memory_and_sqlite_enforce_same_create_only_contract() -> Result<()> {
    let memory = MemoryStore::default();
    contract(&memory, &memory.clone()).await?;
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    contract(
        &SqliteStore::open(&path).await?,
        &SqliteStore::open(&path).await?,
    )
    .await?;
    let state = SqliteStore::open(path)
        .await?
        .load_budget(&key())
        .await?
        .unwrap();
    assert_eq!(state.remaining(), ZERO);
    assert_eq!(state.reservations().len(), 2);
    Ok(())
}

#[derive(Default, Clone)]
struct Count(Arc<AtomicUsize>);
#[async_trait]
impl ModelProvider for Count {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Reply::Final(json!("private-output")))
    }
}
fn agent() -> Agent {
    Agent::builder("demo").run_budget(7, 26).build().unwrap()
}
fn metered(store: impl BudgetStore + 'static, model: &Count, operation: &'static str) -> Runtime {
    Runtime::new(model.clone())
        .token_counter("default", 20, 4, |_| Ok(3))
        .unwrap()
        .stored_model_meter("default", RATES, store, move |_, run, step| {
            assert!(run > 0);
            Some((key(), format!("{operation}/{step}")))
        })
        .unwrap()
}

#[tokio::test]
async fn independent_connections_racing_on_same_id_or_last_balance_dispatch_only_once() -> Result<()>
{
    let dir = tempdir().unwrap();
    for (right_id, initial, error) in [
        ("same", TWO, Error::Conflict),
        ("other", ONE, Error::BudgetExceeded),
    ] {
        let path = dir.path().join(right_id);
        let a = SqliteStore::open(&path).await?;
        let b = SqliteStore::open(&path).await?;
        a.change_budget(&key(), BudgetChange::Open(initial)).await?;
        let calls = Count::default();
        let left = metered(a, &calls, "same");
        let right = metered(b, &calls, right_id);
        let (agent, scope) = (agent(), scope());
        let (x, y) = tokio::join!(
            left.run(&agent, &scope, "private-left"),
            right.run(&agent, &scope, "private-right")
        );
        assert_eq!(x.output.is_ok() as u8 + y.output.is_ok() as u8, 1);
        assert_eq!(x.output.err().or(y.output.err()), Some(error));
        assert_eq!(calls.0.load(Ordering::SeqCst), 1);
        let state = SqliteStore::open(&path)
            .await?
            .load_budget(&key())
            .await?
            .unwrap();
        assert_eq!(state.reservations().len(), 1);
        assert_eq!(state.remaining(), initial.after(ONE)?);
        assert!(
            !String::from_utf8(state.encode()?)
                .unwrap()
                .contains("private-")
        );
    }
    Ok(())
}

#[tokio::test]
async fn run_limits_and_scope_are_checked_before_stored_debit() -> Result<()> {
    let db = MemoryStore::default();
    db.change_budget(&key(), BudgetChange::Open(ONE)).await?;
    let calls = Count::default();
    let rt = metered(db.clone(), &calls, "op");
    let small = Agent::builder("small").run_budget(7, 25).build()?;
    assert_eq!(
        rt.run(&small, &scope(), "x").await.output,
        Err(Error::BudgetExceeded)
    );
    for who in [
        Scope::new("other", "owner", "session")?,
        Scope::new("tenant", "other", "session")?,
        Scope::new("tenant", "owner", "other")?,
    ] {
        assert_eq!(rt.run(&agent(), &who, "x").await.output, Err(Error::Denied));
    }
    let missing = Runtime::new(calls.clone())
        .token_counter("default", 20, 4, |_| Ok(3))?
        .stored_model_meter("default", RATES, db.clone(), |_, _, _| None)?;
    assert_eq!(
        missing.run(&agent(), &scope(), "x").await.output,
        Err(Error::Denied)
    );
    assert!(
        db.load_budget(&key())
            .await?
            .unwrap()
            .reservations()
            .is_empty()
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
    rt.run(&agent(), &scope(), "x").await.output?;
    assert_eq!(db.load_budget(&key()).await?.unwrap().remaining(), ZERO);
    Ok(())
}

struct Interrupted {
    db: MemoryStore,
    cancel: Option<Cancellation>,
}
#[async_trait]
impl BudgetStore for Interrupted {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>> {
        self.db.load_budget(key).await
    }
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()> {
        self.db.change_budget(key, change).await?;
        if let Some(stop) = &self.cancel {
            stop.cancel();
            Ok(())
        } else {
            // Simulate an acknowledgement lost after the transaction committed.
            Err(Error::Storage)
        }
    }
}

#[tokio::test]
async fn cancellation_or_lost_commit_ack_never_dispatches_or_reuses_the_debit() -> Result<()> {
    for cancelled in [true, false] {
        let db = MemoryStore::default();
        db.change_budget(&key(), BudgetChange::Open(TWO)).await?;
        let calls = Count::default();
        let token = Cancellation::default();
        let rt = metered(
            Interrupted {
                db: db.clone(),
                cancel: cancelled.then(|| token.clone()),
            },
            &calls,
            "op",
        );
        let r = rt.run_with(&agent(), &scope(), "x", &token).await;
        assert_eq!(
            r.output,
            Err(if cancelled {
                Error::Cancelled
            } else {
                Error::Storage
            })
        );
        assert_eq!(
            r.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ModelReserved { .. })),
            cancelled
        );
        let state = db.load_budget(&key()).await?.unwrap();
        assert_eq!(state.remaining(), ONE);
        assert!(state.find("op/1").is_some());
        let retry = metered(db.clone(), &calls, "op");
        assert_eq!(
            retry.run(&agent(), &scope(), "x").await.output,
            Err(Error::Conflict)
        );
        assert_eq!(calls.0.load(Ordering::SeqCst), 0);
        assert_eq!(db.load_budget(&key()).await?.unwrap().remaining(), ONE);
    }
    Ok(())
}

#[tokio::test]
async fn process_exit_after_debit_does_not_grant_replay() -> Result<()> {
    const CHILD: &str = "TOMA_BUDGET_EXIT_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(std::fs::read("fixture.marker").unwrap(), b"budget");
        let db = SqliteStore::open("budget.db").await?;
        let rt = metered(db, &Count::default(), "operation").observe(|e| {
            if matches!(e.kind, EventKind::ModelReserved { .. }) {
                std::process::exit(73);
            }
        });
        rt.run(&agent(), &scope(), "x").await.output?;
        panic!("expected process exit before model dispatch");
    }
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    SqliteStore::open(&path)
        .await?
        .change_budget(&key(), BudgetChange::Open(TWO))
        .await?;
    std::fs::write(dir.path().join("fixture.marker"), b"budget").unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .current_dir(dir.path())
        .env(CHILD, "1")
        .args(["--exact", "process_exit_after_debit_does_not_grant_replay"])
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(73));
    let db = SqliteStore::open(&path).await?;
    let state = db.load_budget(&key()).await?.unwrap();
    assert_eq!(state.remaining(), ONE);
    assert_eq!(state.find("operation/1").unwrap().amount()?, ONE);
    let calls = Count::default();
    assert_eq!(
        metered(db.clone(), &calls, "operation")
            .run(&agent(), &scope(), "x")
            .await
            .output,
        Err(Error::Conflict)
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
    metered(db.clone(), &calls, "new-operation")
        .run(&agent(), &scope(), "x")
        .await
        .output?;
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);
    assert_eq!(db.load_budget(&key()).await?.unwrap().remaining(), ZERO);
    Ok(())
}

#[tokio::test]
async fn invalid_ledger_cannot_be_used_or_silently_replaced() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let db = SqliteStore::open(&path).await?;
    db.change_budget(&key(), BudgetChange::Open(TWO)).await?;
    db.change_budget(&key(), BudgetChange::Reserve(item("first")))
        .await?;
    let state = db.load_budget(&key()).await?.unwrap();
    let bytes = state.encode()?;
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let calls = Count::default();
    let rt = metered(db.clone(), &calls, "op");
    for (field, value) in [
        ("format", json!(2)),
        ("reservations", json!([])),
        ("remaining", json!(TWO)),
        ("key", json!("another")),
        ("unknown", json!(true)),
        ("initial", json!({"cost_units":25,"tokens":7})),
        ("reservations", json!([item("dup"), item("dup")])),
        ("reservations", json!([item("bad\nkey")])),
        (
            "reservations",
            json!([ModelReservation {
                input: u64::MAX,
                ..item("overflow")
            }]),
        ),
    ] {
        let mut bad = record.clone();
        bad[field] = value;
        let bad = serde_json::to_vec(&bad).unwrap();
        conn.execute("UPDATE toma_budgets_v1 SET checkpoint=?1", [bad])
            .unwrap();
        assert!(matches!(db.load_budget(&key()).await, Err(Error::Storage)));
        assert_eq!(
            db.change_budget(&key(), BudgetChange::Open(TWO)).await,
            Err(Error::Storage)
        );
        assert_eq!(
            rt.run(&agent(), &scope(), "x").await.output,
            Err(Error::Storage)
        );
    }
    conn.execute(
        "UPDATE toma_budgets_v1 SET checkpoint=zeroblob(?1)",
        [storage::MAX_CHECKPOINT_BYTES as i64 + 1],
    )
    .unwrap();
    assert_eq!(
        rt.run(&agent(), &scope(), "x").await.output,
        Err(Error::Storage)
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn bounded_history_retains_old_ids_and_checks_encoded_bytes() -> Result<()> {
    let k = key();
    let initial = ModelBudget {
        tokens: u64::MAX,
        cost_units: u64::MAX,
    };
    let mut state = BudgetState::advance(&k, None, BudgetChange::Open(initial))?;
    let mut large = state.clone();
    for n in 0..storage::MAX_MODEL_RESERVATIONS {
        let id = n.to_string();
        state = BudgetState::advance(&k, Some(state), BudgetChange::Reserve(item(&id)))?;
        let long = ModelReservation {
            id: format!("{id}{}", "\\".repeat(240)),
            model: "\\".repeat(256),
            ..item("long")
        };
        large = BudgetState::advance(&k, Some(large), BudgetChange::Reserve(long))?;
    }
    assert_eq!(large.encode(), Err(Error::BudgetCapacity));
    let state = BudgetState::decode(&k, &state.encode()?)?;
    assert!(state.find("0").is_some());
    assert!(matches!(
        BudgetState::advance(&k, Some(state.clone()), BudgetChange::Reserve(item("0"))),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        BudgetState::advance(&k, Some(state), BudgetChange::Reserve(item("new"))),
        Err(Error::BudgetCapacity)
    ));
    Ok(())
}

#[tokio::test]
async fn changing_model_alias_cannot_reuse_an_id_or_reset_a_shared_account() -> Result<()> {
    let db = MemoryStore::default();
    let calls = Count::default();
    db.change_budget(&key(), BudgetChange::Open(TWO)).await?;
    let rt = metered(db.clone(), &calls, "ticket-1");
    rt.run(&agent(), &scope(), "x").await.output?;

    let expensive = Agent::builder("demo").model("extra").build()?;
    let switched = |id: &'static str| {
        Runtime::new(calls.clone())
            .model("extra", calls.clone())?
            .token_counter("extra", 20, 4, |_| Ok(3))?
            .stored_model_meter(
                "extra",
                TokenRates {
                    input: 3,
                    output: 5,
                },
                db.clone(),
                move |_, _, step| Some((key(), format!("{id}/{step}"))),
            )
    };
    let duplicate = switched("ticket-1")?.run(&expensive, &scope(), "x").await;
    assert_eq!(duplicate.output, Err(Error::Conflict));
    let over = switched("ticket-2")?.run(&expensive, &scope(), "x").await;
    assert_eq!(over.output, Err(Error::BudgetExceeded));
    let state = db.load_budget(&key()).await?.unwrap();
    assert_eq!(state.remaining(), ONE);
    assert_eq!(state.find("ticket-1/1").unwrap().model, "default");
    assert!(state.find("ticket-2/1").is_none());
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);
    Ok(())
}

#[path = "budgets/usage.rs"]
mod usage;
