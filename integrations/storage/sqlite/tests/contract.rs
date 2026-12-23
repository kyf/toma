use serde_json::{Value, json};
use tempfile::tempdir;
use toma_core::{Error, Scope, ToolCall};
use toma_storage::{
    MAX_CHECKPOINT_BYTES, RunKey, RunPhase, RunState, RunStore, Transition::*, WriteIntent,
};
use toma_storage_memory::MemoryStore;
use toma_storage_sqlite::SqliteStore;

fn key() -> RunKey {
    RunKey::new(
        Scope::new("org", "u", "s").unwrap(),
        "instance",
        "task",
        "run",
    )
    .unwrap()
}
fn intent() -> WriteIntent {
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

async fn contract(first: &dyn RunStore, second: &dyn RunStore) {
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

#[tokio::test]
async fn memory_contract() {
    let store = MemoryStore::default();
    contract(&store, &store.clone()).await;
}

#[tokio::test]
async fn independent_sqlite_connections_and_reopen() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("runs.db");
    {
        let a = SqliteStore::open(&path).await.unwrap();
        let b = SqliteStore::open(&path).await.unwrap();
        contract(&a, &b).await;
    }
    let reopened = SqliteStore::open(&path).await.unwrap();
    assert_eq!(
        reopened.load(&key()).await.unwrap().unwrap().receipt(),
        Some("order-7")
    );
}

#[tokio::test]
async fn corrupted_or_newer_checkpoint_is_never_replaced() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("runs.db");
    let store = SqliteStore::open(&path).await.unwrap();
    let k = key();
    let original = store
        .commit(&k, 0, Submit(intent()))
        .await
        .unwrap()
        .encode()
        .unwrap();
    let mut newer: Value = serde_json::from_slice(&original).unwrap();
    newer["format"] = json!(2);
    let mut bad_order: Value = serde_json::from_slice(&original).unwrap();
    bad_order["changes"]
        .as_array_mut()
        .unwrap()
        .push(json!("ReserveWrite"));
    let db = rusqlite::Connection::open(&path).unwrap();
    for damaged in [
        vec![0xff],
        newer.to_string().into_bytes(),
        bad_order.to_string().into_bytes(),
        vec![0; MAX_CHECKPOINT_BYTES + 1],
    ] {
        db.execute("UPDATE toma_write_runs_v1 SET checkpoint=?1", [&damaged])
            .unwrap();
        assert_eq!(store.load(&k).await.unwrap_err(), Error::Storage);
        assert_eq!(
            store.commit(&k, 0, Submit(intent())).await.unwrap_err(),
            Error::Storage
        );
        let bytes: Vec<u8> = db
            .query_row("SELECT checkpoint FROM toma_write_runs_v1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(bytes, damaged);
    }
}

#[test]
fn stable_operation_key_uses_escaped_components_and_ignores_run_attempt() {
    let a = key();
    let b = RunKey::new(a.scope().clone(), a.instance(), a.task(), "retry").unwrap();
    assert_ne!(a.encoded().unwrap(), b.encoded().unwrap());
    assert_eq!(
        a.operation_id(&intent().call).unwrap(),
        b.operation_id(&intent().call).unwrap()
    );
    let c = RunKey::new(a.scope().clone(), "a/b", "c", "r").unwrap();
    let d = RunKey::new(a.scope().clone(), "a", "b/c", "r").unwrap();
    assert_ne!(
        c.operation_id(&intent().call).unwrap(),
        d.operation_id(&intent().call).unwrap()
    );
    assert!(RunKey::new(a.scope().clone(), "a", "b", " ").is_err());
}
