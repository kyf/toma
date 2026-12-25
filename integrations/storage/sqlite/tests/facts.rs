use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tempfile::tempdir;
use toma::*;
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn scope() -> Scope {
    Scope::new("academy", "learner", "term-1").unwrap()
}

fn key() -> MemoryKey {
    MemoryKey::new(scope(), "study", "level").unwrap()
}

fn fact(text: &str) -> MemoryFact {
    MemoryFact {
        source: "private-assessment".into(),
        version: "private-version".into(),
        text: text.into(),
        expires_at_ms: 200,
    }
}

fn bank() -> MemoryBank {
    MemoryBank::new(|_, _| true).with_clock(|| Ok(100))
}

async fn contract(store: &dyn FactStore) -> Result<()> {
    let b = bank();
    let k = key();
    let empty = b.recall(store, &k).await?;
    assert!(empty.fact.is_none());
    assert_eq!(empty.revision, 0);
    assert_eq!(b.forget(store, &k, 0).await, Err(Error::InvalidTransition));
    assert_eq!(b.remember(store, &k, 0, fact("private-first")).await?, 1);
    assert_eq!(
        b.remember(store, &k, 0, fact("old")).await,
        Err(Error::Conflict)
    );
    let prior = b.recall(store, &k).await?;
    assert_eq!(prior.revision, 1);
    assert!(prior.fact == Some(fact("private-first")));
    let corrected = MemoryFact {
        version: "private-correction".into(),
        ..fact("private-second")
    };
    assert_eq!(b.remember(store, &k, 1, corrected.clone()).await?, 2);
    assert_eq!(b.forget(store, &k, 1).await, Err(Error::Conflict));
    assert!(b.recall(store, &k).await?.fact == Some(corrected));
    let raw = String::from_utf8(store.load_fact(&k).await?.unwrap()).unwrap();
    assert!(!raw.contains("private-first"));
    assert_eq!(b.forget(store, &k, 2).await?, 3);
    let deleted = b.recall(store, &k).await?;
    assert_eq!(deleted.revision, 3);
    assert!(deleted.fact.is_none());
    let raw = String::from_utf8(store.load_fact(&k).await?.unwrap()).unwrap();
    assert!(!raw.contains("private-"));
    for stale in [0, 1, 2] {
        assert_eq!(
            b.remember(store, &k, stale, fact("late")).await,
            Err(Error::Conflict)
        );
    }
    assert_eq!(
        b.remember(store, &k, 3, fact("reuse")).await,
        Err(Error::InvalidTransition)
    );
    assert_eq!(b.forget(store, &k, 3).await, Err(Error::InvalidTransition));
    Ok(())
}

