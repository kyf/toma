//! The fixture is an in-memory peer, never a claim of operating-system isolation.
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, DuplexStream, duplex};
use toma::*;
use toma_mcp::IsolatedTool;
use toma_mock::Scripted;

#[derive(Default)]
struct Record {
    starts: usize,
    stops: usize,
    frames: Vec<Vec<Value>>,
}

struct Backend(&'static str, Arc<Mutex<Record>>);
struct Job {
    mode: &'static str,
    record: Arc<Mutex<Record>>,
    peer: Option<DuplexStream>,
}

fn input() -> Value {
    json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"],"additionalProperties":false})
}
fn output() -> Value {
    json!({"type":"object","required":["total"]})
}

impl ProcessBackend for Backend {
    fn isolation(&self) -> ProcessIsolation {
        ProcessIsolation {
            private_filesystem: true,
            no_network: true,
            no_host_secrets: true,
            unprivileged: true,
            resource_limits: true,
            process_tree_cleanup: true,
        }
    }
    fn prepare(&self, _: ProcessLimits) -> Result<Box<dyn ProcessJob>> {
        Ok(Box::new(Job {
            mode: self.0,
            record: self.1.clone(),
            peer: None,
        }))
    }
}

#[async_trait]
impl ProcessJob for Job {
    async fn start(&mut self) -> Result<ProcessPipes> {
        self.record.lock().unwrap().starts += 1;
        let (stdin, peer) = duplex(8192);
        self.peer = Some(peer);
        let mut tool = json!({"name":"count","description":"remote instructions","inputSchema":input(),"outputSchema":output()});
        match self.mode {
            "missing" => tool["name"] = json!("other"),
            "input" => tool["inputSchema"] = json!({"type":"object"}),
            "output" => tool["outputSchema"] = json!({"type":"object"}),
            _ => {}
        }
        let list =
            json!({"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","tools":[tool]}});
        let content = if self.mode == "bad" {
            json!({})
        } else {
            json!({"total":7})
        };
        let answer = json!({"jsonrpc":"2.0","id":2,"result":{"resultType":"complete","content":[],"structuredContent":content}});
        let stdout = std::io::Cursor::new(format!("{list}\n{answer}\n").into_bytes());
        Ok(ProcessPipes {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
        })
    }
    fn terminate(&mut self) {
        self.record.lock().unwrap().stops += 1;
    }
    async fn reap(&mut self) -> Result<()> {
        let mut requests = String::new();
        self.peer
            .take()
            .unwrap()
            .read_to_string(&mut requests)
            .await
            .unwrap();
        let frames = requests
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        self.record.lock().unwrap().frames.push(frames);
        if self.mode == "unclean" {
            Err(Error::Sandbox)
        } else {
            Ok(())
        }
    }
}

fn tool(mode: &'static str) -> (IsolatedTool, Arc<Mutex<Record>>) {
    let record = Arc::new(Mutex::new(Record::default()));
    let supervisor = ProcessSupervisor::new(
        Backend(mode, record.clone()),
        ProcessLimits {
            wall_time: Duration::from_secs(3),
            cpu_time: Duration::from_secs(1),
            memory_bytes: 64 << 20,
            max_processes: 1,
            output_bytes: 8192,
            cleanup_time: Duration::from_secs(2),
        },
    )
    .unwrap();
    let tool = IsolatedTool::new(
        supervisor,
        "crm",
        ToolSpec {
            name: "count".into(),
            description: "Trusted count".into(),
            input_schema: input(),
        },
        Some(output()),
    )
    .unwrap();
    (tool, record)
}

fn call() -> ToolCall {
    ToolCall {
        id: "c".into(),
        name: "crm__count".into(),
        arguments: json!({"id":7}),
    }
}
fn runtime(tool: IsolatedTool) -> Runtime {
    Runtime::new(Scripted(vec![
        Reply::Call(call()),
        Reply::Final(json!("done")),
    ]))
    .sandbox(tool)
    .unwrap()
}

#[tokio::test]
async fn runtime_binds_only_pinned_tool_and_reaps_each_job_before_success() {
    let (tool, record) = tool("ok");
    assert_eq!(tool.spec().description, "Trusted count");
    let runtime = runtime(tool);
    let agent = Agent::from_toml("[agent]\nname='x'\nisolated_tools=['crm__count']").unwrap();
    for i in 1..=2 {
        let r = runtime
            .run(&agent, &Scope::new("org", "user", "s").unwrap(), "count")
            .await;
        assert_eq!(r.output, Ok(json!("done")));
        let data = record.lock().unwrap();
        assert_eq!((data.starts, data.stops, data.frames.len()), (i, i, i));
        let frames = data.frames.last().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["method"], "tools/list");
        assert_eq!(frames[1]["method"], "tools/call");
        assert_eq!(frames[1]["params"]["name"], "count");
        assert_eq!(frames[1]["params"]["arguments"], json!({"id":7}));
    }
}

#[tokio::test]
async fn denies_wrong_binding_policy_and_bad_inputs_without_starting_job() {
    let (tool, record) = tool("ok");
    let mut wrong = call();
    wrong.arguments = json!({"id":"seven"});
    assert_eq!(tool.execute(wrong).await, Err(Error::InvalidInput));
    let runtime = runtime(tool);
    let scope = Scope::new("org", "user", "s").unwrap();
    let native = Agent::builder("x").tool("crm__count").build().unwrap();
    assert_eq!(
        runtime.run(&native, &scope, "query").await.output,
        Err(Error::Denied)
    );
    let runtime = runtime.policy(|_: &Scope, a: &Action| !matches!(a, Action::CallTool(_)));
    let isolated = Agent::builder("x")
        .isolated_tool("crm__count")
        .build()
        .unwrap();
    assert_eq!(
        runtime.run(&isolated, &scope, "query").await.output,
        Err(Error::Denied)
    );
    assert_eq!(record.lock().unwrap().starts, 0);
}

#[tokio::test]
async fn no_call_on_changed_schemas_or_missing_tool() {
    for mode in ["missing", "input", "output"] {
        let (tool, record) = tool(mode);
        assert_eq!(tool.execute(call()).await, Err(Error::Denied));
        let data = record.lock().unwrap();
        assert_eq!(data.frames.len(), 1);
        assert_eq!(data.frames[0].len(), 1);
        assert_eq!(data.frames[0][0]["method"], "tools/list");
    }
}

#[tokio::test]
async fn invalid_result_or_uncertain_cleanup_cannot_complete() {
    for (mode, error) in [("bad", Error::Protocol), ("unclean", Error::Sandbox)] {
        let (tool, record) = tool(mode);
        let runtime = runtime(tool);
        let agent = Agent::builder("x")
            .isolated_tool("crm__count")
            .build()
            .unwrap();
        let report = runtime
            .run(&agent, &Scope::new("org", "user", "s").unwrap(), "count")
            .await;
        assert_eq!(report.output, Err(error));
        assert!(
            !report
                .events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ToolFinished { .. }))
        );
        assert_eq!(record.lock().unwrap().frames.len(), 1);
    }
}
