use serde_json::json;
use std::sync::Arc;
use toma::{Action, Agent, Error, Reply, Result, Runtime, Scope, Strategy, ToolCall, Turn};
use toma_mcp::Server;
use toma_mock::{Echo, Scripted};

struct Ping;
impl Strategy for Ping {
    fn decide(&self, h: &[Turn]) -> Result<Action> {
        match h.last() {
            Some(Turn::User(_)) => Ok(Action::CallTool(ToolCall {
                id: "p".into(),
                name: "local__ping".into(),
                arguments: json!({"input":"ping"}),
            })),
            Some(Turn::ToolResult { output, .. }) => {
                Ok(Action::Complete(output["content"][0]["text"].clone()))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let scope = Scope::new("demo", "user", "s")?;
    let expected = scope.clone();
    let server = Arc::new(
        Server::new(move |who, name| who == &expected && name == "ping").export(
            "ping",
            "Reply to a ping",
            Runtime::new(Scripted(vec![Reply::Final(json!("pong"))])),
            Agent::builder("responder").build()?,
        )?,
    );
    let client = server.client("local", scope.clone())?;
    let tool = client.discover().await?.pop().ok_or(Error::Protocol)?;
    let agent = Agent::builder("ping")
        .tool("local__ping")
        .strategy(Ping)
        .build()?;
    let report = Runtime::new(Echo)
        .tool(tool)?
        .run(&agent, &scope, "ping")
        .await;
    println!("{}", report.output?);
    Ok(())
}
