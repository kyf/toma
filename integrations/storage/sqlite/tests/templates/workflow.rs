use super::*;
use toma::{
    WorkflowInput::{Fixed, Previous},
    WorkflowStep::{Branch, Model, Tool},
};

fn check(input: WorkflowInput) -> WorkflowStep {
    Tool {
        name: "check".into(),
        input,
    }
}

fn plan(fallback: &str) -> Result<Workflow> {
    Workflow::new(vec![
        Model,
        check(Previous),
        Branch {
            field: "urgent".into(),
            if_true: vec![check(Fixed(json!("escalate")))],
            if_false: vec![check(Fixed(json!(fallback)))],
        },
    ])
}

fn definition() -> Result<Agent> {
    Agent::builder("support").tool("check").max_steps(4).build()
}
fn bound(fallback: &str) -> Result<AgentTemplate> {
    template(definition()?)
        .with_workflow(plan(fallback)?)?
        .allow_child("audit", "v1")
}

#[toma::tool(name = "check", description = "Decide which queue to use")]
async fn check_queue(_scope: &Scope, input: String) -> Result<serde_json::Value> {
    match input.as_str() {
        "urgent" => Ok(json!({"urgent":true})),
        "routine" => Ok(json!({"urgent":false})),
        "escalate" | "standard" => Ok(json!({"queue":input})),
        _ => Err(Error::InvalidInput),
    }
}

