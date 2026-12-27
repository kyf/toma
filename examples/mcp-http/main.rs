use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use toma::{Agent, DynTool, Error, Result, Runtime, Scope};
use toma_mcp::{HttpEndpoint, Server};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let reader = Scope::new("demo", "reader", "desk")?;
    let guest = Scope::new("guest", "reader", "desk")?;
    let permitted = reader.clone();
    let catalog = Server::new(move |who, alias| *who == permitted && alias == "query").export(
        "query",
        "Read the ticket number",
        Runtime::new(Echo),
        Agent::builder("lookup").build()?,
    )?;

    // Only local test credentials. Production hosts resolve identities privately.
    let active = Arc::new(AtomicBool::new(true));
    let live = active.clone();
    let operator = reader.clone();
    let api = Arc::new(HttpEndpoint::new(
        "desk.invalid",
        Arc::new(catalog),
        2,
        Duration::from_secs(3),
        move |token| match token {
            "local-reader" if live.load(Ordering::SeqCst) => Some(operator.clone()),
            "local-guest" => Some(guest.clone()),
            _ => None,
        },
    )?);

    let client = api.client("desk", "local-reader")?;
    let tools = client.discover().await?;
    let tool = tools.first().ok_or(Error::Protocol)?;
    assert_eq!(tool.spec()?.name, "desk__query");
    let args = json!({"input":"ticket-7"});
    let response = tool.call(&reader, args.clone()).await?;
    let output = response["structuredContent"]["output"]
        .as_str()
        .ok_or(Error::Protocol)?;
    let hidden = api.client("desk", "local-guest")?.discover().await?.len();
    active.store(false, Ordering::SeqCst);
    let revoked = tool.call(&reader, args).await == Err(Error::Protocol);
    println!(
        "mcp-http visible={} output={output} guest={hidden} revoked={revoked}",
        tools.len()
    );
    Ok(())
}
