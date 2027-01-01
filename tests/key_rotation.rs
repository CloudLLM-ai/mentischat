//! Key rotation and identity checks: an agent replaces its key with one signed
//! by the old key; the key registry, every signed room that holds the old key
//! (as a pin, an invitation or a ban) and a restart all follow; fingerprints and
//! `whois` let people compare keys out of band.

mod common;

use common::{fresh_bus, name, register, room};
use mentischat::bus::{
    Bus, KeyProof, Registration, SignedOutcome, SignedRequest, KEY_REGISTRY_FILE,
};
use mentischat::errors::MailboxError;
use mentischat::signed::{
    reclaim_payload, register_key_payload, rotate_key_payload, Keypair, SignedOp,
};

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

    async fn say(&self, bus: &Bus, r: &str, counter: u64, body: &str) -> Result<(), MailboxError> {
        self.op(bus, r, counter, SignedOp::Send { body: body.into() })
            .await
            .map(drop)
    }

    fn invite(&self, who: &Actor) -> SignedOp {
        SignedOp::Invite {
            invitee: who.name.into(),
            invitee_key: who.keys.public(),
        }
    }

    /// Rotate to `next` at `counter`; on success this actor signs with `next`.
    async fn rotate(&mut self, bus: &Bus, next: Keypair, counter: u64) -> Result<(), MailboxError> {
        let new = next.public();
        let signature = self
            .keys
            .sign(&rotate_key_payload(self.name, counter, &new));
        let proof = next.sign(&register_key_payload(self.name, &new));
        bus.rotate_key(&name(self.name), new, counter, &signature, &proof)
            .await?;
        self.keys = next;
        Ok(())
    }
}

fn create() -> SignedOp {
    SignedOp::Create {
        description: String::new(),
        public: false,
    }
}

fn code(e: MailboxError) -> &'static str {
    e.code()
}

/// Alice's private room `den` with bob in it.
async fn den(bus: &Bus) -> (Actor, Actor) {
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(bus).await;
    bob.enroll(bus).await;
    alice.op(bus, "den", 1, create()).await.unwrap();
    alice.op(bus, "den", 2, alice.invite(&bob)).await.unwrap();
    bob.op(bus, "den", 1, SignedOp::Join).await.unwrap();
    (alice, bob)
}

/// After a rotation the room pins the new key: the new key signs, the old one
/// no longer does, and the room, the key route and `whois` all show it.
#[tokio::test]
async fn a_rotated_key_takes_over_in_every_room() {
    let (_d, bus) = fresh_bus("rotate");
    let (alice, mut bob) = den(&bus).await;
    let old = Actor::new("bob", 2);
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();

    bob.say(&bus, "den", 2, "new key").await.unwrap();
    assert_eq!(
        code(old.say(&bus, "den", 3, "old key").await.unwrap_err()),
        "invalid_signature"
    );
    let info = bus
        .signed_room_info(&name("alice"), &room("den"))
        .await
        .unwrap();
    let entry = info.members.iter().find(|m| m.agent == "Bob").unwrap();
    assert_eq!(entry.public_key, bob.keys.public().to_hex());
    assert_eq!(entry.fingerprint, bob.keys.public().fingerprint());

    let bound = bus.agent_key(&name("bob")).await.unwrap().unwrap();
    assert_eq!(bound.public_key, bob.keys.public().to_hex());
    let who = bus.whois(&name("bob")).await.unwrap();
    assert_eq!(who.fingerprint, Some(bob.keys.public().fingerprint()));
    assert_ne!(who.fingerprint, Some(old.keys.public().fingerprint()));
    let _ = alice;
}

