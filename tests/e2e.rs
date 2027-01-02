//! End-to-end encrypted rooms through the real client and a real daemon on a
//! loopback port chosen by the OS (never 9480): MLS groups across three and
//! more clients, adding and removing members, and what the daemon can see.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::IntoResponse;

use mentischat::bus::Bus;
use mentischat::client::{Client, ClientError, Daemon, Identity, UpdatePolicy};
use mentischat::names::{AgentName, RoomName};
use mentischat::signed::Envelope;

/// A daemon on an ephemeral loopback port; the bus is kept for inspection.
struct Harness {
    _dir: tempfile::TempDir,
    clients: std::path::PathBuf,
    daemon: Daemon,
    bus: Arc<Bus>,
}

async fn harness() -> Harness {
    harness_with_capacity(mentischat::bus::DEFAULT_ROOM_CAPACITY).await
}

/// A harness whose rooms keep only their last `capacity` messages.
async fn harness_with_capacity(capacity: usize) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(capacity),
    );
    let app = mentischat::build_router(bus.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    Harness {
        clients: dir.path().join("clients"),
        daemon: Daemon::new(addr),
        bus,
        _dir: dir,
    }
}

impl Harness {
    /// A registered, enrolled client for `name`.
    async fn client(&self, name: &str) -> Client {
        let mut c = self.open(name);
        c.register(false).await.unwrap();
        c.enroll().await.unwrap();
        c
    }

    fn open(&self, name: &str) -> Client {
        open_at(&self.clients, name, self.daemon.clone())
    }

    /// Every message body the room still holds, as the daemon stores it,
    /// read straight from the bus (past any membership check a client faces).
    async fn stored_bodies(&self, room: &str, as_member: &str) -> Vec<(String, String)> {
        let (agent, room) = (
            AgentName::parse(as_member).unwrap(),
            RoomName::parse(room).unwrap(),
        );
        let mut all = Vec::new();
        let mut before = None;
        loop {
            let page = self.bus.room_history(&agent, &room, before).await.unwrap();
            let mut older: Vec<_> = page
                .messages
                .into_iter()
                .map(|m| (m.from, m.body))
                .collect();
            older.append(&mut all);
            all = older;
            match page.next {
                Some(next) => before = Some(next),
                None => return all,
            }
        }
    }
}

fn open_at(dir: &Path, name: &str, daemon: Daemon) -> Client {
    Client::open(Identity::open(dir, name).unwrap(), daemon).unwrap()
}

/// What `who` has decrypted and not yet seen in `room`, as `from: text`.
async fn inbox(who: &mut Client, room: &str) -> Vec<String> {
    who.sync(room).await.unwrap();
    who.take_unread(room)
        .unwrap()
        .into_iter()
        .map(|m| format!("{}: {}", m.from, m.body))
        .collect()
}

/// Alice's room with Bob and Carol added and joined.
async fn trio(h: &Harness) -> (Client, Client, Client) {
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    let mut carol = h.client("carol").await;
    alice.create_room("den", "secret den").await.unwrap();
    alice.add_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    // Only admins add members.
    alice.promote("den", "bob").await.unwrap();
    bob.add_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap();
    alice.sync("den").await.unwrap();
    (alice, bob, carol)
}

/// The whole flow: three clients converge on one epoch and member list and
/// read each other's messages; the daemon holds only ciphertext.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_clients_share_a_group_and_the_daemon_sees_only_ciphertext() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;

    alice.send("den", "the launch code is 7-4-1").await.unwrap();
    bob.send("den", "copy that, rotating the staging key")
        .await
        .unwrap();
    assert_eq!(
        inbox(&mut bob, "den").await,
        ["Alice: the launch code is 7-4-1"]
    );
    assert_eq!(
        inbox(&mut carol, "den").await,
        [
            "Alice: the launch code is 7-4-1",
            "Bob: copy that, rotating the staging key"
        ]
    );
    assert_eq!(
        inbox(&mut alice, "den").await,
        ["Bob: copy that, rotating the staging key"]
    );

    let (epoch_a, mut members_a) = alice.group_members("den").unwrap();
    let (epoch_b, mut members_b) = bob.group_members("den").unwrap();
    let (epoch_c, mut members_c) = carol.group_members("den").unwrap();
    assert_eq!((epoch_a, epoch_a), (epoch_b, epoch_c));
    for m in [&mut members_a, &mut members_b, &mut members_c] {
        m.sort();
    }
    assert_eq!(members_a, ["alice", "bob", "carol"]);
    assert_eq!((&members_a, &members_a), (&members_b, &members_c));

    // The daemon's whole view of the room: opaque, signed, no plaintext.
    let stored = h.stored_bodies("den", "alice").await;
    assert!(stored.len() >= 4, "two commits and two messages at least");
    for (from, body) in &stored {
        assert!(body.starts_with("mentischat-signed/1 "), "{from}: {body}");
        for secret in ["launch code", "7-4-1", "staging key", "rotating"] {
            assert!(
                !body.contains(secret),
                "plaintext leaked to the daemon: {body}"
            );
        }
        assert!(body.contains("mls/1 "));
    }
    // And nothing of it reaches a snapshot: a signed room is never saved.
    h.bus.close().await;
    let snapshot = std::fs::read_dir(h._dir.path().join("daemon"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| std::fs::read(e.path()).unwrap_or_default())
        .any(|bytes| String::from_utf8_lossy(&bytes).contains("launch code"));
    assert!(!snapshot);
}

