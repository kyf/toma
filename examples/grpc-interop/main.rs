//! Single-connection Echo fixture for the Node.js cross-language check.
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
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_grpc::run;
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
    let server = Arc::new(
        Server::new(
            &POOL,
            1,
            move |value| {
                (value.as_bytes() == token).then(|| Scope::new("demo", "reader", "test").unwrap())
            },
            |scope, alias, pin| scope.subject == "reader" && alias == "desk" && pin.version == "v1",
        )?
        .export("desk", TemplateId::new("hello", "v1")?)?,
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
        let service = service_fn(move |request| {
            let mounted = server.clone();
            async move { Ok::<_, Infallible>(run(request, |req| mounted.handle(req)).await) }
        });
        http2::Builder::new(TokioExecutor::new())
            .max_concurrent_streams(8)
            .max_header_list_size(16 * 1024)
            .serve_connection(TokioIo::new(socket), service)
            .await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    Ok(())
}
