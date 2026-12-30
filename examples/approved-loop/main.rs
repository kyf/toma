//! Offline approval, CRM write and status-only model handoff.
#[path = "../sales-assistant/crm.rs"]
mod crm;

use crm::Orders;
use serde_json::json;
use std::time::Duration;
use toma::{
    Agent, AgentTemplate, ApprovalDecision, Cancellation, Error, InstanceLimits, InstancePool,
    LoopStore, ModelCapabilities, ModelProvider, ModelRequest, Reply, RunKey, RunPhase, Runtime,
    Scope, TemplateId, ToolCall, Turn, async_trait,
};
use toma_storage_sqlite::SqliteStore;

struct Offline;
#[async_trait]
impl ModelProvider for Offline {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> toma::Result<Reply> {
        // A synthetic proposal is not a grant of write access.
        assert!(request.tools.is_empty());
        match request.history.last() {
            Some(Turn::User(_)) => Ok(Reply::Call(ToolCall {
                id: "suggestion-1".into(),
                name: "follow_up".into(),
                arguments: json!({"customer_id": 7}),
            })),
            Some(Turn::ToolResult { call_id, output })
                if call_id == "suggestion-1" && output == &json!({"status":"completed"}) =>
            {
                Ok(Reply::Final(json!("Follow-up created")))
            }
            _ => Err(Error::Protocol),
        }
    }
}

fn template() -> toma::Result<AgentTemplate> {
    let agent = Agent::builder("sales")
        .write_tool("follow_up")
        .max_steps(4)
        .build()?;
    AgentTemplate::new(agent, "v1", |s, parent| {
        s.tenant == "demo" && s.subject == "sales" && parent.is_none()
    })
}

fn pool(rt: &Runtime) -> toma::Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            lifetime: Duration::from_secs(120),
            tree_steps: 4,
        },
    )?
    .register(template()?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agent.db");
    let orders = Orders::open(dir.path().join("crm.db"))?;
    let key = RunKey::new(
        Scope::new("demo", "sales", "dialog")?,
        "desk",
        "task-7",
        "run-1",
    )?;
    let token = Cancellation::default();
    {
        let db = SqliteStore::open(&path).await?;
        let rt = Runtime::new(Offline);
        let p = pool(&rt)?;
        let id = TemplateId::new("sales", "v1")?;
        template()?.pin(&db).await?;
        let start = p
            .create_loop(&db, &key, &id, "Follow up with customer 7", &token)
            .await?;
        p.advance_loop(&db, &key, start, &token).await?;
        let proposal = db.load_loop(&key).await?.ok_or(Error::Storage)?;
        p.loop_approval(&db, &key, &proposal, &orders, &token)
            .await?
            .submit("create-7", proposal.expires_at_ms())
            .await?;

        // In production present the exact snapshot to an authenticated reviewer.
        let reviewer = Scope::new("demo", "lead", "review")?;
        let reviewed = db.load_loop(&key).await?.ok_or(Error::Storage)?;
        let decision = p
            .loop_approval(&db, &key, &reviewed, &orders, &token)
            .await?
            .decide(
                &reviewer,
                ApprovalDecision::Approve,
                |who, target, intent, _| {
                    who == &reviewer
                        && target == &key
                        && intent.call.id == "create-7"
                        && intent.call.arguments == json!({"customer_id":7})
                },
            )
            .await?;
        println!("{:?}", decision.phase());
    }

    let db = SqliteStore::open(&path).await?;
    let rt = Runtime::new(Offline);
    let p = pool(&rt)?;
    let approved = db.load_loop(&key).await?.ok_or(Error::Storage)?;
    let receipt = p
        .loop_approval(&db, &key, &approved, &orders, &token)
        .await?
        .resume()
        .await?;
    if receipt.phase() != RunPhase::Completed {
        return Err(Error::Tool.into());
    }
    let confirmed = db.load_loop(&key).await?.ok_or(Error::Storage)?;
    let status = p
        .loop_approval(&db, &key, &confirmed, &orders, &token)
        .await?
        .share_status(|target, write, value| {
            target == &key && write.receipt().is_some() && value == &json!({"status":"completed"})
        })
        .await?;
    let candidate = p.advance_loop(&db, &key, status.revision, &token).await?;
    let done = p
        .advance_loop(&db, &key, candidate.revision, &token)
        .await?;
    let result = done.output.ok_or(Error::InvalidOutput)?;
    println!(
        "steps={} revision={} answer={result}",
        done.steps, done.revision
    );
    Ok(())
}
