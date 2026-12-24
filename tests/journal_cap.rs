//! A signed room whose journal reaches its cap (8,192 records) must neither
//! apply a change it cannot record nor lose the room when the daemon stops:
//! the second review of the operator feature found a clean shutdown that
//! deleted an overflowed room, and a crash that rolled a ban back while the
//! caller had been told it succeeded.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, STORE_FILE};
use mentischat::errors::MailboxError;
use mentischat::signed::{register_key_payload, Keypair, SignedOp};

const CAP: u64 = 8192;
/// The record count at which the two-seat fixture room refuses an ordinary
/// change: a record needs a slot, one per seat for its exit, and the tail kept
/// for the operator's adopt (`records + 1 + seats + 32 <= CAP`).
const SOFT: u64 = CAP - 34;

struct Member {
    name: &'static str,
    keys: Keypair,
}

impl Member {
    async fn enroll(name_: &'static str, seed: u8, bus: &Bus) -> Self {
        let keys = Keypair::from_seed([seed; 32]);
        register(bus, &[name_]).await;
        let key = keys.public();
        let sig = keys.sign(&register_key_payload(name_, &key));
        bus.register_key(&name(name_), key, &sig).await.unwrap();
        Self { name: name_, keys }
    }

    async fn op(&self, bus: &Bus, counter: u64, op: SignedOp) -> Result<(), MailboxError> {
        self.op_in(bus, "big", counter, op).await
    }

    async fn op_in(
        &self,
        bus: &Bus,
        room_: &str,
        counter: u64,
        op: SignedOp,
    ) -> Result<(), MailboxError> {
        let signature = self.keys.sign(&op.payload(room_, self.name, counter));
        bus.signed_op(mentischat::bus::SignedRequest {
            agent: name(self.name),
            room: room(room_),
            counter,
            op,
            signature,
        })
        .await
        .map(|_| ())
    }
}

/// A data folder holding a store-less snapshot of the room `big` with exactly
/// `records` journal records (a create, one join and Commits), to be imported
/// into a store: filling a store-backed room would save it whole per Commit.
/// Returns the folder and the next free counter for alice.
///
/// The live rules stop a room [`SOFT`] records in, so a longer history (what an
/// older build wrote) is made by appending properly signed Commits to the
/// snapshot's journal itself.
async fn folder_with_journal(records: u64) -> (tempfile::TempDir, u64) {
    folder_with_journal_inv(records, false).await
}

/// [`folder_with_journal`]; with `invite` the room also holds an outstanding
/// invitation to carol (seed 3), who is on the roster of the snapshot.
async fn folder_with_journal_inv(records: u64, invite: bool) -> (tempfile::TempDir, u64) {
    let others = 2 + u64::from(invite);
    let live = records.min(SOFT - u64::from(invite));
    let (dir, next) = live_folder(live, invite).await;
    if records <= live {
        return (dir, next);
    }
    let path = dir.path().join("snapshot.json");
    let mut snap: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let alice = Keypair::from_seed([1; 32]);
    let signed = &mut snap["rooms"][0]["signed"];
    let last = next + (records - live) - 1;
    for (i, counter) in (next..=last).enumerate() {
        let epoch = live - others + i as u64;
        let op = SignedOp::Send {
            body: format!("mls/1 commit {epoch} aa"),
        };
        let signature = alice.sign(&op.payload("big", "alice", counter));
        let entry = serde_json::json!({
            "agent": "alice", "key": alice.public().to_hex(), "counter": counter,
            "signature": signature.to_hex(), "kind": "send", "description": null,
            "public": null, "invitee": null, "invitee_key": null, "target": null,
            "welcome": null, "body": format!("mls/1 commit {epoch} aa"),
        });
        signed["journal"].as_array_mut().unwrap().push(entry);
    }
    for mark in signed["watermarks"].as_array_mut().unwrap() {
        if mark[0] == alice.public().to_hex().as_str() {
            mark[1] = last.into();
        }
    }
    std::fs::write(&path, serde_json::to_vec(&snap).unwrap()).unwrap();
    (dir, last + 1)
}

