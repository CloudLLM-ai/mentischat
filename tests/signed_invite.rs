//! Invite tokens end to end through the bus: who gets in, who is refused and
//! how, that a token works once, and that all of it survives a restart.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedOutcome, SignedRequest};
use mentischat::errors::MailboxError;
use mentischat::invite::{random_id, Invite, SignedInvite};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};

struct Actor {
    name: &'static str,
    keys: Keypair,
    counter: std::cell::Cell<u64>,
}

impl Actor {
    fn new(name: &'static str, seed: u8) -> Self {
        Self {
            name,
            keys: Keypair::from_seed([seed; 32]),
            counter: std::cell::Cell::new(0),
        }
    }

    async fn enroll(&self, bus: &Bus) {
        register(bus, &[self.name]).await;
        let key = self.keys.public();
        let sig = self.keys.sign(&register_key_payload(self.name, &key));
        bus.register_key(&name(self.name), key, &sig).await.unwrap();
    }

    async fn op(&self, bus: &Bus, r: &str, op: SignedOp) -> Result<SignedOutcome, MailboxError> {
        let counter = self.counter.get() + 1;
        self.counter.set(counter);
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

    /// An invite to `r` this actor signs.
    fn issue(&self, r: &str, audience: Option<&Actor>, expires_ms: Option<u64>) -> SignedInvite {
        Invite {
            room: r.into(),
            issuer: self.name.into(),
            issuer_key: self.keys.public(),
            id: random_id().unwrap(),
            audience: audience.map(|a| a.keys.public()),
            expires_ms,
            home: None,
        }
        .sign(&self.keys)
    }

    async fn redeem(&self, bus: &Bus, r: &str, token: &SignedInvite) -> Result<(), MailboxError> {
        self.op(
            bus,
            r,
            SignedOp::Redeem {
                token: Box::new(token.clone()),
            },
        )
        .await
        .map(drop)
    }

    async fn say(&self, bus: &Bus, r: &str, body: &str) -> Result<(), MailboxError> {
        self.op(bus, r, SignedOp::Send { body: body.into() })
            .await
            .map(drop)
    }
}

fn code(e: MailboxError) -> (&'static str, Option<String>) {
    (e.code(), e.to_json()["reason"].as_str().map(str::to_string))
}

/// A private room `den` founded by alice, with outsiders bob and carol.
async fn den(bus: &Bus) -> (Actor, Actor, Actor) {
    let (alice, bob, carol) = (
        Actor::new("alice", 1),
        Actor::new("bob", 2),
        Actor::new("carol", 3),
    );
    for a in [&alice, &bob, &carol] {
        a.enroll(bus).await;
    }
    alice
        .op(
            bus,
            "den",
            SignedOp::Create {
                description: String::new(),
                public: false,
            },
        )
        .await
        .unwrap();
    (alice, bob, carol)
}

#[tokio::test]
async fn a_bearer_invite_admits_whoever_presents_it_first_and_only_once() {
    let (_d, bus) = common::fresh_bus("bearer");
    let (alice, bob, carol) = den(&bus).await;
    let token = alice.issue("den", None, None);

    // Without it a private room does not exist.
    let err = bob.op(&bus, "den", SignedOp::Join).await.unwrap_err();
    assert_eq!(code(err).0, "room_not_found");

    bob.redeem(&bus, "den", &token).await.unwrap();
    bob.say(&bus, "den", "hello").await.unwrap();

    let err = carol.redeem(&bus, "den", &token).await.unwrap_err();
    assert_eq!(code(err), ("invalid_invite", Some("used".into())));
    let err = bob
        .redeem(&bus, "den", &alice.issue("den", None, None))
        .await;
    assert_eq!(code(err.unwrap_err()).1.as_deref(), Some("already_member"));
}

#[tokio::test]
async fn a_key_bound_invite_admits_only_that_key() {
    let (_d, bus) = common::fresh_bus("bound");
    let (alice, bob, carol) = den(&bus).await;
    let token = alice.issue("den", Some(&bob), None);

    let err = carol.redeem(&bus, "den", &token).await.unwrap_err();
    assert_eq!(code(err), ("invalid_invite", Some("not_for_you".into())));
    // A refusal spends nothing.
    bob.redeem(&bus, "den", &token).await.unwrap();
}

#[tokio::test]
async fn an_expired_invite_is_refused_and_an_unexpired_one_works() {
    let (_d, bus) = common::fresh_bus("expiry");
    let (alice, bob, carol) = den(&bus).await;
    let old = alice.issue("den", None, Some(1));
    let err = bob.redeem(&bus, "den", &old).await.unwrap_err();
    assert_eq!(code(err), ("invalid_invite", Some("expired".into())));

    let future = alice.issue("den", None, Some(u64::MAX / 2));
    carol.redeem(&bus, "den", &future).await.unwrap();
}

#[tokio::test]
async fn forged_foreign_and_stale_tokens_look_like_a_room_that_is_not_there() {
    let (_d, bus) = common::fresh_bus("forged");
    let (alice, bob, carol) = den(&bus).await;
    // Signed by someone who is not in the room.
    let outsider = carol.issue("den", None, None);
    let err = bob.redeem(&bus, "den", &outsider).await.unwrap_err();
    assert_eq!(code(err).0, "room_not_found");

    // A genuine token for another room.
    alice
        .op(
            &bus,
            "other",
            SignedOp::Create {
                description: String::new(),
                public: false,
            },
        )
        .await
        .unwrap();
    let elsewhere = alice.issue("other", None, None);
    let err = bob.redeem(&bus, "den", &elsewhere).await.unwrap_err();
    assert_eq!(code(err).0, "room_not_found");

    // Tampered after signing.
    let mut forged = alice.issue("den", Some(&carol), None);
    forged.invite.audience = None;
    let err = bob.redeem(&bus, "den", &forged).await.unwrap_err();
    assert_eq!(code(err).0, "room_not_found");
}

#[tokio::test]
async fn revoking_and_losing_admin_both_kill_outstanding_invites() {
    let (_d, bus) = common::fresh_bus("revoke");
    let (alice, bob, carol) = den(&bus).await;

    let revoked = alice.issue("den", None, None);
    alice
        .op(
            &bus,
            "den",
            SignedOp::RevokeInvite {
                id: revoked.invite.id,
            },
        )
        .await
        .unwrap();
    let err = bob.redeem(&bus, "den", &revoked).await.unwrap_err();
    assert_eq!(code(err), ("invalid_invite", Some("used".into())));

    // A participant cannot revoke.
    let live = alice.issue("den", None, None);
    bob.redeem(&bus, "den", &alice.issue("den", None, None))
        .await
        .unwrap();
    let err = bob
        .op(&bus, "den", SignedOp::RevokeInvite { id: live.invite.id })
        .await
        .unwrap_err();
    assert_eq!(code(err).0, "not_an_admin");

    // An invite from an admin who is demoted later no longer opens the room.
    alice
        .op(
            &bus,
            "den",
            SignedOp::Promote {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();
    let from_bob = bob.issue("den", None, None);
    alice
        .op(
            &bus,
            "den",
            SignedOp::Demote {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();
    let err = carol.redeem(&bus, "den", &from_bob).await.unwrap_err();
    assert_eq!(code(err).0, "room_not_found");
}

#[tokio::test]
async fn a_banned_agent_cannot_redeem() {
    let (_d, bus) = common::fresh_bus("banned");
    let (alice, bob, _carol) = den(&bus).await;
    alice
        .op(
            &bus,
            "den",
            SignedOp::Ban {
                target: "bob".into(),
                target_key: Some(bob.keys.public()),
            },
        )
        .await
        .unwrap();
    let err = bob
        .redeem(&bus, "den", &alice.issue("den", None, None))
        .await
        .unwrap_err();
    assert_eq!(code(err).0, "banned");
}

#[tokio::test]
async fn membership_and_spent_invites_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let bus = Bus::new(&data).unwrap();
    let (alice, bob, carol) = den(&bus).await;
    let used = alice.issue("den", None, None);
    bob.redeem(&bus, "den", &used).await.unwrap();
    let revoked = alice.issue("den", None, None);
    alice
        .op(
            &bus,
            "den",
            SignedOp::RevokeInvite {
                id: revoked.invite.id,
            },
        )
        .await
        .unwrap();
    bus.close().await;

    let bus = Bus::new(&data).unwrap();
    bob.say(&bus, "den", "still here").await.unwrap();
    for token in [&used, &revoked] {
        let err = carol.redeem(&bus, "den", token).await.unwrap_err();
        assert_eq!(code(err), ("invalid_invite", Some("used".into())));
    }
    carol
        .redeem(&bus, "den", &alice.issue("den", None, None))
        .await
        .unwrap();
}
