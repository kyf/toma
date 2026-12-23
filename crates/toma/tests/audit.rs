use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use toma::*;
use toma_mock::{Echo, Scripted};

fn scope(tenant: &str) -> Scope {
    Scope::new(tenant, "private-user", "private-session").unwrap()
}
fn binding(tenant: u64) -> AuditContext {
    AuditContext::new(9, tenant, 23, 48, 52).unwrap()
}

struct Probe;
#[async_trait]
impl Sandbox for Probe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "private-tool".into(),
            description: "private-schema".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    async fn execute(&self, call: ToolCall) -> Result<serde_json::Value> {
        assert_eq!(call.arguments, json!({"value":"private-input"}));
        Ok(json!("private-result"))
    }
}

#[tokio::test]
async fn audit_is_a_text_free_projection_with_one_binding_per_run() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let out = events.clone();
    let binds = Arc::new(AtomicUsize::new(0));
    let count = binds.clone();
    let raw = Arc::new(AtomicUsize::new(0));
    let observed = raw.clone();
    let rt = Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "private-call".into(),
            name: "private-tool".into(),
            arguments: json!({"value":"private-input"}),
        }),
        Reply::Final(json!("private-final")),
    ]))
    .sandbox(Probe)
    .unwrap()
    .token_counter("default", 256, 32, |_| Ok(10))
    .unwrap()
    .observe(move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
    })
    .audit(
        move |scope, run_id| {
            assert_eq!(scope.tenant, "private-org");
            assert!(run_id > 0);
            count.fetch_add(1, Ordering::SeqCst);
            Some(binding(1))
        },
        move |record| out.lock().unwrap().push(record),
    );
    let agent = Agent::builder("private-agent")
        .isolated_tool("private-tool")
        .build()
        .unwrap();
    let report = rt
        .run(&agent, &scope("private-org"), "private-question")
        .await;
    assert_eq!(report.output, Ok(json!("private-final")));
    assert_eq!(binds.load(Ordering::SeqCst), 1);
    assert_eq!(raw.load(Ordering::SeqCst), report.events.len());
    let records = events.lock().unwrap();
    assert_eq!(records.len(), report.events.len());
    for (record, source) in records.iter().zip(&report.events) {
        assert_eq!(record.version, 1);
        assert_eq!(record.context, binding(1));
        assert_eq!(*record, binding(1).project(source));
        assert_eq!(
            (record.run_id, record.sequence, record.step),
            (report.id, source.sequence, source.step)
        );
    }
    assert!(records.iter().any(|r| r.kind == AuditKind::ToolStarted));
    assert!(records.iter().any(|r| r.kind == AuditKind::ToolFinished));
    assert!(records.iter().any(|r| matches!(
        r.kind,
        AuditKind::TokensEstimated {
            input: 10,
            reserve_output: 32,
            window: 256
        }
    )));
    let encoded = serde_json::to_value(&*records).unwrap();
    assert_eq!(
        encoded[0],
        json!({
            "version":1,"context":{"producer":9,"tenant":1,"subject":23,"root_task":48,"operation":52},
            "run_id":report.id,"step":0,"sequence":0,"kind":{"type":"started"}
        })
    );
    for text in [
        encoded.to_string(),
        format!("{records:?}"),
        format!("{report:?}"),
    ] {
        assert!(!text.contains("private-"));
    }
}

