use super::*;

fn reviewer() -> Scope {
    Scope::new("org", "lead", "review-session").unwrap()
}
fn confirm(who: &Scope, target: &RunKey, state: &LoopState, evidence: &str) -> bool {
    who == &reviewer()
        && target == &key()
        && state.phase() == LoopPhase::InFlight
        && state.revision() == 4
        && state.next_action() == Some(ActionKind::Tool)
        && matches!(state.history().last(),Some(Turn::Assistant(Reply::Call(call))) if call.id=="call-1" && call.arguments==json!({"ticket":7}))
        && evidence == "case-42"
}

async fn interrupted(db: &dyn LoopStore, p: &InstancePool<'_>) -> Result<LoopState> {
    template().pin(db).await?;
    let rev = start(db, p).await?;
    p.advance_loop(db, &key(), rev, &Cancellation::default())
        .await?;
    let ready = db.load_loop(&key()).await?.unwrap();
    db.change_loop(
        &key(),
        Some(&ready),
        LoopChange::Claim {
            max_steps: ready.max_steps(),
            expires_at_ms: ready.expires_at_ms(),
        },
    )
    .await
}

fn late_result() -> LoopChange {
    LoopChange::Append {
        turn: Turn::ToolResult {
            call_id: "call-1".into(),
            output: json!("private-reply"),
        },
        metered_input: None,
    }
}

