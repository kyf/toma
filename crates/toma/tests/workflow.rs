use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use toma::{
    WorkflowInput::*,
    WorkflowStep::{Branch, Model, Tool},
    *,
};
use toma_mock::{Echo, Scripted};

fn scope() -> Scope {
    Scope::new("demo", "desk", "case").unwrap()
}
fn tool(input: WorkflowInput) -> WorkflowStep {
    Tool {
        name: "check".into(),
        input,
    }
}
fn branch(if_true: Vec<WorkflowStep>, if_false: Vec<WorkflowStep>) -> WorkflowStep {
    Branch {
        field: "flag".into(),
        if_true,
        if_false,
    }
}
fn plan() -> Workflow {
    Workflow::new(vec![
        Model,
        branch(
            vec![tool(Fixed(json!("review")))],
            vec![tool(Fixed(json!("normal")))],
        ),
        tool(Previous),
    ])
    .unwrap()
}

#[derive(Default, Clone)]
struct Check(Arc<Mutex<Vec<String>>>);
#[async_trait]
impl toma::Tool for Check {
    type Input = String;
    type Output = String;
    fn name(&self) -> &str {
        "check"
    }
    fn description(&self) -> &str {
        "Record validation order"
    }
    async fn execute(&self, scope: &Scope, input: String) -> Result<String> {
        assert_eq!(scope.subject, "desk");
        self.0.lock().unwrap().push(input.clone());
        Ok(format!("{input}!"))
    }
}

struct Classifier;
#[async_trait]
impl ModelProvider for Classifier {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        assert!(req.tools.is_empty());
        let Some(Turn::User(input)) = req.history.last() else {
            return Err(Error::Protocol);
        };
        Ok(Reply::Final(
            json!({"flag":input=="urgent","complete":true,"next":"skip"}),
        ))
    }
}

#[tokio::test]
async fn branches_rejoin_and_cannot_skip_the_tail_in_a_later_exchange() {
    let check = Check::default();
    let runtime = Runtime::new(Classifier).tool(check.clone()).unwrap();
    let agent = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .build()
        .unwrap();
    let mut session = runtime.session(&agent, scope(), 2).unwrap();
    for (input, expected) in [("urgent", "review!!"), ("other", "normal!!")] {
        let report = session.send(input).await;
        assert_eq!(report.output, Ok(json!(expected)));
        assert_eq!(report.steps, 4);
    }
    assert_eq!(
        *check.0.lock().unwrap(),
        ["review", "review!", "normal", "normal!"]
    );
}

