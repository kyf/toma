//! A deterministic follow-up uses the original order count without another lookup.
use serde_json::{Value, json};
use toma::{
    Agent, Error, ModelCapabilities, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope,
    ToolCall, Turn, async_trait,
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Query {
    customer: u32,
}

#[toma::tool(description = "Read customer sales figures")]
async fn sales(scope: &Scope, query: Query) -> Result<Value> {
    if scope.tenant != "demo" || scope.subject != "manager" || query.customer != 7 {
        return Err(Error::Denied);
    }
    Ok(json!({"total":98000,"orders":32}))
}
struct Fixture;

#[async_trait]
impl ModelProvider for Fixture {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        match request.history {
            [Turn::User(_)] => Ok(Reply::Call(ToolCall {
                name: "sales".into(),
                id: "sales-7".into(),
                arguments: json!({"customer":7}),
            })),
            [.., Turn::ToolResult { output, .. }] => Ok(Reply::Final(output["total"].clone())),
            [_, _, Turn::ToolResult { output, .. }, _, Turn::User(_)] => {
                let total = output["total"].as_f64().ok_or(Error::Protocol)?;
                let count = output["orders"].as_f64().ok_or(Error::Protocol)?;
                Ok(Reply::Final(json!(total / count)))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let runtime = Runtime::new(Fixture)
        .tool(sales())?
        .tool_replay(1, |scope, call| {
            scope.tenant == "demo"
                && scope.subject == "manager"
                && call.name == "sales"
                && call.arguments["customer"] == 7
        })?;
    let agent = Agent::builder("sales").tool("sales").build()?;
    let mut session = runtime.session(&agent, Scope::new("demo", "manager", "case")?, 4)?;
    let total = session.send("客户 7 的总消费是多少？").await.output?;
    let average = session.send("上一份数据的平均每单金额呢？").await.output?;
    let lookups = session
        .exchanges()
        .flat_map(|e| e.steps)
        .filter(|t| matches!(t, Turn::ToolResult { .. }))
        .count();
    println!(
        "total={total} average={average} lookups={lookups} chat_messages={}",
        session.messages().count()
    );
    Ok(())
}
