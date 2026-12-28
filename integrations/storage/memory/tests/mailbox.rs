#[path = "../../../../tests/compatibility/mailbox.rs"]
mod mailbox;

use toma::Result;
use toma_storage_memory::MemoryStore;

#[tokio::test]
async fn stable_ids_backpressure_and_terminal_receipts() {
    mailbox::inbox(&MemoryStore::default()).await;
}

#[tokio::test]
async fn outbox_across_two_handles() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::outbox(&db, &db.clone()).await
}

#[tokio::test]
async fn scope_binding_and_revocation_block_transfers_and_inspection() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::isolate(&db, &db.clone()).await
}

#[tokio::test]
async fn revocation_is_checked_inside_the_lock() -> Result<()> {
    mailbox::revoke_in_transaction(&MemoryStore::default()).await
}

#[tokio::test]
async fn lost_replies_never_duplicate_or_replace_an_event() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::lost_reply(&db, &db.clone()).await
}

#[tokio::test]
async fn oversized_transfer_preserves_both_snapshots() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::failed_transfer_is_atomic(&db, &db.clone()).await
}

#[tokio::test]
async fn bounded_pages_can_be_empty_after_filtering() {
    mailbox::discovery::filtered(&MemoryStore::default()).await;
}

#[tokio::test]
async fn discoveries_across_handles() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::discovery::changes(&db, &db.clone()).await
}

#[tokio::test]
async fn outbox_access_across_handles() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::discovery::access(&db, &db.clone()).await
}

#[tokio::test]
async fn flush_batch_pages() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::flush::pages(&db, &db.clone()).await
}

#[tokio::test]
async fn flush_batch_cancel() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::flush::cancel(&db, &db.clone()).await
}

#[tokio::test]
async fn flush_batch_revoke() -> Result<()> {
    let db = MemoryStore::default();
    mailbox::flush::revoke(&db, &db.clone()).await
}
