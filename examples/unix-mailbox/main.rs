#[cfg(not(unix))]
fn main() {
    eprintln!("This example requires Unix domain sockets.");
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    demo::run().await
}

#[cfg(unix)]
mod demo {
    use std::{
        os::{
            fd::{AsFd, OwnedFd},
            unix::net::UnixStream as StdStream,
        },
        process::{Command, Stdio},
        time::Duration,
    };
    use tokio::{net::UnixStream, time::timeout};
    use toma::{Agent, Error, Runtime, Scope, communication::LocalRouter};
    use toma_local::{UnixAccess, UnixMailbox, serve_mailbox};
    use toma_mock::Echo;

    const TTL: Duration = Duration::from_secs(10);
    type DemoResult = Result<(), Box<dyn std::error::Error>>;

    async fn worker() -> DemoResult {
        // The host passes a private, connected Unix socket on stdin.
        let socket = StdStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        socket.set_nonblocking(true)?;
        let mut mailbox = UnixMailbox::new(UnixStream::from_std(socket)?);
        let mut request = mailbox.recv(TTL).await?;
        let scope = Scope::new("demo", "operator", "ticket-session")?;
        if request.tenant() != scope.tenant
            || request.to() != "worker"
            || request.from() != "desk"
            || request.correlation_id().is_some()
        {
            return Err(Error::Denied.into());
        }
        let agent = Agent::builder("worker").build()?;
        let answer = Runtime::new(Echo)
            .run(&agent, &scope, request.body())
            .await
            .output?;
        mailbox
            .reply(&mut request, answer.as_str().ok_or(Error::Protocol)?)
            .await?;
        Ok(())
    }

    pub async fn run() -> DemoResult {
        if std::env::args_os().nth(1).is_some_and(|v| v == "--worker") {
            return worker().await;
        }
        let router = LocalRouter::new("demo")?;
        let mut desk = router.bind("desk", 1)?;
        let worker = router.bind("worker", 1)?;
        let (server, client) = UnixStream::pair()?;
        let id = desk.send_with_ttl("worker", "ticket-42", TTL)?;
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--worker")
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(client.into_std()?)))
            .stdout(Stdio::null())
            .spawn()?;
        let exchange = async {
            let serve = serve_mailbox(worker, server, |op, peer| {
                peer == "desk" && matches!(op, UnixAccess::Receive | UnixAccess::Reply)
            });
            let receive = async { desk.recv().await.ok_or(Error::Unavailable) };
            let (_, reply) = tokio::try_join!(serve, receive)?;
            if reply.correlation_id != Some(id)
                || reply.from != "worker"
                || reply.to != "desk"
                || reply.tenant != "demo"
                || reply.is_expired()
            {
                return Err(Error::Protocol);
            }
            Ok(reply.body)
        };
        let result = timeout(TTL, exchange).await;
        if !matches!(result, Ok(Ok(_))) {
            let _ = child.kill();
        }
        let status = child.wait()?;
        let value = result.map_err(|_| Error::Timeout)??;
        if !status.success() {
            return Err(Error::Unavailable.into());
        }
        println!("worker -> desk {value}");
        Ok(())
    }
}