/// A member removed by the owner cannot read what follows, even holding the
/// ciphertext, whether or not it ever saw the removal Commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_member_cannot_decrypt_later_messages() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    alice.send("den", "before removal").await.unwrap();
    assert_eq!(inbox(&mut carol, "den").await, ["Alice: before removal"]);

    // Control: carol can still read a message from before the removal that she
    // has not synced, so the failures below are about the removal itself.
    alice
        .send("den", "last words before removal")
        .await
        .unwrap();
    let control = h.stored_bodies("den", "alice").await;
    let (from, body) = control.last().unwrap();
    assert_eq!(
        carol.try_decrypt("den", from, body).unwrap().as_deref(),
        Some("last words before removal")
    );

    alice.remove_member("den", "carol").await.unwrap();
    alice
        .send("den", "after removal: the new plan")
        .await
        .unwrap();

    // Bob follows the removal and reads on.
    assert_eq!(
        inbox(&mut bob, "den").await,
        [
            "Alice: before removal",
            "Alice: last words before removal",
            "Alice: after removal: the new plan"
        ]
    );
    // The daemon no longer lets carol read the room at all.
    let err = carol.sync("den").await.unwrap_err();
    assert_eq!(err.daemon_code(), Some("room_not_found"), "{err}");
    let err = carol.send("den", "let me back in").await.unwrap_err();
    assert_eq!(err.daemon_code(), Some("room_not_found"), "{err}");

    // Past the ACL: hand carol every stored ciphertext. She stayed at the
    // epoch before the removal, so none of the later ones decrypts.
    let stored = h.stored_bodies("den", "alice").await;
    let later: Vec<_> = stored
        .iter()
        .filter(|(_, b)| b.contains("mls/1 app"))
        .collect();
    assert_eq!(later.len(), 3, "before, last words, after");
    let mut readable = Vec::new();
    for (from, body) in later {
        if let Some(text) = carol.try_decrypt("den", from, body).unwrap() {
            readable.push(text);
        }
    }
    assert!(
        !readable.iter().any(|t| t.contains("new plan")),
        "carol read a message from after her removal: {readable:?}"
    );
    // The members' view of the group no longer lists her.
    let (_, members) = alice.group_members("den").unwrap();
    assert!(!members.contains(&"carol".to_string()), "{members:?}");
    let (_, members) = bob.group_members("den").unwrap();
    assert!(!members.contains(&"carol".to_string()), "{members:?}");
}

/// Processing the removal Commit ends the removed client's group, even if the
/// daemon had not yet taken it out of the room.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_sees_its_removal_closes_its_group() {
    let h = harness().await;
    let (mut alice, _bob, mut carol) = trio(&h).await;
    alice.commit_removal("den", "carol").await.unwrap();
    carol.sync("den").await.unwrap();
    let err = carol.send("den", "hello?").await.unwrap_err();
    assert!(
        err.to_string().contains("no longer in secure room"),
        "{err}"
    );
    // Finishing the removal at the daemon changes nothing for the group.
    alice.remove_member("den", "carol").await.unwrap();
}

/// A member who leaves is pruned from the group by the owner, and then cannot
/// read what follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_prunes_members_who_left() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    carol.leave_room("den").await.unwrap();
    let pruned = alice.prune("den").await.unwrap();
    assert_eq!(pruned, ["carol"]);
    alice.send("den", "carol is gone").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: carol is gone"]);
    let stored = h.stored_bodies("den", "alice").await;
    for (from, body) in stored.iter().filter(|(_, b)| b.contains("mls/1 app")) {
        let read = carol.try_decrypt("den", from, body);
        assert!(
            !matches!(read, Ok(Some(ref t)) if t.contains("gone")),
            "{read:?}"
        );
    }
    // Pruning again finds nothing to do.
    assert!(alice.prune("den").await.unwrap().is_empty());
}

/// Two members commit at once: the daemon accepts one per epoch, the loser
/// retries on top of the winner, and everyone ends in the same group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_commits_converge_on_one_group() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    let mut dave = h.client("dave").await;
    let mut erin = h.client("erin").await;
    let (a, b) = tokio::join!(
        alice.add_member("den", "dave"),
        bob.add_member("den", "erin")
    );
    a.unwrap();
    b.unwrap();
    dave.join_room("den").await.unwrap();
    erin.join_room("den").await.unwrap();

    let mut views = Vec::new();
    for c in [&mut alice, &mut bob, &mut carol, &mut dave, &mut erin] {
        c.sync("den").await.unwrap();
        let (epoch, mut names) = c.group_members("den").unwrap();
        names.sort();
        views.push((epoch, names));
    }
    assert!(views.windows(2).all(|w| w[0] == w[1]), "{views:?}");
    assert_eq!(views[0].1, ["alice", "bob", "carol", "dave", "erin"]);

    dave.send("den", "everyone here?").await.unwrap();
    for c in [&mut alice, &mut bob, &mut carol, &mut erin] {
        assert_eq!(inbox(c, "den").await, ["Dave: everyone here?"]);
    }
}

/// A client restarted from its files still has its groups and keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_client_keeps_its_groups() {
    let h = harness().await;
    let (alice, mut bob, _carol) = trio(&h).await;
    drop(alice);
    let mut alice = h.open("alice");
    alice.send("den", "back after a restart").await.unwrap();
    assert_eq!(
        inbox(&mut bob, "den").await,
        ["Alice: back after a restart"]
    );
    bob.send("den", "welcome back").await.unwrap();
    assert_eq!(inbox(&mut alice, "den").await, ["Bob: welcome back"]);
    assert_eq!(alice.secure_rooms(), ["den"]);
}

/// A member added later reads what is sent from its epoch on, and the stored
/// history it receives is its own plaintext log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_member_reads_from_its_epoch_on() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    alice.send("den", "old news").await.unwrap();
    let mut dave = h.client("dave").await;
    alice.add_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    bob.sync("den").await.unwrap();
    alice.send("den", "fresh news").await.unwrap();
    assert_eq!(inbox(&mut dave, "den").await, ["Alice: fresh news"]);
    assert_eq!(dave.history("den").len(), 1);
}

/// An agent whose ordinary KeyPackages were all taken can still be added, by
/// its last-resort package, into more than one room; and one process cannot
/// drain it faster than the rate limit lets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drained_agent_is_still_added_by_its_last_resort_package() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    let mut carol = h.client("carol").await;
    let _mallory = h.client("mallory").await;
    let take = |who: &'static str| {
        let daemon = h.daemon.clone();
        async move {
            daemon
                .call(
                    "POST",
                    "/agents/bob/keypackages/take",
                    Some(&serde_json::json!({ "requester": who })),
                )
                .await
        }
    };
    let mut drained = 0;
    let limited = loop {
        match take("mallory").await {
            Ok(v) if v["lastResort"] == false => drained += 1,
            Ok(_) => panic!("took the last resort before the rate limit"),
            Err(e) => break e,
        }
    };
    assert_eq!(limited.daemon_code(), Some("rate_limited"));
    assert_eq!(drained, mentischat::bus::TAKES_PER_REQUESTER);
    // Another requester drains the rest of the ordinary packages.
    for _ in 0..(mentischat::client::session::KEY_PACKAGE_STOCK - drained) {
        take("alice").await.unwrap();
    }
    assert_eq!(take("alice").await.unwrap()["lastResort"], true);

    alice.create_room("one", "").await.unwrap();
    alice.add_member("one", "bob").await.unwrap();
    bob.join_room("one").await.unwrap();
    carol.create_room("two", "").await.unwrap();
    carol.add_member("two", "bob").await.unwrap();
    bob.join_room("two").await.unwrap();

    alice.send("one", "first room").await.unwrap();
    carol.send("two", "second room").await.unwrap();
    assert_eq!(inbox(&mut bob, "one").await, ["Alice: first room"]);
    assert_eq!(inbox(&mut bob, "two").await, ["Carol: second room"]);
}