/// Each way a rotation can be wrong is refused, and nothing changes.
#[tokio::test]
async fn bad_rotations_are_refused() {
    let (_d, bus) = fresh_bus("rotate-bad");
    let (_alice, bob) = den(&bus).await;
    let next = Keypair::from_seed([22; 32]);
    let new = next.public();
    let good_proof = next.sign(&register_key_payload("bob", &new));
    let good_sig = bob.keys.sign(&rotate_key_payload("bob", 5, &new));
    let rotate = |signature, proof, counter, key| {
        let bus = bus.clone();
        async move {
            bus.rotate_key(&name("bob"), key, counter, &signature, &proof)
                .await
                .unwrap_err()
        }
    };
    // Signed by the new key instead of the old.
    let forged = next.sign(&rotate_key_payload("bob", 5, &new));
    assert_eq!(
        code(rotate(forged, good_proof, 5, new).await),
        "invalid_signature"
    );
    // A proof of possession made by another key.
    let other = Keypair::from_seed([33; 32]);
    let bad_proof = other.sign(&register_key_payload("bob", &new));
    assert_eq!(
        code(rotate(good_sig, bad_proof, 5, new).await),
        "invalid_signature"
    );
    // The signature covers the counter.
    assert_eq!(
        code(rotate(good_sig, good_proof, 6, new).await),
        "invalid_signature"
    );
    // Rotating to the key already bound.
    let same = bob
        .keys
        .sign(&rotate_key_payload("bob", 5, &bob.keys.public()));
    let same_proof = bob
        .keys
        .sign(&register_key_payload("bob", &bob.keys.public()));
    assert_eq!(
        code(rotate(same, same_proof, 5, bob.keys.public()).await),
        "invalid_key"
    );
    // A keyless name has nothing to rotate.
    register(&bus, &["keyless"]).await;
    let err = bus
        .rotate_key(&name("keyless"), new, 5, &good_sig, &good_proof)
        .await
        .unwrap_err();
    assert_eq!(code(err), "key_required");

    // A used counter cannot be used again.
    let mut bob = bob;
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
    let again = Keypair::from_seed([44; 32]);
    let err = bob.rotate(&bus, again, 5).await.unwrap_err();
    assert_eq!(code(err), "stale_counter");
}

/// An invitation and a ban someone else placed under the old key stay as they
/// are when the key rotates (only seats move, so a third party's hold cannot
/// veto or spend the owner's rotation): the ban still binds the name, and the
/// invitee is invited again under the new key.
#[tokio::test]
async fn holds_placed_by_others_stay_under_the_old_key() {
    let (_d, bus) = fresh_bus("rotate-invite");
    let alice = Actor::new("alice", 1);
    let mut carol = Actor::new("carol", 3);
    let mut dave = Actor::new("dave", 4);
    for a in [&alice, &carol, &dave] {
        a.enroll(&bus).await;
    }
    alice.op(&bus, "den", 1, create()).await.unwrap();
    alice
        .op(&bus, "den", 2, alice.invite(&carol))
        .await
        .unwrap();
    let ban = SignedOp::Ban {
        target: "dave".into(),
        target_key: Some(dave.keys.public()),
    };
    alice.op(&bus, "den", 3, ban).await.unwrap();

    carol
        .rotate(&bus, Keypair::from_seed([33; 32]), 9)
        .await
        .unwrap();
    alice
        .op(&bus, "den", 4, alice.invite(&carol))
        .await
        .unwrap();
    carol.op(&bus, "den", 1, SignedOp::Join).await.unwrap();

    dave.rotate(&bus, Keypair::from_seed([44; 32]), 9)
        .await
        .unwrap();
    let info = bus
        .signed_room_info(&name("alice"), &room("den"))
        .await
        .unwrap();
    assert_eq!(info.banned.len(), 1);
    assert_eq!(info.banned[0].agent.to_lowercase(), "dave");
    let again = dave.op(&bus, "den", 1, SignedOp::Join).await.unwrap_err();
    assert!(
        ["banned", "room_not_found"].contains(&code(again)),
        "the ban still binds the name"
    );
}

