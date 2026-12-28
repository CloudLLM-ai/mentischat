//! Leases, acknowledged positions and page-bound acknowledgements.
//!
//! * #62: a room read must not go past room mail another owner (a stream or
//!   an HTTP pull lease) still holds, or a restart skips the held mail and an
//!   expiry delivers the later mail twice.
//! * #63: an acknowledgement bound to a page (`lease.page`) settles only that
//!   page, never a different one leased after it expired or finished.
//!
//! Everything runs on a hand-advanced clock; nothing sleeps.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{bus_with_clock, name, register, room, ManualClock};
use mentischat::bus::{Bus, InboxPage, Retention};

const LEASE_MS: u32 = 30_000;

/// A bus on a manual clock where `a` posts to a room `r` that `b` has joined.
async fn setup() -> (tempfile::TempDir, Arc<Bus>, ManualClock) {
    let (dir, bus, clock) = bus_with_clock("ack_binding", Retention::default());
    register(&bus, &["a", "b"]).await;
    bus.create_room(&name("a"), &room("r"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("b"), &room("r")).await.unwrap();
    (dir, bus, clock)
}

fn bodies(page: &InboxPage) -> Vec<&str> {
    page.messages.iter().map(|m| m.body.as_str()).collect()
}

async fn post(bus: &Bus, body: &str) {
    bus.send_room(&name("a"), &room("r"), body.into())
        .await
        .unwrap();
}

async fn lease_one(bus: &Bus) -> InboxPage {
    bus.check_inbox_leased(&name("b"), 0, Some(1), None, LEASE_MS)
        .await
        .unwrap()
}

async fn plain(bus: &Bus) -> InboxPage {
    bus.check_inbox(&name("b"), 0).await.unwrap()
}

/// A plain pull cannot read room post 2 past leased post 1: it waits until the
/// lease is acknowledged, then delivers 2 exactly once.
#[tokio::test]
async fn test_plain_pull_does_not_read_past_a_leased_room_post() {
    let (_d, bus, _clock) = setup().await;
    post(&bus, "p1").await;
    post(&bus, "p2").await;
    let page = lease_one(&bus).await;
    assert_eq!(bodies(&page), ["p1"]);

    assert!(plain(&bus).await.messages.is_empty(), "p2 must wait for p1");

    let lease = page.lease.unwrap();
    let acked = bus
        .ack_pull_page(
            &name("b"),
            None,
            lease.ack.parse().unwrap(),
            Some(lease.page.parse().unwrap()),
        )
        .unwrap();
    assert_eq!(acked.acked, 1);
    assert_eq!(bodies(&plain(&bus).await), ["p2"]);
    assert!(plain(&bus).await.messages.is_empty());
}

/// When the lease lapses instead, the plain pull gets p1 then p2 in order and
/// neither twice.
#[tokio::test]
async fn test_lease_expiry_redelivers_in_order_without_duplicates() {
    let (_d, bus, clock) = setup().await;
    post(&bus, "p1").await;
    post(&bus, "p2").await;
    assert_eq!(bodies(&lease_one(&bus).await), ["p1"]);
    assert!(plain(&bus).await.messages.is_empty());

    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    assert_eq!(bodies(&plain(&bus).await), ["p1", "p2"]);
    assert!(plain(&bus).await.messages.is_empty());
}

/// A clean restart with a post still leased and a later plain pull attempted
/// delivers both posts again: the saved position stays before the leased post.
#[tokio::test]
async fn test_restart_keeps_a_leased_room_post_unskipped() {
    let (dir, bus, _clock) = setup().await;
    post(&bus, "p1").await;
    post(&bus, "p2").await;
    assert_eq!(bodies(&lease_one(&bus).await), ["p1"]);
    assert!(plain(&bus).await.messages.is_empty());
    bus.close().await;
    drop(bus);

    let restarted = Bus::new(&dir.path().join("ack_binding")).unwrap();
    assert_eq!(bodies(&plain(&restarted).await), ["p1", "p2"]);
}

/// A stream holding room post p1 keeps a plain pull from reading p2, and the
/// stream's own further pushes are not blocked by its own lease.
#[tokio::test]
async fn test_stream_held_room_post_blocks_other_readers_not_itself() {
    let (_d, bus, _clock) = setup().await;
    let stream = bus.open_stream(&name("b")).unwrap();
    post(&bus, "p1").await;
    let first = bus.stream_push(&stream).unwrap().unwrap();
    assert_eq!(first.messages.len(), 1);
    post(&bus, "p2").await;

    assert!(plain(&bus).await.messages.is_empty(), "p2 waits for p1");
    let more = bus.stream_push(&stream).unwrap().unwrap();
    assert_eq!(more.messages[0].body, "p2", "the holder itself goes on");
}

/// A pull lease and a stream do not read past each other's room mail either.
#[tokio::test]
async fn test_pull_lease_and_stream_block_each_other_on_a_room() {
    let (_d, bus, _clock) = setup().await;
    post(&bus, "p1").await;
    post(&bus, "p2").await;
    assert_eq!(bodies(&lease_one(&bus).await), ["p1"]);
    let stream = bus.open_stream(&name("b")).unwrap();
    assert!(bus.stream_push(&stream).unwrap().is_none());
}

/// A stream holds direct m1; an HTTP pull leases m2 and acknowledges it; the
/// stream ends so m1 is unread again and a new lease takes it. A repeat of the
/// first page's acknowledgement (m2's id) must not settle that new page.
#[tokio::test]
async fn test_repeated_ack_cannot_settle_a_different_page() {
    let (_d, bus, _clock) = bus_with_clock("ack_page", Retention::default());
    register(&bus, &["a", "b"]).await;
    bus.send(&name("a"), &name("b"), "m1".into()).await.unwrap();
    let stream = bus.open_stream(&name("b")).unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 1);
    bus.send(&name("a"), &name("b"), "m2".into()).await.unwrap();

    let first = lease_one(&bus).await;
    assert_eq!(bodies(&first), ["m2"]);
    let old = first.lease.unwrap();
    let ack_old = |bus: &Bus| {
        bus.ack_pull_page(
            &name("b"),
            None,
            old.ack.parse().unwrap(),
            Some(old.page.parse().unwrap()),
        )
        .unwrap()
        .acked
    };
    assert_eq!(ack_old(&bus), 1);

    drop(stream);
    let second = lease_one(&bus).await;
    assert_eq!(bodies(&second), ["m1"]);
    assert_ne!(second.lease.as_ref().unwrap().page, old.page);

    assert_eq!(ack_old(&bus), 0, "the retry must not settle m1's page");
    let lease = second.lease.unwrap();
    let ok = bus
        .ack_pull_page(
            &name("b"),
            None,
            lease.ack.parse().unwrap(),
            Some(lease.page.parse().unwrap()),
        )
        .unwrap();
    assert_eq!(ok.acked, 1);
}

