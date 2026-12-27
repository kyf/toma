//! A bounded local smoke test. No public listener, real credentials or external services.
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_http1::{Http1, TransportStats};
use toma_mock::Echo;
use toma_server::{Server, TraceSeed};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = Runtime::new(Echo);
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(5),
        },
    )?
    .register(AgentTemplate::new(
        Agent::builder("support").build()?,
        "v1",
        |s, parent| s.tenant == "demo" && parent.is_none(),
    )?)?;
    let server = Server::new(
        &pool,
        1,
        |token| (token == "fixture").then(|| Scope::new("demo", "operator", "dialog").unwrap()),
        |s, alias, _| s.subject == "operator" && alias == "help",
    )?
    .export("help", TemplateId::new("support", "v1")?)?
    .with_tracing(|_, _| TraceSeed::new(1, 2, false).ok());

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let endpoint = Http1::new(&address.to_string(), 2, Duration::from_secs(5))?;
    // The second reply must still reach the client after shutdown starts.
    let shutdown = Notify::new();
    let draining = Notify::new();
    let run = endpoint.serve_loopback(
        listener,
        async {
            shutdown.notified().await;
            draining.notify_one();
        },
        |req| async {
            let reply = server.handle(req).await;
            if reply.status().is_success() {
                shutdown.notify_one();
                draining.notified().await;
            }
            reply
        },
    );
    let client = async {
        let data = r#"{"agent":"help","input":"ticket-7"}"#;
        for (token, status, expected) in [
            ("wrong", 401, r#"{"error":401}"#),
            ("fixture", 200, r#"{"output":"ticket-7","steps":2}"#),
        ] {
            let mut stream = TcpStream::connect(address).await?;
            let head = format!(
                "POST /v1/runs HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                data.len()
            );
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(data.as_bytes()).await?;
            let mut raw = String::new();
            stream.read_to_string(&mut raw).await?;
            let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with(&format!("HTTP/1.1 {status} ")));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("cache-control: no-store")
            );
            assert!(!headers.to_ascii_lowercase().contains("traceparent"));
            assert_eq!(body, expected);
        }
        Ok::<_, std::io::Error>(())
    };
    let (stats, result) =
        timeout(Duration::from_secs(15), async { tokio::join!(run, client) }).await?;
    result?;
    assert_eq!(
        stats?,
        TransportStats {
            accepted: 2,
            failed: 0
        }
    );
    println!("loopback=2 denied=401 run=200 stopped=true");
    Ok(())
}