/// The key of a member of a room its founder declared end-to-end encrypted is
/// in the MLS group, so it cannot be swapped under the group: leave first. The
/// declaration (the signed `create`), not a Commit-shaped message, decides.
#[tokio::test]
async fn a_key_in_a_secure_room_cannot_rotate() {
    let (_d, bus) = fresh_bus("rotate-secure");
    let (alice, mut bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(&bus).await;
    bob.enroll(&bus).await;
    alice
        .op(
            &bus,
            "den",
            1,
            SignedOp::CreateSecure {
                description: String::new(),
            },
        )
        .await
        .unwrap();
    alice.op(&bus, "den", 2, alice.invite(&bob)).await.unwrap();
    bob.op(&bus, "den", 1, SignedOp::Join).await.unwrap();
    let err = bob
        .rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap_err();
    assert!(matches!(err, MailboxError::KeyInUse { ref room, .. } if room == "den"));
    bob.op(&bus, "den", 2, SignedOp::Leave).await.unwrap();
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
}

/// A Commit-shaped message in a plaintext room does not pin anyone's key.
#[tokio::test]
async fn a_fake_commit_in_a_plain_room_does_not_block_rotation() {
    let (_d, bus) = fresh_bus("rotate-fake-commit");
    let (alice, mut bob) = den(&bus).await;
    alice
        .say(&bus, "den", 3, "mls/1 commit 0 abcd")
        .await
        .unwrap();
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
}

/// A restart replays the rotation from the room's journal: the new key still
/// signs and messages it signed before the restart still verify.
#[tokio::test]
async fn a_rotation_survives_a_restart() {
    let (_d, bus) = fresh_bus("rotate-restart");
    let (_alice, mut bob) = den(&bus).await;
    bob.say(&bus, "den", 2, "before").await.unwrap();
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
    bob.say(&bus, "den", 3, "after").await.unwrap();

    let back = Bus::from_snapshot_bytes(&bus.snapshot_bytes()).expect("restores");
    let info = back
        .signed_room_info(&name("alice"), &room("den"))
        .await
        .expect("the room replays");
    let entry = info.members.iter().find(|m| m.agent == "Bob").unwrap();
    assert_eq!(entry.public_key, bob.keys.public().to_hex());
    bob.say(&back, "den", 4, "after the restart").await.unwrap();
}

/// The key registry records the rotation: after a restart over the same
/// directory only the new key reclaims the name.
#[tokio::test]
async fn the_key_registry_keeps_the_new_key() {
    let dir = tempfile::tempdir().unwrap();
    let registry = |dir: &std::path::Path| {
        Bus::new(dir)
            .unwrap()
            .with_key_registry(&dir.join(KEY_REGISTRY_FILE))
            .unwrap()
            .0
    };
    let mut vega = Actor::new("vega", 7);
    {
        let bus = registry(dir.path());
        vega.enroll(&bus).await;
        bus.operator_set_role(&name("vega"), mentischat::bus::AgentRole::Lead)
            .await
            .unwrap();
        vega.rotate(&bus, Keypair::from_seed([77; 32]), 3)
            .await
            .unwrap();
    }
    let bus = registry(dir.path());
    let reclaim = |k: &Keypair, counter| Registration {
        reclaim: true,
        proof: Some(KeyProof {
            counter,
            signature: k.sign(&reclaim_payload("vega", counter)),
        }),
        ..Registration::default()
    };
    let old = Keypair::from_seed([7; 32]);
    assert!(bus
        .register_with(&name("vega"), reclaim(&old, 10))
        .await
        .is_err());
    // The rotation's counter is spent too.
    assert_eq!(
        code(
            bus.register_with(&name("vega"), reclaim(&vega.keys, 3))
                .await
                .unwrap_err()
        ),
        "stale_counter"
    );
    bus.register_with(&name("vega"), reclaim(&vega.keys, 10))
        .await
        .unwrap();
    assert_eq!(
        bus.whois(&name("vega")).await.unwrap().role,
        Some(mentischat::bus::AgentRole::Lead)
    );
    let bound = bus.agent_key(&name("vega")).await.unwrap().unwrap();
    assert_eq!(bound.public_key, vega.keys.public().to_hex());
}

/// A forged or out-of-order `rotate` line in the key registry is dropped on
/// load, and the binding stays with the key it had.
#[tokio::test]
async fn a_forged_rotation_in_the_registry_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let open = |dir: &std::path::Path| {
        Bus::new(dir)
            .unwrap()
            .with_key_registry(&dir.join(KEY_REGISTRY_FILE))
            .unwrap()
    };
    let vega = Actor::new("vega", 7);
    {
        let (bus, _) = open(dir.path());
        vega.enroll(&bus).await;
    }
    let mallory = Keypair::from_seed([66; 32]);
    let new = mallory.public();
    let line = |signer: &Keypair, old: &Keypair, counter: u64| {
        serde_json::json!({ "rotate": {
            "agent": "vega",
            "old_key": old.public().to_hex(),
            "new_key": new.to_hex(),
            "counter": counter,
            "signature": signer.sign(&rotate_key_payload("vega", counter, &new)).to_hex(),
            "proof": mallory.sign(&register_key_payload("vega", &new)).to_hex(),
        }})
        .to_string()
    };
    let mut text = std::fs::read_to_string(&file).unwrap();
    // Signed by the wrong key; then naming an old key that is not bound;
    // then garbage.
    text.push_str(&format!("{}\n", line(&mallory, &vega.keys, 5)));
    text.push_str(&format!("{}\n", line(&mallory, &mallory, 5)));
    text.push_str("{\"rotate\":{\"agent\":\"vega\"}}\n");
    std::fs::write(&file, text).unwrap();

    let (bus, load) = open(dir.path());
    assert_eq!(load.dropped, 3);
    assert_eq!(load.bound, 1);
    let reclaim = Registration {
        reclaim: true,
        proof: Some(KeyProof {
            counter: 9,
            signature: vega.keys.sign(&reclaim_payload("vega", 9)),
        }),
        ..Registration::default()
    };
    bus.register_with(&name("vega"), reclaim).await.unwrap();
    let bound = bus.agent_key(&name("vega")).await.unwrap().unwrap();
    assert_eq!(bound.public_key, vega.keys.public().to_hex());
}

