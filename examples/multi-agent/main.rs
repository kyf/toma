use toma::{Agent, Error, Result, Runtime, Scope, communication::LocalRouter};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let router = LocalRouter::new("demo")?;
    let mut coordinator = router.bind("coordinator", 8)?;
    let mut worker = router.bind("worker", 8)?;
    let agent = Agent::builder("worker").build()?;
    let scope = Scope::new("demo", "worker", "job-1")?;
    let id = coordinator.send("worker", "ticket-42")?;
    let request = worker.recv().await.ok_or(Error::Unavailable)?;
    let value = Runtime::new(Echo)
        .run(&agent, &scope, &request.body)
        .await
        .output?;
    worker.reply(&request, value.as_str().ok_or(Error::Protocol)?)?;
    let reply = coordinator.recv().await.ok_or(Error::Unavailable)?;
    assert_eq!(reply.correlation_id, Some(id));
    println!("{} -> {}: {}", reply.from, reply.to, reply.body);
    Ok(())
}