/// Adding an agent that never published anything fails clearly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adding_an_agent_with_no_key_packages_at_all_fails() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    alice.create_room("den", "").await.unwrap();
    let bare = h.open("bare");
    bare.register(false).await.unwrap();
    let err = alice.add_member("den", "bare").await.unwrap_err();
    assert!(
        matches!(err.daemon_code(), Some("key_required" | "no_key_package"))
            || err.to_string().contains("no key"),
        "{err}"
    );
}

/// Key files are private and a loosened one is refused.
#[tokio::test]
async fn key_files_are_private_and_loose_ones_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let id = Identity::open(dir.path(), "alice").unwrap();
    let key_path = id.dir().join("identity.key");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&key_path), 0o600);
    assert_eq!(mode(id.dir()), 0o700);
    let again = Identity::open(dir.path(), "alice").unwrap();
    assert_eq!(
        again.public(),
        id.public(),
        "the same file gives the same key"
    );
    assert!(!format!("{id:?}").contains(&std::fs::read_to_string(&key_path).unwrap()));

    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Identity::open(dir.path(), "alice").is_err());
    std::fs::write(&key_path, "not hex").unwrap();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Identity::open(dir.path(), "alice").is_err());
}

/// The state file holds group secrets and is private too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_state_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness().await;
    let mut alice = h.client("alice").await;
    alice.create_room("den", "").await.unwrap();
    let state = h.clients.join("alice").join("state.json");
    assert_eq!(
        std::fs::metadata(state).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

/// A secure room refuses a client that never joined it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operations_on_an_unknown_secure_room_are_usage_errors() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    assert!(alice.send("nowhere", "x").await.is_err());
    assert!(alice.sync("nowhere").await.is_err());
    assert!(alice.history("nowhere").is_empty());
    assert!(alice.take_unread("nowhere").unwrap().is_empty());
    assert!(!alice.is_secure("nowhere"));
}

/// Copy `from`'s client directory for `name` to `to`: what a thief of the files
/// holds.
fn clone_client_dir(from: &Path, to: &Path, name: &str) {
    let (src, dst) = (from.join(name), to.join(name));
    std::fs::create_dir_all(&dst).unwrap();
    for file in ["identity.key", "state.json"] {
        std::fs::copy(src.join(file), dst.join(file)).unwrap();
    }
}

/// Post-compromise security: someone who copied a member's files can read what
/// that member could read until the member's next self-update, and nothing sent
/// after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_self_update_locks_out_someone_holding_stolen_state() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    let stolen_dir = h._dir.path().join("stolen");
    clone_client_dir(&h.clients, &stolen_dir, "carol");
    let mut thief = open_at(&stolen_dir, "carol", h.daemon.clone());

    // Control: before the update the thief reads what carol could.
    alice.send("den", "before the update").await.unwrap();
    let wire = h.stored_bodies("den", "alice").await;
    let (from, body) = wire.last().unwrap();
    assert_eq!(
        thief.try_decrypt("den", from, body).unwrap().as_deref(),
        Some("before the update")
    );

    carol.self_update("den").await.unwrap();
    alice.sync("den").await.unwrap();
    bob.sync("den").await.unwrap();
    alice
        .send("den", "after the update: rotate everything")
        .await
        .unwrap();
    assert_eq!(
        inbox(&mut carol, "den").await,
        [
            "Alice: before the update",
            "Alice: after the update: rotate everything"
        ]
    );
    assert!(inbox(&mut bob, "den")
        .await
        .contains(&"Alice: after the update: rotate everything".to_string()));

    let wire = h.stored_bodies("den", "alice").await;
    let (from, body) = wire.last().unwrap();
    assert_eq!(thief.try_decrypt("den", from, body).unwrap(), None);
    // The group moved on without the thief: epochs differ.
    assert!(carol.group_members("den").unwrap().0 > thief.group_members("den").unwrap().0);
}

/// The policy fires by message count, by time, and right after joining, and a
/// disabled policy never does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_update_policy_fires_by_count_by_time_and_on_joining() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    alice.create_room("den", "").await.unwrap();
    alice.add_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    let epoch = |c: &Client| c.group_members("den").unwrap().0;
    let by_count = UpdatePolicy {
        messages: 3,
        interval: std::time::Duration::ZERO,
    };
    let never = UpdatePolicy {
        messages: 0,
        interval: std::time::Duration::ZERO,
    };

    // A fresh joiner is due at once, once.
    assert!(!bob.maybe_self_update("den", &never).await.unwrap());
    assert!(bob.maybe_self_update("den", &by_count).await.unwrap());
    assert!(!bob.maybe_self_update("den", &by_count).await.unwrap());
    alice.sync("den").await.unwrap();

    // The creator is not due until it has sent three.
    let before = epoch(&alice);
    for i in 0..2 {
        alice.send("den", &format!("m{i}")).await.unwrap();
        assert!(!alice.maybe_self_update("den", &by_count).await.unwrap());
    }
    alice.send("den", "m2").await.unwrap();
    assert!(!alice.maybe_self_update("den", &never).await.unwrap());
    assert!(alice.maybe_self_update("den", &by_count).await.unwrap());
    assert_eq!(epoch(&alice), before + 1);
    assert!(
        !alice.maybe_self_update("den", &by_count).await.unwrap(),
        "count reset"
    );

    // By time.
    let by_time = UpdatePolicy {
        messages: 0,
        interval: std::time::Duration::from_millis(500),
    };
    assert!(!alice.maybe_self_update("den", &by_time).await.unwrap());
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(alice.maybe_self_update("den", &by_time).await.unwrap());
    // Bob follows every update and still reads.
    alice.send("den", "still readable").await.unwrap();
    assert!(inbox(&mut bob, "den")
        .await
        .contains(&"Alice: still readable".to_string()));
    assert!(!alice.maybe_self_update("nowhere", &by_count).await.unwrap());
}