async fn contract_for_plans(db: &dyn TemplateStore) -> Result<()> {
    let first = bound("standard")?;
    first.pin(db).await?;
    let original = db.load_template(&id()).await?.unwrap();
    bound("standard")?.pin(db).await?;
    assert_eq!(bound("changed")?.pin(db).await, Err(Error::Conflict));
    assert_eq!(template(definition()?).pin(db).await, Err(Error::Conflict));
    assert!(matches!(
        AgentTemplate::restore(
            db,
            &id(),
            |_, _| panic!("workflow is not ToolLoop"),
            |_, _| true
        )
        .await,
        Err(Error::Denied)
    ));
    for other in [
        plan("changed")?,
        Workflow::new(vec![Model])?,
        Workflow::new(vec![check(Previous), Model])?,
    ] {
        assert!(matches!(
            AgentTemplate::restore_workflow(
                db,
                &id(),
                other,
                |_, _| panic!("changed plan"),
                |_, _| true
            )
            .await,
            Err(Error::Denied)
        ));
    }
    let wrong = TemplateId::new("support", "v2")?;
    assert!(matches!(
        AgentTemplate::restore_workflow(db, &wrong, plan("standard")?, |_, _| true, |_, _| true)
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        AgentTemplate::restore_workflow(db, &id(), plan("standard")?, |_, _| false, |_, _| true)
            .await,
        Err(Error::Denied)
    ));
    let expected = definition()?;
    let child = TemplateId::new("audit", "v1")?;
    let t = AgentTemplate::restore_workflow(
        db,
        &id(),
        plan("standard")?,
        |d, c| d == expected.definition() && c == [child],
        |_, _| false,
    )
    .await?;
    t.pin(db).await?;
    assert!(db.load_template(&id()).await?.unwrap() == original);
    let rt = Runtime::new(Echo);
    assert!(matches!(
        pool(&rt).register(t)?.spawn(scope(), "support", "v1"),
        Err(Error::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn full_plan_and_inactive_arms_are_immutable_in_both_stores() -> Result<()> {
    contract_for_plans(&MemoryStore::default()).await?;
    let dir = tempdir().unwrap();
    contract_for_plans(&SqliteStore::open(dir.path().join("plans.db")).await?).await
}

#[tokio::test]
async fn a_tool_loop_cannot_be_restored_as_a_workflow() -> Result<()> {
    let db = MemoryStore::default();
    template(definition()?).pin(&db).await?;
    assert!(matches!(
        AgentTemplate::restore_workflow(
            &db,
            &id(),
            plan("standard")?,
            |_, _| panic!("wrong kind"),
            |_, _| true
        )
        .await,
        Err(Error::Denied)
    ));
    assert_eq!(bound("standard")?.pin(&db).await, Err(Error::Conflict));
    Ok(())
}

#[test]
fn rejects_custom_strategies_and_write_only_tools_even_on_unselected_arms() -> Result<()> {
    let custom = Agent::builder("support").strategy(ToolLoop).build()?;
    assert!(matches!(
        template(custom).with_workflow(Workflow::new(vec![Model])?),
        Err(Error::Config(_))
    ));
    let already_bound = bound("standard")?;
    assert!(matches!(
        already_bound.with_workflow(plan("changed")?),
        Err(Error::Config(_))
    ));
    let agent = Agent::builder("support")
        .tool("check")
        .write_tool("submit")
        .build()?;
    let plan = Workflow::new(vec![
        check(Previous),
        Branch {
            field: "urgent".into(),
            if_true: vec![Model],
            if_false: vec![Tool {
                name: "submit".into(),
                input: Previous,
            }],
        },
    ])?;
    assert!(matches!(
        template(agent).with_workflow(plan),
        Err(Error::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn queued_event_after_restart_uses_the_bound_plan_and_new_authority() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("restart.db");
    let key = InstanceKey::new(scope(), "wf-1")?;
    let revision = {
        let store = SqliteStore::open(&path).await?;
        let template = bound("standard")?;
        template.pin(&store).await?;
        let rt = Runtime::new(Echo).tool(check_queue())?;
        let pool = pool(&rt).register(template)?;
        let state = pool.create_sleeping(&store, &key, "support", "v1").await?;
        pool.enqueue_event(&store, &key, state.revision(), "ticket", "urgent")
            .await?
            .revision()
    };
    let store = SqliteStore::open(&path).await?;
    let flag = Arc::new(AtomicBool::new(false));
    let live = flag.clone();
    let expected = definition()?;
    let edge = TemplateId::new("audit", "v1")?;
    let rebound = AgentTemplate::restore_workflow(
        &store,
        &id(),
        plan("standard")?,
        |d, c| d == expected.definition() && c == [edge],
        move |who, p| live.load(Ordering::SeqCst) && who == &scope() && p.is_none(),
    )
    .await?;
    let rt = Runtime::new(Echo).tool(check_queue())?;
    let pool = pool(&rt).register(rebound)?;
    let token = Cancellation::default();
    assert!(matches!(
        pool.deliver_event(&store, &key, revision, "ticket", &token)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(
        store.load_instance(&key).await?.unwrap().revision(),
        revision
    );
    flag.store(true, Ordering::SeqCst);
    let first = pool
        .deliver_event(&store, &key, revision, "ticket", &token)
        .await?;
    assert_eq!(first.report.output, Ok(json!({"queue":"escalate"})));
    assert_eq!(first.state.remaining(), 8);
    let second = pool
        .wake(&store, &key, first.state.revision(), "routine", &token)
        .await?;
    assert_eq!(second.report.output, Ok(json!({"queue":"standard"})));
    assert_eq!(second.state.remaining(), 4);
    Ok(())
}

#[tokio::test]
async fn workflow_never_claims_a_tool_loop_checkpoint() -> Result<()> {
    let db = MemoryStore::default();
    let t = bound("standard")?;
    t.pin(&db).await?;
    let rt = Runtime::new(Echo);
    let pool = pool(&rt).register(t)?;
    let key = RunKey::new(scope(), "root", "task", "run")?;
    assert!(matches!(
        pool.create_loop(&db, &key, &id(), "ticket", &Cancellation::default())
            .await,
        Err(Error::Config(_))
    ));
    assert!(db.load_loop(&key).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn corrupted_workflow_and_oversized_constants_fail_before_authorization() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("damaged.db");
    let store = SqliteStore::open(&path).await?;
    assert_eq!(
        bound(&"x".repeat(storage::MAX_CHECKPOINT_BYTES))?
            .pin(&store)
            .await,
        Err(Error::InvalidInput)
    );
    assert!(store.load_template(&id()).await?.is_none());
    bound("standard")?.pin(&store).await?;
    let bytes = store.load_template(&id()).await?.unwrap();
    let original = std::str::from_utf8(bytes.bytes()).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    for changed in [
        original.replace("standard", "other"),
        original.replace(r#""format":2"#, r#""format":1"#),
        original.replace(r#""urgent""#, r#""other""#),
        original.replace(r#""Model""#, r#""Unknown""#),
    ] {
        assert_ne!(original, changed);
        conn.execute(
            "UPDATE toma_templates_v1 SET manifest=?1",
            [changed.as_bytes()],
        )
        .unwrap();
        assert!(
            AgentTemplate::restore_workflow(
                &store,
                &id(),
                plan("standard")?,
                |_, _| panic!("changed record reached acceptance"),
                |_, _| true
            )
            .await
            .is_err()
        );
    }
    Ok(())
}
