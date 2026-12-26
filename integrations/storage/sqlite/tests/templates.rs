use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::tempdir;
use toma::*;
use toma_mock::Echo;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn id() -> TemplateId {
    TemplateId::new("support", "v1").unwrap()
}

fn scope() -> Scope {
    Scope::new("demo", "staff", "desk").unwrap()
}

fn pool(rt: &Runtime) -> InstancePool<'_> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_depth: 2,
            max_pairs: 3,
            tree_steps: 12,
            lifetime: Duration::from_secs(120),
        },
    )
    .unwrap()
}

fn simple(name: &str) -> Agent {
    Agent::builder(name).build().unwrap()
}
fn template(agent: Agent) -> AgentTemplate {
    AgentTemplate::new(agent, "v1", |_, _| true).unwrap()
}

fn configured() -> Result<Agent> {
    Agent::builder("support")
        .model("local")
        .instructions("classify")
        .tool("search")
        .isolated_tool("compute")
        .write_tool("record")
        .skill("help")
        .output("category")
        .max_steps(9)
        .timeout_ms(4000)
        .max_context_bytes(8192)
        .token_budget(500, 32)
        .run_budget(800, 3200)
        .build()
}

async fn contract(a: &dyn TemplateStore, b: &dyn TemplateStore) -> Result<()> {
    let first = template(configured()?)
        .allow_child("review", "b")?
        .allow_child("collect", "a")?;
    assert!(a.load_template(&id()).await?.is_none());
    first.pin(a).await?;
    let saved = a.load_template(&id()).await?.unwrap();
    let text = r#"
[agent]
name = "support"
model = "local"
instructions = "classify"
tools = ["search"]
isolated_tools = ["compute"]
write_tools = ["record"]
skills = ["help"]
output = "category"
max_steps = 9
timeout_ms = 4000
max_context_bytes = 8192
[agent.token_budget]
window = 500
reserve_output = 32
[agent.run_budget]
tokens = 800
cost_units = 3200
"#;
    let same = AgentTemplate::new(Agent::from_toml(text)?, "v1", |_, _| false)?
        .allow_child("collect", "a")?
        .allow_child("review", "b")?;
    same.pin(b).await?;
    let less = template(configured()?).allow_child("collect", "a")?;
    assert_eq!(less.pin(b).await, Err(Error::Conflict));
    for modified in [
        text.replace("classify", "other"),
        text.replace("compute", "other"),
        text.replace("3200", "3201"),
        text.replace("max_steps = 9", "max_steps = 8"),
    ] {
        let changed = template(Agent::from_toml(&modified)?)
            .allow_child("collect", "a")?
            .allow_child("review", "b")?;
        assert_eq!(changed.pin(b).await, Err(Error::Conflict));
    }
    assert!(b.load_template(&id()).await?.unwrap() == saved);
    let expected = configured()?;
    let children = [
        TemplateId::new("collect", "a")?,
        TemplateId::new("review", "b")?,
    ];
    let restored = AgentTemplate::restore(
        b,
        &id(),
        |d, c| d == expected.definition() && c == children,
        |_, _| false,
    )
    .await?;
    restored.pin(a).await?;
    assert!(matches!(
        AgentTemplate::restore(a, &id(), |_, _| false, |_, _| true).await,
        Err(Error::Denied)
    ));
    let other = TemplateId::new("support", "v2")?;
    assert!(matches!(
        AgentTemplate::restore(a, &other, |_, _| true, |_, _| true).await,
        Err(Error::Denied)
    ));
    AgentTemplate::new(simple("support"), "v2", |_, _| true)?
        .pin(a)
        .await?;
    assert!(b.load_template(&other).await?.is_some());
    assert!(b.load_template(&id()).await?.unwrap() == saved);
    Ok(())
}

#[tokio::test]
async fn sdk_and_toml_pin_the_same_bytes_and_updates_require_a_new_version() -> Result<()> {
    let memory = MemoryStore::default();
    contract(&memory, &memory.clone()).await?;
    let dir = tempdir().unwrap();
    let path = dir.path().join("templates.db");
    contract(
        &SqliteStore::open(&path).await?,
        &SqliteStore::open(&path).await?,
    )
    .await
}

