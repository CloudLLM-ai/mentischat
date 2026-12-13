//! Failure paths and edge cases of `Client` (the secure-room session): damaged
//! state files, counters that fell behind, a hostile or confused peer, and
//! admin-only operations tried by a plain member.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::client::{Client, ClientError, Daemon, Identity};
use mentischat::signed::{
    direct_payload, hex_decode_vec, hex_encode, key_packages_payload, reclaim_payload,
    register_key_payload, Envelope, SignedOp,
};
use serde_json::json;

struct Harness {
    _dir: tempfile::TempDir,
    clients: std::path::PathBuf,
    daemon: Daemon,
    bus: Arc<Bus>,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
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

fn open_at(dir: &Path, name: &str, daemon: Daemon) -> Client {
    Client::open(Identity::open(dir, name).unwrap(), daemon).unwrap()
}

impl Harness {
    async fn client(&self, name: &str) -> Client {
        let mut c = open_at(&self.clients, name, self.daemon.clone());
        c.register(false).await.unwrap();
        c.enroll().await.unwrap();
        c
    }

    fn identity(&self, name: &str) -> Identity {
        Identity::open(&self.clients, name).unwrap()
    }

    /// Every stored wire body in `room`, oldest first, read past membership checks.
    async fn bodies(&self, room: &str, as_member: &str) -> Vec<(String, String)> {
        use mentischat::names::{AgentName, RoomName};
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

/// Alice's secure room `den` with Bob and Carol in it; only Alice is admin.
async fn trio(h: &Harness) -> (Client, Client, Client) {
    let mut alice = h.client("alice").await;
    let mut bob = h.client("bob").await;
    let mut carol = h.client("carol").await;
    alice.create_room("den", "secret den").await.unwrap();
    alice.add_member("den", "bob").await.unwrap();
    bob.join_room("den").await.unwrap();
    alice.add_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap();
    alice.sync("den").await.unwrap();
    bob.sync("den").await.unwrap();
    (alice, bob, carol)
}

fn storage_error(e: ClientError) -> String {
    match e {
        ClientError::Storage(m) => m,
        other => panic!("expected a storage error, got {other:?}"),
    }
}

#[tokio::test]
async fn damaged_state_files_are_refused_with_the_file_named() {
    let root = tempfile::tempdir().unwrap();
    let daemon = Daemon::local();
    let state = root.path().join("vega").join("state.json");

    let identity = Identity::open(root.path(), "Vega").unwrap();
    std::fs::write(&state, b"{ not json").unwrap();
    let msg = storage_error(Client::open(identity, daemon.clone()).unwrap_err());
    assert!(msg.contains("state.json"), "{msg}");

    let identity = Identity::open(root.path(), "Vega").unwrap();
    std::fs::write(&state, br#"{"storage":[["zz","zz"]],"rooms":{}}"#).unwrap();
    let msg = storage_error(Client::open(identity, daemon.clone()).unwrap_err());
    assert!(msg.contains("bad hex"), "{msg}");

    // A state path that cannot be read as a file (a directory) is not
    // mistaken for "no state yet".
    std::fs::remove_file(&state).unwrap();
    std::fs::create_dir(&state).unwrap();
    let identity = Identity::open(root.path(), "Vega").unwrap();
    let msg = storage_error(Client::open(identity, daemon).unwrap_err());
    assert!(msg.contains("state.json"), "{msg}");
}

#[tokio::test]
async fn a_client_prints_without_leaking_its_seed() {
    let root = tempfile::tempdir().unwrap();
    let identity = Identity::open(root.path(), "Vega").unwrap();
    let seed = std::fs::read_to_string(identity.dir().join("identity.key")).unwrap();
    let client = Client::open(identity, Daemon::local()).unwrap();
    let shown = format!("{client:?}");
    assert!(shown.starts_with("Client(Identity(Vega "), "{shown}");
    assert!(!shown.contains(seed.trim()));
}

#[tokio::test]
async fn a_state_file_that_cannot_be_saved_fails_the_operation() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    // Something sits where the state file is renamed into.
    let state = h.clients.join("alice").join("state.json");
    let _ = std::fs::remove_file(&state);
    std::fs::create_dir(&state).unwrap();
    let err = alice.create_room("den", "x").await.unwrap_err();
    assert!(storage_error(err).contains("state.json"));
}

#[tokio::test]
async fn re_add_requests_are_throttled_and_room_lists_follow_leaving() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let hour = std::time::Duration::from_secs(3600);

    assert!(!alice.readd_due("ghost", hour), "unknown room never due");
    assert!(alice.readd_due("den", hour), "first request is due");
    assert!(!alice.readd_due("den", hour), "second is throttled");
    assert!(alice.readd_due("DEN", std::time::Duration::ZERO));

    assert!(alice.is_admin("den").await.unwrap());
    assert!(!bob.is_admin("den").await.unwrap());
    assert_eq!(
        bob.admin_name("den").await.unwrap().as_deref(),
        Some("Alice")
    );
    assert_eq!(alice.admin_name("den").await.unwrap(), None);

    assert_eq!(bob.live_secure_rooms(), vec!["den".to_string()]);
    bob.leave_room("den").await.unwrap();
    assert!(bob.live_secure_rooms().is_empty());
    assert!(bob.is_secure("den"), "the state is kept after leaving");
    assert_eq!(bob.secure_rooms(), vec!["den".to_string()]);
    assert_eq!(
        bob.sync("den").await.unwrap(),
        0,
        "a closed group syncs nothing"
    );
}

#[tokio::test]
async fn unread_counts_follow_what_the_harness_has_taken() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    alice.send("den", "one").await.unwrap();
    alice.send("den", "two").await.unwrap();
    assert_eq!(bob.sync("den").await.unwrap(), 2);
    assert_eq!(bob.unread_counts()["den"], 2);
    assert_eq!(bob.take_unread("den").unwrap().len(), 2);
    assert_eq!(bob.unread_counts()["den"], 0);
    // The sender's own messages were delivered on send.
    assert_eq!(alice.unread_counts()["den"], 0);
}

#[tokio::test]
async fn a_member_who_is_not_an_admin_cannot_remove_ban_or_invite() {
    let h = harness().await;
    let (_alice, mut bob, _carol) = trio(&h).await;

    let err = bob.remove_member("den", "carol").await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Usage(m) if m.contains("admins remove")),
        "{err:?}"
    );
    let err = bob.ban("den", "carol").await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Usage(m) if m.contains("admins ban")),
        "{err:?}"
    );
    let err = bob.create_invite("den", None, None).await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Usage(m) if m.contains("only an admin")),
        "{err:?}"
    );
    // Nothing happened to Carol's leaf.
    let (_, names) = bob.group_members("den").unwrap();
    assert!(names.iter().any(|n| n == "carol"));
}

