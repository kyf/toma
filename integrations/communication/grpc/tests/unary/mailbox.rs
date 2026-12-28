use super::*;
use tokio::time::{Instant, timeout};
use toma::communication::{LocalRouter, Mailbox};
use toma_grpc::{MAILBOX_PATH, MailboxReply, MailboxRequest, mailbox};

fn endpoints() -> (Mailbox, Mailbox) {
    let router = LocalRouter::new("demo").unwrap();
    (
        router.bind("source", 1).unwrap(),
        router.bind("target", 1).unwrap(),
    )
}

fn mail<B>(body: B) -> Request<B> {
    let mut req = request(body);
    *req.uri_mut() = format!("https://local.invalid{MAILBOX_PATH}")
        .parse()
        .unwrap();
    req
}

fn message(data: &[u8]) -> Request<Full<Bytes>> {
    mail(Full::new(Bytes::copy_from_slice(data)))
}

fn mounted<'a>(pool: &'a InstancePool<'a>, source: &Mailbox, target: &Mailbox) -> Server<'a> {
    server(pool)
        .export_mailbox(
            owner(),
            "desk",
            source.request_channel(target).unwrap(),
            |_| true,
        )
        .unwrap()
}

#[tokio::test]
async fn correlated_reply_has_distinct_wire_schema_and_shared_slot() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let (source, mut target) = endpoints();
    let service = mounted(&pool, &source, &target);
    let worker = async {
        let msg = timeout(Duration::from_secs(2), target.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(msg.body, "hi");
        check(run(full(CALL), |r| service.handle(r)).await, 8).await;
        target.reply(&msg, "ok").unwrap();
    };
    let body =
        StreamBody::new(stream::iter(CALL.iter().map(|b| {
            Ok::<_, Infallible>(Frame::data(Bytes::copy_from_slice(&[*b])))
        })));
    let (response, ()) = tokio::join!(
        mailbox(mail(body), |r, d| service.handle_mailbox(r, d)),
        worker
    );
    let bytes = check(response, 0).await;
    assert_eq!(
        bytes.as_ref(),
        b"\x00\x00\x00\x00\x08\x08\x01\x10\x02\x1a\x02ok"
    );
    let reply = MailboxReply::decode(&bytes[5..]).unwrap();
    assert_eq!((reply.request_id, reply.reply_id), (1, 2));
    check(run(full(CALL), |r| service.handle(r)).await, 0).await;
}

#[tokio::test(start_paused = true)]
async fn body_and_reply_share_deadline_and_dropping_rpc_releases_slot() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let (source, mut target) = endpoints();
    let service = mounted(&pool, &source, &target);
    let body = StreamBody::new(stream::once(async {
        tokio::time::sleep(Duration::from_millis(80)).await;
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(CALL)))
    }));
    let mut req = mail(body);
    req.headers_mut()
        .insert("grpc-timeout", "100m".parse().unwrap());
    let expected = Instant::now() + Duration::from_millis(100);
    let worker = async {
        let held = timeout(Duration::from_secs(1), target.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(held.expires_at(), Some(expected));
        tokio::time::sleep_until(expected).await;
        assert_eq!(target.reply(&held, "late"), Err(toma::Error::Timeout));
    };
    let (reply, ()) = tokio::join!(biased; mailbox(req, |r,d| service.handle_mailbox(r,d)), worker);
    check(reply, 4).await;
    for limit in [None, Some("99999999H")] {
        let mut req = message(CALL);
        if let Some(value) = limit {
            req.headers_mut()
                .insert("grpc-timeout", value.parse().unwrap());
        }
        let cap = Instant::now() + Duration::from_secs(60);
        let held = tokio::select! {
            biased;
            _ = mailbox(req, |r,d| service.handle_mailbox(r,d)) => panic!("unexpected response"),
            msg = target.recv() => msg.unwrap(),
        };
        assert_eq!(held.expires_at(), Some(cap));
        assert!(held.is_cancelled());
        assert_eq!(target.reply(&held, "late"), Err(toma::Error::Unavailable));
        check(run(full(CALL), |r| service.handle(r)).await, 0).await;
    }
}

