use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use toma::*;
use toma_mock::Echo;

fn limits() -> InstanceLimits {
    InstanceLimits {
        max_live_per_tenant: 4,
        max_depth: 2,
        max_pairs: 2,
        tree_steps: 20,
        lifetime: Duration::from_secs(20),
    }
}
fn scope(tenant: &str) -> Scope {
    Scope::new(tenant, "user", "session").unwrap()
}
fn open(name: &str) -> AgentTemplate {
    AgentTemplate::new(Agent::builder(name).build().unwrap(), "v1", |_, _| true).unwrap()
}
fn pool(rt: &Runtime, limits: InstanceLimits) -> InstancePool<'_> {
    InstancePool::new(rt, limits)
        .unwrap()
        .register(
            AgentTemplate::new(
                Agent::builder("desk").build().unwrap(),
                "v1",
                |s, parent| s.subject == "user" && parent.is_none(),
            )
            .unwrap()
            .allow_child("worker", "v1")
            .unwrap(),
        )
        .unwrap()
        .register(
            AgentTemplate::new(
                Agent::builder("worker").build().unwrap(),
                "v1",
                |_, parent| parent.is_some_and(|p| p.name == "desk" && p.version == "v1"),
            )
            .unwrap(),
        )
        .unwrap()
}

#[tokio::test]
async fn quota_is_per_tenant_and_release_is_automatic() {
    let rt = Runtime::new(Echo);
    let pool = pool(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            ..limits()
        },
    );
    assert!(matches!(
        pool.spawn(scope("a"), "worker", "v1"),
        Err(Error::Denied)
    ));
    assert!(matches!(
        pool.spawn(scope("a"), "desk", "latest"),
        Err(Error::Denied)
    ));
    assert!(matches!(
        pool.spawn(Scope::new("a", "wrong", "s").unwrap(), "desk", "v1"),
        Err(Error::Denied)
    ));
    let first = pool.spawn(scope("a"), "desk", "v1").unwrap();
    let id = first.id();
    assert_eq!(first.template().version, "v1");
    assert!(matches!(first.child("worker", "v1"), Err(Error::Full)));
    let other = pool.spawn(scope("b"), "desk", "v1").unwrap();
    assert_ne!(id, other.id());
    assert!(matches!(
        pool.spawn(scope("a"), "desk", "v1"),
        Err(Error::Full)
    ));
    assert_eq!(first.run_once("abc").await.output, Ok(json!("abc")));
    let next = pool.spawn(scope("a"), "desk", "v1").unwrap();
    assert_ne!(id, next.id());
    next.cancellation().cancel();
    assert_eq!(next.run_once("abc").await.output, Err(Error::Cancelled));
    assert!(pool.spawn(scope("a"), "desk", "v1").is_ok());
}

