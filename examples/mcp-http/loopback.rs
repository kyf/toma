//! Single-use MCP loopback host controlled through its parent's private pipes.
use std::{
    io::{Read, Write},
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};
use toma::{Agent, Runtime, Scope};
use toma_http1::Http1;
use toma_mcp::{HttpEndpoint, Server};
use toma_mock::Echo;

fn controls(active: Arc<AtomicBool>) -> oneshot::Receiver<()> {
    let (shutdown, stopped) = oneshot::channel();
    // Keep blocking pipe reads off the runtime thread. EOF or an unrecognized
    // command stops the listener. There is no control route on the socket.
    std::thread::spawn(move || {
        let mut command = [0];
        if std::io::stdin().read_exact(&mut command).is_ok() && command[0] == b'R' {
            active.store(false, Ordering::SeqCst);
            println!("revoked");
            if std::io::stdout().flush().is_ok() {
                let _ = std::io::stdin().read_exact(&mut command);
            }
        }
        let _ = shutdown.send(());
    });
    stopped
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut reader = [0; 64];
    let mut guest = [0; 64];
    std::io::stdin().read_exact(&mut reader)?;
    std::io::stdin().read_exact(&mut guest)?;
    if reader == guest || !reader.iter().chain(&guest).all(u8::is_ascii_hexdigit) {
        return Err("expected distinct fixture credentials".into());
    }
    let allowed = Scope::new("desk", "operator", "test")?;
    let restricted = Scope::new("guest", "operator", "test")?;
    let owner = allowed.clone();
    let catalog = Server::new(move |s, name| *s == owner && name == "query").export(
        "query",
        "Read a ticket",
        Runtime::new(Echo),
        Agent::builder("private_lookup").build()?,
    )?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let authority = address.to_string();
    let transport = Http1::new(&authority, 4, Duration::from_secs(5))?;
    let active = Arc::new(AtomicBool::new(true));
    let live = active.clone();
    let endpoint = HttpEndpoint::new(
        &authority,
        Arc::new(catalog),
        1,
        Duration::from_secs(4),
        move |token| {
            if token.as_bytes() == reader && live.load(Ordering::SeqCst) {
                Some(allowed.clone())
            } else if token.as_bytes() == guest {
                Some(restricted.clone())
            } else {
                None
            }
        },
    )?;
    let stopped = controls(active);
    println!("{}", address.port());
    std::io::stdout().flush()?;
    timeout(
        Duration::from_secs(15),
        transport.serve_loopback(
            listener,
            async {
                let _ = stopped.await;
            },
            |req| endpoint.handle(req),
        ),
    )
    .await??;
    println!("stopped");
    Ok(())
}
