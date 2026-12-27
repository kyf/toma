//! Local-only Echo service for a supervising host with private standard streams.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot};
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_http1::Http1;
use toma_mock::Echo;
use toma_server::Server;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    tenant: String,
    subject: String,
    session: String,
    alias: String,
    version: String,
    bearer: String,
}

fn template(path: &Path) -> Result<Agent> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err("regular file required".into());
    }
    let mut text = String::new();
    file.take(65_537).read_to_string(&mut text)?;
    if text.len() > 65_536 {
        return Err("template too large".into());
    }
    let agent = Agent::from_toml(&text)?;
    let def = agent.definition();
    if def.model != "default"
        || def.output.is_some()
        || def.token_budget.is_some()
        || def.run_budget.is_some()
        || !def.tools.is_empty()
        || !def.isolated_tools.is_empty()
        || !def.write_tools.is_empty()
        || !def.skills.is_empty()
    {
        return Err("unsupported local capability".into());
    }
    Ok(agent)
}

fn grant() -> Result<Grant> {
    // Never read a credential from a terminal, arguments or an agent template.
    if io::stdin().is_terminal() {
        return Err("private input required".into());
    }
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(4097)
        .read_until(b'\n', &mut input)?;
    if input.len() > 4096 || !input.ends_with(b"\n") {
        return Err("invalid grant framing".into());
    }
    let grant: Grant = serde_json::from_slice(&input)?;
    if grant.bearer.len() != 64 || !grant.bearer.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid local credential".into());
    }
    Ok(grant)
}

fn emit(event: Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{event}")?;
    out.flush()
}

async fn serve(agent: Agent, grant: Grant) -> Result<()> {
    let owner = Scope::new(&grant.tenant, &grant.subject, &grant.session)?;
    let allowed = owner.clone();
    let id = TemplateId::new(&agent.definition().name, &grant.version)?;
    let rt = Runtime::new(Echo);
    let pool = InstancePool::new(
        &rt,
        InstanceLimits {
            max_live_per_tenant: 4,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: agent.definition().max_steps,
            lifetime: Duration::from_secs(30),
        },
    )?
    .register(AgentTemplate::new(
        agent,
        &grant.version,
        move |scope, parent| *scope == allowed && parent.is_none(),
    )?)?;
    let alias = grant.alias.clone();
    let pinned = id.clone();
    let user = owner.clone();
    let server = Server::new(
        &pool,
        4,
        move |token| (token == grant.bearer).then(|| user.clone()),
        move |scope, name, template| *scope == owner && name == alias && template == &pinned,
    )?
    .export(&grant.alias, id)?;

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
    let [path] = args.as_slice() else {
        eprintln!("usage: toma-local-server <agent.toml>");
        return ExitCode::FAILURE;
    };
    // Suppress configuration text, local paths and transport diagnostics.
    let Ok(agent) = template(Path::new(path)) else {
        eprintln!("local template rejected");
        return ExitCode::FAILURE;
    };
    let Ok(binding) = grant() else {
        eprintln!("local grant rejected");
        return ExitCode::FAILURE;
    };
    match serve(agent, binding).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("local server unavailable");
            ExitCode::FAILURE
        }
    }
}
