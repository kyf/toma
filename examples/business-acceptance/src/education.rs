use super::{Check, Fixture, runtime};
use serde_json::{Value, json};
use toma::{
    Agent, Citation, Error, EvidenceRequest, KnowledgeBase, MemoryBank, MemoryFact, MemoryKey,
    Scope,
};
use toma_storage_sqlite::SqliteStore;

pub async fn check(live: bool) -> Check<Value> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("class.db");
    let scope = Scope::new("school", "student", "lesson")?;
    let k = MemoryKey::new(scope.clone(), "study", "level")?;
    let identity = scope.clone();
    let bank = MemoryBank::new(move |key, _| {
        key.scope() == &identity && key.purpose() == "study" && key.name() == "level"
    })
    .with_clock(|| Ok(100));
    let revision = {
        let db = SqliteStore::open(&path).await?;
        bank.remember(
            &db,
            &k,
            0,
            MemoryFact {
                source: "test".into(),
                version: "v1".into(),
                text: "beginner".into(),
                expires_at_ms: 500,
            },
        )
        .await?
    };
    let db = SqliteStore::open(&path).await?;
    let mut kb = KnowledgeBase::new(|who, p, c| {
        who.subject == "student" && p == "study" && c.version == "v2"
    });
    let citation = |version: &str| Citation {
        source: "science".into(),
        version: version.into(),
        fragment: "water".into(),
    };
    let passage = "Evaporation turns liquid into gas.";
    kb.insert(
        &scope,
        "study",
        citation("v1"),
        "Evaporation: obsolete material",
    )?;
    kb.insert(&scope, "study", citation("v2"), passage)?;
    let hits = kb.search(&scope, "study", "evaporation", 4, 1024)?;
    let request = EvidenceRequest::new(&hits)
        .with_memory(&bank, &db, std::slice::from_ref(&k))?
        .prepare(&scope, "study", "What is evaporation?", 2048)
        .await?;
    let input = request.input(&scope, "study").await?;
    assert!(input.contains("beginner") && input.contains(passage) && !input.contains("obsolete"));
    let agent = Agent::builder("tutor")
        .instructions(
            "Select the one relevant source from evidence. Return an array with its citation only.",
        )
        .output("source")
        .build()?;
    let prepare = |real, version: &str| -> Check<toma::Runtime> {
        Ok(runtime(real, Fixture::Text(json!([citation(version)])))?
            .output::<Vec<Citation>, _>("source", |_, refs| refs.len() == 1)?)
    };
    let stale = prepare(false, "v1")?
        .run(&agent, &scope, input)
        .await
        .output?;
    let stale: Vec<Citation> = serde_json::from_value(stale)?;
    assert!(request.verify(&scope, "study", &stale).await.is_err());
    let selected = prepare(live, "v2")?
        .run(&agent, &scope, input)
        .await
        .output?;
    let refs: Vec<Citation> = serde_json::from_value(selected)?;
    let resolved = request.verify(&scope, "study", &refs).await?;
    if resolved.len() != 1 || resolved[0].text != passage {
        return Err(Error::InvalidOutput.into());
    }
    let other = Scope::new("other", "student", "lesson")?;
    assert!(request.verify(&other, "study", &refs).await.is_err());
    bank.forget(&db, &k, revision).await?;
    assert!(matches!(
        request.verify(&scope, "study", &refs).await,
        Err(Error::Conflict)
    ));
    Ok(
        json!({"domain":"education","citation":refs[0],"stale_denied":true,"cross_tenant_denied":true,"withdrawn_memory_denied":true}),
    )
}
