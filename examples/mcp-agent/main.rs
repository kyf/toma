use serde_json::{Value, json};
use toma::{Action, Agent, Error, Result, Runtime, Scope, Strategy, ToolCall, Turn, async_trait};
use toma_mcp::{Client, Transport};
use toma_mock::Echo;

struct LocalFixture;
#[async_trait]
impl Transport for LocalFixture {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let result = match request["method"].as_str() {
            Some("tools/list") => {
                json!({"resultType":"complete","tools":[{"name":"ping","inputSchema":{"type":"object"}}]})
            }
            Some("tools/call") if request["params"]["name"] == "ping" => {
                json!({"resultType":"complete","content":[{"type":"text","text":"pong"}]})
            }
            _ => return Err(Error::Protocol),
        };
        Ok(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
    }
}

struct Ping;
impl Strategy for Ping {
    fn decide(&self, h: &[Turn]) -> Result<Action> {
        match h.last() {
            Some(Turn::User(_)) => Ok(Action::CallTool(ToolCall {
                id: "p".into(),
                name: "local__ping".into(),
                arguments: json!({}),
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
    let client = Client::new("local", LocalFixture)?;
    let tool = client.discover().await?.pop().ok_or(Error::Protocol)?;
    let agent = Agent::builder("ping")
        .tool("local__ping")
        .strategy(Ping)
        .build()?;
    let scope = Scope::new("demo", "user", "s")?;
    let report = Runtime::new(Echo)
        .tool(tool)?
        .run(&agent, &scope, "ping")
        .await;
    println!("{}", report.output?);
    Ok(())
}
