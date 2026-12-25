use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use toma::*;
use toma_mock::Echo;
use toma_storage_memory::MemoryStore;

fn scope() -> Scope {
    Scope::new("private-school", "private-user", "private-session").unwrap()
}
fn id(fragment: &str) -> Citation {
    Citation {
        source: "book".into(),
        version: "v1".into(),
        fragment: fragment.into(),
    }
}
fn hits() -> Retrieval {
    let mut kb = KnowledgeBase::new(|_, _, _| true);
    kb.insert(&scope(), "learn", id("a"), "water: \"水\"\nliquid")
        .unwrap();
    kb.insert(&scope(), "learn", id("b"), "water \\ ice")
        .unwrap();
    kb.search(&scope(), "learn", "water", 8, 1024).unwrap()
}
fn fact(text: &str) -> MemoryFact {
    MemoryFact {
        source: "assessment".into(),
        version: "v3".into(),
        expires_at_ms: 500,
        text: text.into(),
    }
}
fn key() -> MemoryKey {
    MemoryKey::new(scope(), "learn", "private-slot").unwrap()
}
fn bank() -> MemoryBank {
    MemoryBank::new(|_, _| true).with_clock(|| Ok(100))
}

#[tokio::test]
async fn exact_wire_budget_keeps_the_question_and_only_complete_ranked_evidence() -> Result<()> {
    let scope = scope();
    let result = hits();
    let question = "水?\n\"Explain\"";
    let all = EvidenceRequest::new(&result)
        .prepare(&scope, "learn", question, 65536)
        .await?;
    let json = all.input(&scope, "learn").await?;
    let value: Value = serde_json::from_str(json).unwrap();
    assert_eq!(value["question"], question);
    assert_eq!(value["knowledge"].as_array().unwrap().len(), 2);
    let exact = EvidenceRequest::new(&result)
        .prepare(&scope, "learn", question, json.len())
        .await?;
    assert_eq!(exact.input(&scope, "learn").await?, json);
    let narrow = EvidenceRequest::new(&result)
        .prepare(&scope, "learn", question, json.len() - 1)
        .await?;
    let compact: Value = serde_json::from_str(narrow.input(&scope, "learn").await?).unwrap();
    assert_eq!(compact["knowledge"], json!([value["knowledge"][0]]));
    assert!(matches!(
        narrow.verify(&scope, "learn", &[id("b")]).await,
        Err(Error::InvalidOutput)
    ));
    assert_eq!(
        narrow.verify(&scope, "learn", &[id("a")]).await?[0].text,
        "water: \"水\"\nliquid"
    );
    let only = json!({"question":question,"knowledge":[],"memory":[]})
        .to_string()
        .len();
    let minimum = EvidenceRequest::new(&result)
        .prepare(&scope, "learn", question, only)
        .await?;
    assert_eq!(minimum.input(&scope, "learn").await?.len(), only);
    assert!(matches!(
        EvidenceRequest::new(&result)
            .prepare(&scope, "learn", question, only - 1)
            .await,
        Err(Error::ContextLimit)
    ));
    Ok(())
}

#[tokio::test]
async fn host_order_and_exact_projection_exclude_private_keys_and_omitted_facts() -> Result<()> {
    let store = MemoryStore::default();
    let b = bank();
    let keys = [key(), MemoryKey::new(scope(), "learn", "private-two")?];
    b.remember(&store, &keys[0], 0, fact("basic")).await?;
    b.remember(&store, &keys[1], 0, fact("ice\t雪")).await?;
    let found = hits();
    let prepare = || EvidenceRequest::new(&found).with_memory(&b, &store, &keys);
    let packet = prepare()?.prepare(&scope(), "learn", "quiz", 4096).await?;
    let input = packet.input(&scope(), "learn").await?;
    assert!(!input.contains("private-"));
    let value: Value = serde_json::from_str(input).unwrap();
    assert_eq!(
        value["memory"],
        json!([
            {"source":"assessment","version":"v3","revision":1,"text":"basic"},
            {"source":"assessment","version":"v3","revision":1,"text":"ice\t雪"}
        ])
    );
    let trimmed = prepare()?
        .prepare(&scope(), "learn", "quiz", input.len() - 1)
        .await?;
    let compact: Value = serde_json::from_str(trimmed.input(&scope(), "learn").await?).unwrap();
    assert_eq!(compact["memory"], json!([value["memory"][0]]));
    assert_eq!(compact["knowledge"], value["knowledge"]);
    b.forget(&store, &keys[1], 1).await?;
    assert!(matches!(
        packet.verify(&scope(), "learn", &[id("a")]).await,
        Err(Error::Conflict)
    ));
    trimmed.verify(&scope(), "learn", &[id("a")]).await?;
    Ok(())
}

