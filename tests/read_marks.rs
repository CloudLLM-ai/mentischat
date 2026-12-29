//! Reading a room up to what a view showed, and reading direct mail without
//! the room posts beside it.

use std::sync::Arc;
use std::time::Duration;

mod common;

use common::bus_with_clock;
use mentischat::bus::{Bus, JournalConfig, JournalSync, Retention, StoreFault, STORE_FILE};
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

const LEASE_MS: u32 = 30_000;

/// A bus on a hand-advanced clock with Boss and Vega in `lobby`.
async fn leased_party(tag: &str) -> (tempfile::TempDir, Arc<Bus>, common::ManualClock, RoomName) {
    let (dir, bus, clock) = bus_with_clock(tag, Retention::default());
    let (_, _, room) = party(&bus).await;
    (dir, bus, clock, room)
}

/// Three posts in `lobby`, oldest first, as `(id, body)`.
async fn three_posts(bus: &Bus, room: &RoomName) -> Vec<(u64, &'static str)> {
    let vega = name("Vega");
    let mut posts = Vec::new();
    for body in ["one", "two", "three"] {
        posts.push((post(bus, &vega, room, body).await, body));
    }
    posts
}

/// A read mark through part of what a stream has pushed and not had
/// acknowledged keeps that part read when the stream ends: only the posts
/// after the mark come back.
#[tokio::test]
async fn a_partial_mark_survives_the_end_of_a_stream() {
    let (_d, bus, _clock, room) = leased_party("mark_stream_partial").await;
    let boss = name("Boss");
    let stream = bus.open_stream(&boss).unwrap();
    let posts = three_posts(&bus, &room).await;
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 3);

    bus.mark_room_read(&boss, &room, posts[1].0).unwrap();
    drop(stream);

    assert_eq!(unread(&bus, &boss).await, ["three"]);
}

/// A mark through everything a stream has pushed leaves nothing to come back.
#[tokio::test]
async fn a_full_mark_survives_the_end_of_a_stream() {
    let (_d, bus, _clock, room) = leased_party("mark_stream_full").await;
    let boss = name("Boss");
    let stream = bus.open_stream(&boss).unwrap();
    let posts = three_posts(&bus, &room).await;
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 3);

    bus.mark_room_read(&boss, &room, posts[2].0).unwrap();
    drop(stream);

    assert!(unread(&bus, &boss).await.is_empty());
}

/// The same for a leased HTTP pull whose lease lapses: the marked part stays
/// read, the rest is delivered again.
#[tokio::test]
async fn a_partial_mark_survives_a_lapsed_pull_lease() {
    let (_d, bus, clock, room) = leased_party("mark_pull_partial").await;
    let boss = name("Boss");
    let posts = three_posts(&bus, &room).await;
    let page = bus
        .check_inbox_leased(&boss, 0, None, None, LEASE_MS)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 3);

    bus.mark_room_read(&boss, &room, posts[1].0).unwrap();
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));

    assert_eq!(unread(&bus, &boss).await, ["three"]);
}

/// A full mark settles a leased pull page whole: nothing returns when it lapses.
#[tokio::test]
async fn a_full_mark_survives_a_lapsed_pull_lease() {
    let (_d, bus, clock, room) = leased_party("mark_pull_full").await;
    let boss = name("Boss");
    let posts = three_posts(&bus, &room).await;
    bus.check_inbox_leased(&boss, 0, None, None, LEASE_MS)
        .await
        .unwrap();

    bus.mark_room_read(&boss, &room, posts[2].0).unwrap();
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));

    assert!(unread(&bus, &boss).await.is_empty());
}

/// Posts leased after the mark are not touched by it: they still come back.
#[tokio::test]
async fn a_mark_leaves_later_leases_to_come_back() {
    let (_d, bus, _clock, room) = leased_party("mark_later_leases").await;
    let boss = name("Boss");
    let posts = three_posts(&bus, &room).await;
    bus.mark_room_read(&boss, &room, posts[0].0).unwrap();
    let stream = bus.open_stream(&boss).unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 2);
    drop(stream);

    assert_eq!(unread(&bus, &boss).await, ["two", "three"]);
}

/// A journaled bus whose commits are promised on disk (`sync=full`).
fn full_bus(dir: &std::path::Path) -> Arc<Bus> {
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

/// A room mark the journal refused to commit says so, and asking for the same
/// mark again once the store works commits it: a crash after that does not
/// bring the posts back. Before, the second call changed nothing, reported
/// success and left the mark queued.
#[tokio::test]
async fn a_refused_room_mark_is_reported_and_retried_by_asking_again() {
    let dir = tempfile::tempdir().unwrap();
    let bus = full_bus(dir.path());
    let (boss, vega, room) = party(&bus).await;
    let shown = post(&bus, &vega, &room, "one").await;
    post(&bus, &vega, &room, "two").await;

    bus.inject_store_fault(Some(StoreFault::Write));
    let refused = bus.mark_room_read(&boss, &room, shown).unwrap();
    assert!(!refused.is_durable());
    assert_eq!(refused.warnings(), [mentischat::bus::ACK_NOT_COMMITTED]);
    // Still refused: the retry reports it again instead of claiming success.
    assert!(!bus
        .mark_room_read(&boss, &room, shown)
        .unwrap()
        .is_durable());

    bus.inject_store_fault(None);
    let saved = bus.mark_room_read(&boss, &room, shown).unwrap();
    assert!(saved.is_durable());
    assert!(saved.warnings().is_empty());
    assert_eq!(bus.journal_stats().unwrap().pending_ops, 0);

    // A crash: no close, so only what the journal committed survives.
    drop(bus);
    let bus = full_bus(dir.path());
    assert_eq!(unread(&bus, &boss).await, ["two"]);
}

/// A mark that nothing changed, with nothing waiting to be committed, is
/// durable and asks the store for nothing.
#[tokio::test]
async fn an_unchanged_mark_with_nothing_pending_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    let bus = full_bus(dir.path());
    let (boss, vega, room) = party(&bus).await;
    let shown = post(&bus, &vega, &room, "one").await;
    assert!(bus
        .mark_room_read(&boss, &room, shown)
        .unwrap()
        .is_durable());

    bus.inject_store_fault(Some(StoreFault::Write));
    assert!(
        bus.mark_room_read(&boss, &room, shown)
            .unwrap()
            .is_durable(),
        "nothing was pending, so nothing could be refused"
    );
}

/// Reading direct mail reports a refused commit and, asked again, retries it.
#[tokio::test]
async fn refused_direct_mail_reads_are_reported_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    let bus = full_bus(dir.path());
    let (boss, vega, _room) = party(&bus).await;
    bus.send(&vega, &boss, "direct".into()).await.unwrap();

    bus.inject_store_fault(Some(StoreFault::Write));
    let refused = bus.read_direct_mail(&boss).await.unwrap();
    assert!(!refused.is_durable());
    assert_eq!(refused.warnings(), [mentischat::bus::ACK_NOT_COMMITTED]);

    bus.inject_store_fault(None);
    let saved = bus.read_direct_mail(&boss).await.unwrap();
    assert!(saved.is_durable());
    assert_eq!(bus.journal_stats().unwrap().pending_ops, 0);
    drop(bus);
    let bus = full_bus(dir.path());
    assert!(unread(&bus, &boss).await.is_empty());
}