#[tokio::test]
async fn banning_a_name_that_never_registered_still_bans_it() {
    let h = harness().await;
    let (mut alice, _bob, _carol) = trio(&h).await;
    alice.ban("den", "ghost").await.unwrap();
    let info = alice.room("den").await.unwrap();
    let banned = serde_json::to_string(&info).unwrap();
    assert!(banned.contains("ghost"), "{banned}");
    alice.unban("den", "ghost").await.unwrap();
}

#[tokio::test]
async fn pausing_a_secure_room_posts_no_plaintext_notice() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let before = h.bodies("den", "alice").await.len();
    alice.pause_room("den", Some("maintenance")).await.unwrap();
    assert_eq!(
        h.bodies("den", "alice").await.len(),
        before,
        "a secure room gets no plaintext pause notice"
    );
    alice.resume_room("den").await.unwrap();
    assert_eq!(h.bodies("den", "alice").await.len(), before);
    // Still readable after the pause and resume.
    alice.send("den", "back").await.unwrap();
    bob.sync("den").await.unwrap();
    assert_eq!(bob.take_unread("den").unwrap()[0].body, "back");
}

#[tokio::test]
async fn junk_in_the_room_log_is_skipped_and_real_messages_still_arrive() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    for junk in [
        "plain words, no envelope of ours",
        "mls/1 app",
        "mls/1 app notanumber 00",
        "mls/1 app 1 not-hex",
        "mls/1 app 1 deadbeef",
        "mls/2 app 1 00",
        "mls/1 bogus 1 00",
    ] {
        alice.send_signed("den", junk).await.unwrap();
    }
    alice.send("den", "real").await.unwrap();
    assert_eq!(bob.sync("den").await.unwrap(), 1);
    let got = bob.take_unread("den").unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].body, "real");
}

