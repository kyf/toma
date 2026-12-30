//! Check live tool bindings before a durable plan is saved or a step claimed.
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::*;
use toma_mock::Scripted;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn key(subject: &str) -> RunKey {
    RunKey::new(
        Scope::new("tenant", subject, "desk").unwrap(),
        "agent",
        "task",
        "attempt",
    )
    .unwrap()
}

fn id() -> TemplateId {
    TemplateId::new("support", "v1").unwrap()
}

#[derive(Clone, Default)]
struct Lookup {
    revoked: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl DynTool for Lookup {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: "lookup".into(),
            description: "Reader only".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    fn check_binding(&self, scope: &Scope) -> Result<()> {
        if scope.subject != "reader" || self.revoked.load(SeqCst) {
            return Err(Error::Denied);
        }
        Ok(())
    }
    async fn call(&self, scope: &Scope, _: Value) -> Result<Value> {
        self.check_binding(scope)?;
        self.calls.fetch_add(1, SeqCst);
        Ok(json!("result"))
    }
}

fn runtime(tool: &Lookup) -> Result<Runtime> {
    Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "q".into(),
            name: "lookup".into(),
            arguments: json!({}),
        }),
        Reply::Final(json!("answer")),
    ]))
    .tool(tool.clone())
}

async fn pool<'r>(
    rt: &'r Runtime,
    store: &dyn TemplateStore,
    workflow: bool,
) -> Result<InstancePool<'r>> {
    let agent = Agent::builder("support")
        .tool("lookup")
        .max_steps(6)
        .build()?;
    let mut template = AgentTemplate::new(agent, "v1", |_, parent| parent.is_none())?;
    if workflow {
        template = template.with_workflow(Workflow::new(vec![
            WorkflowStep::Model,
            WorkflowStep::Tool {
                name: "lookup".into(),
                input: WorkflowInput::Fixed(json!({})),
            },
        ])?)?;
    }
    template.pin(store).await?;
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_pairs: 2,
            max_depth: 0,
            tree_steps: 6,
            lifetime: Duration::from_secs(60),
        },
    )?
    .register(template)
}

