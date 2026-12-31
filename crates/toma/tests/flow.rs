//! Assert the host logger sees distinct step numbers without touching audit events.
use serde_json::{Value, json};
use std::sync::Mutex;
use toma::*;
use toma_mock::Scripted;

struct Capture(Mutex<Vec<String>>);
static LOG: Capture = Capture(Mutex::new(Vec::new()));
impl log::Log for Capture {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        m.target().starts_with("toma::")
    }
    fn log(&self, r: &log::Record<'_>) {
        if self.enabled(r.metadata()) {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", r.target(), r.args()));
        }
    }
    fn flush(&self) {}
}
fn take() -> Vec<String> {
    std::mem::take(&mut *LOG.0.lock().unwrap())
}

struct Lookup;
#[async_trait]
impl DynTool for Lookup {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: "lookup".into(),
            description: "private-definition".into(),
            input_schema: json!({"type":"object"}),
        })
    }
    async fn call(&self, _: &Scope, args: Value) -> Result<Value> {
        assert_eq!(args["api_key"], "private-credential");
        if args["index"] == 0 {
            tokio::task::yield_now().await;
        } else if args["fail"] == true {
            return Err(Error::Unknown("private-message".into()));
        }
        Ok(json!({"found":args["index"]}))
    }
}

struct Batch(bool);
#[async_trait]
impl ModelProvider for Batch {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Err(Error::Protocol)
    }
    async fn generate_in(
        &self,
        req: ModelRequest<'_>,
        _: &mut ModelState,
    ) -> Result<ModelTurn<Reply>> {
        if req.history.len() > 1 {
            return Ok(ModelTurn::Single(Reply::Final(json!("ok"))));
        }
        Ok(ModelTurn::Batch(
            (0..2)
                .map(|index| ToolCall {
                    id: format!("private-id-{index}"),
                    name: "lookup".into(),
                    arguments: json!({"index":index,"api_key":"private-credential","fail":self.0}),
                })
                .collect(),
        ))
    }
}

#[tokio::test]
async fn flow_distinguishes_steps_failure_and_rejected_plans() -> Result<()> {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let scope = Scope::new("private-tenant", "private-user", "private-session")?;
    let agent = Agent::builder("demo").tool("lookup").build()?;
    for fail in [false, true] {
        let rt = Runtime::new(Batch(fail))
            .tool(Lookup)?
            .parallel_reads(2, ["lookup"])?;
        let report = rt.run(&agent, &scope, "question").await;
        let lines = take();
        assert!(lines.iter().all(|line| !line.contains("private")));
        let events = lines.join("\n");
        assert!(events.contains("reason=independent_reads"));
        for step in [2, 3] {
            assert!(events.contains(&format!(
                "step={step} event=tool_started tool=lookup route=parallel_read"
            )));
            assert!(events.contains(&format!("step={step} event=tool_call")));
        }
        if fail {
            assert!(report.output.is_err());
            assert!(events.contains("step=3 event=tool_failed tool=lookup code=unknown"));
            assert!(events.contains("step=2 event=tool_interrupted"));
            assert!(events.contains("event=group_aborted"));
            assert!(!events.contains("event=tool_result"));
        } else {
            assert_eq!(report.output?, "ok");
            let results: Vec<_> = lines
                .iter()
                .filter(|s| s.contains("event=tool_result"))
                .collect();
            assert_eq!(results.len(), 2);
            assert!(results[0].contains("step=2") && results[0].contains("\"found\":0"));
            assert!(results[1].contains("step=3") && results[1].contains("\"found\":1"));
            assert!(events.contains("event=group_joined"));
        }
    }

    let args = json!({"plan":[{"step":"one","status":"in_progress"},{"step":"two","status":"in_progress"}]});
    let runtime = Runtime::new(Scripted(vec![Reply::Call(ToolCall {
        id: "private-plan-id".into(),
        name: "progress".into(),
        arguments: args,
    })]))
    .plan_updates("progress", |_, _, _| panic!("rejected plan reached sink"))?;
    let agent = Agent::builder("demo").tool("progress").build()?;
    assert_eq!(
        runtime.run(&agent, &scope, "question").await.output,
        Err(Error::InvalidInput)
    );
    let events = take().join("\n");
    assert!(events.contains("event=plan_rejected reason=multiple_active_steps"));
    assert!(!events.contains("event=plan_published"));

    let rt = Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "private-id".into(),
            name: "skill_search".into(),
            arguments: json!({"query":"*"}),
        }),
        Reply::Final(json!("done")),
    ]))
    .skill(Skill::parse(
        "---\nname: allowed\ndescription: visible\n---\nOK",
    )?)?
    .skill(Skill::parse(
        "---\nname: private-skill\ndescription: hidden\n---\nNo",
    )?)?
    .skill_access(|_, name| name == "allowed")?;
    let a = Agent::builder("demo")
        .available_skill("allowed")
        .available_skill("private-skill")
        .build()?;
    assert_eq!(rt.run(&a, &scope, "question").await.output?, "done");
    let events = take().join("\n");
    assert!(events.contains("event=skill_rank rank=1 score=0 skill=allowed"));
    assert!(!events.contains("private"));
    Ok(())
}
