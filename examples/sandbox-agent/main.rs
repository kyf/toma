use serde_json::json;
use toma::{Action, Agent, Error, Result, Runtime, Scope, Strategy, ToolCall, Turn};
use toma_mock::Echo;
use toma_wasmtime::WasmTool;

struct Double;
impl Strategy for Double {
    fn decide(&self, history: &[Turn]) -> Result<Action> {
        match history.last() {
            Some(Turn::User(n)) => Ok(Action::CallTool(ToolCall {
                id: "one".into(),
                name: "double".into(),
                arguments: json!({"value":n.parse::<i32>().map_err(|_|Error::InvalidInput)?}),
            })),
            Some(Turn::ToolResult { output, .. }) => Ok(Action::Complete(output.clone())),
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let wasm=br#"(module (func (export "run") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))"#;
    let tool = WasmTool::new("double", wasm, 500, 65536)?;
    let agent = Agent::builder("math")
        .isolated_tool("double")
        .strategy(Double)
        .build()?;
    let scope = Scope::new("demo", "user", "s")?;
    let report = Runtime::new(Echo)
        .sandbox(tool)?
        .run(&agent, &scope, "21")
        .await;
    println!("{}", report.output?);
    Ok(())
}