/// A late acknowledgement after expiry, when the same mail was leased again as
/// a new page, settles nothing; a retry that gets the same page back keeps its
/// generation and can still acknowledge it.
#[tokio::test]
async fn test_late_ack_after_expiry_does_not_settle_the_reissued_page() {
    let (_d, bus, clock) = bus_with_clock("ack_late", Retention::default());
    register(&bus, &["a", "b"]).await;
    bus.send(&name("a"), &name("b"), "m1".into()).await.unwrap();

    let first = lease_one(&bus).await.lease.unwrap();
    let renewed = lease_one(&bus).await.lease.unwrap();
    assert_eq!(first.page, renewed.page, "a renewal keeps the generation");

    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    let reissued = lease_one(&bus).await.lease.unwrap();
    assert_ne!(reissued.page, first.page);
    let stale = bus
        .ack_pull_page(
            &name("b"),
            None,
            first.ack.parse().unwrap(),
            Some(first.page.parse().unwrap()),
        )
        .unwrap();
    assert_eq!(stale.acked, 0);
    let fresh = bus
        .ack_pull_page(
            &name("b"),
            None,
            reissued.ack.parse().unwrap(),
            Some(reissued.page.parse().unwrap()),
        )
        .unwrap();
    assert_eq!(fresh.acked, 1);
}

