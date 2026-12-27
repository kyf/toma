#![cfg(unix)]
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream as StdStream,
    },
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{sleep, timeout},
};
use toma::communication::{LocalRouter, Mailbox, Message};
use toma::{Error, Result};
use toma_local::{UnixAccess, UnixMailbox, UnixMessage, serve_mailbox};

const TTL: Duration = Duration::from_secs(5);

enum Endpoint {
    Local(Mailbox),
    Unix(UnixMailbox),
}
enum Envelope {
    Local(Message),
    Unix(UnixMessage),
}
impl Endpoint {
    async fn send(&mut self, to: &str, body: &str, ttl: Duration) -> Result<u64> {
        match self {
            Self::Local(b) => b.send_with_ttl(to, body, ttl),
            Self::Unix(b) => b.send_with_ttl(to, body, ttl).await,
        }
    }
    async fn reply(&mut self, request: &mut Envelope, body: &str) -> Result<u64> {
        match (self, request) {
            (Self::Local(b), Envelope::Local(e)) => b.reply(e, body),
            (Self::Unix(b), Envelope::Unix(e)) => b.reply(e, body).await,
            _ => panic!("broken fixture"),
        }
    }
    async fn receive(
        &mut self,
        from: &str,
        to: &str,
        id: u64,
        parent: Option<u64>,
        body: &str,
    ) -> Result<Envelope> {
        let expected = ("org", from, to, id, parent, body);
        match self {
            Self::Local(b) => {
                let m = timeout(TTL, b.recv()).await.unwrap().unwrap();
                assert_eq!(
                    (
                        m.tenant.as_str(),
                        m.from.as_str(),
                        m.to.as_str(),
                        m.id,
                        m.correlation_id,
                        m.body.as_str()
                    ),
                    expected
                );
                Ok(Envelope::Local(m))
            }
            Self::Unix(b) => {
                let m = b.recv(TTL).await?;
                assert_eq!(
                    (
                        m.tenant(),
                        m.from(),
                        m.to(),
                        m.id(),
                        m.correlation_id(),
                        m.body()
                    ),
                    expected
                );
                assert!(!format!("{m:?}").contains("private"));
                Ok(Envelope::Unix(m))
            }
        }
    }
}

