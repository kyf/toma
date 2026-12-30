//! Offline sales example. The fixture simulates only the model and its usage.
use serde_json::{Value, json};
use toma::{
    Agent, Error, ModelCapabilities, ModelProfile, ModelProvider, ModelRequest, ModelState,
    ModelTurn, Reply, Result, Runtime, Scope, TokenUsage, ToolCall, Turn, async_trait,
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Order {
    id: u64,
}

fn authorize(scope: &Scope, order: &Order) -> Result<()> {
    if scope.tenant != "demo" || scope.subject != "sales" || order.id != 7 {
        return Err(Error::Denied);
    }
    Ok(())
}

#[toma::tool(description = "Read order payment status")]
async fn payment(scope: &Scope, order: Order) -> Result<Value> {
    authorize(scope, &order)?;
    tokio::task::yield_now().await;
    Ok(json!("paid"))
}

#[toma::tool(description = "Read order shipment status")]
async fn shipping(scope: &Scope, order: Order) -> Result<Value> {
    authorize(scope, &order)?;
    Ok(json!("shipped"))
}

struct Fixture;

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        name: name.into(),
        arguments,
    }
}

#[async_trait]
impl ModelProvider for Fixture {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Err(Error::UnsupportedModel)
    }

    async fn generate_in(
        &self,
        req: ModelRequest<'_>,
        state: &mut ModelState,
    ) -> Result<ModelTurn<Reply>> {
        let names: Vec<_> = req.tools.iter().map(|s| s.name.as_str()).collect();
        let turn = match req.history {
            [Turn::User(_)] if names == ["find"] => {
                ModelTurn::Single(Reply::Call(call("find", json!({"query":"order"}))))
            }
            [.., Turn::ToolResult { call_id, .. }]
                if call_id == "call_find" && names == ["find", "payment", "shipping"] =>
            {
                ModelTurn::Batch(vec![
                    call("payment", json!({"id":7})),
                    call("shipping", json!({"id":7})),
                ])
            }
            [
                ..,
                Turn::ToolResult {
                    call_id: a,
                    output: paid,
                },
                Turn::Assistant(_),
                Turn::ToolResult {
                    call_id: b,
                    output: sent,
                },
            ] if a == "call_payment" && b == "call_shipping" => {
                ModelTurn::Single(Reply::Final(json!({"payment":paid,"shipping":sent})))
            }
            _ => return Err(Error::Protocol),
        };
        state.report_usage(TokenUsage {
            input: 40,
            output: 10,
            cached_input: Some(5),
            reasoning_output: None,
        })?;
        Ok(turn)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let rt = Runtime::new(Fixture)
        .model_profile("default", ModelProfile::text_only().with_tools(2)?)?
        .tool(payment())?
        .tool(shipping())?
        .tool_search("find", 2)?
        .parallel_reads(2, ["payment", "shipping"])?;
    let agent = Agent::builder("orders")
        .tool("find")
        .tool("payment")
        .tool("shipping")
        .max_steps(7)
        .build()?;
    let scope = Scope::new("demo", "sales", "case")?;
    let report = rt.run(&agent, &scope, "Check order 7").await;
    let total = report.token_usage()?.ok_or(Error::Protocol)?.total()?;
    let output = report.output?;
    if output != json!({"payment":"paid","shipping":"shipped"}) {
        return Err(Error::InvalidOutput);
    }
    println!(
        "order=7 paid=true shipped=true steps={} fixture_tokens={total}",
        report.steps
    );
    Ok(())
}
