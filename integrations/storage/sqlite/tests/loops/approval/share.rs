use super::*;

async fn written(db: &dyn LoopStore, p: &InstancePool<'_>, tool: &Ledger) -> Result<LoopState> {
    let approved = approve(db, p, tool).await?;
    let r = resume(db, p, tool, &approved).await?;
    assert_eq!(r.phase(), RunPhase::Completed);
    Ok(db.load_loop(&key()).await?.unwrap())
}

async fn disclose(
    db: &dyn LoopStore,
    p: &InstancePool<'_>,
    tool: &Ledger,
    reviewed: &LoopState,
) -> Result<LoopReport> {
    p.loop_approval(db, &key(), reviewed, tool, &Cancellation::default())
        .await?
        .share_status(|k, write, value| {
            k == &key()
                && write.phase() == RunPhase::Completed
                && write.receipt() == Some("private-receipt")
                && value == &json!({"status":"completed"})
        })
        .await
}

fn proposed_call(id: &str) -> Reply {
    Reply::Call(ToolCall {
        id: id.into(),
        name: "place".into(),
        arguments: json!({"units":7}),
    })
}

struct PublicAnswer;

#[async_trait]
impl ModelProvider for PublicAnswer {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        assert!(request.tools.is_empty());
        match request.history {
            [Turn::User(_)] => Ok(proposed_call("model-call")),
            [
                Turn::User(_),
                Turn::Assistant(Reply::Call(call)),
                Turn::ToolResult { call_id, output },
            ] => {
                assert_eq!(call_id, "model-call");
                assert_eq!(&call.id, call_id);
                assert_eq!(output, &json!({"status":"completed"}));
                let text = serde_json::to_string(request.history).unwrap();
                for sensitive in ["order-42", "private-receipt", "lead", "orders-v1"] {
                    assert!(!text.contains(sensitive));
                }
                Ok(Reply::Final(json!("order placed")))
            }
            _ => Err(Error::Protocol),
        }
    }
}

