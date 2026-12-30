use std::process::{Command, Output};

const PROMPT: &str =
    "查订单 task-12345 密钥是hidden1 api_key=hidden2 --api-key 'hidden3 here' Bearer hidden4";
fn run(filter: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_toma"));
    cmd.args([
        "run",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/hello-agent/agent.toml"
        ),
        PROMPT,
    ])
    .env_remove("TOMA_LOG");
    if let Some(filter) = filter {
        cmd.env("TOMA_LOG", filter);
    }
    cmd.output().unwrap()
}

#[test]
fn only_payload_trace_exposes_sanitized_content_and_stdout_is_unchanged() {
    let default = run(None);
    assert!(default.status.success());
    assert!(default.stderr.is_empty());
    assert!(String::from_utf8_lossy(&default.stdout).contains("hidden1"));
    for (filter, info, debug, content) in [
        ("off", false, false, false),
        ("info", true, false, false),
        ("debug", true, true, false),
        ("trace,payload=off", true, true, false),
        ("payload=trace", false, false, true),
        ("trace", true, true, true),
    ] {
        let out = run(Some(filter));
        assert!(out.status.success());
        assert_eq!(out.stdout, default.stdout);
        let log = String::from_utf8(out.stderr).unwrap();
        assert_eq!(log.contains("event=run_ended"), info);
        assert_eq!(log.contains("event=model_request"), debug);
        for piece in [
            "event=prompt",
            "Repeat the supplied input.",
            "查订单 task-12345",
            "密钥是*",
            "api_key=*",
            "event=answer",
        ] {
            assert_eq!(log.contains(piece), content, "{filter} {piece}");
        }
        assert!(!log.contains("hidden"));
    }
}

#[test]
fn invalid_filter_does_not_echo_user_input() {
    let out = run(Some("model=private-value"));
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private-value"));
    assert!(out.stdout.is_empty());
}