#[tokio::test]
async fn the_daemon_refuses_a_replayed_old_commit_and_the_group_is_unmoved() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    carol.sync("den").await.unwrap();
    let epoch = bob.group_members("den").unwrap().0;

    // Alice replays, as a new message, the first Commit of the room.
    let first = h
        .bodies("den", "alice")
        .await
        .into_iter()
        .find_map(|(_, wire)| {
            let env = Envelope::parse(&wire).ok()?;
            env.body
                .starts_with("mls/1 commit ")
                .then(|| env.body.to_string())
        })
        .expect("a commit in the log");
    let err = alice.send_signed("den", &first).await.unwrap_err();
    assert_eq!(err.daemon_code(), Some("stale_epoch"), "{err:?}");
    assert_eq!(bob.sync("den").await.unwrap(), 0);
    assert_eq!(bob.group_members("den").unwrap().0, epoch);
    alice.send("den", "still fine").await.unwrap();
    assert_eq!(bob.sync("den").await.unwrap(), 1);
}

#[tokio::test]
async fn a_message_relabelled_as_another_sender_is_not_trusted() {
    let h = harness().await;
    let (mut alice, mut bob, mut carol) = trio(&h).await;
    alice.send("den", "from alice").await.unwrap();
    let wire = h
        .bodies("den", "alice")
        .await
        .into_iter()
        .rev()
        .find(|(from, _)| from == "Alice")
        .unwrap()
        .1;

    // Carol cannot read it as Bob's: the MLS credential says Alice.
    let err = carol.try_decrypt("den", "bob", &wire).unwrap_err();
    assert!(
        matches!(&err, ClientError::Mls(m) if m.contains("another member")),
        "{err:?}"
    );
    // The honest label works, once (the key is then consumed).
    assert_eq!(
        bob.try_decrypt("den", "alice", &wire).unwrap().as_deref(),
        Some("from alice")
    );
    assert_eq!(bob.try_decrypt("den", "alice", &wire).unwrap(), None);

    // Things that are not decryptable app messages are `None`, not errors.
    let commit = h
        .bodies("den", "alice")
        .await
        .into_iter()
        .find(|(_, wire)| Envelope::parse(wire).is_ok_and(|e| e.body.starts_with("mls/1 commit ")))
        .unwrap()
        .1;
    assert_eq!(carol.try_decrypt("den", "alice", &commit).unwrap(), None);
    for junk in ["no envelope", "mls/1 app 1 zz", "mls/1 app 1 00ff"] {
        // Wrap as the daemon stores it, by sending it and reading it back.
        alice.send_signed("den", junk).await.unwrap();
        let stored = h.bodies("den", "alice").await.pop().unwrap().1;
        assert_eq!(carol.try_decrypt("den", "alice", &stored).unwrap(), None);
    }
    assert_eq!(carol.try_decrypt("den", "alice", "raw").unwrap(), None);
    assert!(matches!(
        carol.try_decrypt("nowhere", "alice", &wire),
        Err(ClientError::Usage(_)) | Ok(None)
    ));
}

#[tokio::test]
async fn a_long_room_log_is_read_across_pages() {
    let h = harness().await;
    let (mut alice, mut bob, _carol) = trio(&h).await;
    let total = 300;
    for i in 0..total {
        alice.send("den", &format!("m{i}")).await.unwrap();
    }
    assert_eq!(bob.sync("den").await.unwrap(), total);
    let got = bob.take_unread("den").unwrap();
    assert_eq!(got.len(), total);
    assert_eq!(got.first().unwrap().body, "m0");
    assert_eq!(got.last().unwrap().body, format!("m{}", total - 1));
}

fn micros_ahead() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64;
    now + 3_600_000_000
}

#[tokio::test]
async fn a_direct_send_whose_counter_fell_behind_retries_above_the_daemons() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let _bob = h.client("bob").await;
    let keys = h.identity("alice");

    // Another session of Alice's pushed the daemon's counter far ahead.
    let ahead = micros_ahead();
    let sig = keys
        .keypair()
        .sign(&direct_payload("alice", "bob", ahead, "ahead"));
    h.daemon
        .call(
            "POST",
            "/messages",
            Some(&json!({"from":"alice","to":"bob","body":"ahead","counter":ahead,"signature":sig.to_hex()})),
        )
        .await
        .unwrap();

    let sent = alice.send_direct("bob", "after").await;
    assert!(sent.is_ok(), "{sent:?}");
}

