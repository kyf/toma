//! A trusted, fixed fixture. Running this peer does not provide isolation.
#![cfg(unix)]

use serde_json::json;
use std::{
    process::{Child, Command, Stdio as Pipe},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::unix::pipe::{Receiver, Sender},
    time::{sleep, timeout},
};
use toma::{DynTool, Error, Scope};
use toma_mcp::{Client, Stdio};

struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Peer {
    fn start(mode: &str) -> (Self, Stdio, Receiver) {
        // No shell or user-supplied command. Only this test owns the process.
        let mut peer = Self(
            Command::new("python3")
                .args([
                    "-I",
                    "-u",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stdio_peer.py"),
                    mode,
                ])
                .env_clear()
                .stdin(Pipe::piped())
                .stdout(Pipe::piped())
                .stderr(Pipe::piped())
                .spawn()
                .unwrap(),
        );
        let input = Sender::from_owned_fd(peer.0.stdin.take().unwrap().into()).unwrap();
        let output = Receiver::from_owned_fd(peer.0.stdout.take().unwrap().into()).unwrap();
        let signal = Receiver::from_owned_fd(peer.0.stderr.take().unwrap().into()).unwrap();
        let transport = Stdio::new(input, output, Duration::from_secs(5)).unwrap();
        (peer, transport, signal)
    }

    async fn exited(&mut self, expected: i32) {
        timeout(Duration::from_secs(3), async {
            loop {
                if let Some(status) = self.0.try_wait().unwrap() {
                    assert_eq!(status.code(), Some(expected));
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("peer did not exit");
    }
}

#[tokio::test]
async fn child_discovers_calls_and_exits_after_all_handles_close() {
    let (mut peer, transport, _signal) = Peer::start("echo");
    let client = Client::new("fixture", transport).unwrap();
    let tool = client.discover().await.unwrap().pop().unwrap();
    assert_eq!(tool.spec().unwrap().name, "fixture__echo");
    let scope = Scope::new("desk", "reader", "test").unwrap();
    assert_eq!(
        tool.call(&scope, json!({"text":42})).await,
        Err(Error::InvalidInput)
    );
    let result = tool.call(&scope, json!({"text":"工单\n七"})).await.unwrap();
    assert_eq!(result["content"][0]["text"], "收到工单\n七");
    drop(client);
    drop(tool);
    peer.exited(0).await;
}

#[tokio::test]
async fn child_observes_matching_cancellation_and_pipe_eof() {
    let (mut peer, transport, mut signal) = Peer::start("cancel");
    let client = Client::new("fixture", transport).unwrap();
    let tool = client.discover().await.unwrap().pop().unwrap();
    let scope = Scope::new("desk", "reader", "test").unwrap();
    tokio::select! {
        result = tool.call(&scope, json!({"text":"工单\n七"})) => panic!("call ended before cancellation: {result:?}"),
        ready = signal.read_u8() => assert_eq!(ready.unwrap(), b'R'),
    }
    // The peer checks requestId and EOF. Both handles stay live here.
    peer.exited(0).await;
    assert!(matches!(client.discover().await, Err(Error::Unavailable)));
}

#[tokio::test]
async fn broken_pipe_disables_the_transport_without_replaying() {
    for (mode, exit, error) in [
        ("truncated", 23, Error::Protocol),
        ("exit", 24, Error::Unavailable),
    ] {
        let (mut peer, transport, _signal) = Peer::start(mode);
        let client = Client::new("fixture", transport).unwrap();
        assert_eq!(client.discover().await.err(), Some(error));
        peer.exited(exit).await;
        assert!(matches!(client.discover().await, Err(Error::Unavailable)));
    }
}

#[tokio::test]
async fn reviewed_stdio_transport_is_bound_locally_and_snapshot_does_not_hold_pipes() {
    let (mut peer, transport, _signal) = Peer::start("echo");
    let owner = Scope::new("private-tenant", "private-user", "private-session").unwrap();
    let client = Client::scoped("fixture", transport, owner.clone()).unwrap();
    let review = client.refresh_for_review().await.unwrap();
    assert!(review.entries().contains_key("fixture__echo"));
    let (baseline, mut tools) = review.accept().unwrap();
    let tool = tools.pop().unwrap();
    let other = Scope::new("private-tenant", "private-user", "other").unwrap();
    assert_eq!(tool.check_binding(&other), Err(Error::Denied));
    assert_eq!(
        tool.call(&other, json!({"text":"unexpected"})).await,
        Err(Error::Denied)
    );
    let result = tool.call(&owner, json!({"text":"工单\n七"})).await.unwrap();
    assert_eq!(result["content"][0]["text"], "收到工单\n七");
    drop(client);
    drop(tool);
    peer.exited(0).await;
    assert_eq!(baseline.entries().len(), 1);
}
