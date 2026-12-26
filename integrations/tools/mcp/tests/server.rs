use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use toma::*;
use toma_mcp::{Server, VERSION};
use toma_mock::{Echo, Scripted};

fn actor() -> Scope {
    Scope::new("org", "operator", "desk").unwrap()
}
fn agent() -> Agent {
    Agent::builder("private-agent")
        .instructions("private-instructions")
        .build()
        .unwrap()
}
fn rpc(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":VERSION});
    json!({"jsonrpc":"2.0","id":19,"method":method,"params":params})
}
fn call(alias: &str) -> Value {
    rpc(
        "tools/call",
        json!({"name":alias,"arguments":{"input":"private-input"}}),
    )
}
fn service(runtime: Runtime) -> Result<Server> {
    Server::new(|s, name| s == &actor() && name == "query").export(
        "query",
        "Query a ticket",
        runtime,
        agent(),
    )
}

#[tokio::test]
async fn real_client_discovers_only_allowed_aliases_and_round_trips_a_structured_output()
-> Result<()> {
    let result = json!({"status":"ready","items":[1,2]});
    let server = Arc::new(
        service(Runtime::new(Scripted(vec![Reply::Final(result.clone())])))?.export(
            "hidden",
            "private-description",
            Runtime::new(Echo),
            agent(),
        )?,
    );
    let s = actor();
    let listed = server.handle(&s, rpc("tools/list", json!({}))).await?;
    assert_eq!(listed["id"], 19);
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 1);
    assert!(!listed.to_string().contains("private-"));
    let client = server.client("support", s.clone())?;
    let mut tools = client.discover().await?;
    assert_eq!(tools.len(), 1);
    let tool = tools.pop().unwrap();
    assert_eq!(tool.spec()?.name, "support__query");
    let output = tool.call(&s, json!({"input":"ticket"})).await?;
    assert_eq!(output["structuredContent"]["output"], result);
    assert_eq!(output["content"][0]["text"], result.to_string());
    assert!(!output.to_string().contains("private-"));
    assert_eq!(
        tool.call(&s, json!({"input":"t","scope":"org"})).await,
        Err(Error::InvalidInput)
    );
    for other in [
        Scope::new("other", "operator", "desk")?,
        Scope::new("org", "other", "desk")?,
        Scope::new("org", "operator", "other")?,
    ] {
        assert!(
            server
                .client("support", other.clone())?
                .discover()
                .await?
                .is_empty()
        );
        assert_eq!(
            tool.call(&other, json!({"input":"ticket"})).await,
            Err(Error::Denied)
        );
        let unknown = server.handle(&other, call("unknown")).await?;
        assert_eq!(server.handle(&other, call("query")).await?, unknown);
        assert_eq!(unknown["error"]["code"], -32602);
    }
    Ok(())
}