#[tokio::test]
async fn both_stores_enforce_revision_history_and_keep_only_a_tombstone() -> Result<()> {
    contract(&MemoryStore::default()).await?;
    let dir = tempdir().unwrap();
    let path = dir.path().join("facts.db");
    contract(&SqliteStore::open(&path).await?).await?;
    let db = SqliteStore::open(&path).await?;
    let state = bank().recall(&db, &key()).await?;
    assert!(state.fact.is_none());
    assert_eq!(state.revision, 3);
    assert_eq!(
        bank().remember(&db, &key(), 0, fact("retry")).await,
        Err(Error::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn full_scope_purpose_and_slot_are_independent() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("facts.db")).await?;
    let b = bank();
    b.remember(&db, &key(), 0, fact("one")).await?;
    for other in [
        MemoryKey::new(Scope::new("other", "learner", "term-1")?, "study", "level")?,
        MemoryKey::new(Scope::new("academy", "other", "term-1")?, "study", "level")?,
        MemoryKey::new(Scope::new("academy", "learner", "other")?, "study", "level")?,
        MemoryKey::new(scope(), "other", "level")?,
        MemoryKey::new(scope(), "study", "other")?,
        MemoryKey::new(scope(), "study\",\"level", "other")?,
    ] {
        assert!(b.recall(&db, &other).await?.fact.is_none());
        assert_eq!(b.forget(&db, &other, 1).await, Err(Error::Conflict));
        b.remember(&db, &other, 0, fact("two")).await?;
        assert_eq!(b.recall(&db, &other).await?.fact.unwrap().text, "two");
    }
    assert_eq!(b.recall(&db, &key()).await?.fact.unwrap().text, "one");
    Ok(())
}

#[tokio::test]
async fn expiry_is_inclusive_but_authorized_deletion_can_still_clear_the_value() -> Result<()> {
    let db = MemoryStore::default();
    let clock = Arc::new(AtomicU64::new(199));
    let time = clock.clone();
    let b = bank().with_clock(move || Ok(time.load(Ordering::SeqCst)));
    let k = key();
    b.remember(&db, &k, 0, fact("original")).await?;
    assert!(b.recall(&db, &k).await?.fact.is_some());
    clock.store(200, Ordering::SeqCst);
    let expired = b.recall(&db, &k).await?;
    assert!(expired.fact.is_none());
    assert_eq!(expired.revision, 1);
    let future = MemoryFact {
        expires_at_ms: 300,
        ..fact("rewrite")
    };
    assert_eq!(b.remember(&db, &k, 1, future).await, Err(Error::Timeout));
    let new = MemoryKey::new(scope(), "study", "new")?;
    assert_eq!(
        b.remember(&db, &new, 0, fact("expired")).await,
        Err(Error::Timeout)
    );
    assert!(db.load_fact(&new).await?.is_none());
    assert_eq!(b.forget(&db, &k, expired.revision).await?, 2);
    clock.store(100, Ordering::SeqCst);
    assert!(b.recall(&db, &k).await?.fact.is_none());
    Ok(())
}

#[tokio::test]
async fn sensitivity_and_disclosure_are_separate_from_read_and_erasure() -> Result<()> {
    let db = MemoryStore::default();
    let b = MemoryBank::new(|k, action| {
        k.scope() == &scope()
            && k.purpose() == "study"
            && k.name() == "level"
            && match action {
                MemoryAccess::Save { fact, .. } => fact.text != "sensitive",
                MemoryAccess::Disclose(_) => false,
                MemoryAccess::Read | MemoryAccess::Forget { .. } => true,
            }
    })
    .with_clock(|| Ok(100));
    let k = key();
    assert_eq!(
        b.remember(&db, &k, 0, fact("sensitive")).await,
        Err(Error::Denied)
    );
    assert_eq!(b.remember(&db, &k, 0, fact("allowed")).await?, 1);
    assert!(matches!(b.recall(&db, &k).await, Err(Error::Denied)));
    let other = MemoryKey::new(scope(), "other", "level")?;
    assert!(matches!(b.recall(&db, &other).await, Err(Error::Denied)));
    assert_eq!(b.forget(&db, &other, 0).await, Err(Error::Denied));
    assert_eq!(b.forget(&db, &k, 1).await?, 2);
    assert!(b.recall(&db, &k).await?.fact.is_none());
    Ok(())
}

struct Revoke {
    permission: Arc<AtomicBool>,
    inner: MemoryStore,
}

#[async_trait]
impl FactStore for Revoke {
    async fn load_fact(&self, key: &MemoryKey) -> Result<Option<Vec<u8>>> {
        let raw = self.inner.load_fact(key).await?;
        self.permission.store(false, Ordering::SeqCst);
        Ok(raw)
    }
    async fn commit_fact(&self, change: MemoryChange) -> Result<()> {
        self.permission.store(false, Ordering::SeqCst);
        self.inner.commit_fact(change).await
    }
}

#[tokio::test]
async fn revocation_during_io_denies_read_update_and_delete() -> Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let store = Revoke {
        permission: allowed.clone(),
        inner: MemoryStore::default(),
    };
    let check = allowed.clone();
    let b = MemoryBank::new(move |_, _| check.load(Ordering::SeqCst)).with_clock(|| Ok(100));
    b.remember(&store.inner, &key(), 0, fact("saved")).await?;
    assert!(matches!(b.recall(&store, &key()).await, Err(Error::Denied)));
    allowed.store(true, Ordering::SeqCst);
    assert_eq!(
        b.remember(&store, &key(), 1, fact("other")).await,
        Err(Error::Denied)
    );
    allowed.store(true, Ordering::SeqCst);
    assert_eq!(b.forget(&store, &key(), 1).await, Err(Error::Denied));
    assert_eq!(
        bank()
            .recall(&store.inner, &key())
            .await?
            .fact
            .unwrap()
            .text,
        "saved"
    );
    Ok(())
}