/// A client that missed Commits past the daemon's retention reports `Behind`
/// (and keeps reporting it), an up-to-date member re-adds it, and it reads
/// again, keeping the plaintext it already had.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_fell_behind_is_re_added_and_reads_again() {
    let h = harness_with_capacity(6).await;
    let (mut alice, _bob, mut carol) = trio(&h).await;
    alice.send("den", "carol reads this").await.unwrap();
    assert_eq!(inbox(&mut carol, "den").await, ["Alice: carol reads this"]);

    for _ in 0..8 {
        alice.self_update("den").await.unwrap();
    }
    let err = carol.sync("den").await.unwrap_err();
    assert!(
        matches!(err, mentischat::client::ClientError::Behind { .. }),
        "{err}"
    );
    let again = carol.sync("den").await.unwrap_err();
    assert!(
        matches!(again, mentischat::client::ClientError::Behind { .. }),
        "{again}"
    );
    assert_eq!(carol.history("den").len(), 1, "what it read is kept");

    alice.readd_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap();
    alice.send("den", "welcome back").await.unwrap();
    assert_eq!(inbox(&mut carol, "den").await, ["Alice: welcome back"]);
    carol.send("den", "thanks").await.unwrap();
    assert!(inbox(&mut alice, "den")
        .await
        .contains(&"Carol: thanks".to_string()));
    let (_, mut names) = alice.group_members("den").unwrap();
    names.sort();
    assert_eq!(
        names,
        ["alice", "bob", "carol"],
        "one leaf for carol, not two"
    );
    assert_eq!(carol.history("den").len(), 3);
}

/// Re-adding someone who is not in the room is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn re_adding_a_stranger_is_refused() {
    let h = harness().await;
    let (mut alice, _bob, _carol) = trio(&h).await;
    let _eve = h.client("eve").await;
    let err = alice.readd_member("den", "eve").await.unwrap_err();
    assert!(err.to_string().contains("not a member"), "{err}");
}

/// Serve `snapshot` (an older daemon state restored from disk) on a new port.
async fn restored_daemon(snapshot: &[u8]) -> Daemon {
    let bus = Arc::new(Bus::from_snapshot_bytes(snapshot).unwrap());
    let app = mentischat::build_router(bus);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    Daemon::new(addr)
}

/// A daemon put back to an older snapshot shows an older epoch than the group
/// the client holds: the client notices, refuses the room, and resumes only
/// when told to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolled_back_epoch_is_detected_and_blocks_the_room() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    alice.sync("den").await.unwrap();
    let old = h.bus.snapshot_bytes();
    alice.self_update("den").await.unwrap();
    bob.sync("den").await.unwrap();
    bob.self_update("den").await.unwrap();

    let older = restored_daemon(&old).await;
    let mut bob = Client::open(Identity::open(&h.clients, "bob").unwrap(), older.clone()).unwrap();
    let err = bob.sync("den").await.unwrap_err();
    assert!(
        matches!(err, mentischat::client::ClientError::RolledBack { .. }),
        "{err}"
    );
    // It stays blocked: no sync, no send, no add, until accepted.
    assert!(matches!(
        bob.send("den", "x").await.unwrap_err(),
        mentischat::client::ClientError::RolledBack { .. }
    ));
    assert!(matches!(
        bob.sync("den").await.unwrap_err(),
        mentischat::client::ClientError::RolledBack { .. }
    ));
    // The flag survives a restart of the client.
    let mut again =
        Client::open(Identity::open(&h.clients, "bob").unwrap(), older.clone()).unwrap();
    assert!(again.sync("den").await.is_err());
    again.accept_rollback("den").await.unwrap();
    assert!(!matches!(
        again.sync("den").await,
        Err(mentischat::client::ClientError::RolledBack { .. })
    ));
}

/// A rollback that keeps the epoch but loses operations the client got
/// accepted is detected by the counter the daemon reports for the client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_that_loses_the_clients_own_operations_is_detected() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    bob.sync("den").await.unwrap();
    alice.sync("den").await.unwrap();
    let old = h.bus.snapshot_bytes();
    bob.send("den", "accepted, then rolled away").await.unwrap();
    let older = restored_daemon(&old).await;
    let mut bob = Client::open(Identity::open(&h.clients, "bob").unwrap(), older.clone()).unwrap();
    let err = bob.sync("den").await.unwrap_err();
    assert!(
        matches!(&err, mentischat::client::ClientError::RolledBack { detail, .. } if detail.contains("counter")),
        "{err}"
    );
}

/// An honest daemon never trips the check, including across a restart that
/// loses nothing and many commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_honest_restart_is_not_a_rollback() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    for _ in 0..3 {
        alice.self_update("den").await.unwrap();
        bob.sync("den").await.unwrap();
    }
    bob.send("den", "hi").await.unwrap();
    let same = restored_daemon(&h.bus.snapshot_bytes()).await;
    let mut bob = Client::open(Identity::open(&h.clients, "bob").unwrap(), same).unwrap();
    bob.sync("den").await.unwrap();
    bob.send("den", "still fine").await.unwrap();
}

/// A secure room's calls refuse joining a room already joined and naming a
/// room the client holds no group for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secure_room_calls_refuse_a_second_join_and_an_unknown_room() {
    use mentischat::client::ClientError;

    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let usage = |e: ClientError| match e {
        ClientError::Usage(text) => text,
        other => panic!("expected a usage error, got {other:?}"),
    };

    alice.readd_member("den", "bob").await.unwrap();
    let said = usage(bob.join_room("den").await.unwrap_err());
    assert!(said.contains("already in secure room den"), "{said}");

    let said = usage(bob.sync("nowhere").await.unwrap_err());
    assert!(said.contains("no secure room nowhere"), "{said}");
    assert!(bob.take_unread("nowhere").unwrap().is_empty());
    // The rollback checks ask the daemon first, then the local groups.
    for result in [
        bob.check_rollback("nowhere").await,
        bob.accept_rollback("nowhere").await,
    ] {
        match result.unwrap_err() {
            ClientError::Usage(text) => assert!(text.contains("no secure room nowhere"), "{text}"),
            ClientError::Daemon { code, .. } => assert_eq!(code, "room_not_found"),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(bob.group_members("nowhere").is_err());
    assert!(bob.unread_counts().contains_key("den"));
}

/// Only an admin of a signed room mints an invite for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_signed_rooms_admin_creates_invites() {
    use mentischat::client::ClientError;

    let h = harness().await;
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    alice
        .create_signed_room("lobby", "a public room", true)
        .await
        .unwrap();
    bob.join_signed("lobby").await.unwrap();
    let refused = bob.create_invite("lobby", None, None).await.unwrap_err();
    assert!(
        matches!(&refused, ClientError::Usage(text) if text.contains("only an admin of lobby")),
        "{refused:?}"
    );
    assert!(alice.create_invite("lobby", None, None).await.is_ok());
}

