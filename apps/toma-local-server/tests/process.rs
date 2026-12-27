use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

const AGENT: &str = include_str!("../../../examples/hello-agent/agent.toml");
const WAIT: Duration = Duration::from_secs(10);

fn binding() -> Value {
    json!({
        "tenant":"local","subject":"operator","session":"job-7",
        "alias":"desk","version":"v1","bearer":"abcd".repeat(16)
    })
}

struct Process {
    child: Child,
    events: Receiver<String>,
}

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Process {
    fn start(agent: &str, input: &[u8]) -> Self {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(agent.as_bytes()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_toma-local-server"))
            .arg(file.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (send, events) = channel();
        let stdout = child.stdout.take().unwrap();
        // Keep the template alive until the child exits.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
            drop(file);
        });
        if !input.is_empty() {
            child.stdin.as_mut().unwrap().write_all(input).unwrap();
        }
        Self { child, events }
    }

    fn event(&self) -> Value {
        serde_json::from_str(&self.events.recv_timeout(WAIT).unwrap()).unwrap()
    }

    fn finish(mut self, success: bool) -> String {
        drop(self.child.stdin.take());
        let until = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "child did not stop");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.success(), success);
        assert!(matches!(
            self.events.recv_timeout(WAIT),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
        let mut err = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        err
    }
}

fn request(port: u16, path: &str, token: &str, body: &str, code: u16, expected: Value) {
    let address = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, data) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with(&format!("HTTP/1.1 {code} ")));
    assert!(!head.contains(token));
    assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
}

#[test]
fn local_child_reuses_the_toml_agent_but_only_exports_the_pinned_alias() {
    let grant = binding();
    let mut process = Process::start(AGENT, format!("{grant}\n").as_bytes());
    let ready = process.event();
    let port = u16::try_from(ready["port"].as_u64().unwrap()).unwrap();
    assert_eq!(ready, json!({"status":"ready","port":port}));
    let token = grant["bearer"].as_str().unwrap();
    let body = r#"{"agent":"desk","input":"hello"}"#;
    request(
        port,
        "/v1/runs",
        "bad-token",
        body,
        401,
        json!({"error":401}),
    );
    request(
        port,
        "/v1/runs",
        token,
        &body.replace("desk", "hello"),
        403,
        json!({"error":403}),
    );
    request(
        port,
        "/v1/runs",
        token,
        r#"{"agent":"desk","input":"hello","tenant":"other"}"#,
        400,
        json!({"error":400}),
    );
    request(
        port,
        "/v1/writes/resume",
        token,
        body,
        404,
        json!({"error":404}),
    );
    request(
        port,
        "/v1/runs",
        token,
        body,
        200,
        json!({"output":"hello","steps":2}),
    );
    drop(process.child.stdin.take());
    assert_eq!(
        process.event(),
        json!({"status":"stopped","accepted":5,"failed":0})
    );
    assert_eq!(process.finish(true), "");
}

#[test]
fn control_byte_stops_an_idle_process_without_waiting_for_eof() {
    let mut process = Process::start(AGENT, format!("{}\n", binding()).as_bytes());
    assert_eq!(process.event()["status"], "ready");
    process
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(
        process.event(),
        json!({"status":"stopped","accepted":0,"failed":0})
    );
    assert_eq!(process.finish(true), "");
}

#[test]
fn missing_invalid_or_ambiguous_grants_never_report_ready() {
    for input in [
        String::new(),
        binding().to_string(),
        format!("{}\n", "x".repeat(4096)),
        format!("{}\n", binding()).replace("operator", " "),
        format!("{}\n", binding()).replace("desk", "bad/alias"),
        format!("{}\n", binding()).replace(&"abcd".repeat(16), "short"),
        format!("{}\n", binding()).replacen('{', r#"{"listen":"0.0.0.0","#, 1),
        format!("{}\n", binding()).replacen('{', r#"{"tenant":"other","#, 1),
    ] {
        let err = Process::start(AGENT, input.as_bytes()).finish(false);
        assert!(matches!(
            err.as_str(),
            "local grant rejected\n" | "local server unavailable\n"
        ));
    }
}

#[test]
fn unsupported_template_rejected_before_reading_a_grant() {
    for text in [
        "private invalid TOML".into(),
        "x".repeat(65_537),
        AGENT.replace("default", "production"),
        format!("{AGENT}\ntools = [\"lookup\"]"),
        format!("{AGENT}\nwrite_tools = [\"order\"]"),
        format!("{AGENT}\nisolated_tools = [\"process\"]"),
        format!("{AGENT}\nskills = [\"other\"]"),
        format!("{AGENT}\noutput = \"invoice\""),
    ] {
        assert_eq!(
            Process::start(&text, b"").finish(false),
            "local template rejected\n"
        );
    }
}
