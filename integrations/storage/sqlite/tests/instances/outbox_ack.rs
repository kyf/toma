//! Return a valid but unrelated outbox receipt after a real commit.
use super::*;
use storage::{OutboxCommand, OutboxState};

struct WrongOutbox<'a> {
    db: &'a MemoryStore,
    replacement: OutboxState,
}

#[async_trait]
impl InstanceStore for WrongOutbox<'_> {
    async fn load_instance(&self, k: &InstanceKey) -> Result<Option<InstanceState>> {
        self.db.load_instance(k).await
    }
    async fn change_instance(
        &self,
        _: &InstanceKey,
        _: u64,
        _: InstanceCommand,
    ) -> Result<InstanceState> {
        panic!("unexpected direct update")
    }
}

#[async_trait]
impl OutboxStore for WrongOutbox<'_> {
    async fn load_outbox(&self, k: &InstanceKey) -> Result<Option<OutboxState>> {
        self.db.load_outbox(k).await
    }
    async fn change_outbox(&self, k: &InstanceKey, cmd: OutboxCommand) -> Result<OutboxState> {
        self.db.change_outbox(k, cmd).await?;
        Ok(self.replacement.clone())
    }
}

#[tokio::test]
async fn wrong_recipient_input_or_deadline_cannot_confirm_staging() -> Result<()> {
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let k = key("org");
    for (foreign, input, shorter) in [
        (true, "body", false),
        (false, "other", false),
        (false, "body", true),
    ] {
        let db = MemoryStore::default();
        let state = p.create_sleeping(&db, &k, "chat", "v1").await?;
        let target = if foreign {
            InstanceKey::new(k.scope().clone(), "another")?
        } else {
            k.clone()
        };
        let other = MemoryStore::default();
        p.create_sleeping(&other, &target, "chat", "v1").await?;
        let deadline = state.expires_at_ms() - 1000;
        p.stage_event(&other, &target, "id", input, deadline - u64::from(shorter))
            .await?;
        let wrong = WrongOutbox {
            db: &db,
            replacement: other.load_outbox(&target).await?.unwrap(),
        };
        assert_eq!(
            p.stage_event(&wrong, &k, "id", "body", deadline).await,
            Err(Error::Storage)
        );
        assert_eq!(
            p.outbox_status(&db, &k, "id").await?,
            Some(OutboxStatus::Pending)
        );
    }
    Ok(())
}

#[tokio::test]
async fn pending_receipt_cannot_confirm_a_transfer_or_withdrawal() -> Result<()> {
    let k = key("org");
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    for transfer in [false, true] {
        let db = MemoryStore::default();
        p.create_sleeping(&db, &k, "chat", "v1").await?;
        p.stage_event(&db, &k, "id", "body", u64::MAX).await?;
        let wrong = WrongOutbox {
            db: &db,
            replacement: db.load_outbox(&k).await?.unwrap(),
        };
        let (result, expected) = if transfer {
            (
                p.flush_event(&wrong, &k, "id").await,
                OutboxStatus::Enqueued { revision: 2 },
            )
        } else {
            (
                p.withdraw_staged_event(&wrong, &k, "id").await,
                OutboxStatus::Withdrawn,
            )
        };
        assert_eq!(result, Err(Error::Storage));
        assert_eq!(p.flush_event(&db, &k, "id").await?, expected);
        assert_eq!(
            db.load_instance(&k).await?.unwrap().revision(),
            if transfer { 2 } else { 1 }
        );
    }
    Ok(())
}

#[tokio::test]
async fn claimed_inbox_revision_must_be_reachable_from_actual_recipient() -> Result<()> {
    let k = key("org");
    let rt = Runtime::new(Echo);
    let p = pool(&rt, limits());
    let db = MemoryStore::default();
    p.create_sleeping(&db, &k, "chat", "v1").await?;
    p.stage_event(&db, &k, "id", "body", u64::MAX).await?;
    let pending = db.load_outbox(&k).await?.unwrap();
    let mut raw: serde_json::Value = serde_json::from_slice(&pending.encode()?).unwrap();
    raw["revision"] = json!(2);
    raw["entries"][0]["input"] = json!(null);
    raw["entries"][0]["status"] = json!({"Enqueued":{"revision":4}});
    let wrong = WrongOutbox {
        db: &db,
        replacement: OutboxState::decode(&k, &serde_json::to_vec(&raw).unwrap())?,
    };
    assert_eq!(p.flush_event(&wrong, &k, "id").await, Err(Error::Storage));
    assert_eq!(
        p.flush_event(&db, &k, "id").await?,
        OutboxStatus::Enqueued { revision: 2 }
    );
    Ok(())
}
