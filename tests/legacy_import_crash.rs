//! A legacy `snapshot.json` imported into SQLite must not be restored over
//! newer state by a crash: after the import the live tables are the truth.

mod common;

use std::path::Path;

use common::{name, room};
use mentischat::bus::{Bus, JournalConfig, STORE_FILE};

/// Write a legacy `snapshot.json` into `dir`: Ann sent "one" and "two" to Bob,
/// Bob has not read either.
async fn legacy_dir(dir: &Path) {
    let bus = Bus::new(dir).unwrap();
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "one".into())
        .await
        .unwrap();
    bus.send(&name("Ann"), &name("Bob"), "two".into())
        .await
        .unwrap();
    std::fs::write(dir.join("snapshot.json"), bus.snapshot_bytes()).unwrap();
    std::mem::forget(bus);
}

fn plain(dir: &Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
}

fn journaled(dir: &Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_journaled_store(&dir.join(STORE_FILE), JournalConfig::default())
        .unwrap()
}

async fn inbox(bus: &Bus, who: &str) -> Vec<String> {
    let page = bus.check_inbox(&name(who), 0).await.unwrap();
    page.messages.into_iter().map(|m| m.body).collect()
}

/// Journal off: after the import Bob reads "one" and "two", Cy and a room are
/// created, and the process dies. The restart has Cy and the room, the read
/// mail stays read, and ids move forward. (Unread imported mail would be lost
/// in such a crash, like any other mail without the journal.)
#[tokio::test]
async fn a_crash_after_a_legacy_import_keeps_newer_state_journal_off() {
    let dir = tempfile::tempdir().unwrap();
    legacy_dir(dir.path()).await;
    let bus = plain(dir.path());
    assert_eq!(inbox(&bus, "Bob").await, ["one", "two"]);
    bus.register(&name("Cy")).await.unwrap();
    bus.create_room(&name("Cy"), &room("lab"), false, None)
        .await
        .unwrap();
    std::mem::forget(bus);

    let bus = plain(dir.path());
    assert!(bus
        .list_rooms(&name("Cy"))
        .await
        .unwrap()
        .rooms
        .iter()
        .any(|r| r.room == "lab"));
    assert!(inbox(&bus, "Bob").await.is_empty(), "read mail stays read");
    let next = bus
        .send(&name("Ann"), &name("Cy"), "four".into())
        .await
        .unwrap()
        .id;
    // "one" and "two" were ids 1 and 2: the import's watermark is kept. (Ids
    // handed out after it are persisted by the stats flush or a clean stop,
    // so a crash can reuse those: that is how it was without the journal.)
    assert!(
        next.parse::<u64>().unwrap() > 2,
        "ids move forward past the import: {next}"
    );
}

/// Journal on: the same crash, and the unread imported mail survives too.
#[tokio::test]
async fn a_crash_after_a_legacy_import_keeps_newer_state_journal_on() {
    let dir = tempfile::tempdir().unwrap();
    legacy_dir(dir.path()).await;
    let bus = journaled(dir.path());
    bus.register(&name("Cy")).await.unwrap();
    bus.create_room(&name("Cy"), &room("lab"), false, None)
        .await
        .unwrap();
    bus.send(&name("Ann"), &name("Bob"), "three".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    std::mem::forget(bus);

    let bus = journaled(dir.path());
    assert!(bus
        .list_rooms(&name("Cy"))
        .await
        .unwrap()
        .rooms
        .iter()
        .any(|r| r.room == "lab"));
    assert_eq!(inbox(&bus, "Bob").await, ["one", "two", "three"]);
}

/// A clean stop after an import, then a restart, loses nothing.
#[tokio::test]
async fn a_clean_stop_after_a_legacy_import_restarts_intact() {
    let dir = tempfile::tempdir().unwrap();
    legacy_dir(dir.path()).await;
    let bus = plain(dir.path());
    bus.register(&name("Cy")).await.unwrap();
    bus.close().await;
    drop(bus);
    let bus = plain(dir.path());
    assert_eq!(inbox(&bus, "Bob").await, ["one", "two"]);
    assert!(bus.history(&name("Cy"), None, None).await.is_ok());
}
