use super::*;
use BudgetChange::{Open, Reserve};

async fn with_one(
    store: &dyn BudgetStore,
    budget: &BudgetKey,
    initial: ModelBudget,
) -> Result<BudgetState> {
    store.change_budget(budget, Open(initial)).await?;
    store.change_budget(budget, Reserve(item("a"))).await?;
    store.load_budget(budget).await?.ok_or(Error::Storage)
}

async fn contract(db: &dyn BudgetStore) -> Result<()> {
    let k = key();
    let state = with_one(db, &k, TWO).await?;
    let v1 = state.encode()?;
    let record: serde_json::Value = serde_json::from_slice(&v1).unwrap();
    assert_eq!(record["format"], 1);
    assert!(record.get("usage").is_none());
    assert!(state.usage("a").is_none());
    // A host-confirmed zero differs from missing evidence and releases no quota.
    let low = ModelUsage::new(1, 0, 0)?;
    assert_eq!(low.amount(RATES)?, ZERO);
    assert!(matches!(
        state.reconcile("missing", low),
        Err(Error::Denied)
    ));
    db.change_budget(&k, state.reconcile("a", low)?).await?;
    db.change_budget(&k, state.reconcile("a", low)?).await?;
    assert_eq!(
        db.change_budget(&k, Reserve(item("a"))).await,
        Err(Error::Conflict)
    );
    assert_eq!(db.load_budget(&k).await?.unwrap().remaining(), ONE);
    for changed in [ModelUsage::new(1, 0, 1)?, ModelUsage::new(2, 0, 0)?] {
        assert_eq!(
            db.change_budget(&k, state.reconcile("a", changed)?).await,
            Err(Error::Conflict)
        );
    }
    db.change_budget(&k, Reserve(item("b"))).await?;
    let next = db.load_budget(&k).await?.unwrap();
    assert_eq!(
        db.change_budget(&k, next.reconcile("b", low)?).await,
        Err(Error::Conflict)
    );
    let actual = ModelUsage::new(2, 3, 4)?;
    db.change_budget(&k, next.reconcile("b", actual)?).await?;
    let saved = db.load_budget(&k).await?.unwrap();
    assert_eq!(saved.remaining(), ZERO);
    assert!(!saved.overdrawn());
    assert_eq!(saved.usage("a"), Some(low));
    assert_eq!(saved.usage("b"), Some(actual));
    assert_eq!(saved.reservations().len(), 2);
    let record: serde_json::Value = serde_json::from_slice(&saved.encode()?).unwrap();
    assert_eq!(record["format"], 2);
    assert_eq!(record["usage"].as_array().unwrap().len(), 2);
    Ok(())
}

#[tokio::test]
async fn memory_and_sqlite_share_the_review_contract() -> Result<()> {
    let dir = tempdir().unwrap();
    contract(&MemoryStore::default()).await?;
    contract(&SqliteStore::open(dir.path().join("db")).await?).await
}

