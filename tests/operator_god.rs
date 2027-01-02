//! The operator is the daemon's administrator: admin of every signed room
//! that was not founded end-to-end encrypted, impossible to remove, ban or
//! demote, seated by its own signed `adopt` (no invitation needed), and able
//! to `/broadcast` to all of them. These tests drive the real [`Operator`]
//! against a bus and replay its journal through restarts, a store, and the
//! cases the first review of the feature found.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, Role, SignedOutcome, SignedRequest, Unseated, STORE_FILE};
use mentischat::dashboard::operator::Operator;
use mentischat::errors::MailboxError;
use mentischat::signed::{hex_encode, register_key_payload, Keypair, SignedOp};

/// A member with a fixed key, acting by hand.
struct Actor {
    name: &'static str,
    keys: Keypair,
}

impl Actor {
    fn new(name: &'static str, seed: u8) -> Self {
        Self {
            name,
            keys: Keypair::from_seed([seed; 32]),
        }
    }

    async fn enroll(&self, bus: &Bus) {
        register(bus, &[self.name]).await;
        let key = self.keys.public();
        let sig = self.keys.sign(&register_key_payload(self.name, &key));
        bus.register_key(&name(self.name), key, &sig).await.unwrap();
    }

    async fn op(
        &self,
        bus: &Bus,
        r: &str,
        counter: u64,
        op: SignedOp,
    ) -> Result<SignedOutcome, MailboxError> {
        let signature = self.keys.sign(&op.payload(r, self.name, counter));
        bus.signed_op(SignedRequest {
            agent: name(self.name),
            room: room(r),
            counter,
            op,
            signature,
        })
        .await
    }
}

fn secure() -> SignedOp {
    SignedOp::CreateSecure {
        description: String::new(),
    }
}

fn create(public: bool) -> SignedOp {
    SignedOp::Create {
        description: String::new(),
        public,
    }
}

fn code(e: MailboxError) -> &'static str {
    e.code()
}

