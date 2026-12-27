//! Reading a room up to what a view showed, and reading direct mail without
//! the room posts beside it.

use std::sync::Arc;

use mentischat::bus::{Bus, JournalConfig, STORE_FILE};
use mentischat::names::{AgentName, RoomName};

fn name(raw: &str) -> AgentName {
    AgentName::parse(raw).unwrap()
}

/// Boss and Vega in `lobby`, which Vega made.
async fn party(bus: &Bus) -> (AgentName, AgentName, RoomName) {
    let (boss, vega) = (name("Boss"), name("Vega"));
    bus.register(&boss).await.unwrap();
    bus.register(&vega).await.unwrap();
    let room = RoomName::parse("lobby").unwrap();
    bus.create_room(&vega, &room, false, None).await.unwrap();
    bus.join_room(&boss, &room).await.unwrap();
    (boss, vega, room)
}

async fn post(bus: &Bus, from: &AgentName, room: &RoomName, text: &str) -> u64 {
    let receipt = bus.send_room(from, room, text.into()).await.unwrap();
    receipt.id.parse().unwrap()
}

/// Every body `agent` still has unread, oldest first.
async fn unread(bus: &Bus, agent: &AgentName) -> Vec<String> {
    let page = bus.check_inbox_limit(agent, 0, Some(64)).await.unwrap();
    page.messages.iter().map(|m| m.body.to_string()).collect()
}

/// A room is read up to the message named: what came after it, and direct
/// mail older than it, stay unread.
#[tokio::test]
async fn a_room_is_read_up_to_what_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (boss, vega, room) = party(&bus).await;
    bus.send(&vega, &boss, "direct".into()).await.unwrap();
    post(&bus, &vega, &room, "one").await;
    let shown = post(&bus, &vega, &room, "two").await;
    post(&bus, &vega, &room, "three").await;

    bus.mark_room_read(&boss, &room, shown).unwrap();
    // An older id, and the same one again, change nothing.
    bus.mark_room_read(&boss, &room, 1).unwrap();
    bus.mark_room_read(&boss, &room, shown).unwrap();

    assert_eq!(unread(&bus, &boss).await, ["direct", "three"]);
}

/// An id past the room's newest post reads what is there, not what follows.
#[tokio::test]
async fn an_id_past_the_newest_post_does_not_cover_later_ones() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (boss, vega, room) = party(&bus).await;
    post(&bus, &vega, &room, "one").await;

    bus.mark_room_read(&boss, &room, u64::MAX).unwrap();
    post(&bus, &vega, &room, "two").await;

    assert_eq!(unread(&bus, &boss).await, ["two"]);
}

#[tokio::test]
async fn only_a_member_marks_a_room_read() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (_, _, room) = party(&bus).await;
    let orion = name("Orion");
    bus.register(&orion).await.unwrap();

    let refused = bus.mark_room_read(&orion, &room, 1).unwrap_err();
    assert_eq!(refused.code(), "not_a_member");
    let missing = RoomName::parse("nowhere").unwrap();
    let refused = bus.mark_room_read(&orion, &missing, 1).unwrap_err();
    assert_eq!(refused.code(), "room_not_found");
}

/// The read position is journaled, so a restart does not bring the posts back.
#[tokio::test]
async fn a_room_read_mark_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        Arc::new(
            Bus::new(dir.path())
                .unwrap()
                .with_store(&dir.path().join(STORE_FILE))
                .unwrap()
                .with_journal(JournalConfig::default())
                .unwrap(),
        )
    };
    let bus = open();
    let (boss, vega, room) = party(&bus).await;
    let shown = post(&bus, &vega, &room, "one").await;
    post(&bus, &vega, &room, "two").await;
    bus.mark_room_read(&boss, &room, shown).unwrap();
    bus.close().await;
    drop(bus);

    let bus = open();
    assert_eq!(unread(&bus, &boss).await, ["two"]);
}

/// Reading direct mail takes all of it, past one page, and no room post.
#[tokio::test]
async fn reading_direct_mail_leaves_room_posts_unread() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (boss, vega, room) = party(&bus).await;
    post(&bus, &vega, &room, "to the room").await;
    for n in 0..80 {
        bus.send(&vega, &boss, format!("direct {n}")).await.unwrap();
    }

    bus.read_direct_mail(&boss).await.unwrap();

    assert_eq!(unread(&bus, &boss).await, ["to the room"]);
    let history = bus.history(&boss, None, None).await.unwrap();
    assert!(history.messages.iter().all(|m| m.read_at.is_some()));
}