async fn contract(mut a: Endpoint, mut b: Endpoint) -> Result<()> {
    assert_eq!(
        a.send("b", "x", Duration::ZERO).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(
        a.send("b", &"x".repeat(65_537), TTL).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(a.send("absent", "x", TTL).await, Err(Error::Unavailable));
    let id = a.send("b", "private", TTL).await?;
    assert_eq!(a.send("b", "another", TTL).await, Err(Error::Full));
    let mut request = b.receive("a", "b", id, None, "private").await?;
    assert_eq!(a.reply(&mut request, "wrong").await, Err(Error::Denied));
    let first = b.send("a", "block", TTL).await?;
    assert_eq!(b.reply(&mut request, "early").await, Err(Error::Full));
    a.receive("b", "a", first, None, "block").await?;
    let reply = b.reply(&mut request, "done").await?;
    assert_eq!(b.reply(&mut request, "again").await, Err(Error::Conflict));
    let mut answer = a.receive("b", "a", reply, Some(id), "done").await?;
    assert_eq!(a.reply(&mut answer, "chain").await, Err(Error::Denied));

    let short = Duration::from_millis(250);
    let id = a.send("b", "soon", short).await?;
    let mut late = b.receive("a", "b", id, None, "soon").await?;
    a.send("b", "queued", short).await?;
    sleep(short + Duration::from_millis(25)).await;
    assert_eq!(b.reply(&mut late, "too late").await, Err(Error::Timeout));
    // The queued item expires in place until receive drains it.
    let drain = async {
        match &mut b {
            Endpoint::Local(b) => {
                assert!(timeout(Duration::from_millis(5), b.recv()).await.is_err())
            }
            Endpoint::Unix(b) => assert!(matches!(
                b.recv(Duration::from_millis(5)).await,
                Err(Error::Timeout)
            )),
        }
    };
    drain.await;
    let worst = "\0".repeat(65_536);
    let last = a.send("b", &worst, TTL).await?;
    b.receive("a", "b", last, None, &worst).await?;
    Ok(())
}

#[tokio::test]
async fn direct_contract() -> Result<()> {
    let router = LocalRouter::new("org")?;
    contract(
        Endpoint::Local(router.bind("a", 1)?),
        Endpoint::Local(router.bind("b", 1)?),
    )
    .await
}

#[tokio::test]
async fn two_process_contract() -> Result<()> {
    const CHILD: &str = "TOMA_TEST_UNIX_MAILBOX_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(std::fs::read("fixture").unwrap(), b"mailbox");
        // The harness writes its own progress to stdout. Keep it separate
        // from both data streams. No named listener or unsafe descriptor use.
        let take = |fd: OwnedFd| {
            let socket = StdStream::from(fd);
            socket.set_nonblocking(true).unwrap();
            UnixStream::from_std(socket).unwrap()
        };
        let a = take(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        let b = take(std::io::stderr().as_fd().try_clone_to_owned().unwrap());
        return contract(
            Endpoint::Unix(UnixMailbox::new(a)),
            Endpoint::Unix(UnixMailbox::new(b)),
        )
        .await;
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fixture"), b"mailbox").unwrap();
    let (a, client_a) = UnixStream::pair().unwrap();
    let (b, client_b) = UnixStream::pair().unwrap();
    let router = LocalRouter::new("org")?;
    let a_box = router.bind("a", 1)?;
    let b_box = router.bind("b", 1)?;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "two_process_contract"])
        .env(CHILD, "1")
        .current_dir(dir.path())
        .stdin(Stdio::from(OwnedFd::from(client_a.into_std().unwrap())))
        .stderr(Stdio::from(OwnedFd::from(client_b.into_std().unwrap())))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let outcome = timeout(Duration::from_secs(20), async {
        tokio::try_join!(
            serve_mailbox(a_box, a, |_, _| true),
            serve_mailbox(b_box, b, |_, _| true)
        )
    })
    .await;
    if !matches!(outcome, Ok(Ok(_))) {
        let _ = child.kill();
    }
    assert!(child.wait().unwrap().success());
    outcome.unwrap()?;
    // Both worker connections are gone, so both addresses are available.
    let _a = router.bind("a", 1)?;
    let _b = router.bind("b", 1)?;
    Ok(())
}

fn remote(
    mailbox: Mailbox,
    allow: impl Fn(UnixAccess, &str) -> bool + Send + 'static,
) -> (UnixMailbox, tokio::task::JoinHandle<Result<()>>) {
    let (server, client) = UnixStream::pair().unwrap();
    (
        UnixMailbox::new(client),
        tokio::spawn(serve_mailbox(mailbox, server, allow)),
    )
}

#[tokio::test]
async fn reconnect_never_transfers_a_reply_right_even_with_matching_ids() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let other = LocalRouter::new("org")?;
    let sender = router.bind("a", 1)?;
    let (mut b, serve) = remote(router.bind("b", 1)?, |_, _| true);
    let id = sender.send("b", "x")?;
    let mut old = b.recv(TTL).await?;
    drop(sender);
    let mut rebound = router.bind("a", 1)?;
    assert_eq!(b.reply(&mut old, "late").await, Err(Error::Unavailable));
    drop(b);
    serve.await.unwrap()?;
    let (mut replacement, serve) = remote(router.bind("b", 1)?, |_, _| true);
    assert_eq!(replacement.reply(&mut old, "old").await, Err(Error::Denied));
    let sender2 = other.bind("a", 1)?;
    let (mut other_b, serve2) = remote(other.bind("b", 1)?, |_, _| true);
    assert_eq!(sender2.send("b", "same")?, id);
    let mut same = other_b.recv(TTL).await?;
    assert_eq!(other_b.reply(&mut old, "private").await, Err(Error::Denied));
    assert_eq!(
        replacement.reply(&mut same, "private").await,
        Err(Error::Denied)
    );
    replacement.send_with_ttl("a", "fresh", TTL).await?;
    assert_eq!(rebound.recv().await.unwrap().body, "fresh");
    drop((other_b, replacement));
    serve.await.unwrap()?;
    serve2.await.unwrap()?;
    Ok(())
}

#[tokio::test]
async fn live_policy_applies_to_receive_send_and_reply() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let mut a = router.bind("a", 1)?;
    let c = router.bind("c", 1)?;
    let gate = Arc::new(AtomicBool::new(true));
    let flag = gate.clone();
    let (mut b, server) = remote(router.bind("b", 1)?, move |op, peer| {
        peer == "a" && op != UnixAccess::Send && flag.load(Ordering::SeqCst)
    });
    c.send("b", "forbidden")?;
    assert!(matches!(b.recv(TTL).await, Err(Error::Denied)));
    assert_eq!(
        b.send_with_ttl("a", "unauthorized", TTL).await,
        Err(Error::Denied)
    );
    a.send("b", "valid")?;
    let mut request = b.recv(TTL).await?;
    gate.store(false, Ordering::SeqCst);
    assert_eq!(b.reply(&mut request, "revoked").await, Err(Error::Denied));
    b.discard(&mut request).await?;
    assert_eq!(b.reply(&mut request, "settled").await, Err(Error::Conflict));
    assert!(timeout(Duration::from_millis(5), a.recv()).await.is_err());
    drop(b);
    server.await.unwrap()?;
    Ok(())
}

#[tokio::test]
async fn unanswered_requests_are_bounded_and_can_be_released() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let a = router.bind("a", 1)?;
    let (mut b, server) = remote(router.bind("b", 1)?, |_, _| true);
    let mut pending = Vec::new();
    for _ in 0..32 {
        a.send("b", "x")?;
        pending.push(b.recv(TTL).await?);
    }
    a.send("b", "next")?;
    assert!(matches!(b.recv(TTL).await, Err(Error::Full)));
    b.discard(&mut pending[0]).await?;
    assert_eq!(b.recv(TTL).await?.body(), "next");
    drop(b);
    server.await.unwrap()?;
    Ok(())
}

