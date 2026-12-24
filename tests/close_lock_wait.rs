//! `Bus::close()` keeps the ordinary wait for a locked database: a lock held
//! for about a second during the stop must not cost the only copy of unread
//! mail (the short wait belongs to the quarantine pass alone).

mod common;

use common::{name, register};
use mentischat::bus::{Bus, STORE_FILE};
use std::time::Duration;

/// One unread DM, no journal, a second connection holding the write lock for
/// about a second while the bus closes: the DM is in the inbox after reopen.
#[tokio::test]
async fn test_close_waits_out_a_short_lock_and_keeps_the_unread_mail() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_store(&dir.path().join(STORE_FILE))
        .unwrap();
    register(&bus, &["alice", "bob"]).await;
    bus.send(&name("alice"), &name("bob"), "keep-me".into())
        .await
        .unwrap();
    let lock = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1000));
        lock.execute_batch("ROLLBACK").unwrap();
    });
    bus.close().await;
    releaser.join().unwrap();
    let back = Bus::new(dir.path())
        .unwrap()
        .with_store(&dir.path().join(STORE_FILE))
        .unwrap();
    let page = back.check_inbox(&name("bob"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1, "the unread mail survived the stop");
}
