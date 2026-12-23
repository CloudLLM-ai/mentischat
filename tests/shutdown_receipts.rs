//! Keyed-send receipts across a shutdown whose final journal flush fails once
//! (#65). The snapshot save succeeds, startup trusts it, and a retry with the
//! same key must still be recognised, not posted a second time.

mod common;

use std::sync::Arc;

use common::name;
use mentischat::bus::{Bus, JournalConfig, JournalSync, StoreFault, STORE_FILE};
use mentischat::tools::send_message;
use serde_json::json;

fn open(dir: &std::path::Path, sync: JournalSync) -> Arc<Bus> {
    Arc::new(
        Bus::new(dir)
            .unwrap()
            .with_store(&dir.join(STORE_FILE))
            .unwrap()
            .with_journal(JournalConfig {
                sync,
                ..JournalConfig::default()
            })
            .unwrap(),
    )
}

/// Under normal sync a keyed send is queued, the one final flush fails, the
/// snapshot saves; after reopening the same key is a repeat with one copy.
#[tokio::test]
async fn a_failed_final_flush_still_leaves_the_receipt_for_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path(), JournalSync::Normal);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let req = json!({"from":"Ann","to":"Bob","body":"once","idempotency_key":"k"});
    send_message(&bus, &req).await.unwrap();
    // Fail exactly the first write (the final journal flush).
    bus.inject_store_fault(Some(StoreFault::Write));
    let clearer = bus.clone();
    bus.inject_before_store_write(Box::new(move || clearer.inject_store_fault(None)));
    bus.close().await;
    drop(bus);

    let bus = open(dir.path(), JournalSync::Normal);
    let retry = send_message(&bus, &req).await.unwrap();
    assert_eq!(retry["repeat"], json!(true));
    let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1, "one copy, not two");
}