struct History;
#[async_trait]
impl ModelProvider for History {
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        let inputs = r
            .history
            .iter()
            .filter_map(|t| match t {
                Turn::User(s) => Some(s),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(Reply::Final(json!(inputs)))
    }
}
#[tokio::test]
async fn parent_and_child_have_distinct_bounded_histories() {
    let rt = Runtime::new(History);
    let pool = pool(
        &rt,
        InstanceLimits {
            max_pairs: 1,
            ..limits()
        },
    );
    let mut parent = pool.spawn(scope("a"), "desk", "v1").unwrap();
    assert_eq!(parent.send("private").await.output, Ok(json!(["private"])));
    let mut worker = parent.child("worker", "v1").unwrap();
    assert_eq!(worker.send("one").await.output, Ok(json!(["one"])));
    assert_eq!(worker.send("two").await.output, Ok(json!(["one", "two"])));
    assert_eq!(
        worker.run_once("three").await.output,
        Ok(json!(["two", "three"]))
    );
    assert_eq!(
        parent.send("next").await.output,
        Ok(json!(["private", "next"]))
    );
    assert_eq!(parent.remaining_steps(), 10);
}

#[tokio::test]
async fn concurrent_siblings_and_streams_share_one_action_budget() {
    let rt = Runtime::new(Echo);
    let pool = pool(
        &rt,
        InstanceLimits {
            tree_steps: 3,
            ..limits()
        },
    );
    let parent = pool.spawn(scope("a"), "desk", "v1").unwrap();
    let mut left = parent.child("worker", "v1").unwrap();
    let mut right = parent.child("worker", "v1").unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let (a, b) = tokio::join!(left.send("a"), right.send_stream("b", tx));
    assert_eq!(a.steps + b.steps, 3);
    assert_eq!(a.output.is_ok() as u8 + b.output.is_ok() as u8, 1);
    assert!(matches!(a.output, Err(Error::StepLimit)) || matches!(b.output, Err(Error::StepLimit)));
    assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("b"));
    assert_eq!(parent.remaining_steps(), 0);
    assert!(matches!(
        parent.child("worker", "v1"),
        Err(Error::StepLimit)
    ));
    let exhausted = left.send("again").await;
    assert_eq!(exhausted.steps, 0);
    assert_eq!(exhausted.output, Err(Error::StepLimit));
}

#[tokio::test]
async fn delegation_rejects_missing_edges_cycles_depth_and_privilege_increase() {
    let rt = Runtime::new(Echo);
    let mut root = open("desk").allow_child("middle", "v1").unwrap();
    let mut catalog = InstancePool::new(&rt, limits()).unwrap();
    for (name, builder) in [
        ("model", Agent::builder("model").model("more")),
        ("tool", Agent::builder("tool").tool("more")),
        ("write", Agent::builder("write").write_tool("more")),
        ("sandbox", Agent::builder("sandbox").isolated_tool("more")),
        ("skill", Agent::builder("skill").skill("more")),
        (
            "available",
            Agent::builder("available").available_skill("more"),
        ),
        (
            "explicit",
            Agent::builder("explicit").explicit_skill("more"),
        ),
        (
            "resource",
            Agent::builder("resource").skill_resource("more"),
        ),
    ] {
        root = root.allow_child(name, "v1").unwrap();
        catalog = catalog
            .register(AgentTemplate::new(builder.build().unwrap(), "v1", |_, _| true).unwrap())
            .unwrap();
    }
    let catalog = catalog
        .register(root)
        .unwrap()
        .register(
            open("middle")
                .allow_child("desk", "v1")
                .unwrap()
                .allow_child("leaf", "v1")
                .unwrap(),
        )
        .unwrap()
        .register(open("leaf").allow_child("end", "v1").unwrap())
        .unwrap()
        .register(open("end"))
        .unwrap();
    let parent = catalog.spawn(scope("a"), "desk", "v1").unwrap();
    for target in [
        "model",
        "tool",
        "write",
        "sandbox",
        "skill",
        "available",
        "explicit",
        "resource",
        "leaf",
    ] {
        assert!(matches!(parent.child(target, "v1"), Err(Error::Denied)));
    }
    let mid = parent.child("middle", "v1").unwrap();
    assert!(matches!(mid.child("desk", "v1"), Err(Error::Denied)));
    let leaf = mid.child("leaf", "v1").unwrap();
    assert!(matches!(leaf.child("end", "v1"), Err(Error::Denied)));
}

#[tokio::test]
async fn revoked_parent_blocks_existing_children_without_charging_actions() {
    let rt = Runtime::new(Echo);
    let access = Arc::new(AtomicBool::new(true));
    let auth = access.clone();
    let root = AgentTemplate::new(
        Agent::builder("desk").build().unwrap(),
        "v1",
        move |_, _| auth.load(Ordering::SeqCst),
    )
    .unwrap()
    .allow_child("worker", "v1")
    .unwrap();
    let pool = InstancePool::new(&rt, limits())
        .unwrap()
        .register(root)
        .unwrap()
        .register(open("worker"))
        .unwrap();
    let parent = pool.spawn(scope("a"), "desk", "v1").unwrap();
    let mut worker = parent.child("worker", "v1").unwrap();
    access.store(false, Ordering::SeqCst);
    assert_eq!(worker.send("blocked").await.output, Err(Error::Denied));
    assert_eq!(parent.remaining_steps(), limits().tree_steps);
    assert!(matches!(parent.child("worker", "v1"), Err(Error::Denied)));
}