/// An operator named `who` whose key is `seed`, kept in a fresh folder so the
/// same identity can be opened again after a restart.
fn operator(who: &str, seed: u8) -> (tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("operator.key"),
        format!("{}\n", hex_encode(&[seed; 32])),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.path().join("operator.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let op = Operator::open(name(who), Some(dir.path())).unwrap();
    (dir, op)
}

async fn roles(bus: &Bus, asker: &str, r: &str) -> Vec<(String, Role)> {
    bus.signed_room_info(&name(asker), &room(r))
        .await
        .unwrap()
        .members
        .into_iter()
        .map(|m| (m.agent, m.role))
        .collect()
}

async fn role_of(bus: &Bus, asker: &str, r: &str, who: &str) -> Option<Role> {
    roles(bus, asker, r)
        .await
        .into_iter()
        .find(|(a, _)| a.eq_ignore_ascii_case(who))
        .map(|(_, role)| role)
}

async fn restart(bus: &Bus) -> Bus {
    Bus::from_snapshot_bytes(&bus.snapshot_bytes()).expect("snapshot restores")
}

/// Alice makes a public room and a private one; Bob joins the public one.
async fn lobbies(bus: &Bus) -> (Actor, Actor) {
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(bus).await;
    bob.enroll(bus).await;
    alice.op(bus, "lobby", 1, create(true)).await.unwrap();
    alice.op(bus, "vault", 2, create(false)).await.unwrap();
    bob.op(bus, "lobby", 1, SignedOp::Join).await.unwrap();
    (alice, bob)
}

/// The operator signs its own `adopt` for rooms that already exist, private
/// ones included, without being invited to any, and is admin there.
#[tokio::test]
async fn test_operator_is_seated_in_every_existing_room() {
    let (_d, bus) = common::fresh_bus("god-seat");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    for r in ["lobby", "vault"] {
        assert_eq!(
            role_of(&bus, "alice", r, "Boss").await,
            Some(Role::Operator),
            "{r}"
        );
    }
    assert!(bus.operator_pending().is_empty());
    assert_eq!(op.adopt_pending(&bus).await.unwrap(), 0, "idempotent");
}

/// A room created after the operator is known waits for the operator's own
/// `adopt`: the daemon seats nobody by itself. The keeper does it.
#[tokio::test]
async fn test_operator_adopts_a_new_room_by_another_founder() {
    let (_d, bus) = common::fresh_bus("god-new");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice.op(&bus, "den", 3, create(false)).await.unwrap();
    assert_eq!(bus.operator_pending(), ["den"]);
    assert_eq!(op.adopt_pending(&bus).await.unwrap(), 1);
    assert_eq!(
        roles(&bus, "alice", "den").await,
        vec![
            ("Alice".to_string(), Role::Admin),
            ("Boss".to_string(), Role::Operator)
        ]
    );
}

/// The keeper task adopts a new room by itself when woken.
#[tokio::test]
async fn test_the_keeper_adopts_new_rooms() {
    let (_d, bus) = common::fresh_bus("god-keeper");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    let op = std::sync::Arc::new(op);
    op.present(&bus).await.unwrap();
    let keeper = op.spawn_keeper(bus.clone());
    alice.op(&bus, "den", 3, create(false)).await.unwrap();
    let mut seated = false;
    for _ in 0..400 {
        if bus.operator_pending().is_empty() {
            seated = true;
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    keeper.abort();
    assert!(seated, "the keeper adopted the new room");
}

/// An admin cannot remove, ban or demote the operator, by name or by key.
#[tokio::test]
async fn test_nobody_can_remove_ban_or_demote_the_operator() {
    let (_d, bus) = common::fresh_bus("god-protected");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let boss_key = op.public_key();
    let attempts = [
        SignedOp::Remove {
            target: "Boss".into(),
        },
        SignedOp::Demote {
            target: "Boss".into(),
        },
        SignedOp::Ban {
            target: "Boss".into(),
            target_key: Some(boss_key),
        },
        SignedOp::Ban {
            target: "Boss".into(),
            target_key: None,
        },
        SignedOp::Ban {
            target: "Elsewhere".into(),
            target_key: Some(boss_key),
        },
    ];
    for (i, attempt) in attempts.into_iter().enumerate() {
        let err = alice
            .op(&bus, "lobby", 10 + i as u64, attempt)
            .await
            .unwrap_err();
        assert_eq!(code(err), "operator_protected", "attempt {i}");
    }
    assert_eq!(
        role_of(&bus, "alice", "lobby", "Boss").await,
        Some(Role::Operator)
    );
    let info = bus
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .unwrap();
    assert!(info.banned.is_empty(), "nothing was banned");
    assert!(info.admins.contains(&"Boss".to_string()));
}

/// A participant cannot learn from the answer to a ban that the operator is
/// protected: authorization comes first, so a non-admin gets `not_an_admin`.
#[tokio::test]
async fn test_a_ban_of_the_operator_by_a_non_admin_is_not_an_admin() {
    let (_d, bus) = common::fresh_bus("god-ban-order");
    let (_alice, bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let err = bob
        .op(
            &bus,
            "lobby",
            10,
            SignedOp::Ban {
                target: "Boss".into(),
                target_key: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_an_admin");
}

/// The operator's own `leave` is refused too: it is in every room, for good.
#[tokio::test]
async fn test_the_operator_cannot_leave_a_room() {
    let (_d, bus) = common::fresh_bus("god-leave");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let err = op
        .act(&bus, &room("lobby"), SignedOp::Leave)
        .await
        .unwrap_err();
    assert_eq!(code(err), "operator_protected");
}

/// Review #7: an `adopt` lifts a ban that named the operator, the lift is part
/// of the journaled op, so the room replays the same, and a ban set that was
/// full does not stop the adoption.
#[tokio::test]
async fn test_adopt_lifts_a_ban_and_replays_the_same() {
    let (_d, bus) = common::fresh_bus("god-ban");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    alice.op(&bus, "vault", 1, create(false)).await.unwrap();
    for (i, who) in ["Boss", "Other"].into_iter().enumerate() {
        alice
            .op(
                &bus,
                "vault",
                2 + i as u64,
                SignedOp::Ban {
                    target: who.into(),
                    target_key: None,
                },
            )
            .await
            .unwrap();
    }
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    assert_eq!(
        role_of(&bus, "alice", "vault", "Boss").await,
        Some(Role::Operator)
    );
    let banned = |info: mentischat::bus::SignedRoomInfo| {
        info.banned.into_iter().map(|b| b.agent).collect::<Vec<_>>()
    };
    let info = bus
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .unwrap();
    assert_eq!(banned(info), ["other"], "only the operator's ban is lifted");
    let back = restart(&restart(&bus).await).await;
    let info = back
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .unwrap();
    assert_eq!(banned(info), ["other"], "replay lifts the same ban");
}

/// Review #7: a renamed operator does not bring the old name's ban back.
#[tokio::test]
async fn test_a_ban_lifted_for_the_operator_stays_lifted_after_a_rename() {
    let (_d, bus) = common::fresh_bus("god-ban-rename");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    alice.op(&bus, "vault", 1, create(false)).await.unwrap();
    alice
        .op(
            &bus,
            "vault",
            2,
            SignedOp::Ban {
                target: "Boss".into(),
                target_key: None,
            },
        )
        .await
        .unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let back = restart(&bus).await;
    let (_k2, new_op) = operator("Chief", 8);
    new_op.present(&back).await.unwrap();
    let info = back
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .unwrap();
    assert!(info.banned.is_empty(), "{:?}", info.banned);
}

/// Review #1: a broadcast, a clean shutdown, a restart, a crash recovery from
/// the store and another restart keep the room, its retained message and its
/// signatures.
#[tokio::test]
async fn test_a_broadcast_survives_shutdown_crash_recovery_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let open = || Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    let bus = std::sync::Arc::new(open());
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let report = op.broadcast(&bus, "maintenance at noon").await.unwrap();
    assert_eq!(
        report.sent,
        ["chiefs-mansion", "leaders-league", "lobby", "vault"]
    );
    // Clean shutdown, then a restart from the saved snapshot.
    bus.close().await;
    drop(bus);
    let second = std::sync::Arc::new(open());
    for r in ["lobby", "vault"] {
        let history = second.operator_room_messages(&room(r), 50).await.unwrap();
        assert!(
            history.iter().any(|m| m.from.eq_ignore_ascii_case("Boss")
                && m.verified
                && m.text.as_deref() == Some("maintenance at noon")),
            "{r}: the broadcast and its signature are back"
        );
    }
    // A crash: no close, so the rooms come back from their own rows.
    op.present(&second).await.unwrap();
    alice
        .op(&second, "lobby", 50, SignedOp::Pause)
        .await
        .unwrap();
    drop(second);
    let third = open();
    assert!(third
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .is_ok());
    // And a journal rewrite (a snapshot round trip) after it.
    let fourth = restart(&third).await;
    for r in ["lobby", "vault"] {
        let history = fourth.operator_room_messages(&room(r), 50).await.unwrap();
        assert!(
            history
                .iter()
                .any(|m| m.verified && m.text.as_deref() == Some("maintenance at noon")),
            "{r}"
        );
    }
}

/// Review #2: an unsigned `operator` record forged into a saved room grants
/// nothing: the record is ignored on read.
#[tokio::test]
async fn test_a_forged_operator_record_grants_nothing() {
    let (_d, bus) = common::fresh_bus("god-forged");
    lobbies(&bus).await;
    let mut snap: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    let rooms = snap["rooms"].as_array_mut().unwrap();
    let lobby = rooms.iter_mut().find(|r| r["name"] == "lobby").unwrap();
    let journal = lobby["signed"]["journal"].as_array_mut().unwrap();
    let mallory = Keypair::from_seed([66; 32]).public().to_hex();
    journal.push(serde_json::json!({
        "agent": "mallory", "key": mallory, "counter": 0, "signature": "",
        "kind": "operator",
    }));
    let back = Bus::from_snapshot_bytes(&serde_json::to_vec(&snap).unwrap())
        .expect("a stale record does not fail the snapshot");
    let info = back
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .expect("the room still restores");
    assert!(!info
        .admins
        .iter()
        .any(|a| a.eq_ignore_ascii_case("mallory")));
    assert!(!info
        .members
        .iter()
        .any(|m| m.agent.eq_ignore_ascii_case("mallory")));
}

/// Review #2: an `adopt` signed by a key that was never the operator does not
/// replay, so a forged journal cannot seat anyone.
#[tokio::test]
async fn test_adopt_by_an_ordinary_key_is_refused_live_and_on_replay() {
    let (_d, bus) = common::fresh_bus("god-forged-adopt");
    let (_alice, _bob) = lobbies(&bus).await;
    let mallory = Actor::new("mallory", 66);
    mallory.enroll(&bus).await;
    let err = mallory
        .op(&bus, "vault", 1, SignedOp::Adopt)
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_an_admin");
    // Forge the record into a snapshot: validly signed, but not an operator key.
    let payload = SignedOp::Adopt.payload("vault", "mallory", 1);
    let sig = mallory.keys.sign(&payload);
    let mut snap: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    let vault = snap["rooms"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["name"] == "vault")
        .unwrap();
    vault["signed"]["journal"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "agent": "mallory", "key": mallory.keys.public().to_hex(), "counter": 1,
            "signature": sig.to_hex(), "kind": "adopt",
        }));
    let back = Bus::from_snapshot_bytes(&serde_json::to_vec(&snap).unwrap()).unwrap();
    assert!(
        back.signed_room_info(&name("alice"), &room("vault"))
            .await
            .is_err(),
        "the forged room is dropped whole"
    );
}

/// Review #3: a name another key holds leaves nobody with operator powers; the
/// daemon (which exits) sees `key_conflict`.
#[tokio::test]
async fn test_an_operator_name_held_by_another_key_gets_no_powers() {
    let (_d, bus) = common::fresh_bus("god-claim");
    let (alice, _bob) = lobbies(&bus).await;
    let squatter = Actor::new("Boss", 50);
    squatter.enroll(&bus).await;
    let (_k, op) = operator("Boss", 9);
    let err = op.present(&bus).await.unwrap_err();
    assert_eq!(code(err), "key_conflict");
    assert!(!bus.is_operator(&name("Boss")));
    for r in ["lobby", "vault"] {
        assert_eq!(role_of(&bus, "alice", r, "Boss").await, None, "{r}");
    }
    // Nothing protects the squatter either.
    alice
        .op(
            &bus,
            "lobby",
            10,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap_err();
}

/// Review #3: the operator's key is not rotated by an API call.
#[tokio::test]
async fn test_the_operators_key_cannot_be_rotated_over_the_api() {
    let (_d, bus) = common::fresh_bus("god-rotate");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let new = Keypair::from_seed([77; 32]);
    let old = Keypair::from_seed([9; 32]);
    let new_key = new.public();
    let sig = old.sign(&mentischat::signed::rotate_key_payload(
        "Boss",
        u64::MAX / 2,
        &new_key,
    ));
    let proof = new.sign(&register_key_payload("Boss", &new_key));
    let err = bus
        .rotate_key(&name("Boss"), new_key, u64::MAX / 2, &sig, &proof)
        .await
        .unwrap_err();
    assert_eq!(code(err), "key_conflict");
}

/// Review #4: a member's plain text that only looks like a Commit changes
/// nothing about the operator, and a broadcast still reaches the room.
#[tokio::test]
async fn test_a_fake_commit_from_a_member_does_not_switch_oversight_off() {
    let (_d, bus) = common::fresh_bus("god-fake-commit");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice
        .op(
            &bus,
            "vault",
            20,
            SignedOp::Send {
                body: "mls/1 commit 0 aa".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        role_of(&bus, "alice", "vault", "Boss").await,
        Some(Role::Operator)
    );
    let err = alice
        .op(
            &bus,
            "vault",
            21,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "operator_protected");
    let report = op.broadcast(&bus, "still here").await.unwrap();
    assert!(report.sent.contains(&"vault".to_string()));
    assert!(report.skipped_secure.is_empty());
    let back = restart(&bus).await;
    op.present(&back).await.unwrap();
    assert_eq!(
        role_of(&back, "alice", "vault", "Boss").await,
        Some(Role::Operator)
    );
}

/// Review #4: a broadcast may not carry the encrypted-room protocol's
/// reserved bodies, so it cannot be used to flip a room.
#[tokio::test]
async fn test_a_broadcast_of_a_reserved_mls_body_is_refused() {
    let (_d, bus) = common::fresh_bus("god-reserved");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let err = op.broadcast(&bus, "mls/1 commit 0 aa").await.unwrap_err();
    assert_eq!(code(err), "invalid_body");
    let history = bus
        .operator_room_messages(&room("lobby"), 50)
        .await
        .unwrap();
    assert!(history
        .iter()
        .all(|m| m.text.as_deref() != Some("mls/1 commit 0 aa")));
}

/// Review #5: a room founded encrypted never takes the operator: no seat
/// before the first Commit, no protections or ban cleanup after.
#[tokio::test]
async fn test_a_secure_room_never_gets_the_operator() {
    let (_d, bus) = common::fresh_bus("god-secure");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice.op(&bus, "safe", 1, secure()).await.unwrap();
    assert_eq!(op.adopt_pending(&bus).await.unwrap(), 0);
    assert!(bus.operator_pending().is_empty());
    assert_eq!(role_of(&bus, "alice", "safe", "Boss").await, None);
    // The operator's own adopt is refused there.
    let err = op
        .act(&bus, &room("safe"), SignedOp::Adopt)
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_a_member");
    // Before and after the first Commit an admin may ban it: no protection.
    let mut counter = 2;
    for body in [None, Some("mls/1 commit 0 aa")] {
        if let Some(body) = body {
            alice
                .op(&bus, "safe", counter, SignedOp::Send { body: body.into() })
                .await
                .unwrap();
            counter += 1;
        }
        let ban = SignedOp::Ban {
            target: "Boss".into(),
            target_key: Some(op.public_key()),
        };
        alice.op(&bus, "safe", counter, ban).await.unwrap();
        let unban = SignedOp::Unban {
            target: "Boss".into(),
        };
        alice.op(&bus, "safe", counter + 1, unban).await.unwrap();
        counter += 2;
    }
    let report = op.broadcast(&bus, "hello").await.unwrap();
    assert_eq!(report.skipped_secure, ["safe"]);
    let back = restart(&bus).await;
    op.present(&back).await.unwrap();
    assert_eq!(role_of(&back, "alice", "safe", "Boss").await, None);
}

/// Review #8: a room whose journal is at its ordinary limit still takes the
/// operator's `adopt` (it is a recovery operation, kept a reserve), still
/// takes the operator's plain messages (they are not journaled), and its
/// durable row is never deleted.
#[tokio::test]
async fn test_a_room_at_its_journal_limit_is_adopted_and_still_takes_plain_messages() {
    // Fill the journal without a store (each Commit would otherwise save the
    // whole room): the create plus Commits up to the ordinary limit.
    let (_d, filler) = common::fresh_bus("god-journal-fill");
    let alice = Actor::new("alice", 1);
    alice.enroll(&filler).await;
    alice.op(&filler, "big", 1, create(false)).await.unwrap();
    for epoch in 0..(8192 - 2304 - 1) as u64 {
        let body = format!("mls/1 commit {epoch} aa");
        alice
            .op(&filler, "big", 2 + epoch, SignedOp::Send { body })
            .await
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    std::fs::write(dir.path().join("snapshot.json"), filler.snapshot_bytes()).unwrap();
    let bus = std::sync::Arc::new(Bus::new(dir.path()).unwrap().with_store(&db).unwrap());
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    assert!(
        bus.operator_coverage().is_empty(),
        "adopted from the reserve"
    );
    let report = op.broadcast(&bus, "hello").await.unwrap();
    assert_eq!(
        report.sent,
        ["big", "chiefs-mansion", "leaders-league"],
        "a plain message takes no journal slot"
    );
    drop(bus);
    let back = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    assert!(
        back.signed_room_info(&name("alice"), &room("big"))
            .await
            .is_ok(),
        "the row survived"
    );
}

/// Review #10: the operator's seats do not count against the 256-room agent
/// cap, live or after a restart.
#[tokio::test]
async fn test_operator_seats_do_not_count_against_the_agent_room_cap() {
    let (_d, bus) = common::fresh_bus("god-cap");
    for i in 0..257u32 {
        let who: &'static str = Box::leak(format!("f{i:04}").into_boxed_str());
        let mut seed = [7u8; 32];
        seed[..4].copy_from_slice(&i.to_be_bytes());
        let founder = Actor {
            name: who,
            keys: Keypair::from_seed(seed),
        };
        founder.enroll(&bus).await;
        founder
            .op(&bus, &format!("r{i:04}"), 1, create(false))
            .await
            .unwrap();
    }
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    assert!(bus.operator_pending().is_empty(), "all 257 adopted");
    // The 257 rooms and both system rooms.
    assert_eq!(bus.operator_rooms(&name("Boss")).len(), 259);
    let back = restart(&bus).await;
    op.present(&back).await.unwrap();
    assert_eq!(
        back.operator_rooms(&name("Boss")).len(),
        259,
        "none dropped on restore"
    );
    // Once the operator is replaced, the old key's seats count: it is an
    // ordinary agent at the cap and cannot make or join another room.
    let (_k2, chief) = operator("Chief", 8);
    let third = restart(&back).await;
    chief.present(&third).await.unwrap();
    let old = Actor {
        name: "Boss",
        keys: Keypair::from_seed([9; 32]),
    };
    let err = old
        .op(&third, "one-more", 1, create(false))
        .await
        .unwrap_err();
    assert_eq!(code(err), "too_many_rooms");
    // A rename that keeps the seed: the former name holds the same key but is
    // not the current pair, so it is held to the cap too. And a restore never
    // trims: all 257 seats are still there for the retired identities.
    let renamed = restart(&third).await;
    let (_k3, same_seed) = operator("Marshal", 9);
    same_seed.present(&renamed).await.unwrap();
    let err = old
        .op(&renamed, "one-more", 1, create(false))
        .await
        .unwrap_err();
    assert_eq!(code(err), "too_many_rooms");
    // A retired operator keeps its 257 ordinary rooms, and loses both system
    // room seats once another operator takes over.
    assert_eq!(renamed.operator_rooms(&name("Boss")).len(), 257);
}

/// Review #13: a full room is reported, and gets the operator once space opens.
#[tokio::test]
async fn test_a_full_room_is_reported_and_adopted_when_space_opens() {
    // 1023 invitations plus Alice fill the room before the operator exists.
    let alice = Actor::new("alice", 1);
    let (_d2, bus2) = common::fresh_bus("god-full");
    alice.enroll(&bus2).await;
    alice.op(&bus2, "packed", 1, create(false)).await.unwrap();
    for i in 0..1023u64 {
        let who: &'static str = Box::leak(format!("g{i:04}").into_boxed_str());
        let guest = Actor::new(who, 3);
        guest.enroll(&bus2).await;
        alice
            .op(
                &bus2,
                "packed",
                2 + i,
                SignedOp::Invite {
                    invitee: who.into(),
                    invitee_key: guest.keys.public(),
                },
            )
            .await
            .unwrap();
    }
    let (_k2, op2) = operator("Boss", 9);
    op2.present(&bus2).await.unwrap();
    let gaps = bus2.operator_coverage();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, Unseated::Full);
    let report = op2.broadcast(&bus2, "hi").await.unwrap();
    assert_eq!(report.unseated[0].code, "room_full");
    // An invitation is a seat: removing one opens space, and the next
    // round seats the operator.
    alice
        .op(
            &bus2,
            "packed",
            5000,
            SignedOp::Remove {
                target: "g0000".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(op2.adopt_pending(&bus2).await.unwrap(), 1);
    assert_eq!(
        role_of(&bus2, "alice", "packed", "Boss").await,
        Some(Role::Operator)
    );
}

/// Review #13: an operator who was invited into a full room takes the
/// invitation's place: seating is net of it.
#[tokio::test]
async fn test_adopt_is_net_of_an_existing_invitation() {
    let (_d, bus) = common::fresh_bus("god-net");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    alice.op(&bus, "packed", 1, create(false)).await.unwrap();
    let boss = Actor::new("Boss", 9);
    boss.enroll(&bus).await;
    alice
        .op(
            &bus,
            "packed",
            2,
            SignedOp::Invite {
                invitee: "Boss".into(),
                invitee_key: boss.keys.public(),
            },
        )
        .await
        .unwrap();
    for i in 0..1022u64 {
        let who: &'static str = Box::leak(format!("h{i:04}").into_boxed_str());
        let guest = Actor::new(who, 3);
        guest.enroll(&bus).await;
        alice
            .op(
                &bus,
                "packed",
                3 + i,
                SignedOp::Invite {
                    invitee: who.into(),
                    invitee_key: guest.keys.public(),
                },
            )
            .await
            .unwrap();
    }
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    assert_eq!(
        role_of(&bus, "alice", "packed", "Boss").await,
        Some(Role::Operator)
    );
}

/// Review #14: an unsigned room gets no operator seat and is reported as such.
#[tokio::test]
async fn test_an_unsigned_room_is_reported_not_seated() {
    let (_d, bus) = common::fresh_bus("god-unsigned");
    register(&bus, &["carol"]).await;
    bus.create_room(&name("carol"), &room("plain"), false, None)
        .await
        .unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let gaps = bus.operator_coverage();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, Unseated::Unsigned);
    let report = op.broadcast(&bus, "hi").await.unwrap();
    assert_eq!(report.unseated[0].code, "unsigned");
    assert_eq!(
        report.sent,
        ["chiefs-mansion", "leaders-league"],
        "only the system rooms"
    );
}

/// A renamed (or re-keyed) operator: the new operator gets the live powers;
/// the old one keeps a seat as a plain member; every journal replays
/// through every restart because the old key stays on the list.
#[tokio::test]
async fn test_a_renamed_operator_takes_the_live_powers_and_old_journals_replay() {
    let (_d, bus) = common::fresh_bus("god-rename");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, old_op) = operator("Boss", 9);
    old_op.present(&bus).await.unwrap();
    let back = restart(&bus).await;
    let (_k2, new_op) = operator("Chief", 8);
    new_op.present(&back).await.unwrap();
    for r in ["lobby", "vault"] {
        assert_eq!(
            role_of(&back, "alice", r, "Chief").await,
            Some(Role::Operator),
            "{r}"
        );
        assert_eq!(
            role_of(&back, "alice", r, "Boss").await,
            Some(Role::Participant),
            "{r}: the old operator is a plain member now"
        );
    }
    // The old name can be removed like anyone; the new one cannot.
    alice
        .op(
            &back,
            "lobby",
            30,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap();
    let err = alice
        .op(
            &back,
            "lobby",
            31,
            SignedOp::Remove {
                target: "Chief".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "operator_protected");
    let third = restart(&restart(&back).await).await;
    assert_eq!(role_of(&third, "alice", "lobby", "Boss").await, None);
    assert!(third
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .is_ok());
}

/// The operator list survives `attach_store` over an already-set operator
/// (the builder-settings bug class): the key is saved and the rooms replay.
#[tokio::test]
async fn test_the_operator_key_list_survives_attaching_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    {
        let bus = std::sync::Arc::new(Bus::new(dir.path()).unwrap().with_store(&db).unwrap());
        lobbies(&bus).await;
        let (_k, op) = operator("Boss", 9);
        op.present(&bus).await.unwrap();
        bus.close().await;
    }
    // A bus that knows its operator before the store is attached.
    let early = Bus::new(dir.path()).unwrap();
    assert!(early
        .set_operator(&name("Boss"), Keypair::from_seed([9; 32]).public())
        .unwrap());
    let bus = early.with_store(&db).unwrap();
    assert!(
        bus.is_operator(&name("Boss")),
        "the operator survives the restore"
    );
    assert!(bus
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .is_ok());
}

/// `/broadcast` reaches every room the operator is in exactly once, as the
/// operator's signed message, and says which encrypted rooms it skipped.
#[tokio::test]
async fn test_broadcast_posts_once_to_every_open_room_and_skips_encrypted_ones() {
    let (_d, bus) = common::fresh_bus("god-broadcast");
    let (alice, _bob) = lobbies(&bus).await;
    alice.op(&bus, "safe", 3, secure()).await.unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let report = op.broadcast(&bus, "maintenance at noon").await.unwrap();
    assert_eq!(
        report.sent,
        ["chiefs-mansion", "leaders-league", "lobby", "vault"]
    );
    assert_eq!(report.skipped_secure, ["safe"]);
    assert!(report.failed.is_empty());
    assert!(report.unseated.is_empty());
    for r in ["chiefs-mansion", "leaders-league", "lobby", "vault"] {
        let history = bus.operator_room_messages(&room(r), 50).await.unwrap();
        let hits: Vec<_> = history
            .iter()
            .filter(|m| {
                m.from.eq_ignore_ascii_case("Boss")
                    && m.verified
                    && m.text.as_deref() == Some("maintenance at noon")
            })
            .collect();
        assert_eq!(hits.len(), 1, "{r}: exactly once");
    }
    assert!(report.summary().starts_with("broadcast to 4 rooms"));
}

/// Nothing is sent for an empty broadcast.
#[tokio::test]
async fn test_an_empty_broadcast_is_refused() {
    let (_d, bus) = common::fresh_bus("god-empty");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let err = op.broadcast(&bus, "   ").await.unwrap_err();
    assert_eq!(code(err), "invalid_body");
}

/// `/broadcast` parses only as a whole word.
#[test]
fn test_the_broadcast_command_parses_only_as_a_whole_word() {
    use mentischat::broadcast::parse;
    assert_eq!(parse("/broadcast hello there"), Some("hello there"));
    assert_eq!(parse("/broadcast"), Some(""));
    assert_eq!(parse("/broadcastx hi"), None);
    assert_eq!(parse("//broadcast hi"), None);
    assert_eq!(parse("hi /broadcast"), None);
}

/// `whois` says which name is the operator, and only that one.
#[tokio::test]
async fn test_whois_marks_the_operator() {
    let (_d, bus) = common::fresh_bus("god-whois");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    assert!(bus.whois(&name("Boss")).await.unwrap().operator);
    assert!(!bus.whois(&name("alice")).await.unwrap().operator);
    let json = serde_json::to_value(bus.whois(&name("alice")).await.unwrap()).unwrap();
    assert!(json.get("operator").is_none(), "absent for everyone else");
}

/// Rotation and retirement, the owner's procedure: the operator's authority is
/// derived from being the daemon's current name and key, never stored, so a
/// retired key has none, while an admin grant made to it on its own is its own.
#[tokio::test]
async fn test_a_retired_operator_key_has_no_authority_and_keeps_only_its_own_grants() {
    let (_d, bus) = common::fresh_bus("god-retire");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, old_op) = operator("Boss", 9);
    old_op.present(&bus).await.unwrap();
    // Before the rename, Boss does something only an admin can.
    old_op
        .act(&bus, &room("lobby"), SignedOp::Pause)
        .await
        .unwrap();
    old_op
        .act(&bus, &room("lobby"), SignedOp::Resume)
        .await
        .unwrap();
    // Alice promotes Boss in the lobby on its own account.
    alice
        .op(
            &bus,
            "lobby",
            40,
            SignedOp::Promote {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap();
    let back = restart(&bus).await;
    let (_k2, new_op) = operator("Chief", 8);
    new_op.present(&back).await.unwrap();
    // The retired key: an admin where it was promoted, a plain member elsewhere.
    assert_eq!(
        role_of(&back, "alice", "lobby", "Boss").await,
        Some(Role::Admin)
    );
    assert_eq!(
        role_of(&back, "alice", "vault", "Boss").await,
        Some(Role::Participant)
    );
    let err = old_op
        .act(&back, &room("vault"), SignedOp::Pause)
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_an_admin");
    // Demoted, the promotion is gone and nothing else stands behind it.
    alice
        .op(
            &back,
            "lobby",
            41,
            SignedOp::Demote {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap();
    let after = restart(&restart(&back).await).await;
    assert_eq!(
        role_of(&after, "alice", "lobby", "Boss").await,
        Some(Role::Participant)
    );
}

/// The three ways the owner changes the operator: a new seed with a new name,
/// the same seed under a new name (each leaves the old name a plain member
/// and the new pair in charge), and a new seed under the old name, which the
/// daemon refuses because the old key is pinned and bound to that name.
#[tokio::test]
async fn test_the_owners_rotation_procedures() {
    let (_d, bus) = common::fresh_bus("god-rotation");
    lobbies(&bus).await;
    let (_k, old_op) = operator("Boss", 9);
    old_op.present(&bus).await.unwrap();

    // Same seed, new name.
    let same_key = restart(&bus).await;
    let (_k2, renamed) = operator("Chief", 9);
    renamed.present(&same_key).await.unwrap();
    assert_eq!(
        role_of(&same_key, "alice", "lobby", "Chief").await,
        Some(Role::Operator)
    );
    assert_eq!(
        role_of(&same_key, "alice", "lobby", "Boss").await,
        Some(Role::Participant)
    );

    // New seed, same name: refused, and nobody gains authority from it.
    let (_k3, rekeyed) = operator("Boss", 8);
    let err = rekeyed.present(&bus).await.unwrap_err();
    assert_eq!(code(err), "key_conflict");
    assert_eq!(
        role_of(&bus, "alice", "lobby", "Boss").await,
        Some(Role::Operator),
        "the old pair is still the operator of the running daemon until it restarts"
    );
}

/// One answer to "is this room encrypted": the founder's declaration. A fake
/// Commit in a plaintext room does not label it encrypted, hide its posting
/// form or stop its members rotating a key; a declared room does all three
/// before any Commit, and the stored row says the same. Observed MLS traffic
/// in an undeclared room is reported separately.
#[tokio::test]
async fn test_encryption_status_follows_the_founders_declaration_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let bus = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    let alice = Actor::new("alice", 1);
    let bob = Actor::new("bob", 2);
    alice.enroll(&bus).await;
    bob.enroll(&bus).await;
    alice.op(&bus, "plain", 1, create(false)).await.unwrap();
    alice
        .op(
            &bus,
            "plain",
            2,
            SignedOp::Send {
                body: "mls/1 commit 0 aa".into(),
            },
        )
        .await
        .unwrap();
    bob.op(&bus, "vault", 1, secure()).await.unwrap();

    let view = bus.operator_view().await.unwrap();
    let find = |n: &str| view.rooms.iter().find(|r| r.room == n).unwrap();
    assert!(!find("plain").encrypted && find("plain").observed_mls);
    assert!(find("vault").encrypted && !find("vault").observed_mls);
    let column = |n: &str| -> i64 {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT encrypted FROM rooms WHERE name_folded = ?1",
                [n],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(column("plain"), 0);
    assert_eq!(column("vault"), 1);

    // Rotation: refused only where the room is declared encrypted.
    let rotate = |who: &'static str, old: &Keypair, new_seed: u8, counter: u64| {
        let new = Keypair::from_seed([new_seed; 32]);
        let new_key = new.public();
        let sig = old.sign(&mentischat::signed::rotate_key_payload(
            who, counter, &new_key,
        ));
        let proof = new.sign(&register_key_payload(who, &new_key));
        (new_key, sig, proof)
    };
    let (nk, sig, proof) = rotate("bob", &bob.keys, 50, 1_000_000);
    let err = bus
        .rotate_key(&name("bob"), nk, 1_000_000, &sig, &proof)
        .await
        .unwrap_err();
    assert_eq!(code(err), "key_in_use", "bob founded a declared room");
    let (nk, sig, proof) = rotate("alice", &alice.keys, 51, 1_000_000);
    bus.rotate_key(&name("alice"), nk, 1_000_000, &sig, &proof)
        .await
        .expect("a fake Commit in a plaintext room does not pin the key");
}

/// A room an admin deleted is gone for the operator too: the keeper does not
/// seat it, no coverage gap names it, and the operator's own room list holds
/// nothing for it (the reverse index is reconciled by the delete). The
/// adopt itself rejects a room retired under the lock; that window is closed
/// by construction, and this checks the observable outcome.
#[tokio::test]
async fn test_a_deleted_room_is_not_adopted_and_leaves_no_reference() {
    let (_d, bus) = common::fresh_bus("god-deleted");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice
        .op(&bus, "vault", 50, SignedOp::DeleteRoom)
        .await
        .unwrap();
    op.present(&bus).await.unwrap();
    assert!(bus.operator_coverage().iter().all(|g| g.room != "vault"));
    assert!(bus
        .operator_rooms(&name("Boss"))
        .iter()
        .all(|r| r.room != "vault"));
    assert!(bus
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .is_err());
}

/// The operator set before the store attaches reaches every restored room:
/// protections and the `operator` role hold in rooms the restore brought in,
/// not only in rooms made afterwards.
#[tokio::test]
async fn test_the_operator_is_installed_in_rooms_restored_after_it_was_set() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let first = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    let alice = Actor::new("alice", 1);
    alice.enroll(&first).await;
    alice.op(&first, "lobby", 1, create(true)).await.unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&first).await.unwrap();
    first.close().await;

    let again = Bus::new(dir.path()).unwrap();
    let boss = name("Boss");
    again.set_operator(&boss, op.public_key()).unwrap();
    let again = again.with_store(&db).unwrap();
    assert_eq!(
        role_of(&again, "alice", "lobby", "Boss").await,
        Some(Role::Operator)
    );
    let err = alice
        .op(
            &again,
            "lobby",
            9,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "operator_protected");
}

/// A broadcast reports every room once: sent rooms sorted, no room both sent
/// and "not reached", and the reason codes are stable (including the one for
/// a room that cannot remember another signing key).
#[tokio::test]
async fn test_a_broadcast_reports_each_room_once_with_stable_codes() {
    let (_d, bus) = common::fresh_bus("god-report");
    let (alice, _bob) = lobbies(&bus).await;
    alice.op(&bus, "zeta", 3, create(false)).await.unwrap();
    alice.op(&bus, "arch", 4, secure()).await.unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let report = op.broadcast(&bus, "maintenance").await.unwrap();
    // Broadcasts reach both signed, unencrypted system rooms.
    assert_eq!(
        report.sent,
        ["chiefs-mansion", "leaders-league", "lobby", "vault", "zeta"]
    );
    assert_eq!(report.skipped_secure, ["arch"]);
    assert!(report.failed.is_empty() && report.unseated.is_empty());
    assert_eq!(Unseated::Watermarks.code(), "key_space_full");
}

/// A 0.5 operator that joined a room the way anyone does holds a plain pin: it
/// has no extra authority until its own signed `adopt` is journaled, because a
/// replay could not reproduce authority nobody signed. It is reported as
/// pending, the keeper adopts it, and then a pause by the operator replays on
/// a clean stop and after a crash instead of quarantining the room.
#[tokio::test]
async fn test_a_plain_member_operator_needs_an_adopt_before_it_has_authority() {
    for clean in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(STORE_FILE);
        let bus = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
        let alice = Actor::new("alice", 1);
        let boss = Actor::new("Boss", 9);
        alice.enroll(&bus).await;
        boss.enroll(&bus).await;
        alice.op(&bus, "lobby", 1, create(true)).await.unwrap();
        boss.op(&bus, "lobby", 1, SignedOp::Join).await.unwrap();
        let (_k, op) = operator("Boss", 9);
        bus.set_operator(&name("Boss"), op.public_key()).unwrap();
        assert_eq!(
            role_of(&bus, "alice", "lobby", "Boss").await,
            Some(Role::Participant),
            "a plain pin is not the operator"
        );
        assert_eq!(bus.operator_coverage()[0].reason, Unseated::Pending);
        let err = boss
            .op(&bus, "lobby", 2, SignedOp::Pause)
            .await
            .unwrap_err();
        assert_eq!(code(err), "not_an_admin");
        op.adopt_pending(&bus).await.unwrap();
        assert!(bus.operator_coverage().is_empty(), "adopted");
        assert_eq!(
            role_of(&bus, "alice", "lobby", "Boss").await,
            Some(Role::Operator)
        );
        op.act(&bus, &room("lobby"), SignedOp::Pause).await.unwrap();
        if clean {
            bus.close().await;
        } else {
            drop(bus);
        }
        let back = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
        let info = back
            .signed_room_info(&name("alice"), &room("lobby"))
            .await
            .expect("the room replays, it is not quarantined");
        assert!(info.paused, "clean: {clean}");
        assert_eq!(back.quarantined_rooms(), 0);
    }
}

/// A journal written when `adopt` stored an admin grant (9c398f11): the
/// operator's adopt, a later demotion of that seat by the founder, replays.
/// The grant is no longer stored, but what was accepted still is.
#[tokio::test]
async fn test_an_old_adopt_stored_as_admin_then_demoted_still_replays() {
    let (_d, first) = common::fresh_bus("god-legacy-demote");
    let (alice, _bob) = lobbies(&first).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&first).await.unwrap();
    // Boss is a retired operator in the next incarnation, so the founder can
    // promote and demote it like any member.
    let bus = restart(&first).await;
    let promote = SignedOp::Promote {
        target: "Boss".into(),
    };
    alice.op(&bus, "lobby", 40, promote).await.unwrap();
    let demote = SignedOp::Demote {
        target: "Boss".into(),
    };
    alice.op(&bus, "lobby", 41, demote).await.unwrap();
    // The old daemon never journaled the promotion (the adopt was the grant):
    // take it out, leaving the adopt followed by the demotion.
    let mut snap: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    for room in snap["rooms"].as_array_mut().unwrap() {
        if let Some(journal) = room["signed"]["journal"].as_array_mut() {
            journal.retain(|r| r["kind"] != "promote");
        }
    }
    let back = Bus::from_snapshot_bytes(&serde_json::to_vec(&snap).unwrap()).unwrap();
    assert_eq!(back.quarantined_rooms(), 0, "the history verifies");
    assert!(back
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .is_ok());
}

/// A retired operator seated early is not the heir of a room: when the founder
/// leaves, succession does not fall to an automatic seat.
#[tokio::test]
async fn test_a_retired_operator_does_not_inherit_a_room_by_succession() {
    let (_d, bus) = common::fresh_bus("god-succession");
    let (alice, bob) = lobbies(&bus).await;
    let (_k, old_op) = operator("Boss", 9);
    old_op.present(&bus).await.unwrap();
    alice.op(&bus, "lobby", 50, SignedOp::Leave).await.unwrap();
    let back = restart(&bus).await;
    let (_k2, new_op) = operator("Chief", 8);
    new_op.present(&back).await.unwrap();
    // Bob, a plain member, is the heir; the retired Boss is not.
    assert_eq!(
        role_of(&back, "bob", "lobby", "Boss").await,
        Some(Role::Participant)
    );
    let err = old_op
        .act(&back, &room("lobby"), SignedOp::Pause)
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_an_admin");
    bob.op(&back, "lobby", 3, SignedOp::Pause).await.unwrap();
}

/// Two callers installing different first operators at once: exactly one
/// wins, the other gets `key_conflict`, and only the winner's key is saved,
/// before and after a restart.
#[test]
fn test_two_first_installers_persist_only_the_winners_key() {
    use std::sync::{Arc, Barrier};
    for round in 0..100u8 {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(STORE_FILE);
        let bus = Arc::new(Bus::new(dir.path()).unwrap().with_store(&db).unwrap());
        let gate = Arc::new(Barrier::new(2));
        let spawn = |who: &'static str, seed: u8| {
            let (bus, gate) = (bus.clone(), gate.clone());
            std::thread::spawn(move || {
                let key = Keypair::from_seed([seed; 32]).public();
                gate.wait();
                bus.set_operator(&name(who), key)
            })
        };
        let (a, b) = (spawn("Boss", 9), spawn("Chief", 8));
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(
            results.iter().filter(|r| matches!(r, Ok(true))).count(),
            1,
            "round {round}"
        );
        assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
        let saved: String = rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT value FROM meta WHERE key = 'operator_keys'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let keys: Vec<String> = serde_json::from_str(&saved).unwrap();
        assert_eq!(keys.len(), 1, "round {round}: {keys:?}");
    }
}

/// Demoting a retired operator takes only the grant: the automatic seat keeps
/// its provenance, so after the founder leaves the heir is Bob, live and after
/// every restore, Bob's pause as heir replays, and Boss cannot delete the room.
#[tokio::test]
async fn test_demoting_a_retired_operator_does_not_make_it_an_heir() {
    let (_d, first) = common::fresh_bus("god-demote-heir");
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(&first).await;
    bob.enroll(&first).await;
    alice.op(&first, "lobby", 1, create(true)).await.unwrap();
    // Boss is seated before Bob joins: the longest-seated member after Alice.
    let (_k, old_op) = operator("Boss", 9);
    old_op.present(&first).await.unwrap();
    bob.op(&first, "lobby", 1, SignedOp::Join).await.unwrap();
    let second = restart(&first).await;
    let (_k2, new_op) = operator("Chief", 8);
    new_op.present(&second).await.unwrap();
    let promote = SignedOp::Promote {
        target: "Boss".into(),
    };
    alice.op(&second, "lobby", 60, promote).await.unwrap();
    let demote = SignedOp::Demote {
        target: "Boss".into(),
    };
    alice.op(&second, "lobby", 61, demote).await.unwrap();
    alice
        .op(&second, "lobby", 62, SignedOp::Leave)
        .await
        .unwrap();
    bob.op(&second, "lobby", 2, SignedOp::Pause).await.unwrap();
    let mut bus = second;
    for round in 0..2 {
        bus = restart(&bus).await;
        assert_eq!(bus.quarantined_rooms(), 0, "round {round}");
        let info = bus
            .signed_room_info(&name("bob"), &room("lobby"))
            .await
            .expect("the room replays");
        assert!(info.paused, "Bob's pause as heir replays, round {round}");
        new_op.present(&bus).await.unwrap();
        let boss = Actor::new("Boss", 9);
        let err = boss
            .op(&bus, "lobby", 1000 + round, SignedOp::DeleteRoom)
            .await
            .unwrap_err();
        assert_eq!(code(err), "not_an_admin", "round {round}");
    }
}

/// The old implicit-grant history (an adopt, then the founder's demotion of
/// that seat) suppresses the operator's historical rights on replay. When the
/// same operator returns, live authority agrees with the replay: it has none
/// until a new adopt, which clears the suppression, so the pause it then signs
/// replays on a second restore instead of failing the room.
#[tokio::test]
async fn test_a_returning_operator_with_a_demoted_history_is_reactivated_by_a_new_adopt() {
    let (_d, first) = common::fresh_bus("god-legacy-return");
    let (alice, _bob) = lobbies(&first).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&first).await.unwrap();
    let bus = restart(&first).await;
    let promote = SignedOp::Promote {
        target: "Boss".into(),
    };
    alice.op(&bus, "lobby", 40, promote).await.unwrap();
    let demote = SignedOp::Demote {
        target: "Boss".into(),
    };
    alice.op(&bus, "lobby", 41, demote).await.unwrap();
    let mut snap: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    for room in snap["rooms"].as_array_mut().unwrap() {
        if let Some(journal) = room["signed"]["journal"].as_array_mut() {
            journal.retain(|r| r["kind"] != "promote");
        }
    }
    let back = Bus::from_snapshot_bytes(&serde_json::to_vec(&snap).unwrap()).unwrap();
    assert_eq!(back.quarantined_rooms(), 0);
    // The same operator pair returns.
    op.present(&back).await.unwrap();
    assert_eq!(
        role_of(&back, "alice", "lobby", "Boss").await,
        Some(Role::Operator),
        "reactivated by a new adopt"
    );
    op.act(&back, &room("lobby"), SignedOp::Pause)
        .await
        .unwrap();
    let again = restart(&back).await;
    assert_eq!(again.quarantined_rooms(), 0, "the pause replays");
    let info = again
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .unwrap();
    assert!(info.paused);
    let third = restart(&again).await;
    assert_eq!(third.quarantined_rooms(), 0, "and a second restore");
}

/// A client takes the daemon for rolled back when it has recorded a lower
/// counter than one the client got an `ok` for, so every accepted operation
/// counts, whether or not it changed anything.
#[tokio::test]
async fn test_an_operation_that_changes_nothing_still_records_its_counter() {
    let (_d, bus) = common::fresh_bus("god-noop");
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(&bus).await;
    bob.enroll(&bus).await;
    alice.op(&bus, "safe", 1, secure()).await.unwrap();
    let invite = SignedOp::Invite {
        invitee: "bob".into(),
        invitee_key: bob.keys.public(),
    };
    // Pending, then pending again, then a member already.
    alice.op(&bus, "safe", 2, invite.clone()).await.unwrap();
    alice.op(&bus, "safe", 3, invite.clone()).await.unwrap();
    let recorded = |bus: Bus| async move {
        bus.signed_room_info(&name("alice"), &room("safe"))
            .await
            .unwrap()
            .your_counter
    };
    assert_eq!(recorded(restart(&bus).await).await, Some(3));
    bob.op(&bus, "safe", 1, SignedOp::Join).await.unwrap();
    alice.op(&bus, "safe", 4, invite).await.unwrap();
    assert_eq!(recorded(restart(&bus).await).await, Some(4));

    // The operator's adopt of a room it is already seated in.
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice.op(&bus, "open", 5, create(true)).await.unwrap();
    op.adopt_pending(&bus).await.unwrap();
    let seat = || async {
        bus.signed_room_info(&name("Boss"), &room("open"))
            .await
            .unwrap()
            .your_counter
            .unwrap()
    };
    let before = seat().await;
    op.act(&bus, &room("open"), SignedOp::Adopt).await.unwrap();
    assert!(seat().await > before);
}
