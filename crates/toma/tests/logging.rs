//! Capture the actual SDK log boundary, including messages sent to an existing host logger.
use serde_json::{Value, json};
use std::sync::Mutex;
use toma::*;
use toma_mock::Scripted;

struct Capture(Mutex<Vec<String>>);
static LOG: Capture = Capture(Mutex::new(Vec::new()));
impl log::Log for Capture {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.target().starts_with("toma::")
    }
    fn log(&self, r: &log::Record<'_>) {
        if self.enabled(r.metadata()) {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", r.level(), r.args()));
        }
    }
    fn flush(&self) {}
}

fn args() -> Value {
    json!({
        "order_id":123,"ak":"hidden14","sk":"hidden15", "signing_key":"hidden16",
        "nested":[{"apiKey":"hidden1","access_token":"hidden2","password":"hidden3","name":"order"}],
        "headers":[{"name":"Authorization","value":"hidden4"},["X-Api-Key","hidden5"]],
        "encoded":r#"{"private_key":"hidden6"}"#,
        "note":"https://demo.test/read?signature=hidden7",
        "cookie":"hidden8",
        "data":"-----BEGIN PRIVATE KEY-----\nhidden9\n-----END PRIVATE KEY-----"
    })
}
struct Probe;
#[async_trait]
impl Sandbox for Probe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lookup".into(),
            description: "hidden-schema".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    async fn execute(&self, call: ToolCall) -> Result<Value> {
        assert_eq!(call.arguments, args());
        Ok(json!({"status":"shipped","clientSecret":"hidden10","note":"hidden-custom"}))
    }
}

struct Media;
#[async_trait]
impl ModelProvider for Media {
    fn accepts_parts(&self) -> bool {
        true
    }
    async fn generate(&self, _: ModelRequest<'_>) -> Result<Reply> {
        Ok(Reply::Final(json!({"content":"hidden-large".repeat(4000)})))
    }
}

#[tokio::test]
async fn trace_sanitizes_prompts_tool_io_and_answers_before_host_logger() {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let scope = Scope::new("hidden-tenant", "hidden-user", "hidden-session").unwrap();
    let agent = Agent::builder("orders")
        .instructions("Lookup order. Authorization: Bearer hidden11")
        .isolated_tool("lookup")
        .build()
        .unwrap();
    let answer = json!({"answer":"Done","auth":"hidden12","note":"hidden-custom"});
    let runtime = Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "hidden-call".into(),
            name: "lookup".into(),
            arguments: args(),
        }),
        Reply::Final(answer.clone()),
    ]))
    .sandbox(Probe)
    .unwrap()
    .redact_log_secret("hidden-custom")
    .unwrap();
    let report = runtime
        .run(
            &agent,
            &scope,
            "Find order 123\nsk-hidden13 and hidden-custom",
        )
        .await;
    assert_eq!(report.output, Ok(answer));
    assert!(
        !serde_json::to_string(&report.events)
            .unwrap()
            .contains("hidden")
    );
    let failure = Runtime::new(Scripted(vec![]))
        .run(&Agent::builder("fail").build().unwrap(), &scope, "retry")
        .await;
    assert_eq!(failure.output, Err(Error::Model));
    let report = Runtime::new(Media)
        .run_parts(
            &Agent::builder("media").build().unwrap(),
            &scope,
            vec![
                ContentPart::Text("照片 密钥是： hidden17".into()),
                ContentPart::Image {
                    source: MediaSource::Url("https://example.test/hidden-image".into()),
                    detail: ImageDetail::Auto,
                },
                ContentPart::File {
                    source: MediaSource::FileId("hidden-file".into()),
                    filename: Some("hidden-name".into()),
                },
            ],
        )
        .await;
    assert!(report.output.is_ok());
    let records = LOG.0.lock().unwrap();
    for line in records.iter() {
        assert!(!line.contains("hidden"));
        assert!(!line.contains('\n'));
        if let Some((_, data)) = line.split_once(" data=") {
            serde_json::from_str::<Value>(data).unwrap();
        }
    }
    let logs = records.join("\n");
    for expected in [
        "event=prompt",
        "照片",
        "[media]",
        "[omitted]",
        "Lookup order.",
        "Find order 123",
        "Authorization: *",
        "event=tool_call",
        r#""tool":"lookup""#,
        r#""order_id":123"#,
        r#""apiKey":"*""#,
        "event=tool_result",
        "shipped",
        r#""clientSecret":"*""#,
        "event=answer",
        "Done",
        "event=run_failed code=model",
    ] {
        assert!(logs.contains(expected), "missing {expected}");
    }
}
