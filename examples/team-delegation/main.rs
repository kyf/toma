use std::time::Duration;
use toma::{
    Agent, AgentTemplate, InstanceLimits, InstancePool, Result, Runtime, Scope, TemplateId,
};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let runtime = Runtime::new(Echo);
    let lead = AgentTemplate::new(Agent::builder("coordinator").build()?, "v1", |s, parent| {
        s.tenant == "demo" && s.subject == "operator" && parent.is_none()
    })?
    .allow_child("reviewer", "v1")?
    .allow_child("tracer", "v2")?;
    let member = |name, version| {
        AgentTemplate::new(Agent::builder(name).build()?, version, |_, p| {
            p.is_some_and(|p| p.name == "coordinator" && p.version == "v1")
        })
    };
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 3,
            max_depth: 1,
            tree_steps: 6,
            max_pairs: 1,
            lifetime: Duration::from_secs(30),
        },
    )?
    .register(lead)?
    .register(member("reviewer", "v1")?)?
    .register(member("tracer", "v2")?)?;
    let scope = Scope::new("demo", "operator", "ticket-42")?;
    let mut team = pool
        .spawn(scope.clone(), "coordinator", "v1")?
        .into_team(2, 2)?;
    let reviewer = TemplateId::new("reviewer", "v1")?;
    let tracer = TemplateId::new("tracer", "v2")?;
    let ttl = Duration::from_secs(5);
    let (review, trace) = tokio::join!(
        team.delegate("review", &reviewer, "ticket-42", ttl, |s, m, v| s == &scope
            && m == &reviewer
            && v == "ticket-42"),
        team.delegate("trace", &tracer, "event-17", ttl, |s, m, v| s == &scope
            && m == &tracer
            && v == "event-17")
    );
    let summary = format!("{}=accepted {}=accepted", review?.task_id, trace?.task_id);
    let report = team.send(&summary).await;
    assert_eq!(report.output?, summary);
    println!("{summary} steps_left={}", team.remaining_steps());
    Ok(())
}
