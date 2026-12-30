//! Local-only Echo service for a supervising host with private standard streams.
mod registry;

use registry::{Registry, Result, Source};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot};
use toma::Runtime;
use toma_http1::Http1;
use toma_mock::Echo;

fn emit(event: Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{event}")?;
    out.flush()
}

async fn serve(registry: Registry) -> Result<()> {
    toma::init_logging_from_env()?;
    let rt = registry.mask_grants(Runtime::new(Echo))?;
    let (pool, access) = registry.install(&rt)?;
    let server = access.mount(&pool)?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let endpoint = Http1::new(&addr.to_string(), 8, Duration::from_secs(35))?;
    let (shutdown, stopped) = oneshot::channel();
    // EOF, an unexpected byte or a broken control pipe all close admission.
    std::thread::Builder::new().spawn(move || {
        let _ = io::stdin().read_exact(&mut [0]);
        let _ = shutdown.send(());
    })?;
    emit(json!({"status":"ready","port":addr.port()}))?;
    let stats = endpoint
        .serve_loopback(
            listener,
            async {
                let _ = stopped.await;
            },
            |request| server.handle(request),
        )
        .await?;
    emit(json!({"status":"stopped","accepted":stats.accepted,"failed":stats.failed}))?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let source = match args.as_slice() {
        [path] => Source::single(Path::new(path)),
        [flag, path] if flag == "--registry" => Source::registry(Path::new(path)),
        _ => {
            eprintln!("usage: toma-local-server <agent.toml> | --registry <registry.toml>");
            return ExitCode::FAILURE;
        }
    };
    let Ok(source) = source else {
        eprintln!("local template rejected");
        return ExitCode::FAILURE;
    };
    if io::stdin().is_terminal() {
        eprintln!("local grant rejected");
        return ExitCode::FAILURE;
    }
    let Ok(registry) = source.authorize(io::stdin().lock()) else {
        eprintln!("local grant rejected");
        return ExitCode::FAILURE;
    };
    match serve(registry).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("local server unavailable");
            ExitCode::FAILURE
        }
    }
}
