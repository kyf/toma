#[path = "../sales-assistant/crm.rs"]
mod crm;

use bytes::Bytes;
use crm::{FollowUp, Orders};
use http::Request;
use http_body_util::{BodyExt, Full};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use toma::{
    Agent, AgentTemplate, ApprovalDecision, InstanceLimits, InstancePool, RunKey, Runtime, Scope,
    TemplateId,
};
use toma_mock::Echo;
use toma_server::Server;
use toma_storage_sqlite::SqliteStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let checkpoint = dir.path().join("runs.db");
    let crm = dir.path().join("orders.db");
    let owner = Scope::new("demo", "sales", "dialog")?;
    let key = RunKey::new(owner.clone(), "desk", "task-7", "run-1")?;
    let agent = Agent::builder("sales").write_tool("follow_up").build()?;
    let runtime = Runtime::new(Echo);
    {
        let store = SqliteStore::open(&checkpoint).await?;
        let orders = Orders::open(&crm)?;
        let run = runtime.write_run(&agent, "v1", &store, &orders)?;
        let expiry = (SystemTime::now().duration_since(UNIX_EPOCH)? + Duration::from_secs(300))
            .as_millis()
            .try_into()?;
        let pending = run
            .submit(&key, "create-7", FollowUp { customer_id: 7 }, expiry)
            .await?;
        // Simulated authenticated approval, separate from the HTTP route.
        run.decide(
            &key,
            &pending,
            &Scope::new("demo", "lead", "review")?,
            ApprovalDecision::Approve,
            |actor, _, intent, _| {
                actor.subject == "lead" && intent.call.arguments["customer_id"] == 7
            },
        )
        .await?;
    }

    let allowed = owner.clone();
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 1,
            lifetime: Duration::from_secs(20),
        },
    )?
    .register(AgentTemplate::new(agent, "v1", move |s, p| {
        s == &allowed && p.is_none()
    })?)?;
    let server = Server::new(
        &pool,
        2,
        move |token| (token == "offline-fixture").then(|| owner.clone()),
        |scope, alias, id| scope.subject == "sales" && alias == "support" && id.version == "v1",
    )?
    .export("support", TemplateId::new("sales", "v1")?)?;
    let orders = Orders::open(&crm)?;
    for _ in 0..2 {
        let store = SqliteStore::open(&checkpoint).await?;
        let request = Request::post("/v1/writes/resume")
            .header("content-type", "application/json")
            .header("authorization", "Bearer offline-fixture")
            .body(Full::new(Bytes::from_static(
                br#"{"agent":"support","operation":"ticket-7"}"#,
            )))?;
        let reply = server
            .handle_write_resume(request, &store, &orders, |s, alias, id| {
                (s == key.scope() && alias == "support" && id == "ticket-7").then(|| key.clone())
            })
            .await;
        assert_eq!(reply.status(), 200);
        let data = reply.into_body().collect().await?.to_bytes();
        println!("{}", std::str::from_utf8(&data)?);
    }
    let count: i64 =
        rusqlite::Connection::open(crm)?
            .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))?;
    assert_eq!(count, 1);
    println!("orders={count}");
    Ok(())
}