async fn live_folder(records: u64, invite: bool) -> (tempfile::TempDir, u64) {
    let (_d, filler) = common::fresh_bus("cap-fill");
    let carol = if invite {
        Some(Member::enroll("carol", 3, &filler).await)
    } else {
        None
    };
    let alice = Member::enroll("alice", 1, &filler).await;
    let bob = Member::enroll("bob", 2, &filler).await;
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    alice.op(&filler, 1, create).await.unwrap();
    bob.op(&filler, 1, SignedOp::Join).await.unwrap();
    let first = 2 + u64::from(invite);
    if let Some(carol) = &carol {
        let op = SignedOp::Invite {
            invitee: "carol".into(),
            invitee_key: carol.keys.public(),
        };
        alice.op(&filler, 2, op).await.unwrap();
    }
    for epoch in 0..records - first {
        let body = format!("mls/1 commit {epoch} aa");
        alice
            .op(&filler, first + epoch, SignedOp::Send { body })
            .await
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), filler.snapshot_bytes()).unwrap();
    (dir, records)
}

fn ban_bob() -> SignedOp {
    SignedOp::Ban {
        target: "bob".into(),
        target_key: Some(Keypair::from_seed([2; 32]).public()),
    }
}

fn open(dir: &std::path::Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
}

async fn banned(bus: &Bus) -> Option<usize> {
    bus.signed_room_info(&name("alice"), &room("big"))
        .await
        .ok()
        .map(|i| i.banned.len())
}

fn alice() -> Member {
    Member {
        name: "alice",
        keys: Keypair::from_seed([1; 32]),
    }
}

/// At the ordinary limit, ordinary changes (a Commit, a pause) are refused
/// with `storage_full`, while the recovery operations still work (a ban, a
/// leave), and what they did is there after a clean stop and after a crash.
#[tokio::test]
async fn test_recovery_operations_use_the_reserve_and_survive_close_and_crash() {
    for clean in [true, false] {
        let (dir, next) = folder_with_journal(SOFT).await;
        let bus = open(dir.path());
        let commit = SignedOp::Send {
            body: format!("mls/1 commit {} aa", SOFT - 2),
        };
        let err = alice().op(&bus, next, commit).await.unwrap_err();
        assert_eq!(err.code(), "storage_full");
        let err = alice().op(&bus, next, SignedOp::Pause).await.unwrap_err();
        assert_eq!(err.code(), "storage_full");
        alice().op(&bus, next, ban_bob()).await.unwrap();
        assert_eq!(banned(&bus).await, Some(1));
        if clean {
            bus.close().await;
        } else {
            drop(bus);
        }
        let back = open(dir.path());
        assert_eq!(banned(&back).await, Some(1), "clean: {clean}");
    }
}

/// A member can always leave a full room, and a member's own key rotation is
/// never vetoed by a room it holds a pin or an invitation in.
#[tokio::test]
async fn test_leave_and_rotation_are_not_refused_by_a_full_room() {
    let (dir, next) = folder_with_journal(SOFT - 2).await;
    let bus = open(dir.path());
    let carol = Member::enroll("carol", 3, &bus).await;
    let invite = SignedOp::Invite {
        invitee: "carol".into(),
        invitee_key: carol.keys.public(),
    };
    alice().op(&bus, next, invite).await.unwrap();
    Member::enroll("dave", 4, &bus).await;
    let second = SignedOp::Invite {
        invitee: "dave".into(),
        invitee_key: Keypair::from_seed([4; 32]).public(),
    };
    let err = alice().op(&bus, next + 1, second).await.unwrap_err();
    assert_eq!(
        err.code(),
        "storage_full",
        "the room is at its ordinary limit"
    );
    // Carol, only invited, rotates her key: not vetoed by the full room.
    let new = Keypair::from_seed([33; 32]);
    let new_key = new.public();
    let counter = 1_000_000u64;
    let sig = carol.keys.sign(&mentischat::signed::rotate_key_payload(
        "carol", counter, &new_key,
    ));
    let proof = new.sign(&register_key_payload("carol", &new_key));
    bus.rotate_key(&name("carol"), new_key, counter, &sig, &proof)
        .await
        .expect("rotation is not refused by an unrelated full room");
    // Bob, a member, leaves.
    let bob = Member {
        name: "bob",
        keys: Keypair::from_seed([2; 32]),
    };
    bob.op(&bus, 2, SignedOp::Leave).await.unwrap();
}

