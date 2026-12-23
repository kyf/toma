use serde_json::json;
use toma::{Agent, Error, Reply, Runtime, Sandbox, Scope, ToolCall};
use toma_mock::Scripted;
use toma_wasmtime::WasmTool;

fn call() -> ToolCall {
    ToolCall {
        id: "1".into(),
        name: "double".into(),
        arguments: json!({"value":21}),
    }
}

#[tokio::test]
async fn isolated_tool_in_runtime() {
    let wasm=br#"(module (func (export "run") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))"#;
    let tool = WasmTool::new("double", wasm, 500, 65536).unwrap();
    assert_eq!(tool.execute(call()).await, Ok(json!(42)));
    let rt = Runtime::new(Scripted(vec![Reply::Call(call()), Reply::Final(json!(42))]))
        .sandbox(tool)
        .unwrap();
    let agent = Agent::builder("math")
        .isolated_tool("double")
        .build()
        .unwrap();
    let scope = Scope::new("tenant", "user", "session").unwrap();
    let report = rt.run(&agent, &scope, "double").await;
    assert_eq!(report.output, Ok(json!(42)));
    assert_eq!(report.steps, 4);
}

#[test]
fn rejects_imports() {
    let wasm = br#"(module (import "env" "read" (func)))"#;
    assert!(matches!(
        WasmTool::new("double", wasm, 500, 65536),
        Err(Error::Sandbox)
    ));
}

#[tokio::test]
async fn fuel_stops_loop() {
    let wasm =
        br#"(module (func (export "run") (param i32) (result i32) (loop br 0) i32.const 9))"#;
    let tool = WasmTool::new("double", wasm, 500, 65536).unwrap();
    assert_eq!(tool.execute(call()).await, Err(Error::Sandbox));
}

#[tokio::test]
async fn memory_limit_rejects_oversized_initial_memory() {
    let wasm = br#"(module (memory 2) (func (export "run") (param i32) (result i32) i32.const 1))"#;
    let tool = WasmTool::new("double", wasm, 500, 65536).unwrap();
    assert_eq!(tool.execute(call()).await, Err(Error::Sandbox));
}
