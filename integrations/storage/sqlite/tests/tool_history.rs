use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;
use toma::*;
use toma_storage_sqlite::SqliteStore;

#[derive(Default, Clone)]
struct Lookup(Arc<AtomicUsize>);
#[async_trait]
impl DynTool for Lookup {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: "lookup".into(),
            description: "lookup".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    async fn call(&self, _: &Scope, _: Value) -> Result<Value> {
        self.0.fetch_add(1, SeqCst);
        Ok(json!({"record":"private-data"}))
    }
}
#[async_trait]
impl ModelProvider for Lookup {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        match r.history.last() {
            Some(Turn::User(s)) if s=="first" => Ok(Reply::Call(ToolCall{id:"call-1".into(),name:"lookup".into(),arguments:json!({})})),
            Some(Turn::ToolResult{..}) => Ok(Reply::Final("done".into())),
            _ => Ok(Reply::Final(r.history.iter().any(|t|matches!(t,Turn::ToolResult{output,..} if output["record"]=="private-data")).into()))
        }
    }
}
fn pool(rt: &Runtime, store_tools: bool) -> Result<InstancePool<'_>> {
    let pool = InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 2,
            tree_steps: 20,
            lifetime: Duration::from_secs(60),
        },
    )?
    .register(AgentTemplate::new(
        Agent::builder("desk").tool("lookup").build()?,
        "v1",
        |scope, parent| scope.tenant == "org" && parent.is_none(),
    )?)?;
    if store_tools {
        pool.persist_tool_history()
    } else {
        Ok(pool)
    }
}

#[tokio::test]
async fn restart_rechecks_grants_without_reexecuting_the_tool() -> Result<()> {
    for (persist, allow) in [(false, true), (true, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("history.db");
        let lookup = Lookup::default();
        let grant = Arc::new(AtomicBool::new(true));
        let check = grant.clone();
        let rt = Runtime::new(lookup.clone())
            .tool(lookup.clone())?
            .tool_replay(2, move |_, _| check.load(SeqCst))?;
        let key = InstanceKey::new(Scope::new("org", "subject", "chat")?, "desk")?;
        let cancel = Cancellation::default();
        {
            let store = SqliteStore::open(&path).await?;
            let pool = pool(&rt, persist)?;
            pool.create_sleeping(&store, &key, "desk", "v1").await?;
            let first = pool.wake(&store, &key, 1, "first", &cancel).await?;
            assert_eq!(first.report.output?, "done");
            assert_eq!(
                first.state.tool_steps(0).unwrap().len(),
                if persist { 2 } else { 0 }
            );
            assert!(!format!("{:?}", first.state).contains("private-data"));
            let bytes = first.state.encode()?;
            let mut encoded: Value = serde_json::from_slice(&bytes).unwrap();
            if persist {
                encoded["tool_history"][0][1]["ToolResult"]["call_id"] = "wrong".into();
                assert_eq!(
                    InstanceState::decode(&key, &serde_json::to_vec(&encoded).unwrap()),
                    Err(Error::Storage)
                );
            } else {
                assert!(encoded.get("tool_history").is_none());
            }
        }
        grant.store(allow, SeqCst);
        let store = SqliteStore::open(&path).await?;
        let pool = pool(&rt, persist)?;
        let second = pool.wake(&store, &key, 3, "next", &cancel).await?;
        assert_eq!(second.report.output?, persist && allow);
        let third = pool.wake(&store, &key, 5, "last", &cancel).await?;
        third.report.output?;
        assert!(
            !String::from_utf8(third.state.encode()?)
                .unwrap()
                .contains("private-data")
        );
        assert_eq!(lookup.0.load(SeqCst), 1);
    }
    Ok(())
}

#[tokio::test]
async fn mixed_exchanges_stay_aligned_when_the_oldest_question_is_evicted() -> Result<()> {
    let temp = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(temp.path().join("mixed.db")).await?;
    let lookup = Lookup::default();
    let rt = Runtime::new(lookup.clone())
        .tool(lookup.clone())?
        .tool_replay(2, |_, call| call.name == "lookup")?;
    let pool = pool(&rt, true)?;
    let key = InstanceKey::new(Scope::new("org", "subject", "mixed")?, "desk")?;
    let cancel = Cancellation::default();
    pool.create_sleeping(&store, &key, "desk", "v1").await?;
    assert_eq!(
        pool.wake(&store, &key, 1, "plain", &cancel)
            .await?
            .report
            .output?,
        false
    );
    let with_tool = pool.wake(&store, &key, 3, "first", &cancel).await?;
    assert_eq!(with_tool.report.output?, "done");
    assert!(with_tool.state.tool_steps(0).unwrap().is_empty());
    assert_eq!(with_tool.state.tool_steps(1).unwrap().len(), 2);
    let shifted = pool.wake(&store, &key, 5, "next", &cancel).await?;
    assert_eq!(shifted.report.output?, true);
    assert_eq!(shifted.state.history()[0].user, "first");
    assert_eq!(shifted.state.tool_steps(0), with_tool.state.tool_steps(1));
    assert!(shifted.state.tool_steps(1).unwrap().is_empty());
    let evicted = pool.wake(&store, &key, 7, "last", &cancel).await?;
    assert_eq!(evicted.report.output?, true);
    let json: Value = serde_json::from_slice(&evicted.state.encode()?).unwrap();
    assert!(json.get("tool_history").is_none());
    assert_eq!(
        pool.wake(&store, &key, 9, "after", &cancel)
            .await?
            .report
            .output?,
        false
    );
    assert_eq!(lookup.0.load(SeqCst), 1);
    Ok(())
}
