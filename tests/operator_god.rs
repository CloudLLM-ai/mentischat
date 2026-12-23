//! The operator is the daemon's administrator: admin of every room that is
//! not end-to-end encrypted, impossible to remove, ban or demote, seated in
//! every such room without an invitation, and able to `/broadcast` to all of
//! them. These tests drive the real [`Operator`] against a bus and replay its
//! journal through a restart.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, Role, SignedOutcome, SignedRequest};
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

/// The operator is seated in rooms that already exist, as admin by grant,
/// private ones included, without being invited to any.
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
    // Seating twice changes nothing.
    assert_eq!(bus.seat_operator().changed, 0);
}

/// A room created after the operator is known has it from the first moment,
/// whoever founded it.
#[tokio::test]
async fn test_operator_is_seated_in_a_new_room_by_another_founder() {
    let (_d, bus) = common::fresh_bus("god-new");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice.op(&bus, "den", 3, create(false)).await.unwrap();
    assert_eq!(
        roles(&bus, "alice", "den").await,
        vec![
            ("Alice".to_string(), Role::Admin),
            ("Boss".to_string(), Role::Operator)
        ]
    );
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

/// The operator's own `leave` is refused too: it is in every room, for good.
#[tokio::test]
async fn test_the_operator_cannot_leave_a_room() {
    let (_d, bus) = common::fresh_bus("god-leave");
    lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let room_name = room("lobby");
    let err = op.act(&bus, &room_name, SignedOp::Leave).await.unwrap_err();
    assert_eq!(code(err), "operator_protected");
}

/// A private room takes the operator without an invitation, a ban that named
/// it ahead of time does not hold, and the stale ban entry is lifted.
#[tokio::test]
async fn test_a_ban_cannot_keep_the_operator_out_of_a_private_room() {
    let (_d, bus) = common::fresh_bus("god-ban");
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
    assert_eq!(
        role_of(&bus, "alice", "vault", "Boss").await,
        Some(Role::Operator)
    );
    let info = bus
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .unwrap();
    assert!(info.banned.is_empty(), "{:?}", info.banned);
}

/// The operator joins a paused private room with its own signed `join`, no
/// invitation needed, and the room's journal still replays.
#[tokio::test]
async fn test_the_operator_joins_a_paused_private_room_unasked() {
    let (_d, bus) = common::fresh_bus("god-join");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    alice.op(&bus, "vault", 1, create(false)).await.unwrap();
    alice.op(&bus, "vault", 2, SignedOp::Pause).await.unwrap();
    // Known to the bus but not yet seated anywhere.
    let boss = Actor::new("Boss", 9);
    boss.enroll(&bus).await;
    assert!(bus.set_operator(&name("Boss"), boss.keys.public()));
    boss.op(&bus, "vault", 1, SignedOp::Join).await.unwrap();
    assert_eq!(
        role_of(&bus, "alice", "vault", "Boss").await,
        Some(Role::Operator)
    );
    let back = restart(&bus).await;
    assert!(back
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .is_ok());
}

/// A journal written before the operator had powers, in which an admin
/// removed the operator and banned its name, replays without error; the
/// daemon then seats the operator again and lifts the ban.
#[tokio::test]
async fn test_an_old_journal_that_removed_the_operator_replays_and_reseats_it() {
    let (_d, old) = common::fresh_bus("god-old");
    let (alice, _bob) = lobbies(&old).await;
    let boss = Actor::new("Boss", 9);
    boss.enroll(&old).await;
    boss.op(&old, "lobby", 1, SignedOp::Join).await.unwrap();
    alice
        .op(
            &old,
            "lobby",
            10,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap();
    alice
        .op(
            &old,
            "lobby",
            11,
            SignedOp::Ban {
                target: "Boss".into(),
                target_key: Some(boss.keys.public()),
            },
        )
        .await
        .unwrap();
    let back = restart(&old).await;
    assert_eq!(role_of(&back, "alice", "lobby", "Boss").await, None);
    let (_k, op) = operator("Boss", 9);
    op.present(&back).await.unwrap();
    assert_eq!(
        role_of(&back, "alice", "lobby", "Boss").await,
        Some(Role::Operator)
    );
    let info = back
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .unwrap();
    assert!(info.banned.is_empty());
    // And that state itself replays.
    let again = restart(&back).await;
    assert!(again
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .is_ok());
}

/// A restart keeps the operator's seat and role, and nobody removes it after.
#[tokio::test]
async fn test_a_restart_keeps_the_operator_seated_and_protected() {
    let (_d, bus) = common::fresh_bus("god-restart");
    let (alice, _bob) = lobbies(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    let back = restart(&bus).await;
    assert_eq!(
        role_of(&back, "alice", "lobby", "Boss").await,
        Some(Role::Admin),
        "before the daemon names its operator the record shows plain admin"
    );
    op.present(&back).await.unwrap();
    for r in ["lobby", "vault"] {
        assert_eq!(
            role_of(&back, "alice", r, "Boss").await,
            Some(Role::Operator)
        );
    }
    assert_eq!(back.seat_operator().changed, 0, "nothing left to do");
    let err = alice
        .op(
            &back,
            "lobby",
            20,
            SignedOp::Remove {
                target: "Boss".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "operator_protected");
}

/// Renaming the operator between runs: the new operator gets the powers, the
/// old name keeps its seat as a participant, and every journal still replays.
#[tokio::test]
async fn test_a_renamed_operator_takes_the_powers_from_the_old_name() {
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
    // Two more restarts replay the revocation and the new grant.
    let third = restart(&restart(&back).await).await;
    assert_eq!(
        role_of(&third, "alice", "lobby", "Boss").await,
        None,
        "removed"
    );
    assert!(third
        .signed_room_info(&name("alice"), &room("vault"))
        .await
        .is_ok());
}

/// The first Commit makes a room end-to-end encrypted: the operator, seated
/// at creation, is taken out again and gets no authority there.
#[tokio::test]
async fn test_an_encrypted_room_takes_the_operator_back() {
    let (_d, bus) = common::fresh_bus("god-secure");
    let alice = Actor::new("alice", 1);
    alice.enroll(&bus).await;
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice.op(&bus, "safe", 1, create(false)).await.unwrap();
    assert_eq!(
        role_of(&bus, "alice", "safe", "Boss").await,
        Some(Role::Operator)
    );
    alice
        .op(
            &bus,
            "safe",
            2,
            SignedOp::Send {
                body: "mls/1 commit 0 aa".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(role_of(&bus, "alice", "safe", "Boss").await, None);
    let report = bus.seat_operator();
    assert_eq!(report.secure, 1);
    assert_eq!(role_of(&bus, "alice", "safe", "Boss").await, None);
    // The same after a restart: the replayed journal agrees.
    let back = restart(&bus).await;
    op.present(&back).await.unwrap();
    assert_eq!(role_of(&back, "alice", "safe", "Boss").await, None);
    assert_eq!(back.seat_operator().secure, 1);
}

/// `/broadcast` reaches every room the operator is in exactly once, as the
/// operator's signed message, skips encrypted rooms and says so.
#[tokio::test]
async fn test_broadcast_posts_once_to_every_open_room_and_skips_encrypted_ones() {
    let (_d, bus) = common::fresh_bus("god-broadcast");
    let (alice, _bob) = lobbies(&bus).await;
    alice.op(&bus, "safe", 3, create(false)).await.unwrap();
    let (_k, op) = operator("Boss", 9);
    op.present(&bus).await.unwrap();
    alice
        .op(
            &bus,
            "safe",
            4,
            SignedOp::Send {
                body: "mls/1 commit 0 aa".into(),
            },
        )
        .await
        .unwrap();
    let report = op.broadcast(&bus, "maintenance at noon").await.unwrap();
    assert_eq!(report.sent, ["lobby", "vault"]);
    assert!(
        report.skipped_secure.is_empty(),
        "the operator was taken out"
    );
    assert!(report.failed.is_empty());
    for r in ["lobby", "vault"] {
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
    assert!(report.summary().starts_with("broadcast to 2 rooms"));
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

/// `/broadcast` typed by an operator in the web dashboard's message box.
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
    let json = serde_json::to_value(bus.whois(&name("Boss")).await.unwrap()).unwrap();
    assert_eq!(json["operator"], true);
}
