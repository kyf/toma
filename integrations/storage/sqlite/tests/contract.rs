#[path = "../../../../tests/compatibility/run_store.rs"]
mod run_store;

use run_store::{contract, intent, key, rejected_changes_are_atomic};
use serde_json::{Value, json};
use tempfile::tempdir;
use toma_core::Error;
use toma_storage::{MAX_CHECKPOINT_BYTES, RunKey, RunStore, Transition::Submit};
use toma_storage_sqlite::SqliteStore;

#[tokio::test]
async fn rollback_is_visible_on_independent_connections() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let a = SqliteStore::open(&path).await.unwrap();
    let b = SqliteStore::open(&path).await.unwrap();
    rejected_changes_are_atomic(&a, &b).await;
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
    let mut missing_reserve: Value = serde_json::from_slice(&original).unwrap();
    missing_reserve["changes"][0]["Submit"]["call"]["arguments"]["memo"] =
        json!("x".repeat(MAX_CHECKPOINT_BYTES - 2048));
    let missing_reserve = serde_json::to_vec(&missing_reserve).unwrap();
    assert!(missing_reserve.len() < MAX_CHECKPOINT_BYTES);
    let db = rusqlite::Connection::open(&path).unwrap();
    for damaged in [
        vec![0xff],
        missing_reserve,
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