/// Returning overlapping stream and HTTP pull leases must keep the direct
/// unread queue sorted by message id: a default `check_inbox` (16 KiB byte
/// cap) with a hot room must deliver `m1`, then `m2`, then the room post,
/// each exactly once and in order.
#[tokio::test]
async fn test_overlapping_stream_and_pull_lease_returns_preserve_order_and_accounting() {
    let (_d, bus, clock) = setup().await;
    let m1 = "a".repeat(10 * 1024);
    let m2 = "b".repeat(10 * 1024);
    bus.send(&name("a"), &name("b"), m1.clone()).await.unwrap();
    let stream = bus.open_stream(&name("b")).unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 1);

    bus.send(&name("a"), &name("b"), m2.clone()).await.unwrap();
    let leased = lease_one(&bus).await;
    assert_eq!(bodies(&leased), [m2.as_str()]);

    // Stream drops first (returns m1), then HTTP pull lease expires (returns m2).
    drop(stream);
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    // Trigger a hot room so default `check_inbox` takes `take_merged` under the
    // 16 KiB return-byte cap, which can hold only one 10 KiB direct message.
    post(&bus, "room-post").await;

    let first = plain(&bus).await;
    assert_eq!(bodies(&first), [m1.as_str()], "m1 must be delivered first");
    let second = plain(&bus).await;
    assert_eq!(
        bodies(&second),
        [m2.as_str(), "room-post"],
        "m2 and the room post must follow in order without loss or duplication"
    );
    assert!(plain(&bus).await.messages.is_empty());
}

/// Without any hot room, returning overlapping stream and HTTP pull leases
/// must still deliver direct mail oldest-first.
#[tokio::test]
async fn test_overlapping_stream_and_pull_lease_returns_keep_direct_only_order() {
    let (_d, bus, clock) = bus_with_clock("ack_direct_order", Retention::default());
    register(&bus, &["a", "b"]).await;
    bus.send(&name("a"), &name("b"), "m1".into()).await.unwrap();
    let stream = bus.open_stream(&name("b")).unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 1);

    bus.send(&name("a"), &name("b"), "m2".into()).await.unwrap();
    assert_eq!(bodies(&lease_one(&bus).await), ["m2"]);

    drop(stream);
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));

    assert_eq!(bodies(&plain(&bus).await), ["m1", "m2"]);
    assert!(plain(&bus).await.messages.is_empty());
}

/// Leaving a room and rejoining starts a fresh membership at the room's head:
/// dropping an old stream that still held a lease from the prior membership
/// must not rewind the new membership back to pre-join posts.
#[tokio::test]
async fn test_old_stream_drop_after_leave_and_rejoin_does_not_rewind_new_membership() {
    let (_d, bus, _clock) = setup().await;
    let stream = bus.open_stream(&name("b")).unwrap();
    post(&bus, "p1").await;
    let pushed = bus.stream_push(&stream).unwrap().unwrap();
    assert_eq!(pushed.messages.len(), 1);
    assert_eq!(pushed.messages[0].body, "p1");

    bus.leave_room(&name("b"), &room("r")).await.unwrap();
    post(&bus, "p2").await;
    bus.join_room(&name("b"), &room("r")).await.unwrap();

    // Dropping the old stream releases the stale lease for p1 from the prior
    // membership; the fresh membership must not see p1 or p2.
    drop(stream);
    post(&bus, "p3").await;

    let page = plain(&bus).await;
    assert_eq!(
        bodies(&page),
        ["p3"],
        "only posts after rejoin may be unread"
    );
    assert_eq!(page.skipped, 0);
    assert!(plain(&bus).await.messages.is_empty());
}

