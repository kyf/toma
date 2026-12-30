mod crm;
use crm::{FollowUp, Orders};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use toma::{Agent, ApprovalDecision, Cancellation, RunKey, Runtime, Scope};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let directory = tempfile::tempdir()?;
    let checkpoint = directory.path().join("runs.db");
    let crm = directory.path().join("crm.db");
    let agent = Agent::builder("sales").write_tool("follow_up").build()?;
    let key = RunKey::new(
        Scope::new("demo", "sales", "dialog")?,
        "desk",
        "task-7",
        "run-1",
    )?;
    let reviewer = Scope::new("demo", "lead", "review")?;
    let expiry = (SystemTime::now().duration_since(UNIX_EPOCH)? + Duration::from_secs(300))
        .as_millis() as u64;
    {
        let store = SqliteStore::open(&checkpoint).await?;
        let orders = Orders::open(&crm)?;
        let runtime = Runtime::new(Echo);
        let run = runtime.write_run(&agent, "v1", &store, &orders)?;
        let pending = run
            .submit(&key, "create-7", FollowUp { customer_id: 7 }, expiry)
            .await?;
        println!("{:?}", pending.phase());
        // A real UI must show this exact request and collect an authenticated decision.
        run.decide(
            &key,
            &pending,
            &reviewer,
            ApprovalDecision::Approve,
            |actor, _, intent, _| {
                actor.subject == "lead" && intent.call.arguments["customer_id"] == 7
            },
        )
        .await?;
    }
    let store = SqliteStore::open(&checkpoint).await?;
    let orders = Orders::open(&crm)?;
    let runtime = Runtime::new(Echo);
    let run = runtime.write_run(&agent, "v1", &store, &orders)?;
    for _ in 0..2 {
        let state = run.resume(&key, &Cancellation::default()).await?;
        println!(
            "{:?} {}",
            state.phase(),
            state.receipt().ok_or(toma::Error::Tool)?
        );
    }
    Ok(())
}
