//! Deterministic decisions, real confined file reads and Wasmtime computation.
use serde_json::{Value, json};
use toma::{
    Agent, Error, ModelCapabilities, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope,
    SkillCatalog, ToolCall, Turn, async_trait,
};
use toma_wasmtime::WasmTool;

struct CustomerService;

#[async_trait]
impl ModelProvider for CustomerService {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }

    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        let request = |id: &str, name: &str, arguments: Value| {
            assert!(req.tools.iter().any(|t| t.name == name));
            Ok(Reply::Call(ToolCall {
                id: id.into(),
                name: name.into(),
                arguments,
            }))
        };
        assert!(!req.instructions.contains("day seven"));
        assert!(!req.tools.iter().any(|t| t.name == "within_window"));
        match req.history.last() {
            Some(Turn::User(_)) => {
                assert_eq!(req.tools.len(), 1);
                assert!(!req.instructions.contains("[skill returns]"));
                request("find", "skill_search", json!({"query":"return"}))
            }
            Some(Turn::ToolResult { call_id, output }) if call_id == "find" => {
                assert_eq!(output["skills"][0]["name"], "returns");
                assert!(!req.instructions.contains("[skill returns]"));
                request("activate", "skill_activate", json!({"skill":"returns"}))
            }
            Some(Turn::ToolResult { call_id, .. }) if call_id == "activate" => {
                assert!(req.instructions.contains("[skill returns]"));
                request(
                    "policy",
                    "skill_read_resource",
                    json!({"skill":"returns","resource":"window"}),
                )
            }
            Some(Turn::ToolResult { call_id, output }) if call_id == "policy" => {
                assert!(output["text"].as_str().unwrap().contains("day seven"));
                request(
                    "compute",
                    "skill_run_script",
                    json!({"skill":"returns","script":"within_window","arguments":{"value":5}}),
                )
            }
            Some(Turn::ToolResult { call_id, output }) if call_id == "compute" => {
                Ok(Reply::Final(json!({"eligible":output==1})))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../examples/progressive-skills");
    let catalog = SkillCatalog::discover(root)?;
    let guest = catalog.script_bytes("returns", "scripts/within_window.wat")?;
    if guest != include_bytes!("returns/scripts/within_window.wat") {
        return Err(Error::Denied);
    }
    let isolated = WasmTool::new("within_window", &guest, 500, 65536)?;
    let runtime = Runtime::new(CustomerService)
        .skill_catalog(catalog)?
        .skill_access(|scope, _| scope.tenant == "demo")?
        .skill_resource("returns", "window", "references/window.md", |scope| {
            scope.subject == "support"
        })?
        .skill_script("returns", isolated, |scope, call| {
            scope.subject == "support" && call.arguments == json!({"value":5})
        })?;
    let agent = Agent::builder("helpdesk")
        .available_skill("returns")
        .skill_resource("window")
        .isolated_tool("within_window")
        .max_steps(10)
        .build()?;
    let report = runtime
        .run(
            &agent,
            &Scope::new("demo", "support", "sample")?,
            "Delivered 5 days ago. Am I eligible?",
        )
        .await;
    let result = report.output?;
    assert_eq!(result["eligible"], true);
    println!(
        "skill=returns eligible={} steps={}",
        result["eligible"], report.steps
    );
    Ok(())
}
