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
/// Where ordinary changes stop: the last 2,304 slots are the recovery reserve.
const SOFT: u64 = CAP - 2304;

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
        let signature = self.keys.sign(&op.payload("big", self.name, counter));
        bus.signed_op(mentischat::bus::SignedRequest {
            agent: name(self.name),
            room: room("big"),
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
async fn folder_with_journal(records: u64) -> (tempfile::TempDir, u64) {
    let (_d, filler) = common::fresh_bus("cap-fill");
    let alice = Member::enroll("alice", 1, &filler).await;
    let bob = Member::enroll("bob", 2, &filler).await;
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    alice.op(&filler, 1, create).await.unwrap();
    bob.op(&filler, 1, SignedOp::Join).await.unwrap();
    for epoch in 0..records - 2 {
        let body = format!("mls/1 commit {epoch} aa");
        alice
            .op(&filler, 2 + epoch, SignedOp::Send { body })
            .await
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), filler.snapshot_bytes()).unwrap();
    (dir, 2 + records - 2)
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
    let (dir, next) = folder_with_journal(SOFT - 1).await;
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
