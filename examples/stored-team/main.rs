use serde_json::json;
use std::{
    num::NonZeroU32,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use toma::{
    Agent, AgentTemplate, BudgetChange, BudgetKey, BudgetStore, Error, InstanceLimits,
    InstancePool, ModelBudget, ModelProvider, ModelRequest, ModelUsage, Reply, Runtime, Scope,
    TaskPhase, TeamLimits, TemplateId, TokenRates, async_trait,
};
use toma_storage_sqlite::SqliteStore;

const RATES: TokenRates = TokenRates {
    input: 2,
    output: 5,
};
const TTL: Duration = Duration::from_secs(60);
const TASK: &str = "ticket-7-v1";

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

// This runtime is bound to a single host operation, even after reopening.
async fn review(db: SqliteStore, key: &BudgetKey) -> toma::Result<()> {
    let account = key.clone();
    let runtime = Runtime::new(Offline)
        .token_counter("default", 32, 8, |_| Ok(3))?
        .stored_model_meter("default", RATES, db, move |who, _, step| {
            (who == account.scope()).then(|| (account.clone(), format!("{TASK}/{step}")))
        })?;
    let owner = key.scope().clone();
    let desk = AgentTemplate::new(
        Agent::builder("desk").build()?,
        "v1",
        move |scope, parent| scope == &owner && parent.is_none(),
    )?
    .allow_child("review", "v2")?;
    let worker = AgentTemplate::new(
        Agent::builder("review").run_budget(7, 26).build()?,
        "v2",
        |_, parent| parent.is_some_and(|p| p.name == "desk" && p.version == "v1"),
    )?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 1,
            max_pairs: 1,
            tree_steps: 4,
            lifetime: TTL,
        },
    )?
    .register(desk)?
    .register(worker)?;
    let team = pool
        .spawn(key.scope().clone(), "desk", "v1")?
        .into_stored_team(key.clone())
        .await?;
    let member = TemplateId::new("review", "v2")?;
    team.delegate(TASK, &member, "ticket-7", TTL, |scope, id, value| {
        scope == key.scope() && id == &member && value == "ok"
    })
    .await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("team.db");
    let key = BudgetKey::new(Scope::new("demo", "support", "queue")?, "batch-1")?;
    let db = SqliteStore::open(&path).await?;
    let limits = TeamLimits {
        manager: TemplateId::new("desk", "v1")?,
        model: "default".into(),
        rates: RATES,
        steps: 4,
        max_tasks: 2,
        max_active: 1,
        expires_at_ms: (SystemTime::now().duration_since(UNIX_EPOCH)? + TTL)
            .as_millis()
            .try_into()?,
    };
    db.change_budget(
        &key,
        BudgetChange::OpenTeam(
            ModelBudget {
                tokens: 14,
                cost_units: 52,
            },
            limits,
        ),
    )
    .await?;
    review(db, &key).await?;

    let db = SqliteStore::open(&path).await?;
    assert_eq!(review(db.clone(), &key).await, Err(Error::Conflict));
    let before = db.load_budget(&key).await?.ok_or(Error::Storage)?;
    let task = before
        .team()
        .and_then(|t| t.find(TASK))
        .ok_or(Error::Storage)?;
    assert_eq!(task.phase(), TaskPhase::Completed);
    assert_eq!(task.calls(), &[(1, format!("{TASK}/1"))]);
    assert_eq!(
        before.remaining(),
        ModelBudget {
            tokens: 7,
            cost_units: 26
        }
    );

    // A verified offline bill adds one input token. Re-delivery cannot debit twice.
    for _ in 0..2 {
        let bill = before.reconcile(&task.calls()[0].1, ModelUsage::new(17, 4, 4)?)?;
        db.change_budget(&key, bill).await?;
    }
    let after = db.load_budget(&key).await?.ok_or(Error::Storage)?;
    println!(
        "duplicate=rejected steps_left={} tokens_left={} cost_left={}",
        after.team().ok_or(Error::Storage)?.remaining_steps(),
        after.remaining().tokens,
        after.remaining().cost_units
    );
    Ok(())
}
