use toma::{
    Citation, Error, EvidenceRequest, KnowledgeBase, MemoryAccess, MemoryBank, MemoryFact,
    MemoryKey, Scope,
};
use toma_storage_sqlite::SqliteStore;

fn assessment(level: &str, version: &str) -> MemoryFact {
    MemoryFact {
        source: "quiz".into(),
        version: version.into(),
        text: level.into(),
        expires_at_ms: 1_000,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("study.db");
    let scope = Scope::new("academy", "learner", "term-1")?;
    let key = MemoryKey::new(scope.clone(), "review", "lesson-level")?;
    let bank = MemoryBank::new(move |k, access| {
        if k.scope() != &scope || k.purpose() != "review" || k.name() != "lesson-level" {
            return false;
        }
        match access {
            MemoryAccess::Save { fact, .. } | MemoryAccess::Disclose(fact) => {
                fact.source == "quiz" && matches!(fact.text.as_str(), "basic" | "advanced")
            }
            MemoryAccess::Read | MemoryAccess::Forget { .. } => true,
        }
    })
    .with_clock(|| Ok(100)); // Simulated time for this offline sample.
    {
        let db = SqliteStore::open(&path).await?;
        bank.remember(&db, &key, 0, assessment("basic", "v1"))
            .await?;
    }
    let db = SqliteStore::open(&path).await?;
    let initial = bank.recall(&db, &key).await?;
    assert_eq!(initial.fact.ok_or(Error::Storage)?.text, "basic");
    let corrected = bank
        .remember(&db, &key, initial.revision, assessment("advanced", "v2"))
        .await?;
    assert_eq!(
        bank.recall(&db, &key)
            .await?
            .fact
            .ok_or(Error::Storage)?
            .text,
        "advanced"
    );
    let mut lessons =
        KnowledgeBase::new(|_, purpose, c| purpose == "review" && c.source == "physics");
    let citation = Citation {
        source: "physics".into(),
        version: "v2".into(),
        fragment: "water".into(),
    };
    lessons.insert(
        key.scope(),
        "review",
        citation.clone(),
        "Evaporation turns liquid into gas.",
    )?;
    let hits = lessons.search(key.scope(), "review", "evaporation", 4, 256)?;
    let request = EvidenceRequest::new(&hits)
        .with_memory(&bank, &db, std::slice::from_ref(&key))?
        .prepare(key.scope(), "review", "Explain evaporation", 512)
        .await?;
    let input = request.input(key.scope(), "review").await?;
    assert!(input.contains("advanced") && input.contains("Evaporation"));
    request
        .verify(key.scope(), "review", std::slice::from_ref(&citation))
        .await?;
    let deleted = bank.forget(&db, &key, corrected).await?;
    assert!(matches!(
        request.verify(key.scope(), "review", &[citation]).await,
        Err(Error::Conflict)
    ));
    drop(request);
    drop(db);

    let db = SqliteStore::open(&path).await?;
    let retired = bank.recall(&db, &key).await?;
    assert!(retired.fact.is_none());
    assert_eq!(retired.revision, deleted);
    let late = bank
        .remember(&db, &key, initial.revision, assessment("basic", "v1"))
        .await;
    let stale_rejected = matches!(late, Err(Error::Conflict));
    println!("corrected={corrected} deleted={deleted} stale_rejected={stale_rejected}");
    Ok(())
}
