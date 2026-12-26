use std::time::Duration;
use toma::{
    Agent, AgentTemplate, Error, InstanceLimits, InstancePool, Result, Runtime, Scope,
    communication::{LocalRouter, SessionAction, TopicAction},
};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let scope = Scope::new("demo", "operator", "case-7")?;
    let router = LocalRouter::new(&scope.tenant)?;
    let intake = router.bind("intake", 1)?;
    let expert = router.bind("expert", 1)?;
    let monitor = router.bind("monitor", 1)?;
    let session = router.open_session(&scope.session, &intake, |tenant, key, actor, action| {
        tenant == "demo"
            && key == "case-7"
            && matches!(
                (actor, action),
                ("intake" | "expert", SessionAction::Handle)
                    | ("intake", SessionAction::OfferTo("expert"))
                    | ("expert", SessionAction::AcceptFrom("intake"))
            )
    })?;
    let topic = router.topic("handoffs", 4, |tenant, _, actor, action| {
        tenant == "demo"
            && matches!(
                (actor, action),
                ("expert", TopicAction::Publish) | ("monitor", TopicAction::Subscribe)
            )
    })?;
    let mut events = topic.subscribe(&monitor)?;
    let ttl = Duration::from_secs(5);
    let request = session.offer(&intake, &expert, ttl)?;
    session.accept(&expert, request)?;
    assert!(matches!(session.begin(&intake), Err(Error::Denied)));

    // The host binds the authenticated expert endpoint to its template.
    let runtime = Runtime::new(Echo);
    let worker = AgentTemplate::new(Agent::builder("expert").build()?, "v1", |s, parent| {
        s.tenant == "demo" && s.subject == "operator" && s.session == "case-7" && parent.is_none()
    })?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: ttl,
        },
    )?
    .register(worker)?;
    let turn = session.begin(&expert)?;
    let result = pool
        .spawn(scope, "expert", "v1")?
        .run_once("case-7")
        .await
        .output?;
    turn.check()?;
    assert_eq!(result, "case-7");
    let id = topic.publish(&expert, "handled", ttl)?;
    drop(turn);
    let event = tokio::time::timeout(ttl, events.recv())
        .await
        .map_err(|_| Error::Timeout)??;
    assert_eq!(event.id, id);
    println!("{} {} {}", event.topic, event.publisher, event.body);
    Ok(())
}