/// Adding an agent again before it joins, or after, leaves the inviter's room
/// usable: the daemon answers the repeated invite `ok` without changing
/// anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_invite_is_not_taken_for_a_rollback() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    alice.create_room("den", "secret den").await.unwrap();
    alice.add_member("den", "bob").await.unwrap();
    // The second add cannot succeed, bob being in the group already.
    let _ = alice.add_member("den", "bob").await;
    alice.sync("den").await.unwrap();
    bob.join_room("den").await.unwrap();
    let _ = alice.add_member("den", "bob").await;
    alice.sync("den").await.unwrap();
    alice.send("den", "still here").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: still here"]);
}

/// What the network does to the next Commit a client posts.
const LOSE_REPLY: u8 = 1;
const LOSE_REQUEST: u8 = 2;
/// What the daemon does to the next lookup of `dave`'s or `erin`'s key: fail
/// for now, or answer that there is none.
const LOOKUP_DOWN: u8 = 3;
const LOOKUP_GONE: u8 = 4;
/// Keep the next encrypted message's body and never pass it on.
const KEEP_MESSAGE: u8 = 5;
/// Keep the next Welcome fetched instead of handing it over, and hand it over
/// at a later fetch.
const KEEP_WELCOME: u8 = 6;
const OLD_WELCOME: u8 = 7;

/// A harness behind a link that can lose one Commit's reply (the daemon has
/// taken it) or its request (the daemon never sees it). The client gets a 502
/// either way, as it would from a proxy in front of a server.
async fn lossy_harness() -> (Harness, Arc<AtomicU8>) {
    lossy_harness_with(mentischat::bus::DEFAULT_ROOM_CAPACITY).await
}

/// A [`lossy_harness`] whose rooms keep only their last `capacity` messages.
async fn lossy_harness_with(capacity: usize) -> (Harness, Arc<AtomicU8>) {
    let (h, fault, _) = faulty_harness(capacity).await;
    (h, fault)
}

