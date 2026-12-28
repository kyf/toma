//! A committed state and its receipt can differ even at the right revision.
use super::*;
use serde_json::Value;

struct WrongAck<'a> {
    db: &'a dyn InstanceStore,
    at: u64,
    field: &'static str,
    value: Value,
}

#[async_trait]
impl InstanceStore for WrongAck<'_> {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        self.db.load_instance(key).await
    }
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        let committed = self.db.change_instance(key, expected, change).await?;
        if committed.revision() != self.at {
            return Ok(committed);
        }
        let mut raw: Value = serde_json::from_slice(&committed.encode()?).unwrap();
        *raw.pointer_mut(self.field).unwrap() = self.value.clone();
        let other = InstanceState::decode(key, &serde_json::to_vec(&raw).unwrap()).unwrap();
        assert_eq!(other.revision(), committed.revision());
        assert_ne!(other, committed);
        Ok(other)
    }
}

#[tokio::test]
async fn creation_cannot_acknowledge_a_different_template() -> Result<()> {
    let db = MemoryStore::default();
    let wrong = WrongAck {
        db: &db,
        at: 1,
        field: "/version",
        value: json!("v2"),
    };
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    assert_eq!(
        p.create_sleeping(&wrong, &k, "chat", "v1").await,
        Err(Error::Storage)
    );
    assert_eq!(db.load_instance(&k).await?.unwrap().version(), "v1");
    Ok(())
}