#[tokio::test]
async fn model_calls_and_invalid_branch_data_stop_before_any_handler() {
    let agent = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .build()
        .unwrap();
    for (reply, error) in [
        (
            Reply::Call(ToolCall {
                id: "wf-1".into(),
                name: "check".into(),
                arguments: json!("review"),
            }),
            Error::Protocol,
        ),
        (Reply::Final(json!({"flag":"false"})), Error::InvalidOutput),
        (Reply::Final(json!({})), Error::InvalidOutput),
    ] {
        let check = Check::default();
        let rt = Runtime::new(Scripted(vec![reply]))
            .tool(check.clone())
            .unwrap();
        assert_eq!(rt.run(&agent, &scope(), "urgent").await.output, Err(error));
        assert!(check.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn write_only_unlisted_and_isolation_mismatch_do_not_dispatch_native_tools() {
    let check = Check::default();
    let rt = Runtime::new(Echo).tool(check.clone()).unwrap();
    for builder in [
        Agent::builder("none"),
        Agent::builder("write").write_tool("check"),
        Agent::builder("isolated").isolated_tool("check"),
    ] {
        let a = builder
            .strategy(Workflow::new(vec![tool(Previous)]).unwrap())
            .build()
            .unwrap();
        assert_eq!(
            rt.run(&a, &scope(), "private").await.output,
            Err(Error::Denied)
        );
    }
    assert!(check.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn host_policy_blocks_mandatory_step_and_contract_can_reject_delivery() {
    let check = Check::default();
    let a = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .output("answer")
        .build()
        .unwrap();
    let rt = Runtime::new(Classifier)
        .tool(check.clone())
        .unwrap()
        .token_counter("default", 64, 4, |r| {
            assert!(matches!(r.history, [Turn::User(_)]));
            Ok(8)
        })
        .unwrap()
        .output::<String, _>("answer", |_, _| false)
        .unwrap()
        .policy(|_: &Scope, action: &Action| {
            !matches!(action, Action::CallTool(c) if c.arguments == "review!")
        });
    let mut session = rt.session(&a, scope(), 2).unwrap();
    assert_eq!(session.send("urgent").await.output, Err(Error::Denied));
    assert_eq!(*check.0.lock().unwrap(), ["review"]);
    assert_eq!(
        session.send("other").await.output,
        Err(Error::InvalidOutput)
    );
    assert_eq!(
        session.send("again").await.output,
        Err(Error::InvalidOutput)
    );
}

#[tokio::test]
async fn step_and_context_limits_do_not_turn_intermediate_values_into_answers() {
    let check = Check::default();
    let rt = Runtime::new(Classifier).tool(check.clone()).unwrap();
    let a = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .max_steps(2)
        .build()
        .unwrap();
    assert_eq!(
        rt.run(&a, &scope(), "urgent").await.output,
        Err(Error::StepLimit)
    );
    let b = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .max_context_bytes(1)
        .build()
        .unwrap();
    assert_eq!(
        rt.run(&b, &scope(), "urgent").await.output,
        Err(Error::ContextLimit)
    );
    assert_eq!(*check.0.lock().unwrap(), ["review"]);
}

#[tokio::test]
async fn model_sees_correlated_tool_result_and_no_tool_declarations() {
    let check = Check::default();
    let rt = Runtime::new(Echo)
        .tool(check.clone())
        .unwrap()
        .token_counter("default", 64, 4, |r| {
            assert!(r.tools.is_empty());
            assert!(matches!(r.history, [
                Turn::User(_), Turn::Assistant(Reply::Call(c)), Turn::ToolResult{call_id,output}
            ] if c.id==*call_id && output=="ticket!"));
            Ok(21)
        })
        .unwrap();
    let flow = Workflow::new(vec![tool(Previous), Model, tool(Previous)]).unwrap();
    let a = Agent::builder("desk")
        .tool("check")
        .strategy(flow)
        .max_context_bytes(1024)
        .build()
        .unwrap();
    let id = scope();
    let (a1, a2) = tokio::join!(rt.run(&a, &id, "ticket"), rt.run(&a, &id, "ticket"));
    for r in [a1, a2] {
        assert_eq!(r.output, Ok(json!("ticket!!")));
        assert!(
            r.events
                .iter()
                .any(|event| matches!(event.kind, EventKind::TokensEstimated { input: 21, .. }))
        );
    }
    assert_eq!(check.0.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn streaming_intermediate_text_is_withheld_even_when_a_later_tool_fails() {
    let check = Check::default();
    let rt = Runtime::new(Echo).tool(check.clone()).unwrap();
    let a = Agent::builder("desk")
        .tool("check")
        .strategy(Workflow::new(vec![Model, tool(Fixed(Value::Null))]).unwrap())
        .build()
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let report = rt
        .run_stream(&a, &scope(), "secret", &Cancellation::default(), tx)
        .await;
    assert_eq!(report.output, Err(Error::InvalidInput));
    let preview = rx.recv().await.unwrap();
    assert_eq!(preview.bytes, 6);
    assert!(preview.text.is_none());
    assert!(check.0.lock().unwrap().is_empty());
}

#[test]
fn rejects_mismatched_arguments_correlation_incomplete_and_extra_turns() {
    let flow = Workflow::new(vec![tool(Previous)]).unwrap();
    let mut history = vec![Turn::User("x".into())];
    let Action::CallTool(call) = flow.decide(&history).unwrap() else {
        panic!()
    };
    history.push(Turn::Assistant(Reply::Call(call.clone())));
    assert_eq!(flow.decide(&history), Err(Error::Protocol));
    history.push(Turn::ToolResult {
        call_id: "other".into(),
        output: json!(7),
    });
    assert_eq!(flow.decide(&history), Err(Error::Protocol));
    history[2] = Turn::ToolResult {
        call_id: call.id.clone(),
        output: json!(7),
    };
    assert_eq!(flow.decide(&history), Ok(Action::Complete(json!(7))));
    history.push(Turn::Assistant(Reply::Final(json!("skip"))));
    assert_eq!(flow.decide(&history), Err(Error::Protocol));
    history.pop();
    history[1] = Turn::Assistant(Reply::Call(ToolCall {
        arguments: json!("changed"),
        ..call
    }));
    assert_eq!(flow.decide(&history), Err(Error::Protocol));
}

#[test]
fn validates_all_paths_and_bounds_even_unselected_arms() {
    for invalid in [
        vec![],
        vec![branch(vec![Model], vec![Model])],
        vec![tool(Previous), branch(vec![Model], vec![])],
        vec![
            tool(Previous),
            branch(vec![tool(Previous)], vec![Model]),
            Model,
        ],
        vec![
            tool(Previous),
            branch(
                vec![Model],
                vec![Tool {
                    name: " ".into(),
                    input: Previous,
                }],
            ),
        ],
        (0..129).map(|_| tool(Previous)).collect(),
    ] {
        assert!(matches!(Workflow::new(invalid), Err(Error::Config(_))));
    }
    assert!(Workflow::new(vec![tool(Previous), branch(vec![Model], vec![Model])]).is_ok());
    let nested = (0..9).fold(tool(Previous), |node, _| {
        branch(vec![node], vec![tool(Previous)])
    });
    assert!(Workflow::new(vec![tool(Previous), nested]).is_err());
}

#[tokio::test]
async fn revocation_after_tool_start_is_rechecked_before_dispatch() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let check = Check::default();
    let permit = Arc::new(AtomicBool::new(true));
    let revoke = permit.clone();
    let rt = Runtime::new(Classifier)
        .tool(check.clone())
        .unwrap()
        .policy(move |_: &Scope, _: &Action| permit.load(Ordering::SeqCst))
        .observe(move |event| {
            if matches!(event.kind, EventKind::ToolStarted { .. }) {
                revoke.store(false, Ordering::SeqCst);
            }
        });
    let agent = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .build()
        .unwrap();
    let result = rt.run(&agent, &scope(), "urgent").await;
    assert_eq!(result.steps, 2);
    assert_eq!(result.output, Err(Error::Denied));
    assert!(check.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pinning_a_workflow_cannot_silently_restore_it_as_tool_loop() {
    use toma_storage_memory::MemoryStore;

    let agent = Agent::builder("desk")
        .tool("check")
        .strategy(plan())
        .build()
        .unwrap();
    let template = AgentTemplate::new(agent, "v1", |_, _| true).unwrap();
    let store = MemoryStore::default();
    assert!(matches!(template.pin(&store).await, Err(Error::Config(_))));
}

#[test]
fn delivery_approval_must_follow_a_value_and_end_the_outer_sequence() {
    use WorkflowStep::Approval;
    for steps in [
        vec![Approval],
        vec![Approval, Model],
        vec![Model, Approval, Approval],
        vec![Model, Approval, tool(Previous)],
        vec![
            Model,
            branch(vec![tool(Previous), Approval], vec![tool(Previous)]),
        ],
    ] {
        assert!(matches!(Workflow::new(steps), Err(Error::Config(_))));
    }
    let mut too_many = (0..128).map(|_| tool(Previous)).collect::<Vec<_>>();
    too_many.push(Approval);
    assert!(matches!(Workflow::new(too_many), Err(Error::Config(_))));
    assert!(
        Workflow::new(vec![Model, Approval])
            .unwrap()
            .requires_output_approval()
    );
}

#[tokio::test]
async fn a_gated_workflow_cannot_run_unguarded_even_in_a_session() -> Result<()> {
    let check = Check::default();
    let rt = Runtime::new(Echo).tool(check.clone())?;
    let agent = Agent::builder("desk")
        .tool("check")
        .strategy(Workflow::new(vec![tool(Previous), WorkflowStep::Approval])?)
        .build()?;
    let report = rt.run(&agent, &scope(), "secret").await;
    assert_eq!(report.output, Err(Error::Denied));
    assert_eq!(report.steps, 0);
    let mut session = rt.session(&agent, scope(), 1)?;
    assert_eq!(session.send("secret").await.output, Err(Error::Denied));
    assert!(check.0.lock().unwrap().is_empty());
    Ok(())
}
