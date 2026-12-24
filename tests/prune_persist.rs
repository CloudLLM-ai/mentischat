//! A room changed by the sweep (a pruned invitation) or by the restore's own
//! trimming is saved at once, not at the next operation on it: a crash in
//! between must not bring the stale invitation back. (Fifth review of the
//! operator feature.)

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, Retention, SignedRequest, STORE_FILE};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};

struct Actor {
    name: String,
    keys: Keypair,
}

impl Actor {
    fn new(name: &str, seed: u8) -> Self {
        Self {
            name: name.into(),
            keys: Keypair::from_seed([seed; 32]),
        }
    }

    async fn enroll(&self, bus: &Bus) {
        register(bus, &[&self.name]).await;
        let key = self.keys.public();
        let sig = self.keys.sign(&register_key_payload(&self.name, &key));
        bus.register_key(&name(&self.name), key, &sig)
            .await
            .unwrap();
    }

    async fn op(&self, bus: &Bus, counter: u64, op: SignedOp) -> Result<(), String> {
        let signature = self.keys.sign(&op.payload("lab", &self.name, counter));
        bus.signed_op(SignedRequest {
            agent: name(&self.name),
            room: room("lab"),
            counter,
            op,
            signature,
        })
        .await
        .map(drop)
        .map_err(|e| e.code().to_string())
    }
}

fn open(dir: &std::path::Path) -> Bus {
    Bus::with_retention(
        dir,
        Retention {
            name_hold: std::time::Duration::ZERO,
            ..Default::default()
        },
    )
    .unwrap()
    .with_store(&dir.join(STORE_FILE))
    .unwrap()
}

/// alice's public room `lab` with a pending invitation to `gee` (key seed 3).
async fn room_with_an_invitation(bus: &Bus) -> Actor {
    let alice = Actor::new("alice", 1);
    let gee = Actor::new("gee", 3);
    alice.enroll(bus).await;
    gee.enroll(bus).await;
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    alice.op(bus, 1, create).await.unwrap();
    let invite = SignedOp::Invite {
        invitee: "gee".into(),
        invitee_key: gee.keys.public(),
    };
    alice.op(bus, 2, invite).await.unwrap();
    gee
}

fn stored_room_json(dir: &std::path::Path) -> String {
    rusqlite::Connection::open(dir.join(STORE_FILE))
        .unwrap()
        .query_row(
            "SELECT record_json FROM rooms WHERE name_folded='lab'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// The sweep prunes the invitation of an invitee that left; the invitee
/// returns under another key; the daemon is killed with no other write to the
/// room. After the restart the new key joins the public room: the stale
/// invitation did not come back.
#[tokio::test]
async fn test_a_swept_invitation_stays_gone_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    let gee = room_with_an_invitation(&bus).await;
    let proof = mentischat::bus::KeyProof {
        counter: 1_000_000,
        signature: gee
            .keys
            .sign(&mentischat::signed::deregister_payload("gee", 1_000_000)),
    };
    bus.deregister_with(&name("gee"), Some(proof))
        .await
        .unwrap();
    bus.sweep().await.unwrap();
    let back = Actor::new("gee", 9);
    back.enroll(&bus).await;
    drop(bus); // killed: no clean stop, no other write to the room
    let bus = open(dir.path());
    back.op(&bus, 1, SignedOp::Join)
        .await
        .expect("the stale invitation did not come back");
}

/// What the restore trims (an invitation whose holder is no longer on the
/// roster) is written back during the same start, so a second crash cannot
/// bring it back either: the stored room already carries the drop record.
#[tokio::test]
async fn test_a_restore_trim_is_saved_during_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    room_with_an_invitation(&bus).await;
    drop(bus);
    rusqlite::Connection::open(dir.path().join(STORE_FILE))
        .unwrap()
        .execute("DELETE FROM agents WHERE name_folded='gee'", [])
        .unwrap();
    assert!(!stored_room_json(dir.path()).contains("\"drop\""));
    let bus = open(dir.path());
    drop(bus); // killed again before anything else touches the room
    assert!(
        stored_room_json(dir.path()).contains("\"drop\""),
        "the trim was saved"
    );
}