/// A genuine rotation line replays on load and compacts to a binding of the
/// new key.
#[tokio::test]
async fn a_rotation_line_replays_and_compacts() {
    let dir = tempfile::tempdir().unwrap();
    let open = |dir: &std::path::Path| {
        Bus::new(dir)
            .unwrap()
            .with_key_registry(&dir.join(KEY_REGISTRY_FILE))
            .unwrap()
    };
    let mut vega = Actor::new("vega", 7);
    {
        let (bus, _) = open(dir.path());
        vega.enroll(&bus).await;
        vega.rotate(&bus, Keypair::from_seed([77; 32]), 3)
            .await
            .unwrap();
    }
    let raw = std::fs::read_to_string(dir.path().join(KEY_REGISTRY_FILE)).unwrap();
    assert!(raw.contains("\"rotate\""), "{raw}");
    {
        let (_bus, load) = open(dir.path());
        assert_eq!((load.bound, load.dropped), (1, 0));
    }
    let raw = std::fs::read_to_string(dir.path().join(KEY_REGISTRY_FILE)).unwrap();
    // Compaction keeps the lineage (the first key's bind, then the verified
    // rotation), which is what carries a ban to the successor key; it replays
    // clean a second time.
    assert!(raw.contains("\"rotate\""), "lineage kept: {raw}");
    assert!(raw.contains(&vega.keys.public().to_hex()));
    let (_bus, load) = open(dir.path());
    assert_eq!((load.bound, load.dropped), (1, 0));
}

/// A stream opened under the old key does not outlive a rotation: it is
/// taken over, so whoever held the old key stops receiving mail.
#[tokio::test]
async fn a_rotation_ends_the_agents_open_streams() {
    let (_d, bus) = fresh_bus("rotate-streams");
    let (_alice, mut bob) = den(&bus).await;
    let stream = bus.open_stream(&name("bob")).unwrap();
    assert!(!stream.taken_over());
    bob.rotate(&bus, Keypair::from_seed([23; 32]), 5)
        .await
        .unwrap();
    assert!(stream.taken_over(), "the old key's stream is ended");
}

