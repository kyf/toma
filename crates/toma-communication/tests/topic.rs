use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use toma_communication::{LocalRouter, TopicAction};
use toma_core::{Error, Result};

const TTL: Duration = Duration::from_secs(2);

#[tokio::test]
async fn role_checked_live_fan_out_and_unsubscribe() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let source = router.bind("source", 1)?;
    let a = router.bind("a", 1)?;
    let b = router.bind("b", 1)?;
    let topic = router.topic("tickets", 2, |tenant, topic, who, action| {
        tenant == "org"
            && topic == "tickets"
            && matches!(
                (who, action),
                ("source", TopicAction::Publish) | ("a" | "b", TopicAction::Subscribe)
            )
    })?;
    assert!(matches!(topic.subscribe(&source), Err(Error::Denied)));
    assert_eq!(topic.publish(&a, "no", TTL), Err(Error::Denied));
    assert_eq!(topic.publish(&source, "no", TTL), Err(Error::Unavailable));
    let mut left = topic.subscribe(&a)?;
    let first = topic.publish(&source, "first", TTL)?;
    let mut right = topic.subscribe(&b)?;
    let id = topic.publish(&source, "second", TTL)?;
    assert_eq!(left.recv().await?.id, first);
    for received in [left.recv().await?, right.recv().await?] {
        assert_eq!(received.id, id);
        assert_eq!(received.topic, "tickets");
        assert_eq!(received.publisher, "source");
        assert_eq!(&*received.body, "second");
    }
    drop(left);
    drop(right);
    assert_eq!(topic.publish(&source, "no", TTL), Err(Error::Unavailable));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn subscriber_lag_is_local_and_expiry_hides_payload() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let actor = router.bind("a", 1)?;
    let topic = router.topic("alerts", 1, |_, _, _, _| true)?;
    let mut fast = topic.subscribe(&actor)?;
    let mut slow = topic.subscribe(&actor)?;
    for text in ["a", "b"] {
        let id = topic.publish(&actor, text, TTL)?;
        assert_eq!(fast.recv().await?.id, id);
    }
    assert!(matches!(slow.recv().await, Err(Error::Full)));
    assert_eq!(&*slow.recv().await?.body, "b");
    topic.publish(&actor, "expired", TTL)?;
    tokio::time::advance(TTL).await;
    assert!(matches!(fast.recv().await, Err(Error::Timeout)));
    Ok(())
}

#[tokio::test]
async fn waiting_receiver_loses_backlog_when_access_is_revoked() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let a = router.bind("a", 1)?;
    let permitted = Arc::new(AtomicBool::new(true));
    let acl = permitted.clone();
    let topic = router.topic("alerts", 4, move |_, _, _, action| {
        action == TopicAction::Publish || acl.load(Ordering::Relaxed)
    })?;
    let mut sub = topic.subscribe(&a)?;
    let (received, ()) = tokio::join!(biased;
    sub.recv(),
    async {
        permitted.store(false,Ordering::Relaxed);
        topic.publish(&a,"secret",TTL).unwrap();
        topic.publish(&a,"queued",TTL).unwrap();
    });
    assert!(matches!(received, Err(Error::Denied)));
    permitted.store(true, Ordering::Relaxed);
    assert!(matches!(sub.recv().await, Err(Error::Unavailable)));
    let mut fresh = topic.subscribe(&a)?;
    let next = topic.publish(&a, "fresh", TTL)?;
    assert_eq!(fresh.recv().await?.id, next);
    Ok(())
}

#[tokio::test]
async fn queued_publisher_must_still_have_the_same_identity_and_grant() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let a = router.bind("a", 1)?;
    let source = router.bind("source", 1)?;
    let permitted = Arc::new(AtomicBool::new(true));
    let acl = permitted.clone();
    let topic = router.topic("alerts", 4, move |_, _, _, action| {
        action == TopicAction::Subscribe || acl.load(Ordering::Relaxed)
    })?;
    let mut sub = topic.subscribe(&a)?;
    topic.publish(&source, "private", TTL)?;
    permitted.store(false, Ordering::Relaxed);
    assert!(matches!(sub.recv().await, Err(Error::Denied)));
    permitted.store(true, Ordering::Relaxed);
    topic.publish(&source, "private", TTL)?;
    drop(source);
    let source = router.bind("source", 1)?;
    assert!(matches!(sub.recv().await, Err(Error::Unavailable)));
    let fresh = topic.publish(&source, "fresh", TTL)?;
    assert_eq!(sub.recv().await?.id, fresh);
    Ok(())
}

#[test]
fn same_label_different_router_or_topic_grants_no_access() -> Result<()> {
    let router = LocalRouter::new("org")?;
    let actor = router.bind("a", 1)?;
    for size in [0, 3, 8192] {
        assert!(matches!(
            router.topic("alerts", size, |_, _, _, _| true),
            Err(Error::InvalidInput)
        ));
    }
    let topic = router.topic("alerts", 4, |_, _, _, _| true)?;
    let _sub = topic.subscribe(&actor)?;
    let isolated = router.topic("alerts", 4, |_, _, _, _| true)?;
    assert_eq!(isolated.publish(&actor, "x", TTL), Err(Error::Unavailable));
    for tenant in ["org", "other"] {
        let foreign = LocalRouter::new(tenant)?.bind("a", 1)?;
        assert_eq!(topic.publish(&foreign, "x", TTL), Err(Error::Denied));
        assert!(matches!(topic.subscribe(&foreign), Err(Error::Denied)));
    }
    assert_eq!(
        topic.publish(&actor, "x", Duration::ZERO),
        Err(Error::InvalidInput)
    );
    assert_eq!(
        topic.publish(&actor, &"x".repeat(65537), TTL),
        Err(Error::InvalidInput)
    );
    Ok(())
}
