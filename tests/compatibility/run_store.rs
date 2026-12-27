//! Shared RunStore tests. Supply two handles to the same empty database.
use serde_json::json;
use toma_core::{Error, Scope, ToolCall};
use toma_storage::{
    MAX_CHECKPOINT_BYTES, RunKey, RunPhase, RunState, RunStore, Transition::*, WriteIntent,
};

pub fn key() -> RunKey {
    RunKey::new(
        Scope::new("org", "u", "s").unwrap(),
        "instance",
        "task",
        "run",
    )
    .unwrap()
}
pub fn intent() -> WriteIntent {
    WriteIntent {
        agent: "orders".into(),
        definition_version: "v2".into(),
        tool_version: "v1".into(),
        call: ToolCall {
            id: "create-1".into(),
            name: "create".into(),
            arguments: json!({"memo":"PRIVATE"}),
        },
        expires_at_ms: 1234,
    }
}

pub async fn contract(first: &dyn RunStore, second: &dyn RunStore) {
    let k = key();
    assert!(first.load(&k).await.unwrap().is_none());
    let mut too_large = intent();
    too_large.call.arguments = json!({"memo":"x".repeat(MAX_CHECKPOINT_BYTES)});
    assert_eq!(
        first.commit(&k, 0, Submit(too_large)).await.unwrap_err(),
        Error::InvalidInput
    );
    let mut deep = intent();
    for _ in 0..136 {
        deep.call.arguments = json!({"inner":deep.call.arguments});
    }
    assert_eq!(
        first.commit(&k, 0, Submit(deep)).await.unwrap_err(),
        Error::InvalidInput
    );
    let submitted = first.commit(&k, 0, Submit(intent())).await.unwrap();
    assert_eq!(submitted.revision(), 1);
    assert_eq!(submitted.phase(), RunPhase::WaitingApproval);
    assert_eq!(
        second.commit(&k, 0, Submit(intent())).await.unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        first.commit(&k, 1, ReserveWrite).await.unwrap_err(),
        Error::InvalidTransition
    );
    for (org, user, session, instance, task, run) in [
        ("other", "u", "s", "instance", "task", "run"),
        ("org", "other", "s", "instance", "task", "run"),
        ("org", "u", "other", "instance", "task", "run"),
        ("org", "u", "s", "other", "task", "run"),
        ("org", "u", "s", "instance", "other", "run"),
        ("org", "u", "s", "instance", "task", "other"),
    ] {
        let other =
            RunKey::new(Scope::new(org, user, session).unwrap(), instance, task, run).unwrap();
        assert!(second.load(&other).await.unwrap().is_none());
        assert_eq!(
            RunState::decode(&other, &submitted.encode().unwrap()).unwrap_err(),
            Error::Storage
        );
    }
    // Both writers saw revision one. Only one can consume it.
    let (a, b) = tokio::join!(
        first.commit(
            &k,
            1,
            Approve {
                actor: "lead-a".into()
            }
        ),
        second.commit(
            &k,
            1,
            Approve {
                actor: "lead-b".into()
            }
        )
    );
    let actor = match (a, b) {
        (Ok(_), Err(Error::Conflict)) => "lead-a",
        (Err(Error::Conflict), Ok(_)) => "lead-b",
        _ => panic!("revision must have one winner"),
    };
    let pending = second.commit(&k, 2, ReserveWrite).await.unwrap();
    assert_eq!(pending.actor(), Some(actor));
    for change in [ReserveWrite, Cancel, Expire, Submit(intent())] {
        assert_eq!(
            first.commit(&k, 3, change).await.unwrap_err(),
            Error::InvalidTransition
        );
    }
    let completed = first
        .commit(
            &k,
            3,
            Complete {
                receipt: "order-7".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(completed.receipt(), Some("order-7"));
    assert_eq!(
        second.commit(&k, 4, Cancel).await.unwrap_err(),
        Error::InvalidTransition
    );
    let restored = second.load(&k).await.unwrap().unwrap();
    assert_eq!(restored.encode().unwrap(), completed.encode().unwrap());
    assert!(restored.intent() == &intent());
    assert_eq!(
        restored
            .changes_since(2)
            .map(|c| (c.revision, c.phase))
            .collect::<Vec<_>>(),
        vec![(3, RunPhase::Reconciling), (4, RunPhase::Completed)]
    );
    assert_eq!(restored.changes_since(u64::MAX).count(), 0);
    let events = serde_json::to_string(&restored.changes_since(0).collect::<Vec<_>>()).unwrap();
    for secret in ["PRIVATE", actor, "order-7"] {
        assert!(!events.contains(secret));
        assert!(!format!("{restored:?}").contains(secret));
    }
    for (i, change) in [
        Reject {
            actor: "lead".into(),
        },
        Cancel,
        Expire,
    ]
    .into_iter()
    .enumerate()
    {
        let other =
            RunKey::new(k.scope().clone(), "instance", "task", &format!("other-{i}")).unwrap();
        first.commit(&other, 0, Submit(intent())).await.unwrap();
        second.commit(&other, 1, change).await.unwrap();
        assert_eq!(
            first
                .commit(
                    &other,
                    2,
                    Approve {
                        actor: "lead".into()
                    }
                )
                .await
                .unwrap_err(),
            Error::InvalidTransition
        );
    }
}

pub async fn rejected_changes_are_atomic(first: &dyn RunStore, peer: &dyn RunStore) {
    let key = key();
    let mut invalid = intent();
    invalid.call.arguments = json!(null);
    assert_eq!(
        first.commit(&key, 0, Submit(invalid)).await.unwrap_err(),
        Error::InvalidTransition
    );
    assert!(peer.load(&key).await.unwrap().is_none());

    let mut state = first.commit(&key, 0, Submit(intent())).await.unwrap();
    for (invalid, allowed) in [
        (
            Approve { actor: "\n".into() },
            Approve {
                actor: "lead".into(),
            },
        ),
        (
            Complete {
                receipt: "early".into(),
            },
            ReserveWrite,
        ),
        (
            Complete {
                receipt: "x".repeat(257),
            },
            Complete {
                receipt: "order-42".into(),
            },
        ),
    ] {
        let rev = state.revision();
        let before = state.encode().unwrap();
        assert_eq!(
            peer.commit(&key, rev, invalid).await.unwrap_err(),
            Error::InvalidTransition
        );
        assert_eq!(
            peer.commit(&key, u64::MAX, allowed.clone())
                .await
                .unwrap_err(),
            Error::Conflict
        );
        assert_eq!(
            first.load(&key).await.unwrap().unwrap().encode().unwrap(),
            before
        );
        state = first.commit(&key, rev, allowed.clone()).await.unwrap();
        assert_eq!(
            peer.commit(&key, rev, allowed).await.unwrap_err(),
            Error::Conflict
        );
        assert_eq!(
            peer.load(&key).await.unwrap().unwrap().encode().unwrap(),
            state.encode().unwrap()
        );
        assert_eq!(state.changes_since(rev).count(), 1);
    }
    assert_eq!(state.receipt(), Some("order-42"));
}
