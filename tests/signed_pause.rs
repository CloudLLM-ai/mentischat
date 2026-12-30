//! Pausing and deleting rooms: who may, what a pause stops, that any admin
//! can lift it, and that both survive a restart.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedOutcome, SignedRequest};
use mentischat::errors::MailboxError;
use mentischat::invite::{random_id, Invite};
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

    async fn say(&self, bus: &Bus, r: &str, body: &str) -> Result<(), MailboxError> {
        self.op(bus, r, SignedOp::Send { body: body.into() })
            .await
            .map(drop)
    }

    async fn run(&self, bus: &Bus, r: &str, op: SignedOp) -> Result<(), MailboxError> {
        self.op(bus, r, op).await.map(drop)
    }
}

fn code(e: MailboxError) -> &'static str {
    e.code()
}

/// A public room `den` founded by alice, with bob a member and carol, dave
/// outside; bob is promoted when `two_admins`.
async fn den(bus: &Bus, two_admins: bool) -> [Actor; 4] {
    let actors = [
        Actor::new("alice", 1),
        Actor::new("bob", 2),
        Actor::new("carol", 3),
        Actor::new("dave", 4),
    ];
    for a in &actors {
        a.enroll(bus).await;
    }
    let [alice, bob, ..] = &actors;
    alice
        .run(
            bus,
            "den",
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        )
        .await
        .unwrap();
    bob.run(bus, "den", SignedOp::Join).await.unwrap();
    if two_admins {
        alice
            .run(
                bus,
                "den",
                SignedOp::Promote {
                    target: "bob".into(),
                },
            )
            .await
            .unwrap();
    }
    actors
}

#[tokio::test]
async fn a_paused_room_stops_participants_and_joins_until_any_admin_resumes_it() {
    let (_d, bus) = common::fresh_bus("pause");
    let [alice, bob, carol, dave] = den(&bus, false).await;
    // A second admin, to lift the pause the first one set.
    alice
        .run(
            &bus,
            "den",
            SignedOp::Promote {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();
    bob.say(&bus, "den", "before").await.unwrap();

    alice.run(&bus, "den", SignedOp::Pause).await.unwrap();
    let info = bus
        .signed_room_info(&name("alice"), &room("den"))
        .await
        .unwrap();
    assert!(info.paused);

    // A participant cannot speak; an admin can (to say why).
    let carol_in = carol.run(&bus, "den", SignedOp::Join).await;
    assert_eq!(code(carol_in.unwrap_err()), "room_paused");
    alice
        .say(&bus, "den", "paused for the release")
        .await
        .unwrap();
    // Nobody can be invited or redeem while paused.
    let invitee = dave.keys.public();
    let invite = alice
        .run(
            &bus,
            "den",
            SignedOp::Invite {
                invitee: "dave".into(),
                invitee_key: invitee,
            },
        )
        .await;
    assert_eq!(code(invite.unwrap_err()), "room_paused");
    let token = Invite {
        room: "den".into(),
        issuer: "alice".into(),
        issuer_key: alice.keys.public(),
        id: random_id().unwrap(),
        audience: None,
        expires_ms: None,
        home: None,
    }
    .sign(&alice.keys);
    let redeem = dave
        .run(
            &bus,
            "den",
            SignedOp::Redeem {
                token: Box::new(token),
            },
        )
        .await;
    assert_eq!(code(redeem.unwrap_err()), "room_paused");

    // Demote bob so he is a participant to test the speaking ban, then
    // restore the admin who resumes.
    alice
        .run(
            &bus,
            "den",
            SignedOp::Demote {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();
    let silenced = bob.say(&bus, "den", "hello?").await;
    assert_eq!(code(silenced.unwrap_err()), "room_paused");
    let not_admin = bob.run(&bus, "den", SignedOp::Resume).await;
    assert_eq!(code(not_admin.unwrap_err()), "not_an_admin");
    alice
        .run(
            &bus,
            "den",
            SignedOp::Promote {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();

    // Another admin lifts it, and everything works again.
    bob.run(&bus, "den", SignedOp::Resume).await.unwrap();
    carol.run(&bus, "den", SignedOp::Join).await.unwrap();
    carol.say(&bus, "den", "back").await.unwrap();
}

#[tokio::test]
async fn only_admins_pause_or_delete_and_a_paused_room_can_be_left() {
    let (_d, bus) = common::fresh_bus("pause-admin");
    let [alice, bob, carol, _dave] = den(&bus, false).await;
    for op in [SignedOp::Pause, SignedOp::Resume, SignedOp::DeleteRoom] {
        let refused = bob.run(&bus, "den", op).await;
        assert_eq!(code(refused.unwrap_err()), "not_an_admin");
    }
    // A stranger learns nothing about a private room's state either way.
    let stranger = carol.run(&bus, "den", SignedOp::Pause).await;
    assert_eq!(code(stranger.unwrap_err()), "not_a_member");
    alice.run(&bus, "den", SignedOp::Pause).await.unwrap();
    bob.run(&bus, "den", SignedOp::Leave).await.unwrap();
}

#[tokio::test]
async fn a_pause_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let bus = Bus::new(&data).unwrap();
    let [alice, bob, ..] = den(&bus, false).await;
    alice.run(&bus, "den", SignedOp::Pause).await.unwrap();
    bus.close().await;

    let bus = Bus::new(&data).unwrap();
    let silenced = bob.say(&bus, "den", "still paused?").await;
    assert_eq!(code(silenced.unwrap_err()), "room_paused");
    alice.run(&bus, "den", SignedOp::Resume).await.unwrap();
    bus.close().await;

    let bus = Bus::new(&data).unwrap();
    bob.say(&bus, "den", "free again").await.unwrap();
}

#[tokio::test]
async fn deleting_a_room_removes_it_for_everyone_and_frees_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let bus = Bus::new(&data).unwrap();
    let [alice, bob, carol, _] = den(&bus, false).await;
    bob.say(&bus, "den", "hello").await.unwrap();

    let outcome = alice.op(&bus, "den", SignedOp::DeleteRoom).await.unwrap();
    assert!(matches!(outcome, SignedOutcome::Left(left) if left.deleted));
    let gone = bob.say(&bus, "den", "anyone?").await;
    assert_eq!(code(gone.unwrap_err()), "room_not_found");
    let again = carol.run(&bus, "den", SignedOp::Join).await;
    assert_eq!(code(again.unwrap_err()), "room_not_found");

    // The name is free: a new room of the same name starts empty.
    carol
        .run(
            &bus,
            "den",
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        )
        .await
        .unwrap();
    bus.close().await;

    // Restarted, the new room is there and the old one did not come back.
    let bus = Bus::new(&data).unwrap();
    assert!(bob.say(&bus, "den", "old member?").await.is_err());
    carol.say(&bus, "den", "new owner").await.unwrap();
}

#[tokio::test]
async fn chief_of_staff_has_no_room_admin_rights() {
    let (_d, bus) = common::fresh_bus("chief_room");
    let [_, bob, ..] = den(&bus, false).await;
    bus.operator_set_role(&name("bob"), mentischat::bus::AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    assert_eq!(
        bob.run(&bus, "den", SignedOp::Pause).await.map_err(code),
        Err("not_an_admin")
    );
}