#[tokio::test]
async fn wrong_scope_never_persists_the_cached_definition() -> Result<()> {
    let rt = runtime(&Lookup::default())?;
    let guest = key("guest");
    let cancel = Cancellation::default();
    let db = MemoryStore::default();
    let p = pool(&rt, &db, false).await?;
    assert_eq!(
        p.create_loop(&db, &guest, &id(), "x", &cancel).await,
        Err(Error::Denied)
    );
    assert!(db.load_loop(&guest).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn workflow_checks_even_hidden_definitions_before_saving_the_plan() -> Result<()> {
    let rt = Runtime::new(toma_mock::Echo).tool(Lookup::default())?;
    let guest = key("guest");
    let cancel = Cancellation::default();
    let db = MemoryStore::default();
    let p = pool(&rt, &db, true).await?;
    assert_eq!(
        p.create_workflow(&db, &guest, &id(), "x", &cancel).await,
        Err(Error::Denied)
    );
    assert!(db.load_workflow(&guest).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn denied_model_and_tool_claims_preserve_the_exact_ready_checkpoint() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("binding.db");
    let mut db = SqliteStore::open(&path).await?;
    let key = key("reader");
    let cancel = Cancellation::default();
    let tool = Lookup::default();
    let rt = runtime(&tool)?;
    let p = pool(&rt, &db, false).await?;
    let mut rev = p.create_loop(&db, &key, &id(), "x", &cancel).await?;
    for calls in [0, 0, 1] {
        let before = db.load_loop(&key).await?.unwrap();
        tool.revoked.store(true, SeqCst);
        assert_eq!(
            p.advance_loop(&db, &key, rev, &cancel).await.err(),
            Some(Error::Denied)
        );
        drop(db);
        db = SqliteStore::open(&path).await?;
        assert!(db.load_loop(&key).await?.unwrap() == before);
        assert_eq!(tool.calls.load(SeqCst), calls);
        tool.revoked.store(false, SeqCst);
        rev = p.advance_loop(&db, &key, rev, &cancel).await?.revision;
    }
    // Completion and later delivery neither offer nor invoke the tool.
    tool.revoked.store(true, SeqCst);
    let completed = p.advance_loop(&db, &key, rev, &cancel).await?;
    assert_eq!(completed.output, Some(json!("answer")));
    assert_eq!(
        p.read_loop_output(&db, &key, completed.revision, &cancel)
            .await?,
        json!("answer")
    );
    assert_eq!(tool.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn workflow_only_claims_the_current_action_and_retries_from_the_same_revision() -> Result<()>
{
    let dir = tempdir().unwrap();
    let path = dir.path().join("binding.db");
    let db = SqliteStore::open(&path).await?;
    let key = key("reader");
    let cancel = Cancellation::default();
    let tool = Lookup::default();
    let rt = Runtime::new(toma_mock::Echo).tool(tool.clone())?;
    let p = pool(&rt, &db, true).await?;
    let rev = p.create_workflow(&db, &key, &id(), "x", &cancel).await?;
    tool.revoked.store(true, SeqCst);
    let step = p.advance_workflow(&db, &key, rev, &cancel).await?;
    let before = db.load_workflow(&key).await?.unwrap();
    assert_eq!(
        p.advance_workflow(&db, &key, step.revision, &cancel)
            .await
            .err(),
        Some(Error::Denied)
    );
    drop(db);
    let db = SqliteStore::open(&path).await?;
    assert!(db.load_workflow(&key).await?.unwrap() == before);
    assert_eq!(tool.calls.load(SeqCst), 0);
    tool.revoked.store(false, SeqCst);
    let step = p
        .advance_workflow(&db, &key, step.revision, &cancel)
        .await?;
    tool.revoked.store(true, SeqCst);
    let done = p
        .advance_workflow(&db, &key, step.revision, &cancel)
        .await?;
    assert_eq!(
        p.read_workflow_output(&db, &key, done.revision, &cancel)
            .await?,
        json!("result")
    );
    assert_eq!(tool.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn revocation_after_claim_still_leaves_an_ambiguous_action() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("binding.db");
    let db = SqliteStore::open(&path).await?;
    let key = key("reader");
    let cancel = Cancellation::default();
    let tool = Lookup::default();
    let revoked = tool.revoked.clone();
    let rt = runtime(&tool)?.observe(move |e| {
        if e.kind == EventKind::Started {
            revoked.store(true, SeqCst);
        }
    });
    let p = pool(&rt, &db, false).await?;
    let rev = p.create_loop(&db, &key, &id(), "x", &cancel).await?;
    assert_eq!(
        p.advance_loop(&db, &key, rev, &cancel).await.err(),
        Some(Error::Denied)
    );
    drop(db);
    let db = SqliteStore::open(&path).await?;
    let saved = db.load_loop(&key).await?.unwrap();
    assert_eq!(saved.phase(), LoopPhase::InFlight);
    tool.revoked.store(false, SeqCst);
    assert_eq!(
        p.advance_loop(&db, &key, saved.revision(), &cancel)
            .await
            .err(),
        Some(Error::InvalidTransition)
    );
    assert_eq!(tool.calls.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn policy_callback_cannot_invalidate_the_offer_between_check_and_claim() -> Result<()> {
    let db = MemoryStore::default();
    let key = key("reader");
    let cancel = Cancellation::default();
    let tool = Lookup::default();
    let revoked = tool.revoked.clone();
    let rt = runtime(&tool)?.policy(move |_: &Scope, action: &Action| {
        if matches!(action, Action::CallModel) {
            revoked.store(true, SeqCst);
        }
        true
    });
    let p = pool(&rt, &db, false).await?;
    let rev = p.create_loop(&db, &key, &id(), "x", &cancel).await?;
    let before = db.load_loop(&key).await?.unwrap();
    assert_eq!(
        p.advance_loop(&db, &key, rev, &cancel).await.err(),
        Some(Error::Denied)
    );
    assert!(tool.revoked.load(SeqCst));
    assert!(db.load_loop(&key).await?.unwrap() == before);
    Ok(())
}

#[tokio::test]
async fn sleeping_loop_preserves_the_event_and_step_allowance_until_rebound() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("event.db");
    let db = SqliteStore::open(&path).await?;
    let key = InstanceKey::new(key("reader").scope().clone(), "support")?;
    let cancel = Cancellation::default();
    let old = Lookup::default();
    let rt = runtime(&old)?;
    let p = pool(&rt, &db, false).await?;
    let initial = p.create_sleeping(&db, &key, "support", "v1").await?;
    old.revoked.store(true, SeqCst);
    assert_eq!(
        p.wake(&db, &key, initial.revision(), "x", &cancel)
            .await
            .err(),
        Some(Error::Denied)
    );
    assert_eq!(db.load_instance(&key).await?.unwrap(), initial);
    let queued = p
        .enqueue_event(&db, &key, initial.revision(), "event-1", "x")
        .await?;
    assert_eq!(
        p.deliver_event(&db, &key, queued.revision(), "event-1", &cancel)
            .await
            .err(),
        Some(Error::Denied)
    );
    drop(db);
    let db = SqliteStore::open(&path).await?;
    assert_eq!(db.load_instance(&key).await?.unwrap(), queued);
    assert_eq!(old.calls.load(SeqCst), 0);

    let fresh = Lookup::default();
    let rt = runtime(&fresh)?;
    let rebound = pool(&rt, &db, false).await?;
    let delivered = rebound
        .deliver_event(&db, &key, queued.revision(), "event-1", &cancel)
        .await?;
    assert_eq!(delivered.report.output?, json!("answer"));
    assert_eq!(
        delivered.state.delivery_status("event-1"),
        Some(DeliveryStatus::Completed)
    );
    assert_eq!(fresh.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn unsupported_interactive_bindings_are_rejected_before_creating_a_checkpoint() -> Result<()>
{
    let subject = key("reader");
    let cancel = Cancellation::default();
    for rt in [
        Runtime::new(Scripted(vec![])).tool_search("lookup", 1)?,
        Runtime::new(Scripted(vec![])).plan_updates("lookup", |_, _, _| Ok(()))?,
        runtime(&Lookup::default())?.tool_text_limit("lookup", 100)?,
        runtime(&Lookup::default())?.model_profile("default", ModelProfile::text_only())?,
    ] {
        let db = MemoryStore::default();
        let p = pool(&rt, &db, false).await?;
        assert_eq!(
            p.create_loop(&db, &subject, &id(), "x", &cancel).await,
            Err(Error::UnsupportedModel)
        );
        assert!(db.load_loop(&subject).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn skill_checkpoints_preserve_static_instructions_and_refuse_transient_state() -> Result<()> {
    for dynamic in [true, false] {
        let db = MemoryStore::default();
        let rt = Runtime::new(Scripted(vec![Reply::Final(json!("done"))])).skill(Skill::parse(
            "---\nname: help\ndescription: answer\n---\nreview carefully",
        )?)?;
        let builder = Agent::builder("support").max_steps(6);
        let a = if dynamic {
            builder.available_skill("help")
        } else {
            builder.skill("help")
        }
        .build()?;
        let template = AgentTemplate::new(a, "v1", |_, _| true)?;
        template.pin(&db).await?;
        let pool = InstancePool::new(
            &rt,
            InstanceLimits {
                max_live_per_tenant: 1,
                max_pairs: 1,
                max_depth: 0,
                tree_steps: 6,
                lifetime: Duration::from_secs(30),
            },
        )?
        .register(template)?;
        let k = key("viewer");
        let result = pool
            .create_loop(&db, &k, &id(), "ticket", &Cancellation::default())
            .await;
        if dynamic {
            assert_eq!(result, Err(Error::UnsupportedModel));
            assert!(db.load_loop(&k).await?.is_none());
        } else {
            result?;
            assert!(
                db.load_loop(&k)
                    .await?
                    .unwrap()
                    .plan()
                    .bindings
                    .contains("review carefully")
            );
        }
    }
    Ok(())
}
