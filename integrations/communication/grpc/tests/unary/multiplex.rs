//! One HTTP/2 connection can carry calls from different authenticated scopes.
//! Deliberately collide the alias, endpoint names, and router-local IDs.
use super::*;
use hyper::{
    client::conn::http2::{self as client, SendRequest},
    server::conn::http2 as server_conn,
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::sync::LazyLock;
use tokio::task::JoinHandle;

// Hyper owns the stream tasks even when the connection uses an in-memory IO pair.
static RT: LazyLock<Runtime> = LazyLock::new(|| Runtime::new(Echo));
static POOL: LazyLock<InstancePool<'static>> = LazyLock::new(|| pool(&RT));

fn scope(tenant: &str) -> Scope {
    Scope::new(tenant, "reader", "session").unwrap()
}

fn send(
    sender: &SendRequest<Full<Bytes>>,
    token: &str,
    text: &str,
    expected: &'static str,
) -> JoinHandle<Option<MailboxReply>> {
    let mut sender = sender.clone();
    let input = MailboxRequest {
        mailbox: "desk".into(),
        body: text.into(),
    };
    let mut req = message(&wire(&input.encode_to_vec()));
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    tokio::spawn(async move {
        sender.ready().await.unwrap();
        let response = sender.send_request(req).await.unwrap();
        assert_eq!(response.version(), Version::HTTP_2);
        assert_eq!(response.status(), 200);
        let body = response.into_body().collect().await.unwrap();
        assert_eq!(body.trailers().unwrap()["grpc-status"], expected);
        let data = body.to_bytes();
        if expected != "0" {
            assert!(data.is_empty());
            return None;
        }
        assert_eq!(data[0], 0);
        assert_eq!(
            u32::from_be_bytes(data[1..5].try_into().unwrap()) as usize,
            data.len() - 5
        );
        Some(MailboxReply::decode(&data[5..]).unwrap())
    })
}

async fn rejected(sender: &SendRequest<Full<Bytes>>, token: &str, status: &'static str) {
    assert!(
        send(sender, token, "probe", status)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn same_connection_keeps_overlapping_mailboxes_isolated_across_streams() {
    let red = LocalRouter::new("red").unwrap();
    let blue = LocalRouter::new("blue").unwrap();
    let source_red = red.bind("source", 1).unwrap();
    let source_blue = blue.bind("source", 1).unwrap();
    let mut red_inbox = red.bind("target", 1).unwrap();
    let mut blue_inbox = blue.bind("target", 1).unwrap();
    let grant = Arc::new(AtomicBool::new(true));
    let gate = grant.clone();
    let server = Server::new(
        &POOL,
        2,
        |credential| match credential {
            "first" => Some(scope("red")),
            "second" => Some(scope("blue")),
            _ => None,
        },
        |_, _, _| false,
    )
    .unwrap()
    .export_mailbox(
        scope("red"),
        "desk",
        source_red.request_channel(&red_inbox).unwrap(),
        move |_| gate.load(Ordering::SeqCst),
    )
    .unwrap()
    .export_mailbox(
        scope("blue"),
        "desk",
        source_blue.request_channel(&blue_inbox).unwrap(),
        |_| true,
    )
    .unwrap();
    let mounted = Arc::new(server);
    let service = service_fn(move |incoming| {
        let mounted = mounted.clone();
        async move {
            Ok::<_, Infallible>(
                mailbox(incoming, |req, due| mounted.handle_mailbox(req, due)).await,
            )
        }
    });
    let (left, right) = tokio::io::duplex(8192);
    let serve = server_conn::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(right), service);
    let exchange = async move {
        let (sender, conn) = client::handshake(TokioExecutor::new(), TokioIo::new(left))
            .await
            .unwrap();
        let calls = async move {
            // Keep blue outstanding through red's revocation, reset and rebind.
            let blue_call = send(&sender, "second", "blue question", "0");
            let revoked = send(&sender, "first", "red question", "7");
            let blue_msg = blue_inbox.recv().await.unwrap();
            let red_msg = red_inbox.recv().await.unwrap();
            assert_eq!(red_msg.id, blue_msg.id);
            assert_eq!(red_msg.body, "red question");
            assert_eq!(blue_msg.body, "blue question");
            rejected(&sender, "unknown", "8").await;

            grant.store(false, Ordering::SeqCst);
            red_inbox.reply(&red_msg, "private red answer").unwrap();
            assert!(revoked.await.unwrap().is_none());
            rejected(&sender, "first", "7").await;
            grant.store(true, Ordering::SeqCst);

            let cancel = send(&sender, "first", "cancel me", "0");
            let held = red_inbox.recv().await.unwrap();
            assert_eq!(held.body, "cancel me");
            cancel.abort();
            assert!(matches!(cancel.await, Err(e) if e.is_cancelled()));
            while !held.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(
                red_inbox.reply(&held, "late"),
                Err(toma::Error::Unavailable)
            );
            rejected(&sender, "unknown", "16").await;

            drop(red_inbox);
            let mut replacement = red.bind("target", 1).unwrap();
            rejected(&sender, "first", "14").await;
            assert!(!blue_msg.is_cancelled());
            let answer_id = blue_inbox.reply(&blue_msg, "blue answer").unwrap();
            let answer = blue_call.await.unwrap().unwrap();
            assert_eq!(answer.request_id, blue_msg.id);
            assert_eq!(answer.reply_id, answer_id);
            assert_eq!(answer.body, "blue answer");
            // A fresh one-slot mailbox should still accept its first message.
            source_red.send("target", "marker").unwrap();
            assert_eq!(replacement.recv().await.unwrap().body, "marker");
        };
        tokio::select! {
            biased;
            () = calls => {},
            result = conn => panic!("client stopped early: {result:?}"),
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            () = exchange => {},
            result = serve => panic!("server stopped early: {result:?}"),
        }
    })
    .await
    .unwrap();
}