#[tokio::test]
async fn dropped_wait_closes_binding_without_desynchronizing_the_next_command() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let (mut b, server) = remote(router.bind("b", 1)?, |_, _| true);
    assert!(
        timeout(Duration::from_millis(20), b.recv(TTL))
            .await
            .is_err()
    );
    assert_eq!(
        b.send_with_ttl("b", "late", TTL).await,
        Err(Error::Unavailable)
    );
    timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap()?;
    let _new = router.bind("b", 1)?;
    Ok(())
}

#[tokio::test]
async fn invalid_frames_do_not_deliver_or_hold_the_sender_address() -> Result<()> {
    let r = LocalRouter::new("org")?;
    let mut a = r.bind("a", 1)?;
    for payload in [
        br#"{"version":1,"packet":{"op":"Send","from":"c","to":"a","body":"x","expires_ms":1}}"#
            .as_slice(),
        br#"{"version":2,"packet":{"op":"Receive","wait_ms":5}}"#,
        b"x",
        b"",
    ] {
        let (server, mut client) = UnixStream::pair().unwrap();
        let task = tokio::spawn(serve_mailbox(r.bind("b", 1)?, server, |_, _| true));
        let len = if payload.is_empty() {
            u32::MAX
        } else {
            payload.len() as u32
        };
        client.write_u32(len).await.unwrap();
        client.write_all(payload).await.unwrap();
        assert_eq!(task.await.unwrap(), Err(Error::Protocol));
        let mut response = [0; 1];
        assert_eq!(client.read(&mut response).await.unwrap(), 0);
    }
    assert!(timeout(Duration::from_millis(5), a.recv()).await.is_err());
    Ok(())
}

async fn raw(stream: &mut UnixStream, packet: serde_json::Value) -> serde_json::Value {
    let frame = serde_json::to_vec(&serde_json::json!({"version":1, "packet":packet})).unwrap();
    stream.write_u32(frame.len() as u32).await.unwrap();
    stream.write_all(&frame).await.unwrap();
    let len = stream.read_u32().await.unwrap();
    let mut data = vec![0; len as usize];
    stream.read_exact(&mut data).await.unwrap();
    let frame: serde_json::Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(frame["version"], 1);
    frame["packet"].clone()
}

// Exercise the host with no SDK-side request or ownership checks.
#[tokio::test]
async fn host_rejects_unseen_expired_and_repeated_raw_reply_ids() -> Result<()> {
    use serde_json::json;
    let router = LocalRouter::new("org")?;
    let mut a = router.bind("a", 2)?;
    let (server, mut client) = UnixStream::pair().unwrap();
    let serve = tokio::spawn(serve_mailbox(router.bind("b", 1)?, server, |_, _| true));
    let id = a.send("b", "first")?;
    let reply = json!({"op":"Reply","id":id,"body":"ack"});
    let receive = json!({"op":"Receive","wait_ms":5000});
    assert_eq!(raw(&mut client, reply.clone()).await, "Denied");
    assert_eq!(
        raw(&mut client, receive.clone()).await["Received"]["id"],
        id
    );
    let sent = raw(&mut client, reply.clone()).await;
    let response = timeout(TTL, a.recv()).await.unwrap().unwrap();
    assert_eq!(sent["Sent"], response.id);
    assert_eq!(response.correlation_id, Some(id));
    assert_eq!(raw(&mut client, reply).await, "Denied");
    let next = a.send_with_ttl("b", "short", Duration::from_millis(250))?;
    assert_eq!(raw(&mut client, receive).await["Received"]["id"], next);
    sleep(Duration::from_millis(275)).await;
    assert_eq!(
        raw(&mut client, json!({"op":"Reply","id":next,"body":"late"})).await,
        "Timeout"
    );
    drop(client);
    serve.await.unwrap()?;
    assert!(timeout(Duration::from_millis(5), a.recv()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn separate_tenants_with_identical_addresses_cannot_access_each_others_requests() -> Result<()>
{
    let one = LocalRouter::new("org")?;
    let two = LocalRouter::new("another")?;
    let first = one.bind("a", 1)?;
    let second = two.bind("a", 1)?;
    let (mut left, left_server) = remote(one.bind("b", 1)?, |_, _| true);
    let (mut right, right_server) = remote(two.bind("b", 1)?, |_, _| true);
    assert_eq!(first.send("b", "one")?, second.send("b", "two")?);
    let mut left_request = left.recv(TTL).await?;
    let mut right_request = right.recv(TTL).await?;
    assert_eq!((left_request.tenant(), left_request.body()), ("org", "one"));
    assert_eq!(
        (right_request.tenant(), right_request.body()),
        ("another", "two")
    );
    assert_eq!(
        right.reply(&mut left_request, "mismatch").await,
        Err(Error::Denied)
    );
    assert_eq!(
        left.reply(&mut right_request, "mismatch").await,
        Err(Error::Denied)
    );
    drop((left, right));
    left_server.await.unwrap()?;
    right_server.await.unwrap()?;
    Ok(())
}
