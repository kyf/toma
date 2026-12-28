use std::time::Duration;
use tokio::time::{Instant, timeout};
use toma_communication::{LocalRouter, Mailbox};
use toma_core::{Error, Result};

fn pair() -> Result<(Mailbox, Mailbox)> {
    let router = LocalRouter::new("org")?;
    Ok((router.bind("host", 1)?, router.bind("desk", 2)?))
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

#[tokio::test]
async fn reverse_replies_are_correlated_and_never_consume_normal_mail() -> Result<()> {
    let (mut host, mut desk) = pair()?;
    let channel = host.request_channel(&desk)?;
    desk.send("host", "ordinary")?;
    let worker = async {
        let a = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        let b = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(a.body, "a");
        assert_eq!(b.body, "b");
        let second = desk.reply(&b, "second")?;
        assert_eq!(desk.reply(&b, "extra"), Err(Error::Conflict));
        let first = desk.reply(&a, "first")?;
        Ok::<_, Error>((a.id, b.id, first, second))
    };
    let (a, b, ids) = tokio::join!(biased;
        channel.request("a".into(),deadline()),
        channel.request("b".into(),deadline()),
        worker
    );
    let (a, b) = (a?, b?);
    assert_eq!((a.request_id, b.request_id, a.reply_id, b.reply_id), ids?);
    assert_eq!((a.body.as_str(), b.body.as_str()), ("first", "second"));
    assert_eq!(host.recv().await.unwrap().body, "ordinary");
    Ok(())
}

#[tokio::test]
async fn rejected_changes_do_not_consume_the_reply() -> Result<()> {
    let (host, mut desk) = pair()?;
    let channel = host.request_channel(&desk)?;
    let worker = async {
        let mut msg = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(host.reply(&msg, "wrong"), Err(Error::Denied));
        msg.from = "someone".into();
        assert_eq!(desk.reply(&msg, "wrong"), Err(Error::Denied));
        msg.from = "host".into();
        msg.id += 1;
        assert_eq!(desk.reply(&msg, "wrong"), Err(Error::Denied));
        msg.id -= 1;
        assert_eq!(
            desk.reply(&msg, "x".repeat(65_537)),
            Err(Error::InvalidInput)
        );
        desk.reply(&msg, "yes").unwrap();
    };
    let (response, ()) = tokio::join!(channel.request("one".into(), deadline()), worker);
    assert_eq!(response?.body, "yes");
    assert!(matches!(
        channel.request("x".repeat(65_537), deadline()).await,
        Err(Error::InvalidInput)
    ));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn full_queue_and_expiry_leave_no_late_delivery() -> Result<()> {
    let (host, mut desk) = pair()?;
    let channel = host.request_channel(&desk)?;
    host.send("desk", "unrelated")?;
    let first = channel.request("expired".into(), deadline());
    let other = async {
        assert!(matches!(
            channel.request("overflow".into(), deadline()).await,
            Err(Error::Full)
        ));
    };
    let (expired, ()) = tokio::join!(biased; first, other);
    assert!(matches!(expired, Err(Error::Timeout)));
    assert_eq!(
        timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap()
            .body,
        "unrelated"
    );
    assert!(
        timeout(Duration::from_millis(1), desk.recv())
            .await
            .is_err()
    );
    let due = deadline();
    let worker = async {
        let msg = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(msg.expires_at(), Some(due));
        tokio::time::sleep_until(due).await;
        assert_eq!(desk.reply(&msg, "late"), Err(Error::Timeout));
    };
    let (expired, ()) = tokio::join!(channel.request("sent".into(), due), worker);
    assert!(matches!(expired, Err(Error::Timeout)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancelled_before_or_after_receiving_never_leaks_into_another_call() -> Result<()> {
    let (host, mut desk) = pair()?;
    let channel = host.request_channel(&desk)?;
    tokio::select! { biased;
        _ = channel.request("abandoned".into(),deadline()) => panic!("unexpected reply"),
        _ = std::future::ready(()) => {}
    }
    let taken = tokio::select! { biased;
        _ = channel.request("taken".into(),deadline()) => panic!("unexpected reply"),
        msg = desk.recv() => msg.unwrap(),
    };
    assert_eq!(taken.body, "taken");
    assert!(taken.is_cancelled());
    assert_eq!(desk.reply(&taken, "late"), Err(Error::Unavailable));
    let worker = async {
        let msg = timeout(Duration::from_secs(3), desk.recv())
            .await
            .unwrap()
            .unwrap();
        desk.reply(&msg, "fresh").unwrap();
    };
    let (reply, ()) = tokio::join!(channel.request("new".into(), deadline()), worker);
    assert_eq!(reply?.body, "fresh");
    Ok(())
}

#[tokio::test]
async fn replaced_endpoints_and_cross_router_binding_fail_closed() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let host = router.bind("host", 1)?;
    let desk = router.bind("desk", 1)?;
    let another = LocalRouter::new("org")?.bind("desk", 1)?;
    assert!(matches!(host.request_channel(&another), Err(Error::Denied)));
    let channel = host.request_channel(&desk)?;
    drop(desk);
    let mut new = router.bind("desk", 1)?;
    assert!(matches!(
        channel.request("stale".into(), deadline()).await,
        Err(Error::Unavailable)
    ));
    let channel = host.request_channel(&new)?;
    let worker = async {
        let msg = timeout(Duration::from_secs(3), new.recv())
            .await
            .unwrap()
            .unwrap();
        drop(host);
        let _replacement = router.bind("host", 1).unwrap();
        assert_eq!(new.reply(&msg, "private"), Err(Error::Unavailable));
    };
    let (result, ()) = tokio::join!(channel.request("before".into(), deadline()), worker);
    assert!(matches!(result, Err(Error::Unavailable)));
    assert!(matches!(
        channel.request("after".into(), deadline()).await,
        Err(Error::Unavailable)
    ));
    Ok(())
}