#[tokio::test]
async fn competing_connections_cannot_replace_the_winning_definition() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("templates.db");
    let left = SqliteStore::open(&path).await?;
    let right = SqliteStore::open(&path).await?;
    let a = template(simple("support"));
    let b = template(configured()?);
    let (x, y) = tokio::join!(a.pin(&left), b.pin(&right));
    let expected = match (x, y) {
        (Ok(()), Err(Error::Conflict)) => simple("support"),
        (Err(Error::Conflict), Ok(())) => configured()?,
        _ => panic!("expected one winner"),
    };
    drop((left, right));
    let fresh = SqliteStore::open(&path).await?;
    AgentTemplate::restore(
        &fresh,
        &id(),
        |d, c| d == expected.definition() && c.is_empty(),
        |_, _| true,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn restart_rebinds_live_authority_before_claiming_a_queued_event() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("queue.db");
    let key = InstanceKey::new(scope(), "case")?;
    let queued = {
        let store = SqliteStore::open(&path).await?;
        let rt = Runtime::new(Echo);
        let root = template(simple("support"));
        root.pin(&store).await?;
        let pool = pool(&rt).register(root)?;
        let s = pool.create_sleeping(&store, &key, "support", "v1").await?;
        pool.enqueue_event(&store, &key, s.revision(), "event-1", "ticket")
            .await?
            .revision()
    };
    let db = SqliteStore::open(&path).await?;
    let live = Arc::new(AtomicBool::new(false));
    let allowed = live.clone();
    let expected = simple("support");
    let restored = AgentTemplate::restore(
        &db,
        &id(),
        |d, c| d == expected.definition() && c.is_empty(),
        move |who, parent| allowed.load(Ordering::SeqCst) && who == &scope() && parent.is_none(),
    )
    .await?;
    let rt = Runtime::new(Echo);
    let pool = pool(&rt).register(restored)?;
    let token = Cancellation::default();
    assert!(matches!(
        pool.deliver_event(&db, &key, queued, "event-1", &token)
            .await,
        Err(Error::Denied)
    ));
    let s = db.load_instance(&key).await?.unwrap();
    assert_eq!(s.phase(), InstancePhase::Queued);
    assert_eq!(s.revision(), queued);
    live.store(true, Ordering::SeqCst);
    let wake = pool
        .deliver_event(&db, &key, queued, "event-1", &token)
        .await?;
    assert_eq!(wake.report.output, Ok(json!("ticket")));
    live.store(false, Ordering::SeqCst);
    assert!(matches!(
        pool.wake(&db, &key, wake.state.revision(), "again", &token)
            .await,
        Err(Error::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn restored_edges_still_require_a_live_child_and_its_own_authorization() -> Result<()> {
    let store = MemoryStore::default();
    template(simple("support"))
        .allow_child("worker", "v1")?
        .pin(&store)
        .await?;
    template(simple("worker")).pin(&store).await?;
    let child_id = TemplateId::new("worker", "v1")?;
    let root = AgentTemplate::restore(
        &store,
        &id(),
        |d, c| d == simple("support").definition() && c == std::slice::from_ref(&child_id),
        |_, p| p.is_none(),
    )
    .await?;
    let rt = Runtime::new(Echo);
    let first = pool(&rt).register(root)?;
    {
        let parent = first.spawn(scope(), "support", "v1")?;
        assert!(matches!(parent.child("worker", "v1"), Err(Error::Denied)));
    }
    let child = AgentTemplate::restore(
        &store,
        &child_id,
        |d, c| d == simple("worker").definition() && c.is_empty(),
        |who, p| who == &scope() && p == Some(&id()),
    )
    .await?;
    let pool = first.register(child)?;
    assert!(matches!(
        pool.spawn(scope(), "worker", "v1"),
        Err(Error::Denied)
    ));
    let parent = pool.spawn(scope(), "support", "v1")?;
    assert_eq!(
        parent.child("worker", "v1")?.run_once("ok").await.output,
        Ok(json!("ok"))
    );
    assert!(matches!(parent.child("worker", "v2"), Err(Error::Denied)));
    Ok(())
}

#[tokio::test]
async fn aliases_do_not_restore_implementations_or_authorize_custom_code() -> Result<()> {
    let store = MemoryStore::default();
    let custom = template(Agent::builder("support").strategy(ToolLoop).build()?);
    assert!(matches!(custom.pin(&store).await, Err(Error::Config(_))));
    assert!(store.load_template(&id()).await?.is_none());
    let request = Agent::builder("support").tool("private").build()?;
    template(request).pin(&store).await?;
    let expected = Agent::builder("support").tool("private").build()?;
    let t = AgentTemplate::restore(
        &store,
        &id(),
        |d, c| d == expected.definition() && c.is_empty(),
        |_, _| true,
    )
    .await?;
    let rt = Runtime::new(Echo);
    let pool = pool(&rt).register(t)?;
    assert_eq!(
        pool.spawn(scope(), "support", "v1")?
            .run_once("x")
            .await
            .output,
        Err(Error::Unknown("private".into()))
    );
    Ok(())
}

#[tokio::test]
async fn malformed_oversize_and_cross_key_records_fail_before_host_acceptance() -> Result<()> {
    let db = MemoryStore::default();
    let big = template(
        Agent::builder("support")
            .instructions("x".repeat(storage::MAX_CHECKPOINT_BYTES))
            .build()?,
    );
    assert_eq!(big.pin(&db).await, Err(Error::InvalidInput));
    assert!(db.load_template(&id()).await?.is_none());
    let bad = TemplateId {
        name: "\n".into(),
        version: "v1".into(),
    };
    assert!(db.load_template(&bad).await.is_err());
    assert!(TemplateId::new("x", "").is_err());

    let dir = tempdir().unwrap();
    let path = dir.path().join("bad.db");
    let store = SqliteStore::open(&path).await?;
    let t = template(simple("support"));
    t.pin(&store).await?;
    let conn = rusqlite::Connection::open(&path).unwrap();
    let bytes = store.load_template(&id()).await?.unwrap();
    let original = std::str::from_utf8(bytes.bytes()).unwrap();
    let child = r#"{"name":"a","version":"v1"}"#;
    for record in [
        original.replace(r#""format":1"#, r#""format":2"#),
        original.replace(r#""version":"v1""#, r#""version":"v2""#),
        original.replace(r#""max_steps":20"#, r#""max_steps":0"#),
        original.replace(r#""max_steps":20,"#, ""),
        original.replace(r#""children":[]"#, r#""unknown":true"#),
        original.replace(
            r#""children":[]"#,
            &format!(r#""children":[{child},{child}]"#),
        ),
        original.replace(
            r#""children":[]"#,
            r#""children":[{"name":"support","version":"v2"}]"#,
        ),
        original.replace(
            r#""children":[]"#,
            r#""children":[{"name":"worker","version":""}]"#,
        ),
    ] {
        assert_ne!(record, original);
        conn.execute(
            "UPDATE toma_templates_v1 SET manifest=?1",
            [record.as_bytes()],
        )
        .unwrap();
        assert!(matches!(
            AgentTemplate::restore(
                &store,
                &id(),
                |_, _| panic!("invalid manifest reached authorizer"),
                |_, _| true
            )
            .await,
            Err(Error::Storage)
        ));
        assert_eq!(t.pin(&store).await, Err(Error::Conflict));
    }
    conn.execute(
        "UPDATE toma_templates_v1 SET manifest=zeroblob(?1)",
        [storage::MAX_CHECKPOINT_BYTES as i64 + 1],
    )
    .unwrap();
    assert!(matches!(
        store.load_template(&id()).await,
        Err(Error::Storage)
    ));
    assert_eq!(t.pin(&store).await, Err(Error::Storage));
    Ok(())
}

#[tokio::test]
async fn well_formed_records_still_require_current_host_approval_of_all_fields_and_edges()
-> Result<()> {
    let expected = simple("support");
    for changed in [
        template(
            Agent::builder("support")
                .instructions("different")
                .build()?,
        ),
        template(Agent::builder("support").tool("extra").build()?),
        template(simple("support")).allow_child("worker", "v1")?,
    ] {
        let store = MemoryStore::default();
        changed.pin(&store).await?;
        let outcome = AgentTemplate::restore(
            &store,
            &id(),
            |d, c| d == expected.definition() && c.is_empty(),
            |_, _| panic!("a rejected template may not authorize instances"),
        )
        .await;
        assert!(matches!(outcome, Err(Error::Denied)));
    }
    Ok(())
}

#[path = "templates/workflow.rs"]
mod workflow;