#[tokio::test]
async fn change_expiry_or_permission_loss_invalidates_the_prepared_answer() -> Result<()> {
    let store = MemoryStore::default();
    let keys = [key()];
    let clock = Arc::new(AtomicU64::new(100));
    let enabled = Arc::new(AtomicBool::new(true));
    let (time, auth) = (clock.clone(), enabled.clone());
    let b = MemoryBank::new(move |_, _| auth.load(Ordering::SeqCst))
        .with_clock(move || Ok(time.load(Ordering::SeqCst)));
    b.remember(&store, &keys[0], 0, fact("basic")).await?;
    let found = hits();
    let packet = EvidenceRequest::new(&found)
        .with_memory(&b, &store, &keys)?
        .prepare(&scope(), "learn", "quiz", 4096)
        .await?;
    packet.input(&scope(), "learn").await?;
    enabled.store(false, Ordering::SeqCst);
    assert!(matches!(
        packet.verify(&scope(), "learn", &[id("a")]).await,
        Err(Error::Denied)
    ));
    enabled.store(true, Ordering::SeqCst);
    // Even identical text under a different revision invalidates a prior answer.
    b.remember(&store, &keys[0], 1, fact("basic")).await?;
    assert_eq!(packet.input(&scope(), "learn").await, Err(Error::Conflict));
    let fresh = EvidenceRequest::new(&found)
        .with_memory(&b, &store, &keys)?
        .prepare(&scope(), "learn", "quiz", 4096)
        .await?;
    fresh.input(&scope(), "learn").await?;
    clock.store(500, Ordering::SeqCst);
    assert!(matches!(
        fresh.verify(&scope(), "learn", &[id("a")]).await,
        Err(Error::Conflict)
    ));
    let expired = EvidenceRequest::new(&found)
        .with_memory(&b, &store, &keys)?
        .prepare(&scope(), "learn", "quiz", 4096)
        .await?;
    assert!(!expired.input(&scope(), "learn").await?.contains("basic"));
    Ok(())
}

#[tokio::test]
async fn check_first_deadline_again_after_later_policy_checks() -> Result<()> {
    let store = MemoryStore::default();
    let keys = [key(), MemoryKey::new(scope(), "learn", "second")?];
    let clock = Arc::new(AtomicU64::new(100));
    let advance = Arc::new(AtomicBool::new(false));
    let (time, current, gate) = (clock.clone(), clock.clone(), advance.clone());
    let b = MemoryBank::new(move |k, action| {
        if k.name() == "second"
            && matches!(action, MemoryAccess::Disclose(_))
            && gate.load(Ordering::SeqCst)
        {
            time.store(500, Ordering::SeqCst);
        }
        true
    })
    .with_clock(move || Ok(current.load(Ordering::SeqCst)));
    b.remember(&store, &keys[0], 0, fact("basic")).await?;
    b.remember(
        &store,
        &keys[1],
        0,
        MemoryFact {
            expires_at_ms: 900,
            ..fact("long")
        },
    )
    .await?;
    let found = hits();
    let packet = EvidenceRequest::new(&found)
        .with_memory(&b, &store, &keys)?
        .prepare(&scope(), "learn", "quiz", 4096)
        .await?;
    advance.store(true, Ordering::SeqCst);
    assert_eq!(packet.input(&scope(), "learn").await, Err(Error::Conflict));
    Ok(())
}

#[tokio::test]
async fn scope_and_purpose_are_checked_for_every_source_and_at_delivery() -> Result<()> {
    let store = MemoryStore::default();
    let b = bank();
    let other = Scope::new("private-school", "another", "private-session")?;
    let live = Arc::new(AtomicBool::new(true));
    let access = live.clone();
    let mut kb = KnowledgeBase::new(move |_, _, _| access.load(Ordering::SeqCst));
    kb.insert(&scope(), "learn", id("a"), "water")?;
    let result = kb.search(&scope(), "learn", "water", 2, 128)?;
    for key in [
        MemoryKey::new(other.clone(), "learn", "level")?,
        MemoryKey::new(scope(), "exam", "level")?,
    ] {
        assert!(matches!(
            EvidenceRequest::new(&result)
                .with_memory(&b, &store, &[key])?
                .prepare(&scope(), "learn", "quiz", 512)
                .await,
            Err(Error::Denied)
        ));
    }
    let packet = EvidenceRequest::new(&result)
        .prepare(&scope(), "learn", "quiz", 512)
        .await?;
    assert_eq!(packet.input(&other, "learn").await, Err(Error::Denied));
    assert!(matches!(
        packet.verify(&scope(), "exam", &[id("a")]).await,
        Err(Error::Denied)
    ));
    live.store(false, Ordering::SeqCst);
    assert_eq!(packet.input(&scope(), "learn").await, Err(Error::Denied));
    assert!(matches!(
        packet.verify(&scope(), "learn", &[id("a")]).await,
        Err(Error::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn invalid_limits_and_repeated_keys_reject_before_model_use() -> Result<()> {
    let store = MemoryStore::default();
    let b = bank();
    let found = hits();
    let many: Vec<_> = (0..17)
        .map(|n| MemoryKey::new(scope(), "learn", &n.to_string()).unwrap())
        .collect();
    for keys in [vec![], vec![key(), key()], many] {
        assert!(matches!(
            EvidenceRequest::new(&found).with_memory(&b, &store, &keys),
            Err(Error::InvalidInput)
        ));
    }
    for (question, limit) in [("", 1), ("  ", 10), ("a", 0), ("a", 65537)] {
        assert!(matches!(
            EvidenceRequest::new(&found)
                .prepare(&scope(), "learn", question, limit)
                .await,
            Err(Error::InvalidInput)
        ));
    }
    let packet = EvidenceRequest::new(&found)
        .prepare(&scope(), "learn", "quiz", 512)
        .await?;
    let input = packet.input(&scope(), "learn").await?;
    let agent = Agent::builder("tutor")
        .max_context_bytes(input.len())
        .build()?;
    assert_eq!(
        Runtime::new(Echo).run(&agent, &scope(), input).await.output,
        Err(Error::ContextLimit)
    );
    let agent = Agent::builder("tutor").max_context_bytes(2048).build()?;
    assert_eq!(
        Runtime::new(Echo).run(&agent, &scope(), input).await.output,
        Ok(json!(input))
    );
    Ok(())
}