#[tokio::test]
async fn enqueue_rejects_a_changed_body_without_requeuing() -> Result<()> {
    let db = MemoryStore::default();
    let wrong = WrongAck {
        db: &db,
        at: 2,
        field: "/pending/input",
        value: json!("changed"),
    };
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    assert_eq!(
        p.enqueue_event(&wrong, &k, 1, "e", "body").await,
        Err(Error::Storage)
    );
    assert_eq!(
        db.load_instance(&k).await?.unwrap().pending_event(),
        Some(("e", "body"))
    );
    assert_eq!(
        p.enqueue_event(&db, &k, 2, "e", "retry").await,
        Err(Error::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn direct_turn_with_a_changed_answer_must_not_be_delivered() -> Result<()> {
    let db = MemoryStore::default();
    let wrong = WrongAck {
        db: &db,
        at: 3,
        field: "/history/0/answer",
        value: json!("changed"),
    };
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    assert_eq!(
        p.wake(&wrong, &k, 1, "answer", &Cancellation::default())
            .await
            .err(),
        Some(Error::Storage)
    );
    let saved = db.load_instance(&k).await?.unwrap();
    assert_eq!(saved.revision(), 3);
    assert_eq!(saved.history()[0].answer, json!("answer"));
    Ok(())
}

#[tokio::test]
async fn changed_event_receipt_after_success_failure_or_oversize_never_replays() -> Result<()> {
    for (input, status, field, other) in [
        (
            "ok",
            DeliveryStatus::Completed,
            "/receipts/0/id",
            json!("other"),
        ),
        ("fail", DeliveryStatus::Failed, "/remaining", json!(7)),
        ("huge", DeliveryStatus::Failed, "/remaining", json!(7)),
    ] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("reopen.db");
        let k = key("org");
        let calls = Arc::new(AtomicUsize::new(0));
        let rt = Runtime::new(Count(calls.clone()));
        let p = pool(&rt, limits());
        let cancel = Cancellation::default();
        {
            let db = SqliteStore::open(&path).await?;
            p.create_sleeping(&db, &k, "chat", "v1").await?;
            p.enqueue_event(&db, &k, 1, "e", input).await?;
            let wrong = WrongAck {
                db: &db,
                at: 4,
                field,
                value: other,
            };
            assert_eq!(
                p.deliver_event(&wrong, &k, 2, "e", &cancel).await.err(),
                Some(Error::Storage),
                "{input}"
            );
        }
        let db = SqliteStore::open(&path).await?;
        let saved = db.load_instance(&k).await?.unwrap();
        assert_eq!(saved.revision(), 4);
        assert_eq!(saved.delivery_status("e"), Some(status));
        assert_eq!(
            p.deliver_event(&db, &k, 2, "e", &cancel).await.err(),
            Some(Error::Conflict)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

#[tokio::test]
async fn closing_a_queued_instance_must_confirm_the_withdrawn_id() -> Result<()> {
    let db = MemoryStore::default();
    let wrong = WrongAck {
        db: &db,
        at: 3,
        field: "/receipts/0/id",
        value: json!("other"),
    };
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    p.enqueue_event(&db, &k, 1, "e", "body").await?;
    assert_eq!(p.close_sleeping(&wrong, &k, 2).await, Err(Error::Storage));
    assert_eq!(
        db.load_instance(&k).await?.unwrap().delivery_status("e"),
        Some(DeliveryStatus::Withdrawn)
    );
    Ok(())
}

#[tokio::test]
async fn changed_interruption_evidence_is_not_an_acknowledgement() -> Result<()> {
    let db = MemoryStore::default();
    let wrong = WrongAck {
        db: &db,
        at: 3,
        field: "/interruption/evidence",
        value: json!("other"),
    };
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    let state = db.change_instance(&k, 1, InstanceCommand::Claim).await?;
    let lead = Scope::new("org", "lead", "review")?;
    assert_eq!(
        p.close_interrupted(&wrong, &k, &state, &lead, "case-1", |_, _, _, _| true)
            .await,
        Err(Error::Storage)
    );
    let saved = db.load_instance(&k).await?.unwrap();
    assert_eq!(saved.interruption_review().unwrap().evidence, "case-1");
    Ok(())
}

struct RevokeAfterCommit {
    db: MemoryStore,
    at: u64,
    allowed: Arc<AtomicBool>,
}

#[async_trait]
impl InstanceStore for RevokeAfterCommit {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        self.db.load_instance(key).await
    }
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        let saved = self.db.change_instance(key, expected, change).await?;
        if saved.revision() == self.at {
            self.allowed.store(false, Ordering::SeqCst);
        }
        Ok(saved)
    }
}

fn revocable<'a>(rt: &'a Runtime, allowed: Arc<AtomicBool>) -> Result<InstancePool<'a>> {
    let template = AgentTemplate::new(Agent::builder("chat").build()?, "v1", move |_, _| {
        allowed.load(Ordering::SeqCst)
    })?;
    InstancePool::new(rt, limits())?.register(template)
}

#[tokio::test]
async fn revoked_template_cannot_receive_a_committed_snapshot_or_reply() -> Result<()> {
    for at in [1, 2, 4] {
        let store = RevokeAfterCommit {
            db: MemoryStore::default(),
            at,
            allowed: Arc::new(AtomicBool::new(true)),
        };
        let rt = Runtime::new(Echo);
        let p = revocable(&rt, store.allowed.clone())?;
        let k = key("org");
        let create = p.create_sleeping(&store, &k, "chat", "v1").await;
        if at == 1 {
            assert_eq!(create, Err(Error::Denied));
        } else {
            let queued = p
                .enqueue_event(&store, &k, create?.revision(), "e", "body")
                .await;
            if at == 2 {
                assert_eq!(queued, Err(Error::Denied));
            } else {
                let result = p
                    .deliver_event(
                        &store,
                        &k,
                        queued?.revision(),
                        "e",
                        &Cancellation::default(),
                    )
                    .await;
                assert_eq!(result.err(), Some(Error::Denied));
            }
        }
        let saved = store.db.load_instance(&k).await?.unwrap();
        assert_eq!(saved.revision(), at);
        if at == 4 {
            assert_eq!(saved.delivery_status("e"), Some(DeliveryStatus::Completed));
            assert_eq!(saved.history()[0].answer, json!("body"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn revocation_inside_interruption_review_blocks_the_close() -> Result<()> {
    let db = MemoryStore::default();
    let allowed = Arc::new(AtomicBool::new(true));
    let rt = Runtime::new(Echo);
    let p = revocable(&rt, allowed.clone())?;
    let k = key("org");
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    let claimed = db.change_instance(&k, 1, InstanceCommand::Claim).await?;
    let lead = Scope::new("org", "lead", "review")?;
    let result = p
        .close_interrupted(&db, &k, &claimed, &lead, "case-1", |_, _, _, _| {
            allowed.store(false, Ordering::SeqCst);
            true
        })
        .await;
    assert_eq!(result, Err(Error::Denied));
    assert_eq!(db.load_instance(&k).await?.unwrap(), claimed);
    Ok(())
}
