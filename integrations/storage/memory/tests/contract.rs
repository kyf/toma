#[path = "../../../../tests/compatibility/run_store.rs"]
mod run_store;

use toma_storage_memory::MemoryStore;

#[tokio::test]
async fn memory_contract() {
    let store = MemoryStore::default();
    run_store::contract(&store, &store.clone()).await;
}

#[tokio::test]
async fn failed_changes_are_invisible_to_other_handles() {
    let store = MemoryStore::default();
    run_store::rejected_changes_are_atomic(&store, &store.clone()).await;
}