/// A [`lossy_harness`] that also hands out the body [`KEEP_MESSAGE`] kept.
async fn faulty_harness(capacity: usize) -> (Harness, Arc<AtomicU8>, Arc<Mutex<String>>) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(capacity),
    );
    let fault = Arc::new(AtomicU8::new(0));
    let armed = fault.clone();
    let kept = Arc::new(Mutex::new(String::new()));
    let keeping = kept.clone();
    let welcome = Arc::new(Mutex::new(Vec::new()));
    let app = mentischat::build_router(bus.clone()).layer(axum::middleware::from_fn(
        move |request: Request, next: Next| {
            let armed = armed.clone();
            let keeping = keeping.clone();
            let welcome = welcome.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let commit = body.windows(12).any(|w| w == b"mls/1 commit");
                let message = body.windows(9).any(|w| w == b"mls/1 app");
                let lookup = ["/agents/dave/key", "/agents/erin/key"]
                    .iter()
                    .any(|p| parts.uri.path().eq_ignore_ascii_case(p));
                let wanted = armed.load(Ordering::SeqCst);
                let due = match wanted {
                    LOSE_REPLY | LOSE_REQUEST => commit,
                    LOOKUP_DOWN | LOOKUP_GONE => lookup && parts.method == "GET",
                    KEEP_MESSAGE => message,
                    KEEP_WELCOME | OLD_WELCOME => parts.uri.path().ends_with("/welcome"),
                    _ => false,
                };
                if due {
                    armed.store(0, Ordering::SeqCst);
                }
                if due && wanted == KEEP_MESSAGE {
                    let sent: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    *keeping.lock().unwrap() = sent["body"].as_str().unwrap().to_string();
                }
                let request = Request::from_parts(parts, body.into());
                match if due { wanted } else { 0 } {
                    LOSE_REPLY => {
                        next.run(request).await;
                        StatusCode::BAD_GATEWAY.into_response()
                    }
                    LOSE_REQUEST | KEEP_MESSAGE => StatusCode::BAD_GATEWAY.into_response(),
                    LOOKUP_DOWN => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    LOOKUP_GONE => StatusCode::NOT_FOUND.into_response(),
                    KEEP_WELCOME => {
                        let response = next.run(request).await;
                        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                            .await
                            .unwrap();
                        *welcome.lock().unwrap() = body.to_vec();
                        StatusCode::BAD_GATEWAY.into_response()
                    }
                    OLD_WELCOME => {
                        let body = welcome.lock().unwrap().clone();
                        ([("content-type", "application/json")], body).into_response()
                    }
                    _ => next.run(request).await,
                }
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let h = Harness {
        clients: dir.path().join("clients"),
        daemon: Daemon::new(addr),
        bus,
        _dir: dir,
    };
    (h, fault, kept)
}

/// Everyone still reads everyone, and the committer can still commit.
async fn assert_room_works(alice: &mut Client, bob: &mut Client, carol: &mut Client) {
    alice.send("den", "from alice").await.unwrap();
    assert_eq!(inbox(bob, "den").await, ["Alice: from alice"]);
    bob.send("den", "from bob").await.unwrap();
    assert_eq!(inbox(alice, "den").await, ["Bob: from bob"]);
    alice.self_update("den").await.unwrap();
    alice.send("den", "after my new key").await.unwrap();
    assert_eq!(
        inbox(carol, "den").await,
        [
            "Alice: from alice",
            "Bob: from bob",
            "Alice: after my new key"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_whose_reply_is_lost_still_takes_effect_for_its_author() {
    for restart in [false, true] {
        let (h, fault) = lossy_harness().await;
        let (mut alice, mut bob, mut carol) = trio(&h).await;
        fault.store(LOSE_REPLY, Ordering::SeqCst);
        alice.self_update("den").await.unwrap_err();
        if restart {
            drop(alice);
            alice = h.open("alice");
        }
        bob.send("den", "hello").await.unwrap();
        assert_eq!(
            inbox(&mut alice, "den").await,
            ["Bob: hello"],
            "restart {restart}"
        );
        assert_eq!(inbox(&mut carol, "den").await, ["Bob: hello"]);
        bob.sync("den").await.unwrap();
        bob.take_unread("den").unwrap();
        assert_room_works(&mut alice, &mut bob, &mut carol).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_can_post_right_after_losing_a_commit_reply() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    fault.store(LOSE_REPLY, Ordering::SeqCst);
    alice.self_update("den").await.unwrap_err();
    assert_room_works(&mut alice, &mut bob, &mut carol).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_that_never_arrived_is_dropped() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    fault.store(LOSE_REQUEST, Ordering::SeqCst);
    alice.self_update("den").await.unwrap_err();
    assert_room_works(&mut alice, &mut bob, &mut carol).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_add_whose_commit_reply_is_lost_works_when_tried_again() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    let mut dave = h.client("dave").await;
    fault.store(LOSE_REPLY, Ordering::SeqCst);
    alice.add_member("den", "dave").await.unwrap_err();
    alice.add_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    alice.send("den", "welcome").await.unwrap();
    assert_eq!(inbox(&mut dave, "den").await, ["Alice: welcome"]);
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: welcome"]);
    assert_eq!(inbox(&mut carol, "den").await, ["Alice: welcome"]);
}

/// The epoch the daemon wants the next Commit in `den` to name.
async fn wire_epoch(h: &Harness) -> u64 {
    let (alice, den) = (
        AgentName::parse("alice").unwrap(),
        RoomName::parse("den").unwrap(),
    );
    h.bus.signed_room_info(&alice, &den).await.unwrap().epoch
}

/// The text of the first Commit `from` posted to `den`.
async fn first_commit_of(h: &Harness, from: &str) -> String {
    h.stored_bodies("den", "alice")
        .await
        .into_iter()
        .filter(|(who, _)| who.eq_ignore_ascii_case(from))
        .map(|(_, stored)| Envelope::parse(&stored).unwrap().body.to_string())
        .find(|body| body.starts_with("mls/1 commit "))
        .unwrap()
}

/// `commit` posted again as the Commit for epoch `wire`.
fn relabel(commit: &str, wire: u64) -> String {
    let hex = commit.rsplit(' ').next().unwrap();
    format!("mls/1 commit {wire} {hex}")
}

/// `commit` relabelled for `wire`, claiming to be from the MLS epoch `epoch`:
/// the eight bytes after the version, wire format and group id `den`.
fn from_the_future(commit: &str, wire: u64, epoch: u64) -> String {
    let hex = commit.rsplit(' ').next().unwrap();
    let (head, tail) = (&hex[..16], &hex[32..]);
    format!("mls/1 commit {wire} {head}{epoch:016x}{tail}")
}

/// Any member can post anything the daemon takes for a Commit. The room goes
/// on, an admin can remove the sender, and later joiners and Commits work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn junk_from_a_member_does_not_freeze_the_room() {
    for junk in ["not MLS", "a replayed Commit", "a future epoch"] {
        let (h, fault) = lossy_harness().await;
        let (mut alice, mut bob, mut carol) = trio(&h).await;
        let wire = wire_epoch(&h).await;
        let body = match junk {
            "not MLS" => format!("mls/1 commit {wire} deadbeef"),
            "a replayed Commit" => relabel(&first_commit_of(&h, "alice").await, wire),
            _ => from_the_future(&first_commit_of(&h, "alice").await, wire, wire + 5),
        };
        carol.send_signed("den", &body).await.unwrap();

        alice.send("den", "still talking").await.unwrap();
        bob.sync("den")
            .await
            .unwrap_or_else(|e| panic!("{junk}: {e}"));
        assert_eq!(
            bob.take_unread("den").unwrap()[0].body,
            "still talking",
            "{junk}"
        );
        alice
            .remove_member("den", "carol")
            .await
            .unwrap_or_else(|e| panic!("{junk}: {e}"));

        // A Commit whose reply is lost still settles after the junk.
        fault.store(LOSE_REPLY, Ordering::SeqCst);
        bob.self_update("den").await.unwrap_err();
        bob.send("den", "after my new key").await.unwrap();
        assert_eq!(
            inbox(&mut alice, "den").await,
            ["Bob: after my new key"],
            "{junk}"
        );

        let mut dave = h.client("dave").await;
        alice.add_member("den", "dave").await.unwrap();
        dave.join_room("den").await.unwrap();
        dave.self_update("den")
            .await
            .unwrap_or_else(|e| panic!("{junk}: {e}"));
        dave.send("den", "hi").await.unwrap();
        assert_eq!(inbox(&mut alice, "den").await, ["Dave: hi"], "{junk}");
        assert_eq!(inbox(&mut bob, "den").await, ["Dave: hi"], "{junk}");
    }
}

/// A member that cannot check who a Commit adds for now tries again; one told
/// there is no such key skips it, and asks to be added again once an admin is
/// seen to have gone on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_lookup_that_fails_is_retried_and_a_refused_one_ends_in_a_re_add() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let mut dave = h.client("dave").await;
    alice.add_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    alice.send("den", "welcome dave").await.unwrap();
    fault.store(LOOKUP_DOWN, Ordering::SeqCst);
    bob.sync("den").await.unwrap_err();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: welcome dave"]);

    let _erin = h.client("erin").await;
    alice.add_member("den", "erin").await.unwrap();
    fault.store(LOOKUP_GONE, Ordering::SeqCst);
    bob.sync("den").await.unwrap();
    alice.send("den", "on we go").await.unwrap();
    let err = bob.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    alice.readd_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    alice.send("den", "back again").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: back again"]);
}

/// A member cannot stop the room by posting another member's message as its
/// own: the message is skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_posted_under_another_name_is_skipped() {
    let (h, fault, kept) = faulty_harness(mentischat::bus::DEFAULT_ROOM_CAPACITY).await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    fault.store(KEEP_MESSAGE, Ordering::SeqCst);
    alice.send("den", "mine").await.unwrap_err();
    let body = kept.lock().unwrap().clone();
    carol.send_signed("den", &body).await.unwrap();
    alice.send("den", "real").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: real"]);
}

/// A daemon put back to before a Commit nobody could use shows no older MLS
/// epoch, and is still caught.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolled_back_daemon_is_caught_after_a_skipped_commit() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    bob.sync("den").await.unwrap();
    let old = h.bus.snapshot_bytes();
    let wire = wire_epoch(&h).await;
    carol
        .send_signed("den", &format!("mls/1 commit {wire} deadbeef"))
        .await
        .unwrap();
    alice.send("den", "x").await.unwrap();
    bob.sync("den").await.unwrap();
    drop(bob);
    let older = restored_daemon(&old).await;
    let mut bob = Client::open(Identity::open(&h.clients, "bob").unwrap(), older).unwrap();
    let err = bob.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::RolledBack { .. }), "{err}");
    bob.accept_rollback("den").await.unwrap();
    assert!(!matches!(
        bob.sync("den").await,
        Err(ClientError::RolledBack { .. })
    ));
}