#[tokio::test]
async fn correction_and_deletion_on_two_connections_cannot_both_win() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("facts.db");
    let left = SqliteStore::open(&path).await?;
    let right = SqliteStore::open(&path).await?;
    let b = bank();
    let k = key();
    b.remember(&left, &k, 0, fact("first")).await?;
    let (edit, delete) = tokio::join!(
        b.remember(&left, &k, 1, fact("second")),
        b.forget(&right, &k, 1)
    );
    drop((left, right));
    let db = SqliteStore::open(path).await?;
    let current = b.recall(&db, &k).await?;
    assert_eq!(current.revision, 2);
    match (edit, delete) {
        (Ok(2), Err(Error::Conflict)) => assert!(current.fact == Some(fact("second"))),
        (Err(Error::Conflict), Ok(2)) => assert!(current.fact.is_none()),
        pair => panic!("unexpected outcomes {pair:?}"),
    }
    assert_eq!(
        b.remember(&db, &k, 1, fact("late")).await,
        Err(Error::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn bad_candidates_and_unavailable_clock_never_publish_or_overwrite() -> Result<()> {
    let db = MemoryStore::default();
    let b = bank();
    let k = key();
    for bad in [
        fact("   "),
        fact(&"x".repeat(8193)),
        MemoryFact {
            source: "".into(),
            ..fact("ok")
        },
        MemoryFact {
            version: "bad\nversion".into(),
            ..fact("ok")
        },
        MemoryFact {
            expires_at_ms: 0,
            ..fact("ok")
        },
    ] {
        assert_eq!(b.remember(&db, &k, 0, bad).await, Err(Error::InvalidInput));
    }
    assert!(MemoryKey::new(scope(), "", "a").is_err());
    assert!(MemoryKey::new(scope(), "study", &"x".repeat(257)).is_err());
    assert!(db.load_fact(&k).await?.is_none());
    b.remember(&db, &k, 0, fact("ok")).await?;
    let unavailable = bank().with_clock(|| Err(Error::Unavailable));
    assert!(matches!(
        unavailable.recall(&db, &k).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        unavailable.remember(&db, &k, 1, fact("changed")).await,
        Err(Error::Unavailable)
    );
    assert_eq!(b.recall(&db, &k).await?.revision, 1);
    Ok(())
}

#[tokio::test]
async fn corrupt_foreign_and_oversized_rows_fail_closed() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("facts.db");
    let db = SqliteStore::open(&path).await?;
    let b = bank();
    let k = key();
    b.remember(&db, &k, 0, fact("original")).await?;
    let raw = rusqlite::Connection::open(path).unwrap();
    let bytes = db.load_fact(&k).await?.unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (name, value) in [
        ("key", serde_json::json!("foreign")),
        ("format", serde_json::json!(2)),
        ("revision", serde_json::json!(0)),
        ("fact", serde_json::Value::Null),
        ("unknown", serde_json::json!("text")),
    ] {
        let mut bad = saved.clone();
        bad[name] = value;
        raw.execute(
            "UPDATE toma_facts_v1 SET checkpoint=?1",
            [serde_json::to_vec(&bad).unwrap()],
        )
        .unwrap();
        assert!(matches!(b.recall(&db, &k).await, Err(Error::Storage)));
        assert_eq!(b.forget(&db, &k, 1).await, Err(Error::Storage));
        assert_eq!(
            b.remember(&db, &k, 1, fact("replace")).await,
            Err(Error::Storage)
        );
    }
    raw.execute("UPDATE toma_facts_v1 SET checkpoint=zeroblob(65537)", [])
        .unwrap();
    assert!(matches!(b.recall(&db, &k).await, Err(Error::Storage)));
    Ok(())
}
