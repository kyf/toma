use serde_json::{Value, json};
use toma::{
    Agent, Error, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, Tool, ToolCall, Turn,
    async_trait,
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Query {
    customer_id: u64,
}

struct Customer;
#[async_trait]
impl Tool for Customer {
    type Input = Query;
    type Output = Value;
    fn name(&self) -> &str {
        "customer"
    }
    fn description(&self) -> &str {
        "Query an accessible demo customer"
    }
    async fn execute(&self, scope: &Scope, query: Query) -> Result<Value> {
        if query.customer_id != 7 || scope.subject != "sales-1" || scope.tenant != "demo" {
            return Err(Error::Denied);
        }
        Ok(json!({"customer_id":7,"days_inactive":16}))
    }
}

// A deterministic model for this fixture. The final output uses the actual tool result.
struct Demo;
#[async_trait]
impl ModelProvider for Demo {
    fn capabilities(&self) -> toma::ModelCapabilities {
        toma::ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        match req.history.last() {
            Some(Turn::User(_)) => Ok(Reply::Call(ToolCall {
                id: "c1".into(),
                name: "customer".into(),
                arguments: json!({"customer_id":7}),
            })),
            Some(Turn::ToolResult { output, .. }) => Ok(Reply::Final(output.clone())),
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let agent = Agent::builder("sales")
        .tool("customer")
        .max_steps(4)
        .build()?;
    let runtime = Runtime::new(Demo).tool(Customer)?;
    let scope = Scope::new("demo", "sales-1", "session-1")?;
    let report = runtime.run(&agent, &scope, "Query customer 7").await;
    println!("{} steps, {}", report.steps, report.output?);
    Ok(())
}
