use serde_json::json;
use std::num::NonZeroU32;
use toma::{
    Agent, BudgetChange, BudgetKey, BudgetStore, Error, ModelBudget, ModelProvider, ModelRequest,
    ModelUsage, Reply, Runtime, Scope, TokenRates, async_trait,
};
use toma_storage_sqlite::SqliteStore;

struct Offline;
#[async_trait]
impl ModelProvider for Offline {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, _: ModelRequest<'_>) -> toma::Result<Reply> {
        Ok(Reply::Final(json!("ok")))
    }
}

// This runtime is bound to one host-assigned operation. Reopening the same
// ticket revision must resolve to the same reservation IDs.
fn for_operation(
    store: SqliteStore,
    key: BudgetKey,
    operation: &'static str,
) -> toma::Result<Runtime> {
    Runtime::new(Offline)
        .token_counter("default", 32, 8, |_| Ok(3))?
        .stored_model_meter(
            "default",
            TokenRates {
                input: 2,
                output: 5,
            },
            store,
            move |who, _, step| {
                (who == key.scope()).then(|| (key.clone(), format!("{operation}/{step}")))
            },
        )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("budget.db");
    let scope = Scope::new("demo", "desk", "queue")?;
    let key = BudgetKey::new(scope.clone(), "period-1")?;
    let agent = Agent::builder("classify").run_budget(7, 26).build()?;
    {
        let db = SqliteStore::open(&path).await?;
        db.change_budget(
            &key,
            BudgetChange::Open(ModelBudget {
                tokens: 14,
                cost_units: 52,
            }),
        )
        .await?;
        let rt = for_operation(db, key.clone(), "ticket-7-v1")?;
        rt.run(&agent, &scope, "classify").await.output?;
    }

    let db = SqliteStore::open(&path).await?;
    for (operation, expected) in [
        ("ticket-7-v1", Err(Error::Conflict)),
        ("ticket-8-v1", Ok(json!("ok"))),
        ("ticket-9-v1", Err(Error::BudgetExceeded)),
    ] {
        let rt = for_operation(db.clone(), key.clone(), operation)?;
        assert_eq!(rt.run(&agent, &scope, "classify").await.output, expected);
    }
    let state = db.load_budget(&key).await?.ok_or(Error::Storage)?;
    println!(
        "reserved={} tokens_left={} cost_left={}",
        state.reservations().len(),
        state.remaining().tokens,
        state.remaining().cost_units
    );
    // Simulated, host-confirmed counts. No provider response or credential
    // enters the ledger. Reapplying the same evidence is harmless.
    let id = "ticket-7-v1/1";
    let usage = ModelUsage::new(17, 4, 4)?;
    for _ in 0..2 {
        db.change_budget(&key, state.reconcile(id, usage)?).await?;
    }
    let reloaded = SqliteStore::open(&path)
        .await?
        .load_budget(&key)
        .await?
        .ok_or(Error::Storage)?;
    let held = reloaded.find(id).ok_or(Error::Storage)?;
    let actual = reloaded
        .usage(id)
        .ok_or(Error::Storage)?
        .amount(held.rates)?;
    println!(
        "actual_tokens={} actual_cost={} overdrawn={}",
        actual.tokens,
        actual.cost_units,
        reloaded.overdrawn()
    );
    Ok(())
}