#[tokio::test]
async fn review_is_bound_to_tenant_template_evidence_and_exact_claim() -> Result<()> {
    let db = MemoryStore::default();
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    let claimed = interrupted(&db, &p).await?;
    let original = String::from_utf8(claimed.encode()?).unwrap();
    assert!(original.contains("\"format\":1"));
    assert!(!original.contains("\"review\":"));
    let forged = LoopState::decode(&key(), original.replace("call-1", "other-id").as_bytes())?;
    let foreign = Scope::new("other", "lead", "review-session")?;
    let actor = reviewer();
    let mut malformed = actor.clone();
    malformed.session = "bad\nref".into();
    for (who, state, evidence, error) in [
        (&foreign, &claimed, "case-42", Error::Denied),
        (&malformed, &claimed, "case-42", Error::Denied),
        (&actor, &forged, "case-42", Error::Conflict),
        (&actor, &claimed, " ", Error::InvalidInput),
        (&actor, &claimed, "bad\nref", Error::InvalidInput),
    ] {
        let result = p
            .close_interrupted_loop(&db, &key(), state, who, evidence, |_, _, _, _| {
                panic!("reject before confirmation")
            })
            .await;
        assert!(matches!(result,Err(e) if e==error));
    }
    let wrong = RunKey::new(scope(), "desk", "other", "attempt-1")?;
    assert!(matches!(
        p.close_interrupted_loop(&db, &wrong, &claimed, &actor, "case-42", confirm)
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        p.close_interrupted_loop(&db, &key(), &claimed, &actor, "wrong", confirm)
            .await,
        Err(Error::Denied)
    ));
    for t in [
        AgentTemplate::new(agent(), "v1", |_, _| false)?,
        AgentTemplate::new(Agent::builder("support").build()?, "v1", |_, _| true)?,
    ] {
        assert!(matches!(
            pool(&rt, t, 8)
                .close_interrupted_loop(&db, &key(), &claimed, &actor, "case-42", confirm)
                .await,
            Err(Error::Denied)
        ));
    }
    let live = Arc::new(AtomicBool::new(true));
    let allow = live.clone();
    let changed = AgentTemplate::new(agent(), "v1", move |_, _| allow.load(Ordering::SeqCst))?;
    let result = pool(&rt, changed, 8)
        .close_interrupted_loop(&db, &key(), &claimed, &actor, "case-42", |_, _, _, _| {
            live.store(false, Ordering::SeqCst);
            true
        })
        .await;
    assert!(matches!(result, Err(Error::Denied)));
    assert!(db.load_loop(&key()).await?.unwrap() == claimed);
    let closed = p
        .close_interrupted_loop(&db, &key(), &claimed, &actor, "case-42", confirm)
        .await?;
    assert_eq!(closed.phase(), LoopPhase::Interrupted);
    assert_eq!(closed.revision(), 5);
    assert_eq!(closed.steps(), 1);
    assert!(closed.history().is_empty());
    assert!(closed.output().is_none());
    assert!(closed.next_action().is_none());
    assert!(closed.remaining_budget().is_none());
    let review = closed.interruption_review().unwrap();
    assert_eq!(review.actor, "lead");
    assert_eq!(review.evidence, "case-42");
    assert!(review.template == id());
    assert_eq!(review.claimed_revision, 4);
    assert_eq!(review.step, 2);
    assert_eq!(review.action, ActionKind::Tool);
    let text = String::from_utf8(closed.encode()?).unwrap();
    for word in [
        "private-ticket",
        "call-1",
        "Read a ticket",
        "review-session",
        "lookup",
    ] {
        assert!(!text.contains(word));
    }
    assert!(matches!(
        p.close_interrupted_loop(&db, &key(), &closed, &actor, "case-42", confirm)
            .await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        p.close_interrupted_loop(&db, &key(), &claimed, &actor, "case-42", confirm)
            .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(start(&db, &p).await, Err(Error::Conflict)));
    assert_eq!(calls.totals(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn independent_reviews_close_once_and_reopen_blocks_a_late_writer() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("interrupted.db");
    let a = SqliteStore::open(&path).await?;
    let b = SqliteStore::open(&path).await?;
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    let claimed = interrupted(&a, &p).await?;
    let (k, actor) = (key(), reviewer());
    let (x, y) = tokio::join!(
        p.close_interrupted_loop(&a, &k, &claimed, &actor, "case-42", confirm),
        p.close_interrupted_loop(&b, &k, &claimed, &actor, "case-42", confirm)
    );
    let closed = match (x, y) {
        (Ok(s), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(s)) => s,
        _ => panic!("expected a unique review"),
    };
    drop((a, b));
    let db = SqliteStore::open(&path).await?;
    assert!(db.load_loop(&k).await?.unwrap() == closed);
    assert!(matches!(
        db.change_loop(&k, Some(&claimed), late_result()).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.change_loop(&k, Some(&closed), late_result()).await,
        Err(Error::InvalidTransition)
    ));
    assert!(matches!(
        p.advance_loop(&db, &k, closed.revision(), &Cancellation::default())
            .await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(calls.totals(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn an_already_committed_receipt_cannot_be_replaced_by_review() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Counts::default().runtime();
    let p = pool(&rt, template(), 8);
    let claimed = interrupted(&db, &p).await?;
    let ready = db
        .change_loop(&key(), Some(&claimed), late_result())
        .await?;
    assert!(matches!(
        p.close_interrupted_loop(&db, &key(), &claimed, &reviewer(), "case-42", confirm)
            .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        p.close_interrupted_loop(&db, &key(), &ready, &reviewer(), "case-42", confirm)
            .await,
        Err(Error::InvalidTransition)
    ));
    assert!(db.load_loop(&key()).await?.unwrap() == ready);
    Ok(())
}

#[tokio::test]
async fn expired_claim_can_be_closed_without_executing_or_restoring_its_budget() -> Result<()> {
    let db = MemoryStore::default();
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    template().pin(&db).await?;
    start(&db, &p).await?;
    let plan = db.load_loop(&key()).await?.unwrap().plan().clone();
    let k = RunKey::new(scope(), "desk", "expired", "attempt-1")?;
    let initial = db
        .change_loop(
            &k,
            None,
            LoopChange::Create {
                plan,
                input: "sensitive".into(),
                started_at_ms: 1,
                expires_at_ms: 2,
                max_steps: 1,
            },
        )
        .await?;
    let claimed = db
        .change_loop(
            &k,
            Some(&initial),
            LoopChange::Claim {
                max_steps: 1,
                expires_at_ms: 2,
            },
        )
        .await?;
    let closed = p
        .close_interrupted_loop(&db, &k, &claimed, &reviewer(), "case-42", |_, _, s, _| {
            s.next_action() == Some(ActionKind::Model)
        })
        .await?;
    let r = closed.interruption_review().unwrap();
    assert_eq!(r.step, 1);
    assert_eq!(r.action, ActionKind::Model);
    assert_eq!(closed.steps(), 0);
    assert!(r.reviewed_at_ms > closed.expires_at_ms());
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}

#[tokio::test]
async fn review_format_rejects_reopening_bad_revision_or_restored_payloads() -> Result<()> {
    let db = MemoryStore::default();
    let rt = Counts::default().runtime();
    let p = pool(&rt, template(), 8);
    let claimed = interrupted(&db, &p).await?;
    let closed = p
        .close_interrupted_loop(&db, &key(), &claimed, &reviewer(), "case-42", confirm)
        .await?;
    let text = String::from_utf8(closed.encode()?).unwrap();
    assert!(closed == LoopState::decode(&key(), text.as_bytes())?);
    for changed in [
        text.replace("\"format\":2", "\"format\":1"),
        text.replace("Interrupted", "Ready"),
        text.replace("\"actor\":\"lead\"", "\"actor\":\"\""),
        text.replace("case-42", " "),
        text.replace("\"step\":2", "\"step\":0"),
        text.replace(
            "\"claimed_revision\":4",
            "\"claimed_revision\":18446744073709551615",
        ),
        text.replace("\"action\":\"Tool\"", "\"action\":\"Model\""),
        text.replace("\"history\":[]", "\"history\":[{\"User\":\"old\"}]"),
        text.replace("\"output\":null", "\"output\":true"),
        text.replace("\"bindings\":\"\"", "\"bindings\":\"old\""),
        text.replacen("\"version\":\"v1\"", "\"version\":\"old\"", 1),
    ] {
        assert_ne!(text, changed);
        assert!(matches!(
            LoopState::decode(&key(), changed.as_bytes()),
            Err(Error::Storage)
        ));
    }
    Ok(())
}