#[tokio::test(start_paused = true)]
async fn descendants_inherit_absolute_expiry_and_cancellation() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt, limits());
    let parent = pool.spawn(scope("a"), "desk", "v1").unwrap();
    tokio::time::advance(Duration::from_secs(19)).await;
    let mut child = parent.child("worker", "v1").unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(child.send("late").await.output, Err(Error::Timeout));
    assert!(matches!(parent.child("worker", "v1"), Err(Error::Timeout)));
    let active = pool.spawn(scope("a"), "desk", "v1").unwrap();
    let worker = active.child("worker", "v1").unwrap();
    active.cancellation().cancel();
    assert_eq!(worker.run_once("no").await.output, Err(Error::Cancelled));
    assert!(matches!(
        active.child("worker", "v1"),
        Err(Error::Cancelled)
    ));
}

#[test]
fn duplicate_versions_and_relaxed_context_are_not_admitted() {
    let rt = Runtime::new(Echo);
    assert!(
        InstancePool::new(
            &rt,
            InstanceLimits {
                tree_steps: 0,
                ..limits()
            }
        )
        .is_err()
    );
    assert!(
        InstancePool::new(&rt, limits())
            .unwrap()
            .register(open("a"))
            .unwrap()
            .register(open("a"))
            .is_err()
    );
    let bounded = Agent::builder("desk")
        .max_context_bytes(100)
        .token_budget(100, 10)
        .build()
        .unwrap();
    let template = AgentTemplate::new(bounded, "v1", |_, _| true)
        .unwrap()
        .allow_child("worker", "v1")
        .unwrap();
    let pool = InstancePool::new(&rt, limits())
        .unwrap()
        .register(template)
        .unwrap()
        .register(open("worker"))
        .unwrap();
    let parent = pool.spawn(scope("a"), "desk", "v1").unwrap();
    assert!(matches!(parent.child("worker", "v1"), Err(Error::Denied)));
}

#[tokio::test]
async fn explicit_skill_cannot_be_promoted_and_is_charged_to_the_instance() -> Result<()> {
    let rt = Runtime::new(Echo).skill(Skill::parse(
        "---\nname: private\ndescription: task\n---\nbody",
    )?)?;
    let root = AgentTemplate::new(
        Agent::builder("desk").explicit_skill("private").build()?,
        "v1",
        |_, _| true,
    )?
    .allow_child("worker", "v1")?;
    let child = AgentTemplate::new(
        Agent::builder("worker")
            .available_skill("private")
            .build()?,
        "v1",
        |_, _| true,
    )?;
    let pool = InstancePool::new(&rt, limits())?
        .register(root)?
        .register(child)?;
    let mut parent = pool.spawn(scope("a"), "desk", "v1")?;
    assert!(matches!(parent.child("worker", "v1"), Err(Error::Denied)));
    let previous = parent.remaining_steps();
    let r = parent.send_with_skills("test", &["private"]).await;
    assert_eq!(r.output?, "test");
    assert!(r.events.iter().any(|e| matches!(
        e.kind,
        EventKind::SkillActivated {
            mode: SkillMode::Explicit,
            ..
        }
    )));
    assert_eq!(parent.remaining_steps(), previous - 2);
    let next = parent.send("again").await;
    assert_eq!(next.output?, "again");
    assert!(
        !next
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::SkillActivated { .. }))
    );
    Ok(())
}
