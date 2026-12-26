use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use toma_communication::{LocalRouter, SessionAction};
use toma_core::{Error, Result};

const TTL: Duration = Duration::from_secs(5);

#[test]
fn one_live_owner_and_no_transfer_during_work() -> Result<()> {
    let router = LocalRouter::new("demo")?;
    let from = router.bind("triage", 1)?;
    let to = router.bind("expert", 1)?;
    let session = router.open_session("ticket-1", &from, |tenant, key, name, action| {
        tenant == "demo"
            && key == "ticket-1"
            && matches!(
                (name, action),
                ("triage" | "expert", SessionAction::Handle)
                    | ("triage", SessionAction::OfferTo("expert"))
                    | ("expert", SessionAction::AcceptFrom("triage"))
            )
    })?;
    assert!(matches!(
        router.open_session("ticket-1", &to, |_, _, _, _| true),
        Err(Error::Conflict)
    ));
    let id = session.offer(&from, &to, TTL)?;
    assert!(matches!(session.begin(&to), Err(Error::Denied)));
    let turn = session.begin(&from)?;
    assert!(matches!(session.begin(&from), Err(Error::Conflict)));
    assert_eq!(session.accept(&to, id), Err(Error::Conflict));
    turn.check()?;
    drop(turn);
    session.accept(&to, id)?;
    assert!(matches!(session.begin(&from), Err(Error::Denied)));
    session.begin(&to)?.check()?;
    assert_eq!(session.accept(&to, id), Err(Error::Conflict));
    assert_eq!(session.offer(&to, &from, TTL), Err(Error::Denied));
    drop(session);
    let _reopened = router.open_session("ticket-1", &to, |_, _, _, _| true)?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn withdrawal_decline_and_expiry_cannot_steal_later_offers() -> Result<()> {
    let router = LocalRouter::new("demo")?;
    let a = router.bind("a", 1)?;
    let b = router.bind("b", 1)?;
    let c = router.bind("c", 1)?;
    let session = router.open_session("s", &a, |_, _, _, _| true)?;
    assert_eq!(session.offer(&a, &a, TTL), Err(Error::Denied));
    assert_eq!(
        session.offer(&a, &b, Duration::ZERO),
        Err(Error::InvalidInput)
    );
    let id = session.offer(&a, &b, TTL)?;
    assert_eq!(session.offer(&a, &c, TTL), Err(Error::Conflict));
    assert_eq!(session.cancel_offer(&c, id), Err(Error::Denied));
    assert_eq!(session.accept(&c, id), Err(Error::Denied));
    session.cancel_offer(&b, id)?;
    assert_eq!(session.accept(&b, id), Err(Error::Conflict));
    let withdraw = session.offer(&a, &b, TTL)?;
    session.cancel_offer(&a, withdraw)?;
    let stale = session.offer(&a, &b, TTL)?;
    tokio::time::advance(TTL).await;
    assert_eq!(session.accept(&b, stale), Err(Error::Timeout));
    let next = session.offer(&a, &b, TTL)?;
    assert_eq!(session.accept(&b, stale), Err(Error::Conflict));
    assert_eq!(session.cancel_offer(&a, withdraw), Err(Error::Conflict));
    session.accept(&b, next)?;
    Ok(())
}

#[test]
fn mailbox_identity_survives_neither_rebinding_nor_a_foreign_router() -> Result<()> {
    let router = LocalRouter::new("tenant")?;
    let a = router.bind("a", 1)?;
    let b = router.bind("b", 1)?;
    let session = router.open_session("s", &a, |_, _, _, _| true)?;
    let id = session.offer(&a, &b, TTL)?;
    for tenant in ["tenant", "other"] {
        let x = LocalRouter::new(tenant)?.bind("b", 1)?;
        assert_eq!(session.accept(&x, id), Err(Error::Denied));
        assert_eq!(session.offer(&a, &x, TTL), Err(Error::Denied));
    }
    drop(b);
    let b = router.bind("b", 1)?;
    assert_eq!(session.accept(&b, id), Err(Error::Denied));
    session.cancel_offer(&a, id)?;
    let id = session.offer(&a, &b, TTL)?;
    drop(a);
    let a = router.bind("a", 1)?;
    assert!(matches!(session.begin(&a), Err(Error::Denied)));
    assert_eq!(session.accept(&b, id), Err(Error::Unavailable));
    Ok(())
}

#[test]
fn concurrent_accepts_have_exactly_one_winner() -> Result<()> {
    let router = LocalRouter::new("demo")?;
    let a = router.bind("a", 1)?;
    let b = router.bind("b", 1)?;
    let barrier = Arc::new(Barrier::new(2));
    let session = router.open_session("s", &a, move |_, _, _, action| {
        if matches!(action, SessionAction::AcceptFrom(_)) {
            barrier.wait();
        }
        true
    })?;
    let id = session.offer(&a, &b, TTL)?;
    std::thread::scope(|s| {
        let f = || session.accept(&b, id);
        let x = s.spawn(f);
        let y = s.spawn(f);
        let outcomes = [x.join().unwrap(), y.join().unwrap()];
        assert!(outcomes.contains(&Ok(())));
        assert!(outcomes.contains(&Err(Error::Conflict)));
    });
    session.begin(&b)?.check()?;
    Ok(())
}

#[test]
fn revoke_sender_or_recipient_before_accept_and_during_turn() -> Result<()> {
    let router = LocalRouter::new("demo")?;
    let a = router.bind("a", 1)?;
    let b = router.bind("b", 1)?;
    let left = Arc::new(AtomicBool::new(true));
    let right = Arc::new(AtomicBool::new(true));
    let (aa, bb) = (left.clone(), right.clone());
    let session = router.open_session("s", &a, move |_, _, actor, _| {
        if actor == "a" {
            aa.load(Ordering::Relaxed)
        } else {
            bb.load(Ordering::Relaxed)
        }
    })?;
    let id = session.offer(&a, &b, TTL)?;
    for grant in [&left, &right] {
        grant.store(false, Ordering::Relaxed);
        assert_eq!(session.accept(&b, id), Err(Error::Denied));
        grant.store(true, Ordering::Relaxed);
    }
    session.accept(&b, id)?;
    let turn = session.begin(&b)?;
    right.store(false, Ordering::Relaxed);
    assert_eq!(turn.check(), Err(Error::Denied));
    Ok(())
}
