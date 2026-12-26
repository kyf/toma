use serde_json::{Value, json};
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use toma::*;

const TTL: Duration = Duration::from_secs(4);

#[derive(Clone, Default)]
struct Inspect(Arc<AtomicUsize>);
#[async_trait]
impl ModelProvider for Inspect {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if matches!(req.history.last(), Some(Turn::User(s)) if s == "wait") {
            std::future::pending::<()>().await;
        }
        let users = req
            .history
            .iter()
            .filter_map(|t| match t {
                Turn::User(s) => Some(s),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(Reply::Final(json!(users)))
    }
}

fn registry(rt: &Runtime, permit: Arc<AtomicBool>) -> Result<InstancePool<'_>> {
    let coordinator =
        AgentTemplate::new(Agent::builder("lead").build()?, "v1", |_, p| p.is_none())?
            .allow_child("specialist", "v2")?;
    let specialist =
        AgentTemplate::new(Agent::builder("specialist").build()?, "v2", move |s, p| {
            permit.load(Ordering::Relaxed)
                && s.tenant == "acme"
                && p.is_some_and(|parent| parent.name == "lead" && parent.version == "v1")
        })?
        .allow_child("lead", "v1")?;
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 3,
            max_depth: 2,
            max_pairs: 2,
            tree_steps: 6,
            lifetime: Duration::from_secs(20),
        },
    )?
    .register(coordinator)?
    .register(specialist)
}

fn manager<'a>(pool: &'a InstancePool<'_>, tenant: &str) -> Result<AgentInstance<'a>> {
    pool.spawn(Scope::new(tenant, "u", "s")?, "lead", "v1")
}

fn worker() -> TemplateId {
    TemplateId::new("specialist", "v2").unwrap()
}

fn allow(_: &Scope, _: &TemplateId, _: &Value) -> bool {
    true
}

#[tokio::test]
async fn private_context_scope_and_correlation_use_exact_child_and_shared_steps() -> Result<()> {
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let mut root = manager(&pool, "acme")?;
    let id = root.id();
    root.send("private").await.output?;
    let mut team = root.into_team(4, 2)?;
    let reply = team
        .delegate("a", &worker(), "selected", TTL, |s, m, v| {
            s == &Scope::new("acme", "u", "s").unwrap()
                && m == &worker()
                && v == &json!(["selected"])
        })
        .await?;
    assert_ne!(reply.instance_id, id);
    assert_eq!(reply.task_id, "a");
    assert_eq!(reply.member, worker());
    assert_eq!(reply.steps, 2);
    assert_eq!(reply.value, json!(["selected"]));
    assert_eq!(team.status("a")?, TaskStatus::Completed);
    assert_eq!(team.cancel("a"), Err(Error::Conflict));
    let report = team.send("summary").await;
    assert_ne!(report.id, reply.run_id);
    assert_eq!(report.output?, json!(["private", "summary"]));
    assert_eq!(team.remaining_steps(), 0);
    assert!(matches!(
        team.delegate("b", &worker(), "x", TTL, allow).await,
        Err(Error::StepLimit)
    ));
    Ok(())
}