#[tokio::test]
async fn a_signed_room_op_whose_counter_fell_behind_retries() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    alice
        .create_signed_room("lobby", "plain", true)
        .await
        .unwrap();
    let keys = h.identity("alice");

    let ahead = micros_ahead();
    let op = SignedOp::Send {
        body: "ahead".into(),
    };
    let sig = keys.keypair().sign(&op.payload("lobby", "alice", ahead));
    h.daemon
        .call(
            "POST",
            "/signed/ops",
            Some(&json!({"op":"send","agent":"alice","room":"lobby","body":"ahead","counter":ahead,"signature":sig.to_hex()})),
        )
        .await
        .unwrap();

    alice.send_signed("lobby", "after").await.unwrap();
    let wire: Vec<String> = h
        .bodies("lobby", "alice")
        .await
        .into_iter()
        .map(|(_, b)| Envelope::parse(&b).map(|e| e.body.to_string()).unwrap_or(b))
        .collect();
    assert!(wire.contains(&"after".to_string()), "{wire:?}");
}

#[tokio::test]
async fn reclaiming_and_deregistering_retry_when_the_key_counter_fell_behind() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let keys = h.identity("alice");

    let ahead = micros_ahead();
    let sig = keys.keypair().sign(&reclaim_payload("alice", ahead));
    h.daemon
        .call(
            "POST",
            "/agents",
            Some(&json!({"agent":"alice","reclaim":true,"counter":ahead,"signature":sig.to_hex()})),
        )
        .await
        .unwrap();

    let again = alice.reclaim(&json!({"provider": "test"})).await.unwrap();
    assert_eq!(again["agent"], "Alice");

    // Push it ahead again, then leave: the proof is retried above it.
    let ahead = ahead + 1_000_000_000;
    let sig = keys.keypair().sign(&reclaim_payload("alice", ahead));
    h.daemon
        .call(
            "POST",
            "/agents",
            Some(&json!({"agent":"alice","reclaim":true,"counter":ahead,"signature":sig.to_hex()})),
        )
        .await
        .unwrap();
    alice.deregister().await.unwrap();
    let err = alice.deregister().await.unwrap_err();
    assert_eq!(err.daemon_code(), Some("unregistered"));
}

/// Bob publishes a KeyPackage that names someone else; Alice refuses to add
/// him with it.
#[tokio::test]
async fn a_key_package_that_is_not_the_targets_identity_is_refused() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    let _mallory = h.client("mallory").await;
    alice.create_room("den", "secret").await.unwrap();

    let taken = h
        .daemon
        .call(
            "POST",
            "/agents/mallory/keypackages/take",
            Some(&json!({"requester": "alice"})),
        )
        .await
        .unwrap();
    let package = hex_decode_vec(taken["keyPackage"].as_str().unwrap()).unwrap();

    // Bob binds his own key but offers Mallory's package.
    let bob = h.identity("bob");
    h.daemon
        .call("POST", "/agents", Some(&json!({"agent": "bob"})))
        .await
        .unwrap();
    let key = bob.public();
    let sig = bob.keypair().sign(&register_key_payload("bob", &key));
    h.daemon
        .call(
            "PUT",
            "/agents/bob/key",
            Some(&json!({"public_key": key.to_hex(), "signature": sig.to_hex()})),
        )
        .await
        .unwrap();
    let packages = vec![package];
    let counter = micros_ahead();
    let sig = bob
        .keypair()
        .sign(&key_packages_payload("bob", counter, &packages, None));
    let put = h
        .daemon
        .call(
            "PUT",
            "/agents/bob/keypackages",
            Some(&json!({
                "counter": counter,
                "key_packages": packages.iter().map(|p| hex_encode(p)).collect::<Vec<_>>(),
                "signature": sig.to_hex(),
            })),
        )
        .await;
    assert!(put.is_ok(), "{put:?}");
    let err = alice.add_member("den", "bob").await.unwrap_err();
    assert!(
        matches!(&err, ClientError::Usage(m) if m.contains("registered identity")),
        "{err:?}"
    );
}
