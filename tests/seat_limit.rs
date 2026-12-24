//! Live admission and replay share one seat calculation. A room holds at most
//! 1,024 members plus invitations; a join or a redeemed token that the live
//! daemon let past that total produced a journal a restart then refused, and
//! the room went to quarantine. These tests fill a room to the boundary and
//! restart it twice.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedRequest};
use mentischat::invite::{random_id, Invite};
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

    async fn op(
        &self,
        bus: &Bus,
        r: &str,
        counter: u64,
        op: SignedOp,
    ) -> Result<(), mentischat::errors::MailboxError> {
        let signature = self.keys.sign(&op.payload(r, &self.name, counter));
        bus.signed_op(SignedRequest {
            agent: name(&self.name),
            room: room(r),
            counter,
            op,
            signature,
        })
        .await
        .map(drop)
    }
}

/// A room founded by alice with `invitees` pending invitations (one of them
/// "dave"), so it holds one pin and `invitees` invitations.
async fn packed(bus: &Bus, public: bool, invitees: u64) -> (Actor, Actor) {
    let alice = Actor::new("alice", 1);
    let dave = Actor::new("dave", 4);
    alice.enroll(bus).await;
    dave.enroll(bus).await;
    let create = SignedOp::Create {
        description: String::new(),
        public,
    };
    alice.op(bus, "packed", 1, create).await.unwrap();
    let invite = |who: &str, key| SignedOp::Invite {
        invitee: who.into(),
        invitee_key: key,
    };
    alice
        .op(bus, "packed", 2, invite("dave", dave.keys.public()))
        .await
        .unwrap();
    for i in 0..invitees - 1 {
        let guest = Actor::new(&format!("g{i:04}"), 3);
        guest.enroll(bus).await;
        alice
            .op(
                bus,
                "packed",
                3 + i,
                invite(&guest.name, guest.keys.public()),
            )
            .await
            .unwrap();
    }
    (alice, dave)
}

/// Restart twice through the snapshot and check the room replays.
async fn survives_two_restarts(bus: &Bus) {
    let mut bytes = bus.snapshot_bytes();
    for _ in 0..2 {
        let back = Bus::from_snapshot_bytes(&bytes).expect("restores");
        assert_eq!(back.quarantined_rooms(), 0);
        back.signed_room_info(&name("alice"), &room("packed"))
            .await
            .expect("the room replays");
        bytes = back.snapshot_bytes();
    }
}

/// With one pin and 1,023 invitations the room is at its total: an uninvited
/// open join is refused `room_full`, not admitted into a journal replay would
/// refuse.
#[tokio::test]
async fn test_an_open_join_at_the_total_is_refused_and_the_room_replays() {
    let (_d, bus) = common::fresh_bus("seat-open");
    packed(&bus, true, 1023).await;
    let carol = Actor::new("carol", 5);
    carol.enroll(&bus).await;
    let err = carol
        .op(&bus, "packed", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "room_full");
    survives_two_restarts(&bus).await;
}

/// A token redeemed by an invitee takes the invitation's place (the total does
/// not change) and is admitted; a stranger's redeem of the same token is
/// refused. Both replay, twice over.
#[tokio::test]
async fn test_a_redeem_at_the_total_is_net_of_the_invitation_and_replays() {
    let (_d, bus) = common::fresh_bus("seat-redeem");
    let (alice, dave) = packed(&bus, false, 1023).await;
    let token = Invite {
        room: "packed".into(),
        issuer: "alice".into(),
        issuer_key: alice.keys.public(),
        id: random_id().unwrap(),
        audience: None,
        expires_ms: None,
    }
    .sign(&alice.keys);
    let erin = Actor::new("erin", 6);
    erin.enroll(&bus).await;
    let redeem = |t: &mentischat::invite::SignedInvite| SignedOp::Redeem {
        token: Box::new(t.clone()),
    };
    let err = erin
        .op(&bus, "packed", 1, redeem(&token))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "room_full");
    dave.op(&bus, "packed", 1, redeem(&token)).await.unwrap();
    survives_two_restarts(&bus).await;
}