#[tokio::test]
async fn malformed_requests_or_spoofed_identity_never_dispatch() -> Result<()> {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let server = service(Runtime::new(Echo).observe(move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
    }))?;
    let valid = call("query");
    let mut wrong_version = valid.clone();
    wrong_version["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("wrong");
    let mut extra = valid.clone();
    extra["params"]["scope"] = json!(["org", "operator", "desk"]);
    let mut no_version = valid.clone();
    no_version["params"]
        .as_object_mut()
        .unwrap()
        .remove("_meta");
    for invalid in [
        wrong_version,
        extra,
        no_version,
        rpc("tools/list", json!({"cursor":"1"})),
    ] {
        let response = server.handle(&actor(), invalid).await?;
        assert_eq!(response["error"]["code"], -32602);
    }
    for bad in [
        json!(["private-input"]),
        json!({}),
        json!({"input":false}),
        json!({"input":" "}),
        json!({"input":"z".repeat(65537)}),
        json!({"input":"t","tenant":"org"}),
    ] {
        let mut req = valid.clone();
        req["params"]["arguments"] = bad;
        assert_eq!(server.handle(&actor(), req).await?["error"]["code"], -32602);
    }
    for malformed in [
        json!(["2.0", 19, "tools/call", valid["params"]]),
        json!({}),
        json!({"jsonrpc":"2.0","method":"tools/list","params":{}}),
        json!({"x":"x".repeat(1_048_576)}),
    ] {
        assert_eq!(
            server.handle(&actor(), malformed).await,
            Err(Error::Protocol)
        );
    }
    let mut invalid = actor();
    invalid.tenant.clear();
    assert_eq!(
        server.handle(&invalid, valid.clone()).await,
        Err(Error::Denied)
    );
    let foreign = Scope::new("other", "operator", "desk")?;
    let mut spoof = valid;
    spoof["params"]["_meta"]["scope"] = json!(["org", "operator", "desk"]);
    assert_eq!(
        server.handle(&foreign, spoof).await?["error"]["code"],
        -32602
    );
    assert_eq!(
        server
            .handle(&actor(), rpc("resources/list", json!({})))
            .await?["error"]["code"],
        -32601
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn discovery_is_not_a_grant_and_revocation_stops_later_steps() -> Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let gate = allowed.clone();
    let revoke = allowed.clone();
    let executions = Arc::new(AtomicUsize::new(0));
    let count = executions.clone();
    let runtime = Runtime::new(Echo).observe(move |event| {
        if matches!(event.kind, EventKind::ModelFinished) {
            count.fetch_add(1, Ordering::SeqCst);
            revoke.store(false, Ordering::SeqCst);
        }
    });
    let server = Arc::new(Server::new(move |_, _| gate.load(Ordering::SeqCst)).export(
        "lookup",
        "query",
        runtime,
        agent(),
    )?);
    let client = server.client("local", actor())?;
    let tool = client.discover().await?.pop().unwrap();
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        tool.call(&actor(), json!({"input":"private-input"})).await,
        Err(Error::Protocol)
    );
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    allowed.store(true, Ordering::SeqCst);
    let answer = server.handle(&actor(), call("lookup")).await?;
    assert_eq!(answer["result"]["isError"], true);
    assert!(!answer.to_string().contains("private-"));
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(client.discover().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn revocation_after_completion_blocks_delivery() -> Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let gate = allowed.clone();
    let rt = Runtime::new(Echo).observe(move |event| {
        if matches!(event.kind, EventKind::Ended(RunStatus::Completed)) {
            allowed.store(false, Ordering::SeqCst);
        }
    });
    let server = Server::new(move |_, _| gate.load(Ordering::SeqCst)).export(
        "query",
        "query",
        rt,
        agent(),
    )?;
    let response = server.handle(&actor(), call("query")).await?;
    assert_eq!(response["result"]["isError"], true);
    assert!(!response.to_string().contains("private-input"));
    Ok(())
}

#[tokio::test]
async fn runtime_policy_failure_step_limit_and_oversized_results_are_sanitized() -> Result<()> {
    for (rt, definition) in [
        (
            Runtime::new(Echo).policy(|_: &Scope, _: &Action| false),
            agent(),
        ),
        (
            Runtime::new(Echo),
            Agent::builder("private-agent").max_steps(1).build()?,
        ),
        (
            Runtime::new(Scripted(vec![Reply::Final(json!(
                "private-result".repeat(50_000)
            ))])),
            agent(),
        ),
        (
            Runtime::new(Echo),
            Agent::builder("private-agent")
                .model("private-missing")
                .build()?,
        ),
    ] {
        let server = Arc::new(Server::new(|_, _| true).export("query", "query", rt, definition)?);
        let answer = server.handle(&actor(), call("query")).await?;
        assert_eq!(answer["id"], 19);
        assert_eq!(answer["result"]["isError"], true);
        assert!(answer["result"].get("structuredContent").is_none());
        assert!(!answer.to_string().contains("private-"));
        let remote = server
            .client("test", actor())?
            .discover()
            .await?
            .pop()
            .unwrap();
        assert_eq!(
            remote
                .call(&actor(), json!({"input":"private-input"}))
                .await,
            Err(Error::Tool)
        );
    }
    Ok(())
}

#[test]
fn only_explicit_distinct_bounded_exports_are_accepted() -> Result<()> {
    assert!(matches!(
        service(Runtime::new(Echo))?.export("query", "duplicate", Runtime::new(Echo), agent()),
        Err(Error::Conflict)
    ));
    let write = Agent::builder("billing").write_tool("record").build()?;
    assert!(matches!(
        Server::new(|_, _| true).export("bill", "billing", Runtime::new(Echo), write),
        Err(Error::Denied)
    ));
    for (name, description) in [
        ("", "query"),
        ("invalid/name", "query"),
        ("query", "  "),
        ("query", "private\nnotes"),
    ] {
        assert!(matches!(
            Server::new(|_, _| true).export(name, description, Runtime::new(Echo), agent()),
            Err(Error::InvalidInput)
        ));
    }
    let mut full = Server::new(|_, _| true);
    for n in 0..64 {
        full = full.export(&format!("agent{n}"), "read", Runtime::new(Echo), agent())?;
    }
    assert!(matches!(
        full.export("last", "query", Runtime::new(Echo), agent()),
        Err(Error::Full)
    ));
    Ok(())
}