/// The daemon removes the member before the Commit that takes its leaf out, so
/// a Commit that never lands is finished by the next prune.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_whose_commit_is_lost_is_finished_by_prune() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    fault.store(LOSE_REQUEST, Ordering::SeqCst);
    let err = alice.remove_member("den", "carol").await.unwrap_err();
    assert!(matches!(err, ClientError::LeafKept { .. }), "{err}");
    let said = err.to_string();
    assert!(said.contains("carol is out of den"), "{said}");
    assert!(said.contains("may still be in the group"), "{said}");
    assert!(said.contains("an admin's client takes it out"), "{said}");
    assert_eq!(alice.prune("den").await.unwrap(), ["carol"]);
    alice.send("den", "just us").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: just us"]);
}

/// With no other admin to ask, every member is asked to add the admin back:
/// it is added once, however many answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_admin_that_fell_behind_is_added_back_once() {
    let h = harness_with_capacity(3).await;
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    let mut carol = h.client("carol").await;
    alice.create_room("den", "secret den").await.unwrap();
    alice.add_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    alice.add_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap();
    alice.sync("den").await.unwrap();
    for _ in 0..3 {
        bob.self_update("den").await.unwrap();
        carol.self_update("den").await.unwrap();
    }
    let err = alice.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    let asked = alice
        .send_direct("bob", "mentischat/readd den")
        .await
        .unwrap();
    let asked: u64 = asked["id"].as_str().unwrap().parse().unwrap();
    let before = wire_epoch(&h).await;
    let (b, c) = tokio::join!(
        bob.answer_readd("den", "alice", asked),
        carol.answer_readd("den", "alice", asked)
    );
    b.unwrap();
    c.unwrap();
    // One Commit takes the old leaf out and one adds the admin back.
    assert_eq!(wire_epoch(&h).await, before + 2);
    // An old request is not answered again.
    bob.answer_readd("den", "alice", asked).await.unwrap();
    assert_eq!(wire_epoch(&h).await, before + 2);
    alice.join_room("den").await.unwrap();
    alice.send("den", "I am back").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: I am back"]);
}

/// A Commit with no answer that has since left the room's history can never be
/// settled from it: the client is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_that_left_the_history_unsettled_leaves_its_author_behind() {
    let (h, fault) = lossy_harness_with(3).await;
    let (mut alice, _bob, mut carol) = trio(&h).await;
    fault.store(LOSE_REPLY, Ordering::SeqCst);
    alice.self_update("den").await.unwrap_err();
    // One member's messages, no admin's, prove nothing by themselves.
    for i in 0..4 {
        carol.sync("den").await.unwrap();
        carol.send("den", &format!("message {i}")).await.unwrap();
    }
    let err = alice.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    carol.readd_member("den", "alice").await.unwrap();
    alice.join_room("den").await.unwrap();
    alice.send("den", "back").await.unwrap();
    assert_eq!(
        inbox(&mut carol, "den").await.last().unwrap(),
        "Alice: back"
    );
}

/// An agent added again before it joined may still hold the first Welcome.
/// Joining with it ends in a group it was since removed from, and it is added
/// once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outdated_welcome_leaves_the_joiner_behind_and_not_shut_out() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let mut dave = h.client("dave").await;
    alice.add_member("den", "dave").await.unwrap();
    fault.store(KEEP_WELCOME, Ordering::SeqCst);
    dave.join_room("den").await.unwrap_err();
    alice.add_member("den", "dave").await.unwrap();
    fault.store(OLD_WELCOME, Ordering::SeqCst);
    dave.join_room("den").await.unwrap();
    // The first sync reads its own leaf going; from then on it is behind.
    dave.sync("den").await.unwrap();
    let err = dave.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    alice.readd_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    alice.send("den", "there you are").await.unwrap();
    assert_eq!(inbox(&mut dave, "den").await, ["Alice: there you are"]);
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: there you are"]);
}

/// A skipped Commit is named in the client's log, with why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skipped_commit_is_logged_with_its_sender() {
    let (logs, _guard) = common::capture_logs();
    let h = harness().await;
    let (_alice, mut bob, mut carol) = trio(&h).await;
    bob.sync("den").await.unwrap();
    let wire = wire_epoch(&h).await;
    carol
        .send_signed("den", &format!("mls/1 commit {wire} deadbeef"))
        .await
        .unwrap();
    bob.sync("den").await.unwrap();
    let seen = logs.lines().join("\n");
    assert!(
        seen.contains("skipped a Commit") && seen.to_lowercase().contains("carol"),
        "{seen}"
    );
    assert!(!seen.contains("deadbeef"), "{seen}");
}

/// Removing a member that already left is refused by the daemon, and still
/// takes its leaf out of the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_member_that_left_takes_its_leaf_out() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    carol.leave_room("den").await.unwrap();
    let err = alice.remove_member("den", "carol").await.unwrap_err();
    assert_eq!(err.daemon_code(), Some("not_a_member"), "{err}");
    bob.sync("den").await.unwrap();
    let (_, members) = bob.group_members("den").unwrap();
    assert_eq!(members, ["alice", "bob"]);
}