/// A crash between a rotation's registry write and the room's save leaves a
/// seat under the old key while the agent is bound to the new one. The restore
/// drops that seat (a journaled departure) instead of keeping a member that
/// can never sign, and the member is invited again under the key it has: no
/// split keys, no quarantine, and the same after another restart.
#[tokio::test]
async fn a_crash_between_the_registry_and_the_room_drops_the_split_seat() {
    let (_d, bus) = fresh_bus("rotate-crash");
    let (alice, mut bob) = den(&bus).await;
    let before: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
    // The crash: the agent rows hold the new key, the room is the old save.
    let mut after: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    after["rooms"] = before["rooms"].clone();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("snapshot.json"),
        serde_json::to_vec(&after).unwrap(),
    )
    .unwrap();
    let mut restored = Bus::new(dir.path()).unwrap();
    for round in 0..2 {
        assert_eq!(restored.quarantined_rooms(), 0, "round {round}");
        let info = restored
            .signed_room_info(&name("alice"), &room("den"))
            .await
            .expect("the room replays");
        assert!(
            info.members
                .iter()
                .all(|m| !m.agent.eq_ignore_ascii_case("bob")),
            "the split seat was dropped, round {round}"
        );
        if round == 0 {
            let bytes = restored.snapshot_bytes();
            let again = tempfile::tempdir().unwrap();
            std::fs::write(again.path().join("snapshot.json"), bytes).unwrap();
            restored = Bus::new(again.path()).unwrap();
        }
    }
    let counter = 3;
    alice
        .op(&restored, "den", counter, alice.invite(&bob))
        .await
        .unwrap();
    bob.op(&restored, "den", 1, SignedOp::Join).await.unwrap();
}

fn public_den() -> SignedOp {
    SignedOp::Create {
        description: String::new(),
        public: true,
    }
}

