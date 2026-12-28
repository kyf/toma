//! Single-connection Echo fixture for the Node.js and Python clients.
use hyper::{server::conn::http2, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::{
    convert::Infallible,
    io::{Read, Write},
    net::Ipv4Addr,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use toma::communication::LocalRouter;
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_grpc::{MAILBOX_PATH, mailbox, run};
use toma_mock::Echo;
use toma_server::Server;

// Hyper dispatches streams on owned tasks. All streams use one host, one
// instance pool and a single admission slot for the life of this child.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new(Echo));
static POOL: LazyLock<InstancePool<'static>> = LazyLock::new(|| {
    let agent = Agent::from_toml(include_str!("../hello-agent/agent.toml")).unwrap();
    let template = AgentTemplate::new(agent, "v1", |s, parent| {
        s.tenant == "demo" && parent.is_none()
    })
    .unwrap();
    InstancePool::new(
        &RUNTIME,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 4,
            lifetime: Duration::from_secs(5),
        },
    )
    .unwrap()
    .register(template)
    .unwrap()
});

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // No credential in the command line, URL or output. Only the supervising
    // client has the other end of this pipe.
    let mut token = [0u8; 64];
    std::io::stdin().read_exact(&mut token)?;
    if !token.iter().all(u8::is_ascii_hexdigit) {
        return Err("expected a private fixture credential".into());
    }
    let router = LocalRouter::new("demo")?;
    let portal = router.bind("portal", 1)?;
    let mut worker = router.bind("support", 1)?;
    let channel = portal.request_channel(&worker)?;
    let server = Arc::new(
        Server::new(
            &POOL,
            1,
            move |value| {
                (value.as_bytes() == token).then(|| Scope::new("demo", "reader", "test").unwrap())
            },
            |scope, alias, pin| scope.subject == "reader" && alias == "desk" && pin.version == "v1",
        )?
        .export("desk", TemplateId::new("hello", "v1")?)?
        .export_mailbox(
            Scope::new("demo", "reader", "test")?,
            "tickets",
            channel,
            |s| s.subject == "reader",
        )?,
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    println!("{}", listener.local_addr()?.port());
    std::io::stdout().flush()?;
    timeout(Duration::from_secs(15), async move {
        let (socket, peer) = listener.accept().await?;
        drop(listener);
        if !peer.ip().is_loopback() {
            return Err("expected a local client".into());
        }
        let service = service_fn(move |request: http::Request<hyper::body::Incoming>| {
            let mounted = server.clone();
            async move {
                let response = if request.uri().path() == MAILBOX_PATH {
                    mailbox(request, |req, due| mounted.handle_mailbox(req, due)).await
                } else {
                    run(request, |req| mounted.handle(req)).await
                };
                Ok::<_, Infallible>(response)
            }
        });
        let serve = http2::Builder::new(TokioExecutor::new())
            .max_concurrent_streams(8)
            .max_header_list_size(16 * 1024)
            .serve_connection(TokioIo::new(socket), service);
        let handle = async {
            while let Some(message) = worker.recv().await {
                assert_eq!(message.from, "portal");
                let reset = message.body == "hold-for-reset";
                if reset || message.body == "hold-for-deadline" {
                    // Synchronize with the supervisor after receipt, without
                    // sending any credential or application data down the pipe.
                    println!(
                        "{}",
                        if reset {
                            "mailbox-received"
                        } else {
                            "mailbox-waiting"
                        }
                    );
                    std::io::stdout().flush().unwrap();
                    while !message.is_cancelled() && !message.is_expired() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    let late = worker.reply(&message, "late");
                    if reset {
                        assert_eq!(late, Err(toma::Error::Unavailable));
                        println!("mailbox-cancelled");
                    } else {
                        // The client may reset the stream as its own timer fires.
                        assert!(matches!(
                            late,
                            Err(toma::Error::Timeout | toma::Error::Unavailable)
                        ));
                        println!("mailbox-finished");
                    }
                    std::io::stdout().flush().unwrap();
                } else {
                    worker
                        .reply(&message, format!("received {}", message.body))
                        .unwrap();
                    assert_eq!(
                        worker.reply(&message, "duplicate"),
                        Err(toma::Error::Conflict)
                    );
                }
            }
        };
        tokio::select! {
            result = serve => result?,
            () = handle => panic!("fixture closed"),
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    Ok(())
}
