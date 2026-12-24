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

/// The last free slot takes the ban: it is accepted, and it is still there
/// after a clean stop and after a crash.
#[tokio::test]
async fn test_the_last_journal_slot_takes_a_ban_that_survives_close_and_crash() {
    for clean in [true, false] {
        let (dir, next) = folder_with_journal(CAP - 1).await;
        let bus = open(dir.path());
        let alice = Member {
            name: "alice",
            keys: Keypair::from_seed([1; 32]),
        };
        alice.op(&bus, next, ban_bob()).await.unwrap();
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

/// A full journal refuses the change with `storage_full` instead of applying
/// it: the room is unchanged after the refusal, a clean stop and a crash.
#[tokio::test]
async fn test_a_full_journal_refuses_changes_and_the_room_survives_close_and_crash() {
    for clean in [true, false] {
        let (dir, next) = folder_with_journal(CAP).await;
        let bus = open(dir.path());
        let alice = Member {
            name: "alice",
            keys: Keypair::from_seed([1; 32]),
        };
        let err = alice.op(&bus, next, ban_bob()).await.unwrap_err();
        assert_eq!(err.code(), "storage_full");
        let commit = SignedOp::Send {
            body: format!("mls/1 commit {} aa", CAP - 2),
        };
        let err = alice.op(&bus, next + 1, commit).await.unwrap_err();
        assert_eq!(err.code(), "storage_full");
        assert_eq!(banned(&bus).await, Some(0));
        if clean {
            bus.close().await;
        } else {
            drop(bus);
        }
        let back = open(dir.path());
        assert_eq!(banned(&back).await, Some(0), "the room is still there");
    }
}

/// A change nobody asked for (a member leaving the roster) cannot be refused;
/// when it overflows the journal the room is kept as last saved on a clean
/// stop, not deleted with the snapshot that could not hold it.
#[tokio::test]
async fn test_an_overflow_from_a_roster_drop_keeps_the_room_on_a_clean_stop() {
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
    bus.close().await;
    let back = open(dir.path());
    assert!(banned(&back).await.is_some(), "the room survived the stop");
}
