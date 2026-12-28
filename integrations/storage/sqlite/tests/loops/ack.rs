//! The store commits the correct change but returns a different, valid state
//! at exactly the same revision. Reading the stored state remains possible.
use super::*;
use toma::storage::TemplateBytes;

struct WrongAck {
    db: MemoryStore,
    at: u64,
}

#[async_trait]
impl TemplateStore for WrongAck {
    async fn pin_template(&self, id: &TemplateId, bytes: TemplateBytes) -> Result<()> {
        self.db.pin_template(id, bytes).await
    }
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>> {
        self.db.load_template(id).await
    }
}

#[async_trait]
impl LoopStore for WrongAck {
    async fn load_loop(&self, key: &RunKey) -> Result<Option<LoopState>> {
        self.db.load_loop(key).await
    }
    async fn change_loop(
        &self,
        key: &RunKey,
        old: Option<&LoopState>,
        mut change: LoopChange,
    ) -> Result<LoopState> {
        let saved = self.db.change_loop(key, old, change.clone()).await?;
        if saved.revision() != self.at {
            return Ok(saved);
        }
        match &mut change {
            LoopChange::Create { input, .. } => *input = "different".into(),
            LoopChange::Claim { max_steps, .. } => *max_steps -= 1,
            LoopChange::Append { turn, .. } => match turn {
                Turn::Assistant(Reply::Call(call)) => call.arguments = json!({"ticket":8}),
                Turn::Assistant(Reply::Final(value)) | Turn::ToolResult { output: value, .. } => {
                    *value = json!("different")
                }
                _ => panic!("unexpected turn"),
            },
            LoopChange::Complete(value) => *value = json!("different"),
            LoopChange::CloseInterrupted { evidence, .. } => *evidence = "different".into(),
            _ => panic!("unexpected change"),
        }
        let other = LoopState::advance(key, old, old, change).unwrap();
        assert_eq!(saved.revision(), other.revision());
        assert!(saved != other);
        Ok(other)
    }
}

#[tokio::test]
async fn mismatched_creation_and_step_receipts_never_grant_progress() -> Result<()> {
    let cancel = Cancellation::default();
    for (at, totals) in [
        (1, (0, 0)),
        (2, (0, 0)),
        (3, (1, 0)),
        (4, (1, 0)),
        (5, (1, 1)),
        (6, (1, 1)),
        (7, (2, 1)),
        (8, (2, 1)),
        (9, (2, 1)),
    ] {
        let store = WrongAck {
            db: MemoryStore::default(),
            at,
        };
        let calls = Counts::default();
        let rt = calls.runtime();
        let p = pool(&rt, template(), 8);
        template().pin(&store).await?;
        let mut progress = start(&store, &p).await;
        while let Ok(rev) = progress {
            assert!(rev < at, "accepted mismatched receipt at revision {at}");
            progress = p
                .advance_loop(&store, &key(), rev, &cancel)
                .await
                .map(|step| step.revision);
        }
        assert_eq!(calls.totals(), totals, "dispatches at revision {at}");
        assert_eq!(progress, Err(Error::Storage), "revision {at}");
        let saved = store.load_loop(&key()).await?.unwrap();
        assert_eq!(saved.revision(), at);
        if saved.phase() == LoopPhase::InFlight {
            assert_eq!(
                p.advance_loop(&store, &key(), at, &cancel).await.err(),
                Some(Error::InvalidTransition)
            );
        } else if saved.phase() == LoopPhase::Completed {
            assert_eq!(
                p.read_loop_output(&store, &key(), at, &cancel).await?,
                json!("approved")
            );
        }
        assert_eq!(calls.totals(), totals);
    }
    Ok(())
}

#[tokio::test]
async fn changed_review_evidence_is_not_returned_as_a_confirmed_closure() -> Result<()> {
    let store = WrongAck {
        db: MemoryStore::default(),
        at: 3,
    };
    let calls = Counts::default();
    let rt = calls.runtime();
    let p = pool(&rt, template(), 8);
    template().pin(&store).await?;
    start(&store, &p).await?;
    let ready = store.load_loop(&key()).await?.unwrap();
    let claimed = store
        .change_loop(
            &key(),
            Some(&ready),
            LoopChange::Claim {
                max_steps: ready.max_steps(),
                expires_at_ms: ready.expires_at_ms(),
            },
        )
        .await?;
    let lead = Scope::new("org", "lead", "review")?;
    assert_eq!(
        p.close_interrupted_loop(&store, &key(), &claimed, &lead, "case-42", |_, _, _, _| {
            true
        })
        .await
        .err(),
        Some(Error::Storage)
    );
    let saved = store.load_loop(&key()).await?.unwrap();
    assert_eq!(saved.phase(), LoopPhase::Interrupted);
    assert_eq!(saved.interruption_review().unwrap().evidence, "case-42");
    assert_eq!(calls.totals(), (0, 0));
    Ok(())
}