/// A ban whose Commit fails has still banned, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ban_whose_commit_is_lost_says_the_member_is_out() {
    let (h, fault) = lossy_harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    fault.store(LOSE_REQUEST, Ordering::SeqCst);
    let err = alice.ban("den", "carol").await.unwrap_err();
    assert!(matches!(err, ClientError::LeafKept { .. }), "{err}");
    assert!(err.to_string().contains("carol is out of den"), "{err}");
    let shut_out = carol.sync("den").await.unwrap_err();
    assert_eq!(shut_out.daemon_code(), Some("room_not_found"), "{shut_out}");
    assert_eq!(alice.prune("den").await.unwrap(), ["carol"]);
    alice.send("den", "just us").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: just us"]);
}

/// A Commit from before a client joined is passed in silence, also after a
/// re-add; one posted again afterwards is reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_commits_posted_since_the_join_are_reported_as_skipped() {
    let (logs, _guard) = common::capture_logs();
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    for _ in 0..3 {
        bob.self_update("den").await.unwrap();
    }
    let mut dave = h.client("dave").await;
    alice.add_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    dave.sync("den").await.unwrap();
    carol.sync("den").await.unwrap();
    alice.readd_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap_err();
    carol.sync("den").await.ok();
    carol.join_room("den").await.unwrap();
    carol.sync("den").await.unwrap();
    let said = |logs: &mentischat::tui::LogBuffer| logs.lines().join("\n");
    assert!(!said(&logs).contains("skipped a Commit"), "{}", said(&logs));

    let old = first_commit_of(&h, "alice").await;
    let wire = wire_epoch(&h).await;
    bob.send_signed("den", &relabel(&old, wire)).await.unwrap();
    dave.sync("den").await.unwrap();
    assert_eq!(
        said(&logs).matches("skipped a Commit").count(),
        1,
        "{}",
        said(&logs)
    );
}

/// `alice`'s secure room `den` with `others` in it, all ordinary members.
async fn den_of(h: &Harness, others: &[&str]) -> (Client, Vec<Client>) {
    let mut alice = h.client("alice").await;
    alice.create_room("den", "secret den").await.unwrap();
    let mut members = Vec::new();
    for name in others {
        let mut member = h.client(name).await;
        alice.add_member("den", name).await.unwrap();
        member.join_room("den").await.unwrap();
        members.push(member);
    }
    alice.sync("den").await.unwrap();
    for member in &mut members {
        member.sync("den").await.unwrap();
    }
    (alice, members)
}

/// Have `member` post a Commit claiming an epoch well ahead of the room's.
async fn claim_a_later_epoch(h: &Harness, member: &mut Client) {
    let wire = wire_epoch(h).await;
    let forged = from_the_future(&first_commit_of(h, "alice").await, wire, wire + 5);
    member.send_signed("den", &forged).await.unwrap();
}

/// A claim from a member that then leaves the daemon moves nobody, whether or
/// not they read it before it left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_from_a_member_that_deregisters_moves_nobody() {
    let h = harness().await;
    let (mut alice, mut others) = den_of(&h, &["bob", "carol"]).await;
    let mut carol = others.pop().unwrap();
    let mut bob = others.pop().unwrap();
    claim_a_later_epoch(&h, &mut carol).await;
    carol.deregister().await.unwrap();
    bob.sync("den").await.unwrap();
    alice.sync("den").await.unwrap();
    alice.send("den", "all here").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: all here"]);
}

/// Two members together are believed by an ordinary member and never by an
/// admin, which puts them out and adds the others back. One member's word is
/// not enough however often it is given.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_members_together_never_move_an_admin() {
    let (logs, _guard) = common::capture_logs();
    let h = harness().await;
    let (mut alice, mut others) = den_of(&h, &["bob", "carol", "dave"]).await;
    let mut dave = others.pop().unwrap();
    let mut carol = others.pop().unwrap();
    let mut bob = others.pop().unwrap();
    for _ in 0..2 {
        claim_a_later_epoch(&h, &mut carol).await;
        bob.sync("den").await.unwrap();
    }
    claim_a_later_epoch(&h, &mut dave).await;
    let err = bob.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    alice.sync("den").await.unwrap();
    alice.sync("den").await.unwrap();
    let said = logs.lines().join("\n");
    assert_eq!(said.matches("two members claim").count(), 1, "{said}");
    alice.remove_member("den", "carol").await.unwrap();
    alice.remove_member("den", "dave").await.unwrap();
    alice.readd_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    alice.send("den", "just us").await.unwrap();
    assert_eq!(inbox(&mut bob, "den").await, ["Alice: just us"]);
}

/// A claim that was believed is read: after the re-add it does not count
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_that_was_believed_is_not_read_again() {
    let h = harness().await;
    let (mut alice, mut others) = den_of(&h, &["bob", "dave"]).await;
    let mut dave = others.pop().unwrap();
    let mut bob = others.pop().unwrap();
    alice.promote("den", "bob").await.unwrap();
    // Sent as a message, which its author's own client never reads.
    let wire = wire_epoch(&h).await;
    let forged = from_the_future(&first_commit_of(&h, "alice").await, wire, wire + 5).replacen(
        "mls/1 commit",
        "mls/1 app",
        1,
    );
    bob.send_signed("den", &forged).await.unwrap();
    let err = dave.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
    bob.readd_member("den", "dave").await.unwrap();
    dave.join_room("den").await.unwrap();
    bob.send("den", "welcome back").await.unwrap();
    assert_eq!(inbox(&mut dave, "den").await, ["Bob: welcome back"]);
}

/// Commits that leave the history between the add and the join leave no gap
/// the joiner can count; an admin's next one shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commits_gone_before_the_join_show_only_by_a_claim() {
    let h = harness_with_capacity(3).await;
    let (mut alice, mut others) = den_of(&h, &["bob"]).await;
    let mut bob = others.pop().unwrap();
    let mut dave = h.client("dave").await;
    alice.add_member("den", "dave").await.unwrap();
    for _ in 0..4 {
        bob.self_update("den").await.unwrap();
        alice.sync("den").await.unwrap();
    }
    // One ordinary member's word is all that shows it.
    dave.join_room("den").await.unwrap();
    dave.sync("den").await.unwrap();
    alice.self_update("den").await.unwrap();
    let err = dave.sync("den").await.unwrap_err();
    assert!(matches!(err, ClientError::Behind { .. }), "{err}");
}
