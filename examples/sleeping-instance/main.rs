use std::{path::Path, time::Duration};
use toma::{
    Agent, AgentTemplate, Cancellation, InstanceKey, InstanceLimits, InstancePool, Runtime, Scope,
};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sessions.db");
    let key = InstanceKey::new(Scope::new("demo", "user", "conversation")?, "assistant-1")?;
    let next = turn(&path, &key, None, "first").await?;
    turn(&path, &key, Some(next), "second").await?;
    Ok(())
}

async fn turn(
    path: &Path,
    key: &InstanceKey,
    revision: Option<u64>,
    input: &str,
) -> toma::Result<u64> {
    let store = SqliteStore::open(path).await?;
    let runtime = Runtime::new(Echo);
    let agent = Agent::from_toml("[agent]\nname='support'")?;
    let template = AgentTemplate::new(agent, "v1", |scope, parent| {
        scope.tenant == "demo" && scope.subject == "user" && parent.is_none()
    })?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 3,
            tree_steps: 6,
            lifetime: Duration::from_secs(3600),
        },
    )?
    .register(template)?;
    let expected = match revision {
        None => pool
            .create_sleeping(&store, key, "support", "v1")
            .await?
            .revision(),
        Some(rev) => rev,
    };
    let wake = pool
        .wake(&store, key, expected, input, &Cancellation::default())
        .await?;
    println!(
        "{} {:?} pairs={} steps={}",
        wake.report.output?,
        wake.state.phase(),
        wake.state.history().len(),
        wake.state.remaining()
    );
    Ok(wake.state.revision())
}
