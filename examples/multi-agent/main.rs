use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Error, InstanceLimits, InstancePool, Result, Runtime, Scope,
    communication::LocalRouter,
};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let scope = Scope::new("demo", "operator", "job-1")?;
    let router = LocalRouter::new(&scope.tenant)?;
    let mut coordinator = router.bind("coordinator", 8)?;
    let mut worker = router.bind("worker", 8)?;
    let runtime = Runtime::new(Echo);
    let parent = AgentTemplate::new(
        Agent::builder("coordinator").build()?,
        "v1",
        |scope, from| scope.tenant == "demo" && scope.subject == "operator" && from.is_none(),
    )?
    .allow_child("worker", "v1")?;
    let child = AgentTemplate::new(Agent::builder("worker").build()?, "v1", |_, from| {
        from.is_some_and(|p| p.name == "coordinator" && p.version == "v1")
    })?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 1,
            tree_steps: 4,
            max_pairs: 1,
            lifetime: Duration::from_secs(30),
        },
    )?
    .register(parent)?
    .register(child)?;
    let mut root = pool.spawn(scope, "coordinator", "v1")?;
    let ttl = Duration::from_secs(20);
    let deadline = tokio::time::Instant::now() + ttl;
    let id = coordinator.send_with_ttl("worker", "ticket-42", ttl)?;
    let request = tokio::time::timeout_at(deadline, worker.recv())
        .await
        .map_err(|_| Error::Timeout)?
        .ok_or(Error::Unavailable)?;
    let value = root
        .child("worker", "v1")?
        .run_once(&request.body)
        .await
        .output?;
    worker.reply(&request, value.as_str().ok_or(Error::Protocol)?)?;
    let reply = tokio::time::timeout_at(deadline, coordinator.recv())
        .await
        .map_err(|_| Error::Timeout)?
        .ok_or(Error::Unavailable)?;
    if reply.correlation_id != Some(id) || reply.from != "worker" {
        return Err(Error::Protocol);
    }
    let accepted = root.send(&reply.body).await.output?;
    assert_eq!(root.remaining_steps(), 0);
    println!(
        "{} -> {}: {}",
        reply.from,
        reply.to,
        accepted.as_str().ok_or(Error::Protocol)?
    );
    Ok(())
}