#[tokio::test]
async fn only_one_disclosure_wins_and_reopened_model_sees_status_only() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("handoff.db");
    let tool = Ledger::new(dir.path());
    let (k, token) = (key(), Cancellation::default());
    {
        let (a, b) = (
            SqliteStore::open(&path).await?,
            SqliteStore::open(&path).await?,
        );
        let rt = Runtime::new(PublicAnswer);
        let p = pool(&rt, orders()?, 4);
        let state = written(&a, &p, &tool).await?;
        let x = p.loop_approval(&a, &k, &state, &tool, &token).await?;
        let y = p.loop_approval(&b, &k, &state, &tool, &token).await?;
        let r = match tokio::join!(
            x.share_status(|_, _, _| true),
            y.share_status(|_, _, _| true)
        ) {
            (Ok(r), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(r)) => r,
            _ => panic!("one disclosure must win"),
        };
        assert_eq!(
            (r.steps, r.revision, r.next_action, r.output),
            (2, 8, Some(ActionKind::Model), None)
        );
        assert_eq!(r.events[1].kind, EventKind::WriteStatusRequested);
        assert_eq!(r.events[1].step, 2);
        assert_eq!(
            r.events.last().unwrap().kind,
            EventKind::Ended(RunStatus::Paused)
        );
        assert!(matches!(
            disclose(&b, &p, &tool, &state).await,
            Err(Error::Conflict)
        ));
    }
    let db = SqliteStore::open(&path).await?;
    let rt = Runtime::new(PublicAnswer);
    let p = pool(&rt, orders()?, 4);
    let ready = db.load_loop(&k).await?.unwrap();
    assert_eq!(ready.phase(), LoopPhase::Ready);
    assert!(ready.pending_write().is_none());
    let proposal = p.advance_loop(&db, &k, 8, &token).await?;
    assert_eq!(proposal.next_action, Some(ActionKind::Complete));
    let done = p.advance_loop(&db, &k, proposal.revision, &token).await?;
    assert_eq!((done.revision, done.steps), (12, 4));
    assert_eq!(
        p.read_loop_output(&db, &k, 12, &token).await?,
        json!("order placed")
    );
    let saved = db.load_loop(&k).await?.unwrap();
    let archive = saved.settled_writes().collect::<Vec<_>>();
    assert_eq!(archive.len(), 1);
    assert_eq!(archive[0].0, 2);
    assert_eq!(archive[0].1.actor(), Some("lead"));
    assert_eq!(archive[0].1.receipt(), Some("private-receipt"));
    assert_eq!(tool.counts(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn status_requires_current_permission_exact_key_and_host_consent() -> Result<()> {
    let dir = tempdir().unwrap();
    let tool = Ledger::new(dir.path());
    let db = MemoryStore::default();
    let rt = runtime();
    let p = pool(&rt, orders()?, 4);
    let state = written(&db, &p, &tool).await?;
    let other = RunKey::new(scope(), "desk", "different", "attempt-1")?;
    let token = Cancellation::default();
    assert!(matches!(
        p.loop_approval(&db, &other, &state, &tool, &token).await,
        Err(Error::Denied)
    ));
    let forged = String::from_utf8(state.encode()?)
        .unwrap()
        .replace("private-receipt", "not-reviewed");
    let forged = LoopState::decode(&key(), forged.as_bytes())?;
    assert!(matches!(
        disclose(&db, &p, &tool, &forged).await,
        Err(Error::Conflict)
    ));
    for case in ["denied", "revoke", "cancel"] {
        let token = Cancellation::default();
        let result = p
            .loop_approval(&db, &key(), &state, &tool, &token)
            .await?
            .share_status(|_, _, v| {
                assert_eq!(v, &json!({"status":"completed"}));
                if case == "revoke" {
                    tool.allowed.store(false, Ordering::SeqCst);
                }
                if case == "cancel" {
                    token.cancel();
                }
                case != "denied"
            })
            .await;
        assert_eq!(
            result.err(),
            Some(if case == "cancel" {
                Error::Cancelled
            } else {
                Error::Denied
            })
        );
        tool.allowed.store(true, Ordering::SeqCst);
        assert!(db.load_loop(&key()).await?.unwrap() == state);
    }
    let lost = After {
        db: &db,
        hook: &|_| Err(Error::Storage),
    };
    assert!(matches!(
        disclose(&lost, &p, &tool, &state).await,
        Err(Error::Storage)
    ));
    let latest = db.load_loop(&key()).await?.unwrap();
    assert_eq!(latest.revision(), 8);
    assert_eq!(latest.settled_writes().count(), 1);
    assert!(matches!(
        disclose(&db, &p, &tool, &state).await,
        Err(Error::Conflict)
    ));
    assert_eq!(tool.counts(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn unconfirmed_states_cannot_be_shared_as_a_tool_result() -> Result<()> {
    let dir = tempdir().unwrap();
    let tool = Ledger::new(dir.path());
    let db = MemoryStore::default();
    let rt = runtime();
    let p = pool(&rt, orders()?, 4);
    let token = Cancellation::default();
    let k = key();
    let mut state = waiting(&db, &p, &tool).await?;
    for phase in [
        RunPhase::WaitingApproval,
        RunPhase::Approved,
        RunPhase::Reconciling,
    ] {
        assert_eq!(state.pending_write().unwrap().phase(), phase);
        assert!(state.pending_write_status().is_none());
        assert!(matches!(
            p.loop_approval(&db, &k, &state, &tool, &token)
                .await?
                .share_status(|_, _, _| panic!("no status is available"))
                .await,
            Err(Error::InvalidTransition)
        ));
        assert!(matches!(
            db.change_loop(
                &k,
                Some(&state),
                LoopChange::ShareWriteStatus {
                    max_steps: 4,
                    expires_at_ms: state.expires_at_ms()
                }
            )
            .await,
            Err(Error::InvalidTransition)
        ));
        if phase == RunPhase::WaitingApproval {
            p.loop_approval(&db, &k, &state, &tool, &token)
                .await?
                .decide(&reviewer(), ApprovalDecision::Approve, |_, _, _, _| true)
                .await?;
        } else if phase == RunPhase::Approved {
            let after = After {
                db: &db,
                hook: &|_| Err(Error::Storage),
            };
            assert_eq!(
                resume(&after, &p, &tool, &state).await.unwrap_err(),
                Error::Storage
            );
        }
        state = db.load_loop(&k).await?.unwrap();
    }
    assert_eq!(tool.counts(), (0, 0));
    Ok(())
}

#[tokio::test]
async fn multiple_writes_keep_order_reject_operation_reuse_and_preserve_step_limit() -> Result<()> {
    let dir = tempdir().unwrap();
    let tool = Ledger::new(dir.path());
    let db = MemoryStore::default();
    let rt = Runtime::new(Scripted(vec![
        proposed_call("model-call"),
        proposed_call("second"),
    ]));
    let p = pool(&rt, orders()?, 4);
    let (k, token) = (key(), Cancellation::default());
    let state = written(&db, &p, &tool).await?;
    let next = disclose(&db, &p, &tool, &state).await?;
    p.advance_loop(&db, &k, next.revision, &token).await?;
    let proposal = db.load_loop(&k).await?.unwrap();
    assert_eq!(proposal.steps(), 3);
    assert_eq!(
        p.loop_approval(&db, &k, &proposal, &tool, &token)
            .await?
            .submit("order-42", proposal.expires_at_ms())
            .await
            .unwrap_err(),
        Error::InvalidTransition
    );
    p.loop_approval(&db, &k, &proposal, &tool, &token)
        .await?
        .submit("order-43", proposal.expires_at_ms())
        .await?;
    let pending = db.load_loop(&k).await?.unwrap();
    p.loop_approval(&db, &k, &pending, &tool, &token)
        .await?
        .decide(&reviewer(), ApprovalDecision::Reject, |_, _, _, _| true)
        .await?;
    let rejected = db.load_loop(&k).await?.unwrap();
    let result = p
        .loop_approval(&db, &k, &rejected, &tool, &token)
        .await?
        .share_status(|_, _, v| v == &json!({"status":"rejected"}))
        .await?;
    assert_eq!((result.revision, result.steps), (13, 4));
    let saved = db.load_loop(&k).await?.unwrap();
    assert_eq!(
        saved
            .settled_writes()
            .map(|(n, w)| (n, w.phase()))
            .collect::<Vec<_>>(),
        [(2, RunPhase::Completed), (4, RunPhase::Rejected)]
    );
    assert!(
        matches!(saved.history().last(),Some(Turn::ToolResult{call_id,output}) if call_id=="second" && output==&json!({"status":"rejected"}))
    );
    assert!(matches!(
        p.advance_loop(&db, &k, result.revision, &token).await,
        Err(Error::StepLimit)
    ));
    assert_eq!(tool.counts(), (1, 0));
    Ok(())
}

#[tokio::test]
async fn corrupt_status_is_denied_and_closing_a_later_interruption_scrubs_private_records()
-> Result<()> {
    let db = MemoryStore::default();
    let rt = runtime();
    let p = pool(&rt, orders()?, 4);
    let dir = tempdir().unwrap();
    let tool = Ledger::new(dir.path());
    let state = written(&db, &p, &tool).await?;
    disclose(&db, &p, &tool, &state).await?;
    let saved = db.load_loop(&key()).await?.unwrap();
    let raw = String::from_utf8(saved.encode()?).unwrap();
    for changed in [
        raw.replace("\"status\":\"completed\"", "\"status\":\"rejected\""),
        raw.replace("\"revision\":8", "\"revision\":5"),
        raw.replace("\"step\":2", "\"step\":0"),
        raw.replace("\"step\":2", "\"step\":4294967295"),
        raw.replace("\"format\":5", "\"format\":1"),
        raw.replace("\"units\":7", "\"units\":9")
            .replacen("\"units\":9", "\"units\":7", 1),
    ] {
        assert_ne!(raw, changed);
        assert!(matches!(
            LoopState::decode(&key(), changed.as_bytes()),
            Err(Error::Storage)
        ));
    }
    let claim = db
        .change_loop(
            &key(),
            Some(&saved),
            LoopChange::Claim {
                max_steps: 4,
                expires_at_ms: saved.expires_at_ms(),
            },
        )
        .await?;
    assert_eq!(claim.revision(), 9);
    let closed = p
        .close_interrupted_loop(&db, &key(), &claim, &reviewer(), "proof-1", |_, _, _, _| {
            true
        })
        .await?;
    let review = closed.interruption_review().unwrap();
    assert_eq!((review.step, review.claimed_revision), (3, 9));
    let bytes = closed.encode()?;
    assert!(LoopState::decode(&key(), &bytes)? == closed);
    let raw = String::from_utf8(bytes).unwrap();
    assert!(!raw.contains("private-receipt") && !raw.contains("order-42"));
    assert_eq!(closed.settled_writes().count(), 0);
    Ok(())
}

#[tokio::test]
async fn expiry_and_withdrawal_require_audit_and_do_not_grant_write_or_disclosure() -> Result<()> {
    for (transition, code) in [
        (Transition::Expire, "expired"),
        (Transition::Cancel, "cancelled"),
    ] {
        let dir = tempdir().unwrap();
        let tool = Ledger::new(dir.path());
        let db = MemoryStore::default();
        let live = Arc::new(AtomicBool::new(true));
        let active = live.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let context = AuditContext::new(4, 5, 6, 7, 8)?;
        let rt = runtime().audit(
            move |_, _| active.load(Ordering::SeqCst).then_some(context),
            move |event| sink.lock().unwrap().push(event),
        );
        let p = pool(&rt, orders()?, 4);
        let (k, token) = (key(), Cancellation::default());
        let wait = waiting(&db, &p, &tool).await?;
        let terminal = db
            .change_loop(
                &k,
                Some(&wait),
                LoopChange::WriteApproval {
                    transition,
                    max_steps: 4,
                    expires_at_ms: wait.expires_at_ms(),
                },
            )
            .await?;
        assert_eq!(
            terminal.pending_write_status(),
            Some(json!({"status":code}))
        );
        events.lock().unwrap().clear();
        live.store(false, Ordering::SeqCst);
        let slot = p.loop_approval(&db, &k, &terminal, &tool, &token).await?;
        assert!(matches!(
            slot.share_status(|_, _, _| panic!("no audit binding"))
                .await,
            Err(Error::Denied)
        ));
        assert!(db.load_loop(&k).await?.unwrap() == terminal);
        assert!(events.lock().unwrap().is_empty());
        live.store(true, Ordering::SeqCst);
        let slot = p.loop_approval(&db, &k, &terminal, &tool, &token).await?;
        let report = slot
            .share_status(|_, _, public| public == &json!({"status":code}))
            .await?;
        assert_eq!(report.revision, 6);
        assert_eq!(tool.counts(), (0, 0));
        let events = events.lock().unwrap();
        assert_eq!(events[1].kind, AuditKind::WriteStatusRequested);
        let text = serde_json::to_string(&*events).unwrap();
        assert!(
            !text.contains("order-42") && !text.contains("units") && !text.contains("model-call")
        );
    }
    Ok(())
}
