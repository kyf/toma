use serde_json::json;
use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Cancellation, Error, InstanceLimits, InstancePool, LoopStore,
    ModelCapabilities, ModelProvider, ModelRequest, Reply, RunKey, Runtime, Scope, TemplateId,
    ToolCall, Turn, async_trait,
};
use toma_storage_sqlite::SqliteStore;

#[toma::tool(description = "Look up a demo ticket status")]
async fn status(scope: &Scope, number: u64) -> toma::Result<String> {
    if scope.tenant != "demo" || number != 7 {
        return Err(Error::Denied);
    }
    Ok("resolved".into())
}

struct Offline;
#[async_trait]
impl ModelProvider for Offline {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> toma::Result<Reply> {
        match request.history.last() {
            Some(Turn::User(_)) => Ok(Reply::Call(ToolCall {
                id: "lookup-7".into(),
                name: "status".into(),
                arguments: json!(7),
            })),
            Some(Turn::ToolResult { call_id, output }) if call_id == "lookup-7" => {
                Ok(Reply::Final(output.clone()))
            }
            _ => Err(Error::Protocol),
        }
    }
}

fn allowed(scope: &Scope, parent: Option<&TemplateId>) -> bool {
    scope.tenant == "demo" && scope.subject == "desk" && parent.is_none()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tasks.db");
    let agent = || {
        Agent::builder("support")
            .tool("status")
            .max_steps(4)
            .build()
    };
    let id = TemplateId::new("support", "v1")?;
    let key = RunKey::new(
        Scope::new("demo", "desk", "queue")?,
        "desk-1",
        "case-7",
        "run-1",
    )?;
    let limits = InstanceLimits {
        max_live_per_tenant: 1,
        max_depth: 0,
        max_pairs: 1,
        tree_steps: 4,
        lifetime: Duration::from_secs(300),
    };
    let cancel = Cancellation::default();
    {
        let store = SqliteStore::open(&path).await?;
        let template = AgentTemplate::new(agent()?, "v1", allowed)?;
        template.pin(&store).await?;
        let rt = Runtime::new(Offline).tool(status())?;
        let pool = InstancePool::new(&rt, limits)?.register(template)?;
        let rev = pool
            .create_loop(&store, &key, &id, "Ticket 7", &cancel)
            .await?;
        let first = pool.advance_loop(&store, &key, rev, &cancel).await?;
        assert_eq!(first.next_action, Some(toma::ActionKind::Tool));
        println!("pending tool at revision {}", first.revision);
    }

    // New connection, bindings and permissions. Only a confirmed Ready action may run.
    let store = SqliteStore::open(&path).await?;
    let expected = agent()?;
    let template = AgentTemplate::restore(
        &store,
        &id,
        |d, children| d == expected.definition() && children.is_empty(),
        allowed,
    )
    .await?;
    let rt = Runtime::new(Offline).tool(status())?;
    let pool = InstancePool::new(&rt, limits)?.register(template)?;
    let mut revision = store
        .load_loop(&key)
        .await?
        .ok_or(Error::Storage)?
        .revision();
    loop {
        let report = pool.advance_loop(&store, &key, revision, &cancel).await?;
        revision = report.revision;
        if report.output.is_some() {
            // Simulate losing the final delivery. The host only has its RunKey.
            break;
        }
    }
    drop(store);
    let reopened = SqliteStore::open(&path).await?;
    let saved = reopened.load_loop(&key).await?.ok_or(Error::Storage)?;
    assert_eq!(saved.phase(), toma::LoopPhase::Completed);
    let value = pool
        .read_loop_output(&reopened, &key, saved.revision(), &cancel)
        .await?;
    println!(
        "steps={} revision={} result={value}",
        saved.steps(),
        saved.revision()
    );
    Ok(())
}
