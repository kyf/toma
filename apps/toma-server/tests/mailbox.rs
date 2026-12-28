use bytes::Bytes;
use http::{Request, Response, header};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::{Instant, timeout};
use toma::{
    communication::{LocalRouter, Mailbox},
    *,
};
use toma_mock::Echo;
use toma_server::Server;

fn owner() -> Scope {
    Scope::new("org", "alice", "s").unwrap()
}
fn endpoints() -> Result<(Mailbox, Mailbox)> {
    let router = LocalRouter::new("org")?;
    Ok((router.bind("portal", 1)?, router.bind("worker", 1)?))
}
fn pool(rt: &Runtime) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(10),
        },
    )
}
fn server<'a>(pool: &'a InstancePool<'a>) -> Result<Server<'a>> {
    Server::new(
        pool,
        1,
        |token| match token {
            "fixture" => Some(owner()),
            "other" => Scope::new("org", "bob", "s").ok(),
            "foreign" => Scope::new("other", "alice", "s").ok(),
            "session" => Scope::new("org", "alice", "t").ok(),
            _ => None,
        },
        |_, _, _| false,
    )
}
fn request(token: &str, body: Value) -> Request<Full<Bytes>> {
    Request::post("/v1/mailbox/request")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(serde_json::to_vec(&body).unwrap().into()))
        .unwrap()
}
fn query() -> Value {
    json!({"mailbox":"help","body":"工单"})
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

async fn read(r: Response<Full<Bytes>>, status: u16) -> Value {
    assert_eq!(r.status(), status);
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    let v: Value =
        serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    if status != 200 {
        assert_eq!(v, json!({"error":status}));
    }
    v
}

#[tokio::test(start_paused = true)]
async fn route_and_alias_pin_full_scope_and_never_take_identity_from_body() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let (host, mut desk) = endpoints()?;
    let channel = host.request_channel(&desk)?;
    assert!(matches!(
        server(&pool)?.export_mailbox(
            Scope::new("other", "alice", "s")?,
            "help",
            channel.clone(),
            |_| true
        ),
        Err(Error::Denied)
    ));
    assert!(
        server(&pool)?
            .export_mailbox(owner(), "bad/name", channel.clone(), |_| true)
            .is_err()
    );
    let base = server(&pool)?;
    read(
        base.handle_mailbox(request("fixture", query()), deadline())
            .await,
        403,
    )
    .await;
    let service = base.export_mailbox(owner(), "help", channel.clone(), |s| *s == owner())?;
    read(service.handle(request("fixture", query())).await, 404).await;
    for (token, status) in [
        ("bad", 401),
        ("other", 403),
        ("foreign", 403),
        ("session", 403),
    ] {
        read(
            service
                .handle_mailbox(request(token, query()), deadline())
                .await,
            status,
        )
        .await;
    }
    let mut repeated = request("fixture", query());
    repeated
        .headers_mut()
        .append(header::AUTHORIZATION, "Bearer fixture".parse().unwrap());
    read(service.handle_mailbox(repeated, deadline()).await, 401).await;
    for (body, status) in [
        (json!({"mailbox":"worker","body":"data"}), 403),
        (json!({"mailbox":"help","body":" "}), 400),
        (json!({"mailbox":"help","body":"data","from":"admin"}), 400),
        (json!({"mailbox":"help","body":"data","request_id":1}), 400),
    ] {
        read(
            service
                .handle_mailbox(request("fixture", body), deadline())
                .await,
            status,
        )
        .await;
    }
    assert!(
        timeout(Duration::from_millis(1), desk.recv())
            .await
            .is_err()
    );
    assert!(
        service
            .export_mailbox(owner(), "help", channel, |_| true)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn shared_slot_and_correlated_response() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let (host, mut desk) = endpoints()?;
    let service =
        server(&pool)?.export_mailbox(owner(), "help", host.request_channel(&desk)?, |_| true)?;
    let work = async {
        let msg = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (&*msg.tenant, &*msg.from, &*msg.to, &*msg.body),
            ("org", "portal", "worker", "工单")
        );
        let mut run = request("fixture", json!({}));
        *run.uri_mut() = "/v1/runs".parse().unwrap();
        read(service.handle(run).await, 429).await;
        let id = desk.reply(&msg, "已处理").unwrap();
        assert_eq!(desk.reply(&msg, "extra"), Err(Error::Conflict));
        (msg.id, id)
    };
    let (response, (request_id, reply_id)) = tokio::join!(
        service.handle_mailbox(request("fixture", query()), deadline()),
        work
    );
    assert_eq!(
        read(response, 200).await,
        json!({"body":"已处理","request_id":request_id,"reply_id":reply_id})
    );
    read(
        service
            .handle_mailbox(request("bad", query()), deadline())
            .await,
        401,
    )
    .await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn full_inbox_deadline_and_reset_release_the_server_slot() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let (host, mut desk) = endpoints()?;
    let service =
        server(&pool)?.export_mailbox(owner(), "help", host.request_channel(&desk)?, |_| true)?;
    host.send("worker", "busy")?;
    read(
        service
            .handle_mailbox(request("fixture", query()), deadline())
            .await,
        429,
    )
    .await;
    assert_eq!(
        timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap()
            .body,
        "busy"
    );
    let due = deadline();
    let delayed = async {
        let item = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.expires_at(), Some(due));
        tokio::time::sleep_until(due).await;
        assert_eq!(desk.reply(&item, "late"), Err(Error::Timeout));
    };
    let (result, ()) = tokio::join!(
        service.handle_mailbox(request("fixture", query()), due),
        delayed
    );
    read(result, 504).await;
    let waiting = tokio::select! {biased;
        _ = service.handle_mailbox(request("fixture",query()),deadline()) => panic!("unexpected response"),
        m = desk.recv() => m.unwrap()
    };
    assert!(waiting.is_cancelled());
    assert_eq!(desk.reply(&waiting, "late"), Err(Error::Unavailable));
    read(
        service
            .handle_mailbox(request("bad", query()), deadline())
            .await,
        401,
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn changed_identity_or_revoked_mailbox_grant_withholds_the_reply() -> Result<()> {
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let (host, mut desk) = endpoints()?;
    for change_identity in [true, false] {
        let gate = Arc::new(AtomicBool::new(true));
        let identity = gate.clone();
        let access = gate.clone();
        let service = Server::new(
            &pool,
            1,
            move |_| {
                if change_identity && !identity.load(Ordering::SeqCst) {
                    Scope::new("org", "alice", "new").ok()
                } else {
                    Some(owner())
                }
            },
            |_, _, _| false,
        )?
        .export_mailbox(owner(), "help", host.request_channel(&desk)?, move |_| {
            change_identity || access.load(Ordering::SeqCst)
        })?;
        let revoke = async {
            let msg = timeout(Duration::from_secs(3), desk.recv())
                .await
                .unwrap()
                .unwrap();
            gate.store(false, Ordering::SeqCst);
            desk.reply(&msg, "PRIVATE").unwrap();
        };
        let (response, ()) = tokio::join!(
            service.handle_mailbox(request("fixture", query()), deadline()),
            revoke
        );
        read(response, 403).await;
    }
    Ok(())
}

#[tokio::test]
async fn expired_or_unverified_request_never_polls_private_body() -> Result<()> {
    struct Private;
    impl http_body::Body for Private {
        type Data = Bytes;
        type Error = std::convert::Infallible;
        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<std::result::Result<http_body::Frame<Bytes>, Self::Error>>>
        {
            panic!("unexpected read")
        }
    }
    let rt = Runtime::new(Echo);
    let pool = pool(&rt)?;
    let service = server(&pool)?;
    for (token, due, code) in [("bad", deadline(), 401), ("fixture", Instant::now(), 504)] {
        let req = request(token, query()).map(|_| Private);
        read(service.handle_mailbox(req, due).await, code).await;
    }
    Ok(())
}
