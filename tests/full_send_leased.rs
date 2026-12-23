//! Full sync and a stream that leases a direct send before its commit (#64).
//!
//! A direct send is visible to the recipient's stream before SQLite commits
//! it. When the commit fails after the stream leased the message, the send
//! cannot be retracted; it must still not report success, and a keyed retry
//! must finish the commit before it reports success.

mod common;

use std::sync::{Arc, Mutex};

use common::name;
use mentischat::bus::{Bus, JournalConfig, JournalSync, StoreFault, STORE_FILE};
use mentischat::tools::send_message;
use serde_json::json;

fn open(dir: &std::path::Path) -> Arc<Bus> {
    Arc::new(
        Bus::new(dir)
            .unwrap()
            .with_store(&dir.join(STORE_FILE))
            .unwrap()
            .with_journal(JournalConfig {
                sync: JournalSync::Full,
                ..JournalConfig::default()
            })
            .unwrap(),
    )
}

/// Arm the bus so the next commit first lets Bob's stream lease his mail,
/// then fails as a write error. The returned session must outlive the send:
/// dropping a stream hands its leases back.
fn lease_then_fail(bus: &Arc<Bus>) -> Arc<mentischat::bus::StreamSession> {
    let session = Arc::new(bus.open_stream(&name("Bob")).unwrap());
    let held = session.clone();
    let leaser = bus.clone();
    let leased = Arc::new(Mutex::new(0));
    let seen = leased.clone();
    bus.inject_before_store_write(Box::new(move || {
        let push = leaser.stream_push(&held).unwrap().expect("a lease");
        *seen.lock().unwrap() = push.messages.len();
    }));
    bus.inject_store_fault(Some(StoreFault::Write));
    session
}

/// The commit fails after the stream leased the message: the send fails.
#[tokio::test]
async fn a_full_send_leased_before_its_failed_commit_is_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let _session = lease_then_fail(&bus);
    let err = bus
        .send(&name("Ann"), &name("Bob"), "leased".into())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
}

/// A keyed retry after the store recovers commits the leased message, reports
/// success as a repeat, and posts nothing twice; a crash then keeps it.
#[tokio::test]
async fn a_keyed_retry_commits_a_leased_send_without_posting_twice() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let _session = lease_then_fail(&bus);
    let req = json!({"from":"Ann","to":"Bob","body":"once","idempotency_key":"k"});
    assert!(send_message(&bus, &req).await.is_err());
    bus.inject_store_fault(None);
    let retry = send_message(&bus, &req).await.unwrap();
    assert_eq!(retry["repeat"], json!(true), "{retry}");
    // A crash: nothing is flushed on the way out.
    std::mem::forget(bus);
    let bus = open(dir.path());
    let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1, "exactly one copy survives");
}