#[tokio::test(start_paused = true)]
async fn wrong_route_auth_scope_malformed_data_and_missing_target_fail_closed() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let (source, mut target) = endpoints();
    let service = mounted(&pool, &source, &target);
    let dispatch = |r, d| service.handle_mailbox(r, d);
    check(mailbox(full(CALL), dispatch).await, 12).await;
    check(run(message(CALL), |r| service.handle(r)).await, 12).await;
    let mut no_auth = mail(StreamBody::new(stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            panic!("unauthenticated request body was polled")
        },
    )));
    no_auth.headers_mut().remove(header::AUTHORIZATION);
    check(mailbox(no_auth, dispatch).await, 16).await;
    let mut other = message(CALL);
    other
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer other".parse().unwrap());
    check(mailbox(other, dispatch).await, 7).await;
    let mut dup = message(CALL);
    dup.headers_mut()
        .append(header::AUTHORIZATION, "Bearer fixture".parse().unwrap());
    check(mailbox(dup, dispatch).await, 16).await;
    for data in [
        wire(b"\x0a\x04desk\x12\x02hi\x18\x01"),
        wire(b"\x0a\x04desk\x12\x02hi\x12\x02hi"),
        wire(b"\x0a\x04desk\x12\x01\xff"),
        wire(b"\x0a\x04desk"),
        wire(b""),
        CALL.repeat(2),
    ] {
        check(mailbox(message(&data), dispatch).await, 3).await;
    }
    assert!(
        timeout(Duration::from_millis(1), target.recv())
            .await
            .is_err()
    );
    source.send("target", "full").unwrap();
    check(mailbox(message(CALL), dispatch).await, 8).await;
    assert_eq!(target.recv().await.unwrap().body, "full");
    drop(target);
    check(mailbox(message(CALL), dispatch).await, 14).await;
}

#[tokio::test]
async fn revoked_grant_hides_a_reply_even_after_the_worker_received_the_message() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let (source, mut target) = endpoints();
    let grant = Arc::new(AtomicBool::new(true));
    let gate = grant.clone();
    let service = server(&pool)
        .export_mailbox(
            owner(),
            "desk",
            source.request_channel(&target).unwrap(),
            move |_| gate.load(Ordering::SeqCst),
        )
        .unwrap();
    let worker = async {
        let msg = timeout(Duration::from_secs(2), target.recv())
            .await
            .unwrap()
            .unwrap();
        grant.store(false, Ordering::SeqCst);
        target.reply(&msg, "PRIVATE").unwrap();
    };
    let dispatch = |r, d| service.handle_mailbox(r, d);
    let (response, ()) = tokio::join!(mailbox(message(CALL), dispatch), worker);
    check(response, 7).await;
    check(mailbox(message(CALL), dispatch).await, 7).await;
}

#[tokio::test]
async fn invalid_host_reply_does_not_expose_application_data() {
    for (json, status) in [
        (json!({"request_id":0,"reply_id":2,"body":"private"}), 13),
        (json!({"request_id":2,"reply_id":2,"body":"private"}), 13),
        (json!({"request_id":3,"reply_id":2,"body":"private"}), 13),
        (
            json!({"request_id":1,"reply_id":2,"body":"private","internal":true}),
            13,
        ),
        (
            json!({"request_id":1,"reply_id":2,"body":"x".repeat(65537)}),
            8,
        ),
    ] {
        let response = mailbox(message(CALL), |_, _| async move {
            Response::new(Full::new(Bytes::from(serde_json::to_vec(&json).unwrap())))
        })
        .await;
        check(response, status).await;
    }
}

#[tokio::test]
async fn concurrent_streams_keep_their_own_replies_in_reverse_order() {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt);
    let router = LocalRouter::new("demo").unwrap();
    let source = router.bind("source", 1).unwrap();
    let mut target = router.bind("target", 2).unwrap();
    let service = Server::new(&pool, 2, |_| Some(owner()), |_, _, _| false)
        .unwrap()
        .export_mailbox(
            owner(),
            "desk",
            source.request_channel(&target).unwrap(),
            |_| true,
        )
        .unwrap();
    let call = |text: &str| {
        let bytes = MailboxRequest {
            mailbox: "desk".into(),
            body: text.into(),
        }
        .encode_to_vec();
        mailbox(message(&wire(&bytes)), |r, d| service.handle_mailbox(r, d))
    };
    let worker = async {
        let first = target.recv().await.unwrap();
        let second = target.recv().await.unwrap();
        target.reply(&second, second.body.clone()).unwrap();
        target.reply(&first, first.body.clone()).unwrap();
    };
    let (a, b, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(biased; call("工单 A"),call("工单 B"),worker)
    })
    .await
    .unwrap();
    let a = MailboxReply::decode(&check(a, 0).await[5..]).unwrap();
    let b = MailboxReply::decode(&check(b, 0).await[5..]).unwrap();
    assert_eq!(a.body, "工单 A");
    assert_eq!(b.body, "工单 B");
    assert!(a.request_id < b.request_id && b.reply_id < a.reply_id);
}

#[path = "multiplex.rs"]
mod multiplex;