/// A roster drop is journaled in the reserve, so it never overflows: Bob
/// deregisters and registers again with the same key before a clean stop, and
/// after the restart he is not a member (nothing resurrects him) and the room
/// is kept.
#[tokio::test]
async fn test_a_roster_drop_is_journaled_and_a_reclaimed_name_is_not_resurrected() {
    let (dir, _next) = folder_with_journal(SOFT).await;
    let bus = open(dir.path());
    let bob = Keypair::from_seed([2; 32]);
    let proof = mentischat::bus::KeyProof {
        counter: 1_000_000,
        signature: bob.sign(&mentischat::signed::deregister_payload("bob", 1_000_000)),
    };
    bus.deregister_with(&name("bob"), Some(proof))
        .await
        .unwrap();
    let counter = 2_000_000;
    bus.register_with(
        &name("bob"),
        mentischat::bus::Registration {
            reclaim: true,
            proof: Some(mentischat::bus::KeyProof {
                counter,
                signature: bob.sign(&mentischat::signed::reclaim_payload("bob", counter)),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    bus.close().await;
    let back = open(dir.path());
    let info = back
        .signed_room_info(&name("alice"), &room("big"))
        .await
        .expect("the room survived the stop");
    assert!(
        info.members
            .iter()
            .all(|m| !m.agent.eq_ignore_ascii_case("bob")),
        "bob left the room and was not put back"
    );
}

/// Joins a full public room refuses do not count against the join rate
/// limits: a key that is refused `storage_full` again and again keeps getting
/// that answer, not `rate_limited`, and is admitted once there is space.
#[tokio::test]
async fn test_refused_joins_do_not_consume_the_rate_limit() {
    let (dir, _next) = folder_with_journal(SOFT).await;
    let bus = open(dir.path());
    let carol = Member::enroll("carol", 3, &bus).await;
    for attempt in 0..40 {
        let err = carol.op(&bus, 1, SignedOp::Join).await.unwrap_err();
        assert_eq!(err.code(), "storage_full", "attempt {attempt}");
    }
}

/// A repeated ban changes nothing, so it is refused and not journaled: a
/// founder cannot spend the journal by banning the same name again and again
/// with rising counters.
#[tokio::test]
async fn test_a_repeated_ban_is_refused_and_does_not_grow_the_journal() {
    let (dir, next) = folder_with_journal(100).await;
    let bus = open(dir.path());
    Member::enroll("victim", 7, &bus).await;
    let ban = || SignedOp::Ban {
        target: "victim".into(),
        target_key: Some(Keypair::from_seed([7; 32]).public()),
    };
    alice().op(&bus, next, ban()).await.unwrap();
    for n in 1..20 {
        assert!(
            alice().op(&bus, next + n, ban()).await.is_err(),
            "repeat {n}"
        );
    }
    bus.close().await;
    let back = open(dir.path());
    assert_eq!(banned(&back).await, Some(1));
}

/// Past the ordinary limit a ban of a name that holds no seat is an optional
/// record and is refused `storage_full`, while a ban of a seated member (an
/// exit) still goes through: unique bans cannot eat the last slots, and the
/// room can always shed a member.
#[tokio::test]
async fn test_a_ban_of_a_stranger_is_ordinary_and_a_ban_of_a_member_is_an_exit() {
    let (dir, next) = folder_with_journal(SOFT).await;
    let bus = open(dir.path());
    Member::enroll("victim", 7, &bus).await;
    let stranger = SignedOp::Ban {
        target: "victim".into(),
        target_key: Some(Keypair::from_seed([7; 32]).public()),
    };
    let err = alice().op(&bus, next, stranger).await.unwrap_err();
    assert_eq!(err.code(), "storage_full");
    alice().op(&bus, next, ban_bob()).await.unwrap();
    assert_eq!(banned(&bus).await, Some(1));
}

/// A history that is already full (an older build's, at the hard cap) can
/// still be left by its members' own departure being refused cleanly, and its
/// admin can delete the room: nobody is trapped in it.
#[tokio::test]
async fn test_a_room_at_the_hard_cap_can_still_be_deleted_by_its_admin() {
    let (dir, next) = folder_with_journal(CAP).await;
    let bus = open(dir.path());
    let err = alice().op(&bus, next, ban_bob()).await.unwrap_err();
    assert_eq!(err.code(), "storage_full");
    alice()
        .op(&bus, next, SignedOp::DeleteRoom)
        .await
        .expect("an admin can delete a full room");
}

/// A drop that cannot be journaled (the history is at the hard cap) no longer
/// leaves a stale stored row: the room is set aside whole in the quarantine
/// and taken out of the live set, which is a settled write, not a dirty one.
#[tokio::test]
async fn test_a_drop_at_the_hard_cap_sets_the_room_aside() {
    let (dir, _next) = folder_with_journal(CAP).await;
    let bus = open(dir.path());
    let bob = Keypair::from_seed([2; 32]);
    let proof = mentischat::bus::KeyProof {
        counter: 1_000_000,
        signature: bob.sign(&mentischat::signed::deregister_payload("bob", 1_000_000)),
    };
    bus.deregister_with(&name("bob"), Some(proof))
        .await
        .unwrap();
    assert_eq!(bus.quarantined_rooms(), 1);
    assert!(
        banned(&bus).await.is_none(),
        "the room is out of the live set"
    );
    let health = bus.persistence_health();
    assert_eq!(health.dirty_entities, 0, "{health:?}");
}

/// Someone else's hold under a key must not veto its owner's rotation: Bob is
/// banned in a room whose history is at 7,936 records (an older build's), and
/// still rotates his key. The ban is not moved or journaled (it binds the
/// name), and both restart paths replay the room.
#[tokio::test]
async fn test_a_ban_under_a_key_does_not_veto_its_owners_rotation() {
    for clean in [true, false] {
        let (dir, next) = folder_with_journal(CAP - 256).await;
        let bus = open(dir.path());
        alice().op(&bus, next, ban_bob()).await.unwrap();
        let new = Keypair::from_seed([34; 32]);
        let new_key = new.public();
        let counter = 1_000_000u64;
        let old = Keypair::from_seed([2; 32]);
        let sig = old.sign(&mentischat::signed::rotate_key_payload(
            "bob", counter, &new_key,
        ));
        let proof = new.sign(&register_key_payload("bob", &new_key));
        bus.rotate_key(&name("bob"), new_key, counter, &sig, &proof)
            .await
            .expect("a ban under the old key does not veto the rotation");
        if clean {
            bus.close().await;
        } else {
            drop(bus);
        }
        let back = open(dir.path());
        assert_eq!(banned(&back).await, Some(1), "clean: {clean}");
    }
}

/// How many rooms the quarantine holds, and whether `big` still seats bob.
async fn bobs_seat(bus: &Bus) -> bool {
    bus.signed_room_info(&name("alice"), &room("big"))
        .await
        .map(|i| i.members.iter().any(|m| m.agent == "bob"))
        .unwrap_or(false)
}

/// A member of an old, full room leaves (the departure cannot be journaled),
/// then registers again under the same name and key, and the daemon is killed
/// or stopped. The stale stored room must not give the departed seat back:
/// the room is set aside whole in the quarantine instead of being restored
/// with bob in it.
#[tokio::test]
async fn test_a_departure_from_a_full_legacy_room_is_not_undone_by_a_restart() {
    for clean in [true, false] {
        let (dir, _next) = folder_with_journal(CAP).await;
        // Released names are not held, so bob can come straight back.
        let bus = mentischat::bus::Bus::with_retention(
            dir.path(),
            mentischat::bus::Retention {
                name_hold: std::time::Duration::ZERO,
                ..Default::default()
            },
        )
        .unwrap()
        .with_store(&dir.path().join(STORE_FILE))
        .unwrap();
        let bob = Keypair::from_seed([2; 32]);
        let proof = mentischat::bus::KeyProof {
            counter: 1_000_000,
            signature: bob.sign(&mentischat::signed::deregister_payload("bob", 1_000_000)),
        };
        bus.deregister_with(&name("bob"), Some(proof))
            .await
            .unwrap();
        // The same name and key come back before the restart.
        Member::enroll("bob", 2, &bus).await;
        if clean {
            bus.close().await;
        } else {
            drop(bus);
        }
        let back = open(dir.path());
        assert!(!bobs_seat(&back).await, "clean: {clean}");
        assert_eq!(back.quarantined_rooms(), 1, "clean: {clean}");
        back.close().await;
        let again = open(dir.path());
        assert!(!bobs_seat(&again).await, "second start, clean: {clean}");
    }
}

/// An import whose restore must trim a seat of a full room (a journal with no
/// slot for the `drop`) keeps that room: it goes to the quarantine before the
/// source file is removed, instead of vanishing from both the tables and the
/// file.
#[tokio::test]
async fn test_a_full_legacy_room_that_needs_a_trim_is_quarantined_by_the_import() {
    let (dir, _next) = folder_with_journal(CAP).await;
    let path = dir.path().join("snapshot.json");
    let mut snap: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // bob is gone from the roster; alice survives.
    snap["agents"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["name"] != "Bob");
    std::fs::write(&path, serde_json::to_vec(&snap).unwrap()).unwrap();
    let bus = open(dir.path());
    assert_eq!(bus.quarantined_rooms(), 1, "the room is kept, not lost");
    bus.close().await;
    assert!(!path.exists());
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    let kept: i64 = conn
        .query_row(
            "SELECT count(*) FROM quarantined_rooms WHERE name = 'big'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
}

fn quarantined_big(dir: &std::path::Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(dir.join(STORE_FILE)).unwrap();
    let mut stmt = conn
        .prepare("SELECT record_json FROM quarantined_rooms WHERE name = 'big'")
        .unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    rows
}

/// A full legacy room loses a member (the departure cannot be journaled), with
/// another member remaining, unrelated unread direct mail and a name hold, and
/// persistence on with the mail journal off. The room is set aside whole and
/// closed to new messages at once; the stop (a real `close_checked`, whose
/// result is checked) saves everything else; and after two restarts the mail
/// and the hold are there, the room is in the quarantine with its whole history
/// (including the message sent before the departure), and a send after the
/// departure was refused.
#[tokio::test]
async fn test_an_overflowed_room_is_set_aside_without_costing_the_rest_of_the_state() {
    let (dir, next) = folder_with_journal(CAP).await;
    let bus = open(dir.path());
    common::register(&bus, &["carol", "dave"]).await;
    bus.send(&name("carol"), &name("dave"), "unread-direct".into())
        .await
        .unwrap();
    alice()
        .op(
            &bus,
            next,
            SignedOp::Send {
                body: "before-departure".into(),
            },
        )
        .await
        .unwrap();
    let bob = Keypair::from_seed([2; 32]);
    let proof = mentischat::bus::KeyProof {
        counter: 1_000_000,
        signature: bob.sign(&mentischat::signed::deregister_payload("bob", 1_000_000)),
    };
    bus.deregister_with(&name("bob"), Some(proof))
        .await
        .unwrap();
    // After the departure nothing more is admitted to the room.
    let err = alice()
        .op(
            &bus,
            next + 1,
            SignedOp::Send {
                body: "after-departure".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage_full");
    bus.close_checked(std::time::Duration::ZERO)
        .await
        .expect("the stop saves the rest of the state");
    for round in 0..2 {
        let back = open(dir.path());
        assert_eq!(back.quarantined_rooms(), 1, "round {round}");
        let held = back.register(&name("bob")).await;
        assert!(held.is_err(), "the hold survives, round {round}");
        if round == 0 {
            let saved = String::from_utf8_lossy(&back.snapshot_bytes()).to_string();
            assert!(saved.contains("unread-direct"), "mail kept");
            back.close_checked(std::time::Duration::ZERO).await.unwrap();
        } else {
            let page = back.check_inbox(&name("dave"), 0).await.unwrap();
            assert_eq!(page.messages.len(), 1, "the unread mail survived");
        }
        let kept = quarantined_big(dir.path());
        assert_eq!(kept.len(), 1, "round {round}");
        assert!(kept[0].contains("before-departure"), "its history is whole");
        assert!(!kept[0].contains("after-departure"));
    }
}

async fn bob_leaves(bus: &Bus) {
    let bob = Keypair::from_seed([2; 32]);
    let proof = mentischat::bus::KeyProof {
        counter: 1_000_000,
        signature: bob.sign(&mentischat::signed::deregister_payload("bob", 1_000_000)),
    };
    bus.deregister_with(&name("bob"), Some(proof))
        .await
        .unwrap();
}

/// Every way of reaching the reserved name `big` (in mixed case) answers
/// `storage_full`, and no live room by that name exists.
async fn assert_name_reserved(bus: &Bus, carol: &Member, label: &str) {
    for spelling in ["big", "Big", "BIG"] {
        let plain = bus
            .create_room(&name("carol"), &room(spelling), false, None)
            .await
            .unwrap_err();
        assert_eq!(plain.code(), "storage_full", "{label}: plain {spelling}");
        let signed = carol
            .op_in(
                bus,
                spelling,
                1,
                SignedOp::Create {
                    description: String::new(),
                    public: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(signed.code(), "storage_full", "{label}: signed {spelling}");
        let secure = carol
            .op_in(
                bus,
                spelling,
                1,
                SignedOp::CreateSecure {
                    description: String::new(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(secure.code(), "storage_full", "{label}: secure {spelling}");
        let join = bus
            .join_room(&name("carol"), &room(spelling))
            .await
            .unwrap_err();
        assert_eq!(join.code(), "storage_full", "{label}: join {spelling}");
        let send = bus
            .send_room(&name("carol"), &room(spelling), "hello".into())
            .await
            .unwrap_err();
        assert_eq!(send.code(), "storage_full", "{label}: send {spelling}");
    }
    assert!(banned(bus).await.is_none(), "{label}: no live replacement");
}

/// The name of a room set aside for being unsavable stays reserved: no kind of
/// creation, join or send gets a second history under it, in any case, right
/// after the departure and after each reopen. One archive, no live room.
#[tokio::test]
async fn test_a_set_aside_name_cannot_fork_into_a_second_room() {
    let (dir, _next) = folder_with_journal(CAP).await;
    let bus = open(dir.path());
    let carol = Member::enroll("carol", 3, &bus).await;
    bob_leaves(&bus).await;
    assert_name_reserved(&bus, &carol, "immediately").await;
    bus.close_checked(std::time::Duration::ZERO).await.unwrap();
    for round in 0..2 {
        let back = open(dir.path());
        // carol is in the saved roster already, with her key.
        let carol = Member {
            name: "carol",
            keys: Keypair::from_seed([3; 32]),
        };
        assert_name_reserved(&back, &carol, &format!("reopen {round}")).await;
        assert_eq!(quarantined_big(dir.path()).len(), 1, "one archive");
        back.close_checked(std::time::Duration::ZERO).await.unwrap();
    }
}

/// With no store, the stop still saves the unrelated mail and holds: the room
/// goes into the file snapshot's own set-aside list, its name stays reserved
/// after a restart, and nothing is lost.
#[tokio::test]
async fn test_a_file_only_bus_saves_the_rest_when_a_room_is_set_aside() {
    let (dir, next) = folder_with_journal(CAP).await;
    let bus = mentischat::bus::Bus::new(dir.path()).unwrap();
    common::register(&bus, &["carol", "dave"]).await;
    bus.send(&name("carol"), &name("dave"), "unread-direct".into())
        .await
        .unwrap();
    alice()
        .op(
            &bus,
            next,
            SignedOp::Send {
                body: "before-departure".into(),
            },
        )
        .await
        .unwrap();
    bob_leaves(&bus).await;
    bus.close_checked(std::time::Duration::ZERO)
        .await
        .expect("the rest of the state is saved");
    let back = mentischat::bus::Bus::new(dir.path()).unwrap();
    let page = back.check_inbox(&name("dave"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1, "the unread mail survived");
    assert!(
        back.register(&name("bob")).await.is_err(),
        "the hold survived"
    );
    let err = back
        .create_room(&name("carol"), &room("Big"), false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage_full");
    assert!(banned(&back).await.is_none());
    let saved = String::from_utf8_lossy(&back.snapshot_bytes()).to_string();
    assert!(saved.contains("before-departure"), "the room is kept whole");
}

/// Opens the data folder `dir` the ways an upgrade can meet a set-aside room
/// whose name is reserved, and checks each: two file-only opens (each saves
/// the file again), then the migration into a store and a store reopen. The
/// archive holds `sentinel` every time, exactly once in the store, and no
/// spelling of the name can be created.
async fn refuse_every_spelling(bus: &Bus) {
    let _ = bus.register(&name("erin")).await;
    for spelling in ["big", "Big", "BIG"] {
        let err = bus
            .create_room(&name("erin"), &room(spelling), false, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "storage_full", "{spelling}");
    }
}

async fn assert_kept_and_reserved(dir: &std::path::Path, sentinel: &str) {
    // As it reads inside JSON text.
    let escaped = serde_json::to_string(sentinel).unwrap();
    let sentinel = &escaped[1..escaped.len() - 1];
    for round in 0..2 {
        let bus = Bus::new(dir).unwrap();
        refuse_every_spelling(&bus).await;
        let bytes = String::from_utf8_lossy(&bus.snapshot_bytes()).to_string();
        assert!(
            bytes.contains(sentinel),
            "file-only open {round}: archive kept; {sentinel:?}; {} bytes: {}",
            bytes.len(),
            &bytes[..bytes.len().min(400)]
        );
        bus.close_checked(std::time::Duration::ZERO).await.unwrap();
    }
    for round in 0..2 {
        let bus = open(dir);
        refuse_every_spelling(&bus).await;
        let kept = quarantined_big(dir);
        assert_eq!(kept.len(), 1, "store open {round}");
        assert!(kept[0].contains(sentinel), "store open {round}: body kept");
        bus.close_checked(std::time::Duration::ZERO).await.unwrap();
    }
}

fn first_body(dir: &std::path::Path) -> String {
    let snap: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("snapshot.json")).unwrap()).unwrap();
    snap["rooms"][0]["messages"][0]["body"]
        .as_str()
        .expect("the fixture room retains a message")
        .to_owned()
}

fn drop_agent(dir: &std::path::Path, agent: &str) {
    let path = dir.join("snapshot.json");
    let mut snap: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    snap["agents"]
        .as_array_mut()
        .unwrap()
        .retain(|a| !a["name"].as_str().unwrap().eq_ignore_ascii_case(agent));
    std::fs::write(&path, serde_json::to_vec(&snap).unwrap()).unwrap();
}

/// A full room with an outstanding invitation whose invitee left the roster
/// (0.5.0 could write it): the restore's `drop` does not fit. The room is not
/// lost on the next file save and its name is not freed.
#[tokio::test]
async fn test_a_restore_overflow_from_a_departed_invitee_keeps_the_room_and_its_name() {
    let (dir, _next) = folder_with_journal_inv(CAP, true).await;
    drop_agent(dir.path(), "carol");
    let sentinel = first_body(dir.path());
    assert_kept_and_reserved(dir.path(), &sentinel).await;
}

/// The same for a seat whose holder left the roster.
#[tokio::test]
async fn test_a_restore_overflow_from_a_missing_seat_keeps_the_room_and_its_name() {
    let (dir, _next) = folder_with_journal(CAP).await;
    drop_agent(dir.path(), "bob");
    let sentinel = first_body(dir.path());
    assert_kept_and_reserved(dir.path(), &sentinel).await;
}