/// Same guarantee for an HTTP pull lease that expires after the member left
/// and rejoined the room.
#[tokio::test]
async fn test_old_pull_lease_expiry_after_leave_and_rejoin_does_not_rewind_new_membership() {
    let (_d, bus, clock) = setup().await;
    post(&bus, "p1").await;
    assert_eq!(bodies(&lease_one(&bus).await), ["p1"]);

    bus.leave_room(&name("b"), &room("r")).await.unwrap();
    post(&bus, "p2").await;
    bus.join_room(&name("b"), &room("r")).await.unwrap();

    // Let the stale HTTP pull lease expire, then post p3.
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    post(&bus, "p3").await;

    let page = plain(&bus).await;
    assert_eq!(
        bodies(&page),
        ["p3"],
        "expired lease from prior membership must not expose pre-join posts"
    );
    assert_eq!(page.skipped, 0);
    assert!(plain(&bus).await.messages.is_empty());
}

/// While an old stream from a prior membership is still open, a rejoined
/// membership is not blocked from reading new posts, and dropping the old
/// stream afterwards still does not rewind it.
#[tokio::test]
async fn test_live_old_stream_after_leave_and_rejoin_does_not_block_new_membership() {
    let (_d, bus, _clock) = setup().await;
    let stream = bus.open_stream(&name("b")).unwrap();
    post(&bus, "p1").await;
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 1);

    bus.leave_room(&name("b"), &room("r")).await.unwrap();
    post(&bus, "p2").await;
    bus.join_room(&name("b"), &room("r")).await.unwrap();
    post(&bus, "p3").await;

    let page = plain(&bus).await;
    assert_eq!(bodies(&page), ["p3"]);
    assert_eq!(page.skipped, 0);

    drop(stream);
    assert!(plain(&bus).await.messages.is_empty());
}

/// What `b` has waiting: the roster's count, and the `/notify` digest's count
/// and rooms.
async fn waiting(bus: &Bus) -> (i64, usize, Vec<String>) {
    let roster = bus.list_agents().await.unwrap();
    let queued = roster.agents.iter().find(|a| a.name == "B").unwrap().queued;
    let watcher = bus.open_notify(&name("b")).unwrap();
    let digest = bus.notify_digest(&watcher).unwrap();
    (queued, digest.unread, digest.rooms)
}

/// A room post a stream took and never acknowledged is not unread once its
/// reader has left the room: it cannot come back. Direct mail still is.
#[tokio::test]
async fn test_leased_room_post_is_not_unread_after_leaving() {
    let (_d, bus, _clock) = setup().await;
    let stream = bus.open_stream(&name("b")).unwrap();
    post(&bus, "p1").await;
    bus.send(&name("a"), &name("b"), "d1".into()).await.unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 2);
    assert_eq!(waiting(&bus).await, (2, 2, vec!["r".to_string()]));

    bus.leave_room(&name("b"), &room("r")).await.unwrap();
    assert_eq!(waiting(&bus).await, (1, 1, vec![]));

    // A new membership does not bring the old one's post back either.
    bus.join_room(&name("b"), &room("r")).await.unwrap();
    assert_eq!(waiting(&bus).await, (1, 1, vec![]));
}

/// The same when the room is deleted, and for a post an HTTP pull leased.
#[tokio::test]
async fn test_leased_room_post_is_not_unread_after_its_room_is_gone() {
    let (_d, bus, _clock) = setup().await;
    post(&bus, "p1").await;
    assert_eq!(bodies(&lease_one(&bus).await), ["p1"]);
    assert_eq!(waiting(&bus).await, (1, 1, vec!["r".to_string()]));

    bus.leave_room(&name("a"), &room("r")).await.unwrap();
    bus.leave_room(&name("b"), &room("r")).await.unwrap();
    assert_eq!(waiting(&bus).await, (0, 0, vec![]));
}

