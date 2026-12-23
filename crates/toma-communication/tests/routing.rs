use std::{sync::Barrier, time::Duration};
use tokio::time::{advance, timeout};
use toma_communication::LocalRouter;
use toma_core::{Error, Result};

#[tokio::test]
async fn late_reply_cannot_reach_a_rebound_address() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let a = router.bind("a", 1)?;
    let mut b = router.bind("b", 1)?;
    a.send("b", "request")?;
    let request = b.recv().await.unwrap();
    drop(a);
    let mut replacement = router.bind("a", 1)?;
    assert_eq!(b.reply(&request, "sensitive"), Err(Error::Unavailable));
    b.send("a", "fresh")?;
    assert_eq!(replacement.recv().await.unwrap().body, "fresh");
    Ok(())
}

#[tokio::test]
async fn recipient_binding_is_specific_to_mailbox_and_router() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let a = router.bind("a", 1)?;
    let mut b = router.bind("b", 1)?;
    a.send("b", "request")?;
    let request = b.recv().await.unwrap();
    let other = LocalRouter::new("tenant")?;
    let _a2 = other.bind("a", 1)?;
    let b2 = other.bind("b", 1)?;
    assert_eq!(b2.reply(&request, "cross"), Err(Error::Denied));
    drop(b);
    let rebound = router.bind("b", 1)?;
    assert_eq!(rebound.reply(&request, "stale"), Err(Error::Denied));
    Ok(())
}

#[tokio::test]
async fn modified_headers_and_response_chaining_are_denied() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let mut a = router.bind("a", 1)?;
    let mut b = router.bind("b", 1)?;
    let _c = router.bind("c", 1)?;
    let id = a.send("b", "PRIVATE")?;
    let mut request = b.recv().await.unwrap();
    assert!(!format!("{request:?}").contains("PRIVATE"));
    request.id += 10;
    assert_eq!(b.reply(&request, "mismatch"), Err(Error::Denied));
    request.id = id;
    request.from = "c".into();
    assert_eq!(b.reply(&request, "redirect"), Err(Error::Unavailable));
    request.from = "a".into();
    b.reply(&request, "valid")?;
    let mut answer = a.recv().await.unwrap();
    assert_eq!(answer.correlation_id, Some(id));
    answer.correlation_id = None;
    assert_eq!(a.reply(&answer, "loop"), Err(Error::Denied));
    Ok(())
}

#[tokio::test]
async fn full_queue_does_not_consume_response_right() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let mut a = router.bind("a", 1)?;
    let mut b = router.bind("b", 1)?;
    a.send("b", "request")?;
    let request = b.recv().await.unwrap();
    b.send("a", "block")?;
    assert_eq!(b.reply(&request, "first"), Err(Error::Full));
    a.recv().await.unwrap();
    b.reply(&request, "second")?;
    assert_eq!(a.recv().await.unwrap().body, "second");
    assert_eq!(b.reply(&request, "third"), Err(Error::Conflict));
    Ok(())
}

#[tokio::test]
async fn two_simultaneous_replies_only_enqueue_one() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let mut a = router.bind("a", 4)?;
    let mut b = router.bind("b", 1)?;
    a.send("b", "request")?;
    let request = b.recv().await.unwrap();
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let send = || {
            barrier.wait();
            b.reply(&request, "answer")
        };
        let other = scope.spawn(send);
        let result = send();
        assert!(matches!(
            (result, other.join().unwrap()),
            (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
        ));
    });
    b.send("a", "next")?;
    assert_eq!(a.recv().await.unwrap().body, "answer");
    assert_eq!(a.recv().await.unwrap().body, "next");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn expiry_applies_to_queued_messages_and_inflight_replies() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let mut a = router.bind("a", 4)?;
    let mut b = router.bind("b", 4)?;
    let ttl = Duration::from_secs(10);
    assert_eq!(
        a.send_with_ttl("b", "invalid", Duration::ZERO),
        Err(Error::InvalidInput)
    );
    a.send_with_ttl("b", "first", ttl)?;
    a.send_with_ttl("b", "second", ttl)?;
    a.send_with_ttl("b", "queued", ttl)?;
    let first = b.recv().await.unwrap();
    let second = b.recv().await.unwrap();
    advance(ttl - Duration::from_secs(1)).await;
    b.reply(&first, "queued reply")?;
    advance(Duration::from_secs(1)).await;
    assert!(second.is_expired());
    assert_eq!(b.reply(&second, "late"), Err(Error::Timeout));
    assert!(timeout(ttl, a.recv()).await.is_err());
    a.send("b", "fresh")?;
    assert_eq!(b.recv().await.unwrap().body, "fresh");
    Ok(())
}