#[tokio::test]
async fn denied_member_and_other_tenant_cannot_invoke_or_read_peer_status() -> Result<()> {
    let model = Inspect::default();
    let runtime = Runtime::new(model.clone());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(4, 1)?;
    let other = manager(&pool, "other")?.into_team(4, 1)?;
    let wrong = TemplateId::new("specialist", "v1")?;
    assert!(matches!(
        team.delegate("a", &wrong, "x", TTL, allow).await,
        Err(Error::Denied)
    ));
    assert_eq!(other.status("a"), Err(Error::Unavailable));
    assert_eq!(other.cancel("a"), Err(Error::Unavailable));
    assert!(matches!(
        other.delegate("a", &worker(), "x", TTL, allow).await,
        Err(Error::Denied)
    ));
    assert_eq!(model.0.load(Ordering::Relaxed), 0);
    assert!(matches!(
        team.delegate("a", &worker(), "x", TTL, allow).await,
        Err(Error::Conflict)
    ));
    team.delegate("b", &worker(), "x", TTL, allow).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn duplicate_competes_with_live_task_and_cancellation_only_stops_one_member() -> Result<()> {
    let model = Inspect::default();
    let runtime = Runtime::new(model.clone());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(2, 1)?;
    let member = worker();
    let (first, ()) = tokio::join!(biased;
        team.delegate("a",&member,"wait",TTL,allow),
        async {
            assert_eq!(team.status("a"),Ok(TaskStatus::Running));
            assert!(matches!(team.delegate("a",&member,"x",TTL,allow).await,Err(Error::Conflict)));
            assert!(matches!(team.delegate("b",&member,"x",TTL,allow).await,Err(Error::Full)));
            team.cancel("a").unwrap();
            assert_eq!(team.status("a"),Ok(TaskStatus::Cancelling));
            assert!(matches!(team.delegate("b",&member,"x",TTL,allow).await,Err(Error::Full)));
        }
    );
    assert!(matches!(first, Err(Error::Cancelled)));
    assert_eq!(team.status("a")?, TaskStatus::Cancelled);
    team.delegate("b", &member, "x", TTL, allow).await?;
    assert!(matches!(
        team.delegate("c", &member, "x", TTL, allow).await,
        Err(Error::Full)
    ));
    assert_eq!(model.0.load(Ordering::Relaxed), 2);
    assert_eq!(team.remaining_steps(), 3);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn parent_cancel_interrupts_both_siblings() -> Result<()> {
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(4, 2)?;
    let member = worker();
    let (left, right, ()) = tokio::join!(biased;
        team.delegate("a",&member,"wait",TTL,allow),
        team.delegate("b",&member,"wait",TTL,allow),
        async { team.cancellation().cancel() }
    );
    assert!(matches!(left, Err(Error::Cancelled)));
    assert!(matches!(right, Err(Error::Cancelled)));
    assert_eq!(team.remaining_steps(), 4);
    assert_eq!(team.status("a"), Err(Error::Cancelled));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn deadline_and_dropped_future_release_capacity_but_never_reuse_the_claim() -> Result<()> {
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(3, 1)?;
    let member = worker();
    assert!(matches!(
        team.delegate("slow", &member, "wait", TTL, allow).await,
        Err(Error::Timeout)
    ));
    assert_eq!(team.status("slow")?, TaskStatus::TimedOut);
    tokio::select! { biased;
        _ = team.delegate("gone",&member,"wait",TTL,allow) => panic!(),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(team.status("gone")?, TaskStatus::Interrupted);
    assert!(matches!(
        team.delegate("gone", &member, "x", TTL, allow).await,
        Err(Error::Conflict)
    ));
    team.delegate("retry", &member, "x", TTL, allow).await?;
    assert_eq!(team.remaining_steps(), 2);
    Ok(())
}

#[tokio::test]
async fn host_must_accept_and_authority_must_survive_the_callback() -> Result<()> {
    let permit = Arc::new(AtomicBool::new(true));
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, permit.clone())?;
    let team = manager(&pool, "acme")?.into_team(3, 1)?;
    assert!(matches!(
        team.delegate("deny", &worker(), "x", TTL, |_, _, _| false)
            .await,
        Err(Error::Denied)
    ));
    let revoked = team
        .delegate("revoked", &worker(), "x", TTL, |_, _, _| {
            permit.store(false, Ordering::Relaxed);
            true
        })
        .await;
    assert!(matches!(revoked, Err(Error::Denied)));
    assert_eq!(team.status("revoked")?, TaskStatus::Failed);
    permit.store(true, Ordering::Relaxed);
    let late = team
        .delegate("late", &worker(), "x", TTL, |_, _, _| {
            team.cancel("late").unwrap();
            true
        })
        .await;
    assert!(matches!(late, Err(Error::Cancelled)));
    assert_eq!(team.status("late")?, TaskStatus::Cancelled);
    Ok(())
}

#[tokio::test]
async fn revocation_by_end_observer_prevents_even_host_review() -> Result<()> {
    let permit = Arc::new(AtomicBool::new(true));
    let revoked = permit.clone();
    let runtime = Runtime::new(Inspect::default()).observe(move |event| {
        if matches!(event.kind, EventKind::Ended(_)) {
            revoked.store(false, Ordering::Relaxed);
        }
    });
    let pool = registry(&runtime, permit)?;
    let team = manager(&pool, "acme")?.into_team(1, 1)?;
    let result = team
        .delegate("a", &worker(), "x", TTL, |_, _, _| panic!())
        .await;
    assert!(matches!(result, Err(Error::Denied)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn aborted_provider_keeps_its_reservation_and_prevents_double_spend() -> Result<()> {
    let model = Inspect::default();
    let budget = BudgetAccount::new(
        Scope::new("acme", "u", "s")?,
        ModelBudget {
            tokens: 7,
            cost_units: 26,
        },
    )?;
    let account = budget.clone();
    let runtime = Runtime::new(model.clone())
        .token_counter("default", 100, 8, |_| Ok(3))?
        .model_meter(
            "default",
            TokenRates {
                input: 2,
                output: 5,
            },
            move |_| Some(account.clone()),
        )?;
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(2, 1)?;
    assert!(matches!(
        team.delegate("a", &worker(), "wait", TTL, allow).await,
        Err(Error::Timeout)
    ));
    assert!(matches!(
        team.delegate("b", &worker(), "x", TTL, allow).await,
        Err(Error::BudgetExceeded)
    ));
    assert_eq!(
        budget.remaining()?,
        ModelBudget {
            tokens: 0,
            cost_units: 0
        }
    );
    assert_eq!(model.0.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test]
async fn bounds_checked_before_admission() -> Result<()> {
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    for (total, active) in [(0, 0), (1, 0), (2, 3), (4097, 1)] {
        assert!(matches!(
            manager(&pool, "acme")?.into_team(total, active),
            Err(Error::InvalidInput)
        ));
    }
    let team = manager(&pool, "acme")?.into_team(1, 1)?;
    for (id, ttl) in [
        ("", TTL),
        ("bad id", TTL),
        ("a", Duration::ZERO),
        ("a", Duration::MAX),
    ] {
        assert!(matches!(
            team.delegate(id, &worker(), "x", ttl, allow).await,
            Err(Error::InvalidInput)
        ));
    }
    team.delegate("a", &worker(), "x", TTL, allow).await?;
    Ok(())
}
#[tokio::test]
async fn simultaneous_threads_share_a_single_claim_even_after_settlement() -> Result<()> {
    let model = Inspect::default();
    let runtime = Runtime::new(model.clone());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(4, 2)?;
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let issue = || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            barrier.wait();
            rt.block_on(team.delegate("same", &worker(), "x", TTL, allow))
        };
        let a = scope.spawn(issue);
        let b = scope.spawn(issue);
        let outcomes = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|r| matches!(r, Err(Error::Conflict)))
                .count(),
            1
        );
    });
    assert_eq!(model.0.load(Ordering::Relaxed), 1);
    assert_eq!(team.remaining_steps(), 4);
    Ok(())
}

#[tokio::test]
async fn expired_during_synchronous_review_cannot_be_delivered() -> Result<()> {
    let runtime = Runtime::new(Inspect::default());
    let pool = registry(&runtime, Arc::new(AtomicBool::new(true)))?;
    let team = manager(&pool, "acme")?.into_team(1, 1)?;
    let ttl = Duration::from_millis(50);
    let late = team
        .delegate("late", &worker(), "x", ttl, |_, _, _| {
            std::thread::sleep(ttl);
            true
        })
        .await;
    assert!(matches!(late, Err(Error::Timeout)));
    assert_eq!(team.status("late")?, TaskStatus::TimedOut);
    Ok(())
}