/// What `bob` has waiting, in full: the roster's `queued` and the `/notify`
/// digest's count, rooms, senders and newest id.
async fn waiting_of_bob(bus: &Bus) -> (i64, mentischat::bus::MailDigest) {
    let roster = bus.list_agents().await.unwrap();
    let queued = roster
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("bob"))
        .unwrap()
        .queued;
    let watcher = bus.open_notify(&name("bob")).unwrap();
    (queued, bus.notify_digest(&watcher).unwrap())
}

/// An admin deletes a signed room while `bob`, who holds a stream lease of its
/// post, is still seated. The name is then recreated: the old post does not
/// come back through the new room, and only mail of the new room counts, in
/// the roster, the digest's count, rooms and senders, and its newest id.
#[tokio::test]
async fn test_leased_room_post_does_not_survive_an_admin_deletion_and_recreation() {
    use mentischat::signed::{register_key_payload, Keypair, SignedOp};

    let (_d, bus, _clock) = bus_with_clock("ack_admin_delete", Retention::default());
    let keys = [Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32])];
    for (who, k) in ["alice", "bob"].into_iter().zip(&keys) {
        register(&bus, &[who]).await;
        let key = k.public();
        let sig = k.sign(&register_key_payload(who, &key));
        bus.register_key(&name(who), key, &sig).await.unwrap();
    }
    let op = |who: &'static str, k: &Keypair, counter: u64, op: SignedOp| {
        let bus = bus.clone();
        let signature = k.sign(&op.payload("r", who, counter));
        async move {
            bus.signed_op(mentischat::bus::SignedRequest {
                agent: name(who),
                room: room("r"),
                counter,
                op,
                signature,
            })
            .await
            .unwrap();
        }
    };
    let create = || SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let say = |body: &str| SignedOp::Send { body: body.into() };

    op("alice", &keys[0], 1, create()).await;
    op("bob", &keys[1], 1, SignedOp::Join).await;
    let stream = bus.open_stream(&name("bob")).unwrap();
    op("alice", &keys[0], 2, say("old")).await;
    let pushed = bus.stream_push(&stream).unwrap().unwrap();
    assert_eq!(pushed.messages.len(), 1);
    let old_id: u64 = pushed.messages[0].id.parse().unwrap();
    let (queued, digest) = waiting_of_bob(&bus).await;
    assert_eq!((queued, digest.unread), (1, 1));

    // Bob is still seated when the admin deletes the room.
    op("alice", &keys[0], 3, SignedOp::DeleteRoom).await;
    let (queued, digest) = waiting_of_bob(&bus).await;
    assert_eq!((queued, digest.unread, digest.newest), (0, 0, 0));
    assert!(digest.rooms.is_empty() && digest.from.is_empty());

    // The name is recreated and Bob joins it: still nothing of the old room.
    op("alice", &keys[0], 4, create()).await;
    op("bob", &keys[1], 2, SignedOp::Join).await;
    let (queued, digest) = waiting_of_bob(&bus).await;
    assert_eq!((queued, digest.unread, digest.newest), (0, 0, 0));

    op("alice", &keys[0], 5, say("new")).await;
    let (queued, digest) = waiting_of_bob(&bus).await;
    assert_eq!((queued, digest.unread), (1, 1));
    assert_eq!(digest.rooms, ["r"]);
    assert_eq!(digest.from.len(), 1);
    assert!(digest.from[0].eq_ignore_ascii_case("alice"));
    assert!(digest.newest > old_id);
    let page = plain_as(&bus, "bob").await;
    // A signed post carries its envelope before the body.
    assert_eq!(page.messages.len(), 1);
    assert!(page.messages[0].body.ends_with("\nnew"));
    assert_eq!(page.messages[0].id.parse::<u64>().unwrap(), digest.newest);
}

async fn plain_as(bus: &Bus, who: &str) -> InboxPage {
    bus.check_inbox(&name(who), 0).await.unwrap()
}