#[tokio::test]
async fn review_is_bound_to_scope_account_and_exact_reservation() -> Result<()> {
    let db = MemoryStore::default();
    let state = with_one(&db, &key(), TWO).await?;
    let usage = ModelUsage::new(1, 4, 5)?;
    for other in [
        BudgetKey::new(scope(), "other")?,
        BudgetKey::new(Scope::new("other", "owner", "session")?, "period-1")?,
        BudgetKey::new(Scope::new("tenant", "other", "session")?, "period-1")?,
        BudgetKey::new(Scope::new("tenant", "owner", "other")?, "period-1")?,
    ] {
        with_one(&db, &other, TWO).await?;
        assert_eq!(
            db.change_budget(&other, state.reconcile("a", usage)?).await,
            Err(Error::Denied)
        );
        assert_eq!(db.load_budget(&other).await?.unwrap().remaining(), ONE);
    }
    for changed in [
        ModelReservation {
            model: "new".into(),
            ..item("a")
        },
        ModelReservation {
            input: 2,
            ..item("a")
        },
        ModelReservation {
            output_cap: 3,
            ..item("a")
        },
        ModelReservation {
            rates: TokenRates {
                input: 1,
                output: 4,
            },
            ..item("a")
        },
    ] {
        let other = MemoryStore::default();
        other.change_budget(&key(), Open(TWO)).await?;
        other.change_budget(&key(), Reserve(changed)).await?;
        assert_eq!(
            other
                .change_budget(&key(), state.reconcile("a", usage)?)
                .await,
            Err(Error::Denied)
        );
        assert!(
            other
                .load_budget(&key())
                .await?
                .unwrap()
                .usage("a")
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn excess_only_debits_the_dimension_that_increased() -> Result<()> {
    for (input, output, remaining) in [
        (
            10,
            0,
            ModelBudget {
                tokens: 4,
                cost_units: 26,
            },
        ),
        (
            0,
            6,
            ModelBudget {
                tokens: 7,
                cost_units: 22,
            },
        ),
        (
            4,
            5,
            ModelBudget {
                tokens: 5,
                cost_units: 19,
            },
        ),
    ] {
        let db = MemoryStore::default();
        let state = with_one(&db, &key(), TWO).await?;
        let actual = ModelUsage::new(1, input, output)?;
        db.change_budget(&key(), state.reconcile("a", actual)?)
            .await?;
        let stored = db.load_budget(&key()).await?.unwrap();
        assert_eq!(stored.remaining(), remaining);
        assert_eq!(stored.find("a").unwrap().amount()?, ONE);
        assert!(!stored.overdrawn());
        let decoded = BudgetState::decode(&key(), &stored.encode()?)?;
        assert_eq!(decoded.remaining(), remaining);
        assert_eq!(decoded.usage("a"), Some(actual));
        assert_eq!(
            db.change_budget(&key(), Reserve(item("b"))).await,
            Err(Error::BudgetExceeded)
        );
    }
    Ok(())
}

#[tokio::test]
async fn actual_overrun_survives_reopen_and_blocks_even_zero_rate_dispatch() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let calls = Count::default();
    let high = ModelUsage::new(77, 0, 6)?;
    {
        let db = SqliteStore::open(&path).await?;
        db.change_budget(
            &key(),
            Open(ModelBudget {
                tokens: 100,
                cost_units: 26,
            }),
        )
        .await?;
        let runtime = metered(db.clone(), &calls, "request");
        runtime.run(&agent(), &scope(), "hello").await.output?;
        let state = db.load_budget(&key()).await?.unwrap();
        db.change_budget(&key(), state.reconcile("request/1", high)?)
            .await?;
    }
    let db = SqliteStore::open(&path).await?;
    let stored = db.load_budget(&key()).await?.unwrap();
    assert!(stored.overdrawn());
    assert_eq!(
        stored.remaining(),
        ModelBudget {
            tokens: 93,
            cost_units: 0
        }
    );
    assert_eq!(stored.usage("request/1"), Some(high));
    let runtime = Runtime::new(calls.clone())
        .token_counter("default", 20, 4, |_| Ok(3))?
        .stored_model_meter(
            "default",
            TokenRates {
                input: 0,
                output: 0,
            },
            db.clone(),
            |_, _, _| Some((key(), "new".into())),
        )?;
    assert_eq!(
        runtime.run(&agent(), &scope(), "again").await.output,
        Err(Error::BudgetExceeded)
    );
    let original = metered(db.clone(), &calls, "request");
    assert_eq!(
        original.run(&agent(), &scope(), "replay").await.output,
        Err(Error::Conflict)
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.load_budget(&key()).await?.unwrap().reservations().len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn competing_reports_only_debit_once_and_can_be_read_after_lost_ack() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    let k = key();
    let state = with_one(&a, &k, TWO).await?;
    let x = ModelUsage::new(99, 4, 5)?;
    let y = ModelUsage::new(98, 5, 4)?;
    let (left, right) = tokio::join!(
        a.change_budget(&k, state.reconcile("a", x)?),
        b.change_budget(&k, state.reconcile("a", y)?)
    );
    let (winner, expected) = match (left, right) {
        (Ok(()), Err(Error::Conflict)) => (
            x,
            ModelBudget {
                tokens: 5,
                cost_units: 19,
            },
        ),
        (Err(Error::Conflict), Ok(())) => (
            y,
            ModelBudget {
                tokens: 5,
                cost_units: 22,
            },
        ),
        other => panic!("unexpected results {other:?}"),
    };
    let (left, right) = tokio::join!(
        a.change_budget(&k, state.reconcile("a", winner)?),
        b.change_budget(&k, state.reconcile("a", winner)?)
    );
    left?;
    right?;
    drop((a, b));
    let saved = SqliteStore::open(path)
        .await?
        .load_budget(&k)
        .await?
        .unwrap();
    assert_eq!(saved.usage("a"), Some(winner));
    assert_eq!(saved.remaining(), expected);
    Ok(())
}

#[tokio::test]
async fn reservation_race_does_not_erase_evidence_or_reset_the_balance() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    let k = key();
    let state = with_one(&a, &k, TWO).await?;
    let usage = ModelUsage::new(1, 4, 4)?;
    let (review, reserve) = tokio::join!(
        a.change_budget(&k, state.reconcile("a", usage)?),
        b.change_budget(&k, Reserve(item("b")))
    );
    review?;
    let saved = b.load_budget(&k).await?.unwrap();
    assert_eq!(saved.usage("a"), Some(usage));
    match reserve {
        Ok(()) => {
            assert!(saved.overdrawn());
            assert_eq!(saved.remaining(), ZERO);
            assert!(saved.find("b").is_some());
        }
        Err(Error::BudgetExceeded) => {
            assert!(!saved.overdrawn());
            assert_eq!(
                saved.remaining(),
                ModelBudget {
                    tokens: 6,
                    cost_units: 24
                }
            );
            assert!(saved.find("b").is_none());
        }
        other => panic!("unexpected reservation {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn invalid_counters_and_failed_commit_leave_the_original_hold_in_place() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let db = SqliteStore::open(&path).await?;
    let state = with_one(&db, &key(), TWO).await?;
    assert_eq!(ModelUsage::new(0, 1, 1), Err(Error::InvalidInput));
    for bad in [
        ModelUsage::new(1, u64::MAX, 0)?,
        ModelUsage::new(1, 0, u64::MAX)?,
    ] {
        assert!(matches!(
            state.reconcile("a", bad),
            Err(Error::BudgetExceeded)
        ));
    }
    let raw = rusqlite::Connection::open(path).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER reject_review BEFORE UPDATE ON toma_budgets_v1
                       BEGIN SELECT RAISE(ABORT,'refuse'); END;",
    )
    .unwrap();
    let review = state.reconcile("a", ModelUsage::new(1, 7, 3)?)?;
    assert_eq!(db.change_budget(&key(), review).await, Err(Error::Storage));
    let original = db.load_budget(&key()).await?.unwrap();
    assert_eq!(original.encode()?, state.encode()?);
    assert!(original.usage("a").is_none());
    Ok(())
}

#[tokio::test]
async fn damaged_usage_or_inconsistent_balance_cannot_grant_new_capacity() -> Result<()> {
    let db = MemoryStore::default();
    let state = with_one(&db, &key(), TWO).await?;
    db.change_budget(&key(), Reserve(item("b"))).await?;
    db.change_budget(&key(), state.reconcile("a", ModelUsage::new(1, 4, 4)?)?)
        .await?;
    let state = db.load_budget(&key()).await?.unwrap();
    db.change_budget(&key(), state.reconcile("b", ModelUsage::new(2, 1, 3)?)?)
        .await?;
    let saved = db.load_budget(&key()).await?.unwrap();
    assert!(saved.overdrawn());
    let record: serde_json::Value = serde_json::from_slice(&saved.encode()?).unwrap();
    let line = &record["usage"][0];
    for (path, value) in [
        ("/format", json!(1)),
        ("/usage", json!([])),
        ("/usage", json!([line])),
        ("/summary/count", json!(1)),
        ("/summary/overdrawn", json!(false)),
        ("/usage", json!([line, line])),
        ("/usage/1/usage/evidence", json!(1)),
        ("/usage/0/usage/input", json!(0)),
        ("/usage/0/reservation_id", json!("unknown")),
        ("/usage/0/actual", json!(ZERO)),
        ("/remaining", json!(ONE)),
    ] {
        let mut bad = record.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(
            matches!(
                BudgetState::decode(&key(), &serde_json::to_vec(&bad).unwrap()),
                Err(Error::Storage)
            ),
            "{path}"
        );
    }
    Ok(())
}