#[tokio::test]
async fn concurrent_runs_remain_separate_and_unknown_subject_is_denied_before_model() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let out = events.clone();
    let rt = Runtime::new(Echo).audit(
        |s, _| match s.tenant.as_str() {
            "left" => Some(binding(1)),
            "right" => Some(binding(2)),
            _ => None,
        },
        move |r| out.lock().unwrap().push(r),
    );
    let a = Agent::builder("assistant").build().unwrap();
    let (left, right) = (scope("left"), scope("right"));
    let (x, y) = tokio::join!(
        rt.run(&a, &left, "private-one"),
        rt.run(&a, &right, "private-two")
    );
    let denied = rt.run(&a, &scope("third"), "private-three").await;
    assert_eq!(denied.output, Err(Error::Denied));
    assert_eq!(denied.steps, 0);
    let records = events.lock().unwrap();
    assert_eq!(records.len(), x.events.len() + y.events.len());
    for (report, context) in [(x, binding(1)), (y, binding(2))] {
        assert_eq!(report.status, RunStatus::Completed);
        let actual = records
            .iter()
            .filter(|e| e.run_id == report.id)
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            report
                .events
                .iter()
                .map(|e| context.project(e))
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn audit_only_receives_termination_codes_for_cancelled_and_failed_runs() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let out = trace.clone();
    let rt = Runtime::new(Echo).audit(
        |_, _| Some(binding(1)),
        move |r| out.lock().unwrap().push(r),
    );
    let a = Agent::builder("assistant")
        .model("private-model")
        .build()
        .unwrap();
    let token = Cancellation::default();
    token.cancel();
    let s = scope("left");
    let cancelled = rt.run_with(&a, &s, "private-text", &token).await;
    let failed = rt.run(&a, &s, "private-text").await;
    let records = trace.lock().unwrap();
    assert_eq!(records.len(), 4);
    for (report, status) in [
        (cancelled, RunStatus::Cancelled),
        (failed, RunStatus::Failed),
    ] {
        assert_eq!(report.status, status);
        assert!(
            records
                .iter()
                .any(|r| r.run_id == report.id && r.kind == AuditKind::Ended { status })
        );
        assert!(!format!("{report:?}").contains("private-"));
    }
    assert!(
        !serde_json::to_string(&*records)
            .unwrap()
            .contains("private-")
    );
}

#[test]
fn context_trimming_is_numeric_and_unassigned_references_are_rejected() {
    for i in 0..5 {
        let mut r = [1; 5];
        r[i] = 0;
        assert_eq!(
            AuditContext::new(r[0], r[1], r[2], r[3], r[4]),
            Err(Error::InvalidInput)
        );
    }
    let event = RunEvent {
        run_id: 1,
        sequence: 3,
        step: 2,
        kind: EventKind::ContextTrimmed {
            dropped_pairs: 4,
            bytes: 251,
        },
    };
    assert_eq!(
        serde_json::to_value(binding(1).project(&event)).unwrap()["kind"],
        json!({
            "type":"context_trimmed","dropped_pairs":4,"bytes":251
        })
    );
}

#[tokio::test]
async fn streaming_preview_text_stays_out_of_the_audit_channel() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let rt = Runtime::new(Echo).audit(
        |_, _| Some(binding(1)),
        move |e| sink.lock().unwrap().push(e),
    );
    let a = Agent::builder("support").build().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let report = rt
        .run_stream(
            &a,
            &scope("left"),
            "private-preview",
            &Cancellation::default(),
            tx,
        )
        .await;
    assert_eq!(
        rx.recv().await.unwrap().text.as_deref(),
        Some("private-preview")
    );
    assert_eq!(report.output, Ok(json!("private-preview")));
    let events = events.lock().unwrap();
    assert_eq!(events.len(), report.events.len());
    assert!(
        !serde_json::to_string(&*events)
            .unwrap()
            .contains("private-")
    );
}

#[tokio::test]
async fn audit_callback_cancellation_prevents_tool_dispatch() {
    let token = Cancellation::default();
    let stop = token.clone();
    let rt = Runtime::new(Scripted(vec![Reply::Call(ToolCall {
        id: "x".into(),
        name: "private-tool".into(),
        arguments: json!({"unexpected":"never execute"}),
    })]))
    .sandbox(Probe)
    .unwrap()
    .audit(
        |_, _| Some(binding(1)),
        move |event| {
            if event.kind == AuditKind::ToolStarted {
                stop.cancel();
            }
        },
    );
    let a = Agent::builder("support")
        .isolated_tool("private-tool")
        .build()
        .unwrap();
    let report = rt.run_with(&a, &scope("left"), "x", &token).await;
    assert_eq!(report.status, RunStatus::Cancelled);
    assert!(
        !report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolFinished { .. }))
    );
}