/// Alice's public room `den` bans Bob under his key and, under another target,
/// that same key; Bob then rotates to a new key. Returns the actors: alice,
/// the rotated bob, and `mallory`, an alias bound to Bob's successor key.
async fn banned_bob_rotates(bus: &Bus) -> (Actor, Actor, Actor) {
    let (alice, mut bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.enroll(bus).await;
    bob.enroll(bus).await;
    alice.op(bus, "den", 1, public_den()).await.unwrap();
    let ban = SignedOp::Ban {
        target: "bob".into(),
        target_key: Some(bob.keys.public()),
    };
    alice.op(bus, "den", 2, ban).await.unwrap();
    bob.rotate(bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
    // The alias: a different name bound to the key Bob rotated to.
    let mallory = Actor {
        name: "mallory",
        keys: Keypair::from_seed([22; 32]),
    };
    mallory.enroll(bus).await;
    (alice, bob, mallory)
}

/// The refusal a banned agent sees in a public room.
fn is_ban_refusal(e: MailboxError) -> bool {
    e.code() == "banned"
}

fn token_for(alice: &Actor) -> SignedOp {
    use mentischat::invite::{random_id, Invite};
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
    SignedOp::Redeem {
        token: Box::new(token),
    }
}

/// A ban placed under Bob's old key still stops his successor key under
/// another name: by public join and by token redemption, for the aliases bound
/// to either key, and the original name in any case. No registry.
#[tokio::test]
async fn a_ban_follows_the_successor_key_to_an_alias_without_a_registry() {
    let (_d, bus) = fresh_bus("ban-alias");
    let (alice, bob, mallory) = banned_bob_rotates(&bus).await;
    let err = mallory
        .op(&bus, "den", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert!(
        is_ban_refusal(err),
        "public join by the successor-key alias"
    );
    let err = mallory
        .op(&bus, "den", 2, token_for(&alice))
        .await
        .unwrap_err();
    assert!(is_ban_refusal(err), "token by the successor-key alias");
    let err = bob.op(&bus, "den", 1, SignedOp::Join).await.unwrap_err();
    assert!(is_ban_refusal(err), "the original name");
    // Lifting the ban of the original key lifts the successor's.
    let unban = SignedOp::Unban {
        target: "bob".into(),
    };
    alice.op(&bus, "den", 3, unban).await.unwrap();
    mallory.op(&bus, "den", 3, SignedOp::Join).await.unwrap();
}

/// The same with the registry, and across a restart: the lineage is durable
/// (a verified `rotate` chain in the registry file, kept through compaction),
/// so the alias is still refused after the daemon comes back.
#[tokio::test]
async fn a_ban_follows_the_successor_key_to_an_alias_through_the_registry_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let open = || {
        Bus::new(dir.path())
            .unwrap()
            .with_key_registry(&file)
            .unwrap()
            .0
    };
    let bus = open();
    let (alice, _bob, mallory) = banned_bob_rotates(&bus).await;
    let err = mallory
        .op(&bus, "den", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert!(is_ban_refusal(err));
    std::fs::write(dir.path().join("snapshot.json"), bus.snapshot_bytes()).unwrap();
    drop(bus);
    // Two restarts: the second reads the compacted registry.
    for round in 0..2 {
        let back = open();
        back.register(&name("mallory")).await.ok();
        let err = mallory
            .op(&back, "den", 10 + round, SignedOp::Join)
            .await
            .unwrap_err();
        assert!(is_ban_refusal(err), "round {round}");
        let err = mallory
            .op(&back, "den", 20 + round, token_for(&alice))
            .await
            .unwrap_err();
        assert!(is_ban_refusal(err), "token, round {round}");
        drop(back);
    }
}

/// A crash can stop a rotation after the registry append and before the
/// agent's and the rooms' saves. Alice's private rooms `den` and `lab` each seat
/// Bob (an admin there), and the registry file is the one written after Bob
/// rotated from key one to key two, while the saved roster and rooms are
/// whatever the crash left. Returns the post-rotation registry file's bytes,
/// the snapshots taken before and after the rotation, and Bob under each key.
async fn rotation_cut_short() -> (Vec<u8>, serde_json::Value, serde_json::Value, Actor, Actor) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap()
        .0;
    let (alice, mut bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    let old_bob = Actor::new("bob", 2);
    alice.enroll(&bus).await;
    bob.enroll(&bus).await;
    let mut counter = 1;
    for room in ["den", "lab"] {
        alice.op(&bus, room, counter, create()).await.unwrap();
        counter += 1;
        alice
            .op(&bus, room, counter, alice.invite(&bob))
            .await
            .unwrap();
        counter += 1;
        bob.op(&bus, room, 1, SignedOp::Join).await.unwrap();
        let promote = SignedOp::Promote {
            target: "bob".into(),
        };
        alice.op(&bus, room, counter, promote).await.unwrap();
        counter += 1;
    }
    let before: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    bob.rotate(&bus, Keypair::from_seed([22; 32]), 5)
        .await
        .unwrap();
    let after: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    let registry = std::fs::read(&file).unwrap();
    (registry, before, after, old_bob, bob)
}

/// Restore `snapshot` with a copy of `registry`, as a daemon start would.
fn restore_with(registry: &[u8], snapshot: &serde_json::Value) -> (tempfile::TempDir, Bus) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    std::fs::write(&file, registry).unwrap();
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let bus = Bus::from_snapshot_bytes(&serde_json::to_vec(snapshot).unwrap())
        .unwrap()
        .with_key_registry(&file)
        .unwrap()
        .0;
    (dir, bus)
}

/// After the reconciliation Bob's old key has no authority anywhere (it cannot
/// administer or take its name back) and his new key keeps its seat and role,
/// in both rooms, and a second restore replays the journal it left.
async fn assert_old_key_is_dead(bus: &Bus, old: &Actor, new: &Actor, registry: &[u8]) {
    assert_eq!(bus.quarantined_rooms(), 0);
    for (n, room_name) in ["den", "lab"].into_iter().enumerate() {
        let err = old
            .op(bus, room_name, 50, SignedOp::Pause)
            .await
            .unwrap_err();
        assert!(
            ["invalid_signature", "not_a_member", "room_not_found"].contains(&err.code()),
            "the old key administers {room_name}: {}",
            err.code()
        );
        let _ = n;
    }
    let reclaimed = reclaim_as(bus, old, 7_000).await;
    assert!(reclaimed.is_err(), "the old key reclaims the name");
    for room_name in ["den", "lab"] {
        new.op(bus, room_name, 60, SignedOp::Pause)
            .await
            .unwrap_or_else(|e| panic!("the new key is not an admin of {room_name}: {e:?}"));
    }
    let again = restore_with(
        registry,
        &serde_json::from_slice(&bus.snapshot_bytes()).unwrap(),
    );
    assert_eq!(again.1.quarantined_rooms(), 0, "the journal replays");
}

async fn reclaim_as(bus: &Bus, who: &Actor, counter: u64) -> Result<(), MailboxError> {
    let opts = Registration {
        reclaim: true,
        proof: Some(KeyProof {
            counter,
            signature: who.keys.sign(&reclaim_payload(who.name, counter)),
        }),
        ..Registration::default()
    };
    bus.register_with(&name(who.name), opts).await.map(drop)
}

/// Kill point one: after the registry append, before the agent's save. The
/// roster and both rooms still say key one; the registry says key two.
#[tokio::test]
async fn a_crash_after_the_registry_append_leaves_the_old_key_no_authority() {
    let (registry, before, _after, old, new) = rotation_cut_short().await;
    let (_dir, bus) = restore_with(&registry, &before);
    assert_old_key_is_dead(&bus, &old, &new, &registry).await;
}

/// Kill point two: after the agent's save, before the rooms'. The roster says
/// key two, the rooms key one: the seats move forward through the verified
/// rotation instead of being lost.
#[tokio::test]
async fn a_crash_after_the_agent_write_moves_the_seats_forward() {
    let (registry, before, after, old, new) = rotation_cut_short().await;
    let mut cut = after.clone();
    cut["rooms"] = before["rooms"].clone();
    let (_dir, bus) = restore_with(&registry, &cut);
    assert_old_key_is_dead(&bus, &old, &new, &registry).await;
}

/// Kill point three: between the rooms' saves: `den` is saved under key two,
/// `lab` still under key one.
#[tokio::test]
async fn a_crash_between_room_writes_settles_every_room() {
    let (registry, before, after, old, new) = rotation_cut_short().await;
    let mut cut = after.clone();
    let mixed: Vec<serde_json::Value> = before["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .zip(after["rooms"].as_array().unwrap())
        .map(|(b, a)| {
            if a["name"] == "den" {
                a.clone()
            } else {
                b.clone()
            }
        })
        .collect();
    cut["rooms"] = serde_json::Value::Array(mixed);
    let (_dir, bus) = restore_with(&registry, &cut);
    assert_old_key_is_dead(&bus, &old, &new, &registry).await;
}

/// A sole seat under a key its member no longer has, and nothing in a registry
/// to prove the rotation, does not cost the room: the room and its messages
/// stay through a clean save and a restore, instead of being repaired away.
#[tokio::test]
async fn a_split_sole_seat_keeps_the_room_and_its_messages() {
    let (_d, bus) = fresh_bus("sole-seat");
    let (alice, solo) = (Actor::new("alice", 1), Actor::new("zed", 4));
    alice.enroll(&bus).await;
    solo.enroll(&bus).await;
    solo.op(&bus, "solo", 1, create()).await.unwrap();
    solo.say(&bus, "solo", 2, "kept").await.unwrap();
    let before: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    let mut zed = Actor::new("zed", 4);
    zed.rotate(&bus, Keypair::from_seed([44; 32]), 9)
        .await
        .unwrap();
    let mut cut: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    cut["rooms"] = before["rooms"].clone();
    let mut restored = Bus::from_snapshot_bytes(&serde_json::to_vec(&cut).unwrap()).unwrap();
    for round in 0..2 {
        assert_eq!(restored.quarantined_rooms(), 0, "round {round}");
        let info = restored
            .signed_room_info(&name("zed"), &room("solo"))
            .await
            .expect("the room survives");
        assert!(info
            .members
            .iter()
            .any(|m| m.agent.eq_ignore_ascii_case("zed")));
        let saved = restored.snapshot_bytes();
        assert!(
            String::from_utf8_lossy(&saved).contains("kept"),
            "its messages are kept, round {round}"
        );
        restored = Bus::from_snapshot_bytes(&saved).unwrap();
    }
}
