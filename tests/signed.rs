//! Signed rooms: key binding, pinned membership, replay protection, and the
//! signed REST routes. Crypto and envelope tests are pure; the rest drive a
//! real `Bus` with real Ed25519 signatures.

mod common;

use common::{
    bus_with, capture_logs, deregister_proof, fresh_bus, name, proven_reclaim, register, room,
    traffic_bus, traffic_lines,
};
use mentischat::bus::{
    Bus, JournalConfig, JournalSync, Retention, SignedOutcome, SignedRequest, StatsWindow,
    StoreFault, TrafficLog, MAX_BANS, MAX_KEY_PACKAGE_BYTES, MAX_ROOMS_PER_AGENT, MAX_ROOM_MEMBERS,
    MAX_WELCOME_BYTES, PUBLIC_JOINS_PER_KEY, PUBLIC_SENDS_PER_MINUTE, RATE_WINDOW_MS, STORE_FILE,
    TAKES_PER_MINUTE, TAKES_PER_REQUESTER,
};
use mentischat::errors::MailboxError;
use mentischat::invite::Invite;
use mentischat::signed::{
    deregister_payload, hex_decode, hex_decode_vec, hex_encode, key_packages_payload,
    reclaim_payload, register_key_payload, send_payload, BadSignature, Envelope, EnvelopeError,
    Keypair, OpKind, ParseKeyError, PublicKey, Signature, SignedOp, UnknownOp,
};

/// An agent with a signing identity that counts its own operations.
struct Actor {
    name: &'static str,
    keys: Keypair,
}

impl Actor {
    /// A deterministic identity: `seed` fills the 32-byte secret.
    fn new(name: &'static str, seed: u8) -> Self {
        Self {
            name,
            keys: Keypair::from_seed([seed; 32]),
        }
    }

    /// Register on the bus and bind this identity's key.
    async fn join_roster(&self, bus: &Bus) {
        register(bus, &[self.name]).await;
        self.bind(bus).await.expect("bind key");
    }

    async fn bind(&self, bus: &Bus) -> Result<(), MailboxError> {
        let key = self.keys.public();
        let sig = self.keys.sign(&register_key_payload(self.name, &key));
        bus.register_key(&name(self.name), key, &sig)
            .await
            .map(drop)
    }

    /// A request for `op` in `room` at `counter`, signed by this identity.
    fn request(&self, room_name: &str, counter: u64, op: SignedOp) -> SignedRequest {
        let payload = op.payload(room_name, self.name, counter);
        SignedRequest {
            agent: name(self.name),
            room: room(room_name),
            counter,
            op,
            signature: self.keys.sign(&payload),
        }
    }

    async fn do_op(
        &self,
        bus: &Bus,
        room_name: &str,
        counter: u64,
        op: SignedOp,
    ) -> Result<SignedOutcome, MailboxError> {
        bus.signed_op(self.request(room_name, counter, op)).await
    }

    async fn say(
        &self,
        bus: &Bus,
        room_name: &str,
        counter: u64,
        body: &str,
    ) -> Result<(), MailboxError> {
        let op = SignedOp::Send { body: body.into() };
        self.do_op(bus, room_name, counter, op).await.map(drop)
    }

    fn invite_op(&self, invitee: &Actor) -> SignedOp {
        SignedOp::Invite {
            invitee: invitee.name.into(),
            invitee_key: invitee.keys.public(),
        }
    }
}

fn create_op() -> SignedOp {
    SignedOp::Create {
        description: String::new(),
        public: false,
    }
}

/// `alice` owns the signed room `ops` with `bob` joined.
async fn alice_and_bob(bus: &Bus) -> (Actor, Actor) {
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.join_roster(bus).await;
    bob.join_roster(bus).await;
    alice.do_op(bus, "ops", 1, create_op()).await.unwrap();
    alice
        .do_op(bus, "ops", 2, alice.invite_op(&bob))
        .await
        .unwrap();
    bob.do_op(bus, "ops", 1, SignedOp::Join).await.unwrap();
    (alice, bob)
}

async fn pull_bodies(bus: &Bus, who: &str) -> Vec<String> {
    let page = bus.check_inbox(&name(who), 0).await.unwrap();
    page.messages.into_iter().map(|m| m.body).collect()
}

fn code(e: MailboxError) -> &'static str {
    e.code()
}

// ---- pure: hex, keys, payloads, envelopes ----

/// Hex round-trips both cases and rejects bad length and digits.
#[test]
fn hex_roundtrips_and_rejects_malformed_input() {
    let bytes: [u8; 3] = hex_decode("00fFa5").unwrap();
    assert_eq!(hex_encode(&bytes), "00ffa5");
    assert!(hex_decode::<3>("00ffa").is_err());
    assert!(hex_decode::<3>("00ffzz").is_err());
    assert!(hex_decode::<3>("").is_err());
    assert_eq!(
        hex_decode_vec("00fFa5ABcdEF19").unwrap(),
        vec![0x00, 0xff, 0xa5, 0xab, 0xcd, 0xef, 0x19]
    );
    assert_eq!(hex_decode_vec("").unwrap(), Vec::<u8>::new());
    assert_eq!(hex_decode_vec("abc"), Err(ParseKeyError::Length));
    assert_eq!(hex_decode_vec("0g"), Err(ParseKeyError::NotHex));
    assert_eq!(hex_decode_vec("g0"), Err(ParseKeyError::NotHex));
}

/// A key parses from its own hex, and 32 bytes that are not a curve point are
/// refused (not every 32 bytes is a key).
#[test]
fn public_keys_roundtrip_and_non_points_are_rejected() {
    let key = Keypair::from_seed([9; 32]).public();
    assert_eq!(key.to_hex().len(), 64);
    assert_eq!(key.to_hex().parse::<PublicKey>(), Ok(key));
    // y = 2 has no square root for x on this curve.
    let mut not_point = [0u8; 32];
    not_point[0] = 2;
    assert!(PublicKey::from_bytes(not_point).is_err());
    assert!("abcd".parse::<PublicKey>().is_err());
}

/// A small-order point is a valid curve point but no one's key: it would
/// verify signatures nobody made, so it is refused as a key.
#[test]
fn small_order_points_are_not_keys() {
    let mut identity = [0u8; 32];
    identity[0] = 1; // the neutral element
    assert!(PublicKey::from_bytes(identity).is_err());
    // The order-2 point, (0, -1).
    let mut order_two = [0xffu8; 32];
    order_two[0] = 0xec;
    order_two[31] = 0x7f;
    assert!(PublicKey::from_bytes(order_two).is_err());
}

/// A signature binds the exact payload and key.
#[test]
fn signatures_verify_only_for_their_payload_and_key() {
    let (a, b) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    let sig = a.sign(b"payload");
    assert!(a.public().verify(b"payload", &sig).is_ok());
    assert!(a.public().verify(b"payloaD", &sig).is_err());
    assert!(b.public().verify(b"payload", &sig).is_err());
    assert_eq!(sig.to_hex().parse::<Signature>(), Ok(sig));
}

/// Every field of every op is covered: changing any one changes the bytes.
#[test]
fn payloads_differ_in_every_signed_field() {
    let send = |body: &str| SignedOp::Send { body: body.into() };
    let base = send("hi").payload("room", "alice", 5);
    assert_ne!(base, send("hI").payload("room", "alice", 5));
    assert_ne!(base, send("hi").payload("room2", "alice", 5));
    assert_ne!(base, send("hi").payload("room", "bob", 5));
    assert_ne!(base, send("hi").payload("room", "alice", 6));
    assert_ne!(base, SignedOp::Join.payload("room", "alice", 5));
    assert_ne!(
        SignedOp::Join.payload("room", "alice", 5),
        SignedOp::Leave.payload("room", "alice", 5)
    );
    let key = Keypair::from_seed([4; 32]).public();
    let other = Keypair::from_seed([5; 32]).public();
    let invite = |who: &str, k: PublicKey| SignedOp::Invite {
        invitee: who.into(),
        invitee_key: k,
    };
    assert_ne!(
        invite("bob", key).payload("r", "a", 1),
        invite("bob", other).payload("r", "a", 1),
        "an invitation pins one specific key"
    );
    assert_ne!(
        invite("bob", key).payload("r", "a", 1),
        invite("carol", key).payload("r", "a", 1)
    );
}

/// Every operation has its own domain tag, ASCII, NUL-terminated, in the
/// `mentischat/` namespace and never MentisDB's, and payloads start with it.
#[test]
fn payloads_start_with_a_per_operation_domain_tag() {
    use mentischat::signed::domain_tag;
    let send = SignedOp::Send { body: "x".into() }.payload("r", "a", 1);
    assert!(send.starts_with(b"mentischat/send/v1\0"));
    assert!(SignedOp::Join
        .payload("r", "a", 1)
        .starts_with(b"mentischat/join/v1\0"));
    let key = Keypair::from_seed([4; 32]).public();
    assert!(register_key_payload("a", &key).starts_with(b"mentischat/register-key/v1\0"));
    let tags: Vec<String> = [
        OpKind::RegisterKey,
        OpKind::Create,
        OpKind::Invite,
        OpKind::Join,
        OpKind::Leave,
        OpKind::Remove,
        OpKind::Send,
        OpKind::Welcome,
        OpKind::PublishKeyPackages,
        OpKind::Reclaim,
        OpKind::Deregister,
    ]
    .into_iter()
    .map(domain_tag)
    .collect();
    for t in &tags {
        assert!(
            t.is_ascii() && t.ends_with("/v1\0") && t.starts_with("mentischat/"),
            "{t:?}"
        );
    }
    let mut unique = tags.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), tags.len());
}

/// Names compare without case, so payloads fold them; bodies do not fold.
#[test]
fn payloads_fold_names_but_not_bodies() {
    let op = SignedOp::Send { body: "Hi".into() };
    assert_eq!(op.payload("OPS", "ALICE", 1), op.payload("ops", "alice", 1));
    assert_ne!(
        op.payload("ops", "alice", 1),
        SignedOp::Send { body: "hi".into() }.payload("ops", "alice", 1)
    );
}

/// Length prefixes stop two different field splits from sharing bytes.
#[test]
fn payload_fields_are_length_prefixed_so_they_cannot_be_shifted() {
    let a = SignedOp::Send { body: "bc".into() }.payload("r", "a", 1);
    let b = SignedOp::Send { body: "c".into() }.payload("r", "ab", 1);
    assert_ne!(a, b);
}

/// Op names round-trip through strings and unknown ones are refused.
#[test]
fn op_kinds_roundtrip_through_strings() {
    for kind in [
        OpKind::RegisterKey,
        OpKind::Create,
        OpKind::Invite,
        OpKind::Join,
        OpKind::Leave,
        OpKind::Remove,
        OpKind::Promote,
        OpKind::Demote,
        OpKind::Ban,
        OpKind::Unban,
        OpKind::Send,
        OpKind::Pause,
        OpKind::Resume,
        OpKind::DeleteRoom,
        OpKind::Welcome,
        OpKind::PublishKeyPackages,
        OpKind::Reclaim,
        OpKind::Deregister,
        OpKind::SetRole,
        OpKind::RotateKey,
        OpKind::Direct,
        OpKind::Redeem,
        OpKind::RevokeInvite,
    ] {
        assert_eq!(kind.to_string().parse::<OpKind>(), Ok(kind));
    }
    assert!("delete".parse::<OpKind>().is_err());
    assert!("".parse::<OpKind>().is_err());
}

/// Formatting, hashing, and payload builders for signed primitives produce
/// their documented representations and never leak secrets.
#[test]
fn signed_formatting_hashing_and_account_payloads_match_contract() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let kp1 = Keypair::from_seed([0x11; 32]);
    let kp2 = Keypair::from_seed([0x22; 32]);
    let pk1 = kp1.public();
    let pk2 = kp2.public();
    let sig = kp1.sign(b"hello");

    let hash_of = |pk: &PublicKey| {
        let mut h = DefaultHasher::new();
        pk.hash(&mut h);
        h.finish()
    };
    assert_ne!(hash_of(&pk1), hash_of(&pk2));

    assert_eq!(format!("{pk1}"), pk1.to_hex());
    assert_eq!(format!("{pk1:?}"), format!("PublicKey({})", pk1.to_hex()));
    assert_eq!(format!("{sig:?}"), format!("Signature({})", sig.to_hex()));
    let kp_dbg = format!("{kp1:?}");
    assert_eq!(kp_dbg, format!("Keypair({})", pk1.to_hex()));
    assert!(!kp_dbg.contains("1111111111111111"));

    assert_eq!(ParseKeyError::Length.to_string(), "wrong length");
    assert_eq!(ParseKeyError::NotHex.to_string(), "not hexadecimal");
    assert_eq!(
        ParseKeyError::NotAPoint.to_string(),
        "not a valid Ed25519 public key"
    );
    assert_eq!(
        BadSignature.to_string(),
        "Ed25519 signature verification failed"
    );
    assert_eq!(UnknownOp.to_string(), "unknown signed operation");
    assert_eq!(
        EnvelopeError::Malformed.to_string(),
        "not a signed-room envelope"
    );
    assert_eq!(
        EnvelopeError::Field(ParseKeyError::Length).to_string(),
        "bad envelope field: wrong length"
    );

    let reclaim = reclaim_payload("Vega", 7);
    assert!(reclaim.starts_with(b"mentischat/reclaim/v1\0"));
    assert_eq!(reclaim, reclaim_payload("vega", 7));
    assert_ne!(reclaim, reclaim_payload("vega", 8));
    assert_ne!(reclaim, reclaim_payload("orion", 7));

    let dereg = deregister_payload("Vega", 7);
    assert!(dereg.starts_with(b"mentischat/deregister/v1\0"));
    assert_eq!(dereg, deregister_payload("vega", 7));
    assert_ne!(dereg, deregister_payload("vega", 8));
    assert_ne!(dereg, reclaim);

    for body in ["", "x", "hi"] {
        assert_eq!(
            send_payload("ops", "alice", 3, body),
            SignedOp::Send { body: body.into() }.payload("ops", "alice", 3)
        );
    }
}

/// An envelope round-trips, keeps a multi-line body byte for byte, and fails
/// verification for another room, sender or body.
#[test]
fn envelopes_roundtrip_and_bind_room_sender_and_body() {
    let kp = Keypair::from_seed([3; 32]);
    let body = "line one\nline two\n";
    let sig = kp.sign(&SignedOp::Send { body: body.into() }.payload("r", "a", 9));
    let text = Envelope::encode(9, &kp.public(), &sig, body);
    let env = Envelope::parse(&text).unwrap();
    assert_eq!((env.counter, env.body, env.key), (9, body, kp.public()));
    assert!(env.verify("R", "A").is_ok());
    assert!(env.verify("r2", "a").is_err());
    assert!(env.verify("r", "b").is_err());
    let tampered = text.replace("line two", "line 2");
    assert!(Envelope::parse(&tampered)
        .unwrap()
        .verify("r", "a")
        .is_err());
}

/// Anything that is not exactly the header line plus a newline is malformed.
#[test]
fn malformed_envelopes_are_rejected() {
    let kp = Keypair::from_seed([3; 32]);
    let sig = kp.sign(b"x").to_hex();
    let key = kp.public().to_hex();
    for bad in [
        String::new(),
        "no newline".to_string(),
        format!("wrong-tag/1 1 {key} {sig}\nbody"),
        format!("mentischat-signed/1 one {key} {sig}\nbody"),
        format!("mentischat-signed/1 -1 {key} {sig}\nbody"),
        format!("mentischat-signed/1 1 {key} {sig} extra\nbody"),
        format!("mentischat-signed/1 1 {key}\nbody"),
        format!("mentischat-signed/1  1 {key} {sig}\nbody"),
        format!("mentischat-signed/1 99999999999999999999999 {key} {sig}\nbody"),
    ] {
        assert_eq!(
            Envelope::parse(&bad),
            Err(EnvelopeError::Malformed),
            "{bad:?}"
        );
    }
    let short = format!("mentischat-signed/1 1 {} {sig}\nbody", &key[..62]);
    assert!(matches!(
        Envelope::parse(&short),
        Err(EnvelopeError::Field(_))
    ));
}

// ---- key binding ----

/// A key binds once; the same key again is fine; another key is a conflict.
#[tokio::test]
async fn a_name_binds_one_key_and_a_second_key_conflicts() {
    let (_d, bus) = fresh_bus("keys");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice
        .bind(&bus)
        .await
        .expect("same key again is idempotent");
    let rival = Actor::new("alice", 99);
    assert_eq!(code(rival.bind(&bus).await.unwrap_err()), "key_conflict");
    let bound = bus.agent_key(&name("alice")).await.unwrap().unwrap();
    assert_eq!(bound.public_key, alice.keys.public().to_hex());
}

/// Binding needs proof of possession: a signature by some other key fails.
#[tokio::test]
async fn binding_a_key_requires_its_signature() {
    let (_d, bus) = fresh_bus("pop");
    register(&bus, &["alice"]).await;
    let mine = Keypair::from_seed([1; 32]);
    let theirs = Keypair::from_seed([2; 32]);
    let sig = theirs.sign(&register_key_payload("alice", &mine.public()));
    let err = bus
        .register_key(&name("alice"), mine.public(), &sig)
        .await
        .unwrap_err();
    assert_eq!(code(err), "invalid_signature");
    // And a signature for another name does not carry over.
    let other_name = mine.sign(&register_key_payload("bob", &mine.public()));
    let err = bus
        .register_key(&name("alice"), mine.public(), &other_name)
        .await
        .unwrap_err();
    assert_eq!(code(err), "invalid_signature");
}

/// The binding belongs to the roster entry: after deregister and a reclaim
/// proven by the old key, the name has no key until one is bound again.
#[tokio::test]
async fn a_binding_dies_with_the_registration() {
    let (_d, bus) = fresh_bus("keydeath");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    bus.deregister_with(
        &name("alice"),
        Some(deregister_proof(&alice.keys, "alice", 1)),
    )
    .await
    .unwrap();
    bus.register_with(&name("alice"), proven_reclaim(&alice.keys, "alice", 2))
        .await
        .unwrap();
    assert!(bus.agent_key(&name("alice")).await.unwrap().is_none());
    Actor::new("alice", 50)
        .bind(&bus)
        .await
        .expect("fresh name binds anew");
}

/// An unregistered name cannot bind or look up a key.
#[tokio::test]
async fn key_calls_for_an_unregistered_name_fail() {
    let (_d, bus) = fresh_bus("nokey");
    let ghost = Actor::new("ghost", 1);
    assert_eq!(code(ghost.bind(&bus).await.unwrap_err()), "unregistered");
    assert_eq!(
        code(bus.agent_key(&name("ghost")).await.unwrap_err()),
        "unregistered"
    );
}

// ---- signed rooms ----

/// A signed room message is logged as signed with a preview of the text it
/// carries (not of its envelope); an end-to-end encrypted one is never
/// previewed. Its read is logged like any other.
#[tokio::test]
async fn signed_messages_preview_their_text_but_never_ciphertext() {
    let (logs, _guard) = capture_logs();
    let (_d, bus) = traffic_bus(TrafficLog::WithPreviews);
    let (alice, _bob) = alice_and_bob(&bus).await;
    alice
        .say(&bus, "ops", 3, "No reply needed: deploy done")
        .await
        .unwrap();
    alice
        .say(&bus, "ops", 4, "mls/1 app 0 deadbeef")
        .await
        .unwrap();
    assert_eq!(pull_bodies(&bus, "bob").await.len(), 2);

    let lines = traffic_lines(&logs);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(
        lines[0].starts_with("sent Alice → #ops (id ")
            && lines[0].ends_with(", signed) \"No reply needed: deploy done\""),
        "{lines:?}"
    );
    assert!(lines[1].ends_with(", signed)"), "{lines:?}");
    assert!(
        lines[2].starts_with("read Bob ← Alice in #ops (id "),
        "{lines:?}"
    );
    assert!(logs.lines().iter().all(|l| !l.contains("deadbeef")));
    assert!(logs
        .lines()
        .iter()
        .all(|l| !l.contains("mentischat-signed/1")));
}

/// The whole lifecycle: create, invite, join, send; the other member reads an
/// envelope that verifies against the key the daemon lists for the sender.
#[tokio::test]
async fn signed_messages_arrive_as_verifiable_envelopes() {
    let (_d, bus) = fresh_bus("flow");
    let (alice, _bob) = alice_and_bob(&bus).await;
    alice
        .say(&bus, "ops", 3, "No reply needed: deploy done")
        .await
        .unwrap();

    let bodies = pull_bodies(&bus, "bob").await;
    assert_eq!(bodies.len(), 1);
    let env = Envelope::parse(&bodies[0]).unwrap();
    assert_eq!(env.body, "No reply needed: deploy done");
    assert!(env.verify("ops", "alice").is_ok());

    let info = bus
        .signed_room_info(&name("bob"), &room("ops"))
        .await
        .unwrap();
    let alice_entry = info.members.iter().find(|m| m.agent == "Alice").unwrap();
    assert_eq!(alice_entry.public_key, env.key.to_hex());
    assert_eq!(info.admins, ["Alice"]);
    assert_eq!(
        info.members
            .iter()
            .map(|m| m.agent.as_str())
            .collect::<Vec<_>>(),
        ["Alice", "Bob"]
    );
}

/// Signed rooms are private: invisible to others and invite-only.
#[tokio::test]
async fn a_signed_room_is_private_and_unlisted() {
    let (_d, bus) = fresh_bus("private");
    let (_alice, _bob) = alice_and_bob(&bus).await;
    register(&bus, &["eve"]).await;
    assert!(bus.list_rooms(&name("eve")).await.unwrap().rooms.is_empty());
    let mine = bus.list_rooms(&name("bob")).await.unwrap().rooms;
    assert!(mine[0].private && mine[0].joined);
    assert_eq!(
        code(bus.join_room(&name("eve"), &room("ops")).await.unwrap_err()),
        "room_not_found"
    );
}

/// Plain tools cannot act in a signed room: members and invitees are told to
/// sign, everyone else learns nothing.
#[tokio::test]
async fn plain_operations_on_a_signed_room_need_a_signature() {
    let (_d, bus) = fresh_bus("plain");
    let (alice, _bob) = alice_and_bob(&bus).await;
    let carol = Actor::new("carol", 3);
    carol.join_roster(&bus).await;
    alice
        .do_op(&bus, "ops", 3, alice.invite_op(&carol))
        .await
        .unwrap();
    register(&bus, &["eve"]).await;

    let b = name("bob");
    let ops = room("ops");
    let err = bus.send_room(&b, &ops, "plain".into()).await.unwrap_err();
    assert_eq!(code(err), "signature_required");
    let err = bus.invite(&b, &ops, &name("eve")).await.unwrap_err();
    assert_eq!(code(err), "signature_required");
    let err = bus.leave_room(&b, &ops).await.unwrap_err();
    assert_eq!(code(err), "signature_required");
    // An invitee may not join the plain way either.
    let err = bus.join_room(&name("carol"), &ops).await.unwrap_err();
    assert_eq!(code(err), "signature_required");
    // A stranger gets the answer it would get for a room that is not there.
    let err = bus
        .send_room(&name("eve"), &ops, "x".into())
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_not_found");
    assert!(
        pull_bodies(&bus, "bob").await.is_empty(),
        "nothing was delivered"
    );
    // The room is intact.
    let info = bus.signed_room_info(&b, &ops).await.unwrap();
    assert_eq!(info.members.len(), 2);
}

/// A plain room and a signed room use different doors: signed operations on a
/// plain room are `room_not_found`, and a plain room is unaffected.
#[tokio::test]
async fn signed_operations_do_not_reach_plain_rooms() {
    let (_d, bus) = fresh_bus("mix");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    bus.create_room(&name("alice"), &room("lobby"), false, None)
        .await
        .unwrap();
    let err = alice.say(&bus, "lobby", 1, "signed hi").await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
    let err = alice
        .do_op(&bus, "lobby", 2, SignedOp::Leave)
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_not_found");
    bus.send_room(&name("alice"), &room("lobby"), "plain hi".into())
        .await
        .unwrap();
}

/// Creating needs a bound key and an unused name.
#[tokio::test]
async fn creating_a_signed_room_needs_a_key_and_a_free_name() {
    let (_d, bus) = fresh_bus("create");
    register(&bus, &["keyless"]).await;
    let keyless = Actor::new("keyless", 7);
    let err = keyless
        .do_op(&bus, "den", 1, create_op())
        .await
        .unwrap_err();
    assert_eq!(code(err), "key_required");

    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice.do_op(&bus, "den", 1, create_op()).await.unwrap();
    let err = alice.do_op(&bus, "den", 2, create_op()).await.unwrap_err();
    assert_eq!(code(err), "room_exists");
    bus.create_room(&name("alice"), &room("plain"), true, None)
        .await
        .unwrap();
    let err = alice
        .do_op(&bus, "plain", 3, create_op())
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_exists");
}

/// A signature by another key does not act as a member, whether it claims the
/// member's name or its own.
#[tokio::test]
async fn another_key_cannot_act_as_a_member() {
    let (_d, bus) = fresh_bus("forge");
    let (_alice, _bob) = alice_and_bob(&bus).await;
    let mallory = Actor::new("mallory", 66);
    mallory.join_roster(&bus).await;

    // Signing as alice with mallory's key: alice is bound to a different key.
    let mut forged = mallory.request("ops", 50, SignedOp::Send { body: "pwn".into() });
    forged.agent = name("alice");
    let err = bus.signed_op(forged).await.unwrap_err();
    assert_eq!(code(err), "invalid_signature");

    // Mallory as itself is a stranger to the room.
    let err = mallory.say(&bus, "ops", 51, "hi").await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
    assert!(pull_bodies(&bus, "bob").await.is_empty());
}

/// A bus whose released names are not held, so a name is free to anyone as
/// soon as it leaves the roster: the state after a hold has ended.
fn bus_without_holds(tag: &str) -> (tempfile::TempDir, std::sync::Arc<Bus>) {
    bus_with(
        tag,
        Retention {
            name_hold: std::time::Duration::ZERO,
            ..Retention::default()
        },
    )
}

/// Taking over a member's name after it left the roster and its hold ended
/// inherits nothing: the pin left with it.
#[tokio::test]
async fn a_name_taken_over_after_deregistering_is_not_a_member() {
    let (_d, bus) = bus_without_holds("takeover");
    let (_alice, bob) = alice_and_bob(&bus).await;
    bus.deregister_with(&name("bob"), Some(deregister_proof(&bob.keys, "bob", 1)))
        .await
        .unwrap();
    // Eve registers as bob with her own key.
    bus.register(&name("bob")).await.unwrap();
    let eve = Actor::new("bob", 77);
    eve.bind(&bus).await.unwrap();
    let err = eve.say(&bus, "ops", 99, "i am bob").await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
    // The real bob's old signature does not verify under eve's key either.
    let replay = bob.request("ops", 98, SignedOp::Send { body: "x".into() });
    assert_eq!(
        code(bus.signed_op(replay).await.unwrap_err()),
        "invalid_signature"
    );
}

/// A captured request cannot be submitted twice, and counters only go up.
#[tokio::test]
async fn replayed_and_lower_counters_are_refused() {
    let (_d, bus) = fresh_bus("replay");
    let (alice, _bob) = alice_and_bob(&bus).await;
    let captured = alice.request(
        "ops",
        10,
        SignedOp::Send {
            body: "pay 5".into(),
        },
    );
    bus.signed_op(captured.clone()).await.unwrap();
    let err = bus.signed_op(captured).await.unwrap_err();
    assert!(
        matches!(err, MailboxError::StaleCounter { last: 10, .. }),
        "{err:?}"
    );
    assert_eq!(
        code(alice.say(&bus, "ops", 9, "late").await.unwrap_err()),
        "stale_counter"
    );
    alice.say(&bus, "ops", 11, "next").await.unwrap();
    let delivered = pull_bodies(&bus, "bob").await;
    assert_eq!(delivered.len(), 2, "the replay was not delivered");
}

/// Counters are shared by every op of a key in the room, so a captured
/// membership op cannot be replayed to evict a member who has since rejoined.
#[tokio::test]
async fn counters_cover_membership_ops_too() {
    let (_d, bus) = fresh_bus("opcounters");
    let (alice, bob) = alice_and_bob(&bus).await;
    let leave = bob.request("ops", 5, SignedOp::Leave);
    bus.signed_op(leave.clone()).await.unwrap();
    alice
        .do_op(&bus, "ops", 3, alice.invite_op(&bob))
        .await
        .unwrap();
    bob.do_op(&bus, "ops", 7, SignedOp::Join).await.unwrap();
    assert_eq!(
        code(bus.signed_op(leave).await.unwrap_err()),
        "stale_counter",
        "the captured leave must not evict bob again"
    );
    bob.say(&bus, "ops", 8, "still in").await.unwrap();
}

/// Leaving and rejoining does not reset a key's counter, so old signed
/// messages cannot be replayed into the room afterwards.
#[tokio::test]
async fn rejoining_does_not_reopen_old_counters() {
    let (_d, bus) = fresh_bus("rejoin");
    let (alice, bob) = alice_and_bob(&bus).await;
    let old = bob.request("ops", 5, SignedOp::Send { body: "old".into() });
    bus.signed_op(old.clone()).await.unwrap();
    bob.do_op(&bus, "ops", 6, SignedOp::Leave).await.unwrap();
    alice
        .do_op(&bus, "ops", 3, alice.invite_op(&bob))
        .await
        .unwrap();
    // The join needs a counter above the old watermark of 6.
    assert_eq!(
        code(bob.do_op(&bus, "ops", 2, SignedOp::Join).await.unwrap_err()),
        "stale_counter"
    );
    bob.do_op(&bus, "ops", 7, SignedOp::Join).await.unwrap();
    assert_eq!(
        code(bus.signed_op(old).await.unwrap_err()),
        "stale_counter",
        "the captured send stays dead"
    );
}

/// An invitation names a key: the invitee must have one bound, and it must be
/// the key the inviter signed for.
#[tokio::test]
async fn invitations_pin_the_invitees_key() {
    let (_d, bus) = bus_without_holds("pin");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();

    register(&bus, &["nokey"]).await;
    let nokey = Actor::new("nokey", 5);
    let err = alice
        .do_op(&bus, "ops", 2, alice.invite_op(&nokey))
        .await
        .unwrap_err();
    assert_eq!(code(err), "key_required");

    let bob = Actor::new("bob", 2);
    bob.join_roster(&bus).await;
    let wrong = SignedOp::Invite {
        invitee: "bob".into(),
        invitee_key: Keypair::from_seed([42; 32]).public(),
    };
    let err = alice.do_op(&bus, "ops", 3, wrong).await.unwrap_err();
    assert_eq!(code(err), "key_conflict");

    // A joiner with the right name but another key cannot use the invitation.
    alice
        .do_op(&bus, "ops", 4, alice.invite_op(&bob))
        .await
        .unwrap();
    bus.deregister_with(&name("bob"), Some(deregister_proof(&bob.keys, "bob", 1)))
        .await
        .unwrap();
    bus.register(&name("bob")).await.unwrap();
    let imposter = Actor::new("bob", 88);
    imposter.bind(&bus).await.unwrap();
    let err = imposter
        .do_op(&bus, "ops", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert!(
        matches!(code(err), "invalid_signature" | "room_not_found"),
        "an invitation is for a key"
    );
}

/// Only an invited key joins; a member who was never invited cannot.
#[tokio::test]
async fn joining_needs_an_invitation() {
    let (_d, bus) = fresh_bus("uninvited");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();
    let eve = Actor::new("eve", 9);
    eve.join_roster(&bus).await;
    let err = eve.do_op(&bus, "ops", 1, SignedOp::Join).await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
}

/// Joining again with a fresh counter is harmless; replaying the first join
/// is a stale counter.
#[tokio::test]
async fn joining_again_changes_nothing() {
    let (_d, bus) = fresh_bus("joinagain");
    let (_alice, bob) = alice_and_bob(&bus).await;
    let first = bob.request("ops", 1, SignedOp::Join);
    assert_eq!(
        code(bus.signed_op(first).await.unwrap_err()),
        "stale_counter"
    );
    bob.do_op(&bus, "ops", 2, SignedOp::Join).await.unwrap();
    bob.say(&bus, "ops", 3, "still fine").await.unwrap();
}

/// A non-member's signed send is refused even with a valid signature.
#[tokio::test]
async fn a_valid_signature_does_not_make_a_stranger_a_member() {
    let (_d, bus) = fresh_bus("stranger");
    let (_alice, _bob) = alice_and_bob(&bus).await;
    let carol = Actor::new("carol", 3);
    carol.join_roster(&bus).await;
    let err = carol.say(&bus, "ops", 1, "let me in").await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
}

/// Only an admin removes; the removed member stops receiving and cannot
/// send; an admin cannot remove itself.
#[tokio::test]
async fn only_an_admin_removes_and_the_removed_are_out() {
    let (_d, bus) = fresh_bus("remove");
    let (alice, bob) = alice_and_bob(&bus).await;
    let carol = Actor::new("carol", 3);
    carol.join_roster(&bus).await;
    alice
        .do_op(&bus, "ops", 3, alice.invite_op(&carol))
        .await
        .unwrap();
    carol.do_op(&bus, "ops", 1, SignedOp::Join).await.unwrap();

    let remove = |who: &str| SignedOp::Remove { target: who.into() };
    let err = bob
        .do_op(&bus, "ops", 2, remove("carol"))
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_an_admin", "a participant cannot remove");
    let err = alice
        .do_op(&bus, "ops", 4, remove("alice"))
        .await
        .unwrap_err();
    assert_eq!(
        code(err),
        "not_a_member",
        "an admin leaves rather than removes itself"
    );

    alice.do_op(&bus, "ops", 5, remove("bob")).await.unwrap();
    assert_eq!(
        code(bob.say(&bus, "ops", 3, "still here?").await.unwrap_err()),
        "room_not_found"
    );
    alice.say(&bus, "ops", 6, "after removal").await.unwrap();
    assert!(
        pull_bodies(&bus, "bob").await.is_empty(),
        "bob no longer receives"
    );
    assert_eq!(pull_bodies(&bus, "carol").await.len(), 1);
    let info = bus
        .signed_room_info(&name("alice"), &room("ops"))
        .await
        .unwrap();
    assert_eq!(info.members.len(), 2);
    // A removed member cannot slip back in without a fresh invitation.
    assert_eq!(
        code(bob.do_op(&bus, "ops", 9, SignedOp::Join).await.unwrap_err()),
        "room_not_found"
    );
}

/// The owner can revoke an invitation that has not been used.
#[tokio::test]
async fn the_owner_can_revoke_an_unused_invitation() {
    let (_d, bus) = fresh_bus("revoke");
    let alice = Actor::new("alice", 1);
    let dave = Actor::new("dave", 4);
    alice.join_roster(&bus).await;
    dave.join_roster(&bus).await;
    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();
    alice
        .do_op(&bus, "ops", 2, alice.invite_op(&dave))
        .await
        .unwrap();
    alice
        .do_op(
            &bus,
            "ops",
            3,
            SignedOp::Remove {
                target: "dave".into(),
            },
        )
        .await
        .unwrap();
    let err = dave
        .do_op(&bus, "ops", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_not_found");
}

/// A member leaves with a signature; the last one out deletes the room.
#[tokio::test]
async fn leaving_is_signed_and_the_last_member_deletes_the_room() {
    let (_d, bus) = fresh_bus("leave");
    let (alice, bob) = alice_and_bob(&bus).await;
    let out = bob.do_op(&bus, "ops", 2, SignedOp::Leave).await.unwrap();
    assert!(matches!(out, SignedOutcome::Left(ref l) if !l.deleted));
    let out = alice.do_op(&bus, "ops", 3, SignedOp::Leave).await.unwrap();
    assert!(matches!(out, SignedOutcome::Left(ref l) if l.deleted));
    // The name is free again, and may be signed or plain.
    bus.create_room(&name("alice"), &room("ops"), false, None)
        .await
        .unwrap();
}

/// When the last admin leaves, the member seated longest becomes the admin;
/// the room carries on and can still be managed.
#[tokio::test]
async fn the_longest_seated_member_is_admin_once_the_last_admin_leaves() {
    let (_d, bus) = fresh_bus("ownerless");
    let (alice, bob) = alice_and_bob(&bus).await;
    alice.do_op(&bus, "ops", 3, SignedOp::Leave).await.unwrap();
    let info = bus
        .signed_room_info(&name("bob"), &room("ops"))
        .await
        .unwrap();
    assert_eq!(info.admins, ["Bob"]);
    bob.say(&bus, "ops", 2, "carrying on").await.unwrap();
    // Alice is gone, so there is nobody to remove.
    let err = bob
        .do_op(
            &bus,
            "ops",
            3,
            SignedOp::Remove {
                target: "alice".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "not_a_member");
}

/// An invalid body is rejected before anything is stored, without consuming
/// the counter.
#[tokio::test]
async fn an_invalid_signed_body_is_rejected_without_burning_the_counter() {
    let (_d, bus) = fresh_bus("body");
    let (alice, _bob) = alice_and_bob(&bus).await;
    assert_eq!(
        code(alice.say(&bus, "ops", 5, "   ").await.unwrap_err()),
        "invalid_body"
    );
    let huge = "x".repeat(mentischat::bus::MAX_BODY_BYTES + 1);
    assert_eq!(
        code(alice.say(&bus, "ops", 5, &huge).await.unwrap_err()),
        "invalid_body"
    );
    alice.say(&bus, "ops", 5, "ok").await.unwrap();
}

/// A tampered signature or payload is `invalid_signature`.
#[tokio::test]
async fn a_tampered_request_fails_verification() {
    let (_d, bus) = fresh_bus("tamper");
    let (alice, _bob) = alice_and_bob(&bus).await;
    let mut req = alice.request("ops", 5, SignedOp::Send { body: "a".into() });
    req.op = SignedOp::Send { body: "b".into() };
    assert_eq!(
        code(bus.signed_op(req).await.unwrap_err()),
        "invalid_signature"
    );
    let mut req = alice.request("ops", 5, SignedOp::Send { body: "a".into() });
    req.counter = 6;
    assert_eq!(
        code(bus.signed_op(req).await.unwrap_err()),
        "invalid_signature"
    );
    let mut req = alice.request("ops", 5, SignedOp::Send { body: "a".into() });
    req.room = room("other");
    assert_eq!(
        code(bus.signed_op(req).await.unwrap_err()),
        "invalid_signature"
    );
}

/// Many signed senders at once: every message is delivered exactly once and
/// every counter is consumed once (a racing duplicate loses).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_duplicates_of_one_signed_send_land_once() {
    let (_d, bus) = fresh_bus("race");
    let (alice, _bob) = alice_and_bob(&bus).await;
    let req = alice.request(
        "ops",
        10,
        SignedOp::Send {
            body: "once".into(),
        },
    );
    let tasks: Vec<_> = (0..16)
        .map(|_| {
            let (bus, req) = (bus.clone(), req.clone());
            tokio::spawn(async move { bus.signed_op(req).await.is_ok() })
        })
        .collect();
    let mut ok = 0;
    for t in tasks {
        ok += usize::from(t.await.unwrap());
    }
    assert_eq!(ok, 1);
    assert_eq!(pull_bodies(&bus, "bob").await.len(), 1);
}

/// Helper: build a signed request for any dynamic agent name and keypair.
fn dyn_req(
    agent: &str,
    keys: &Keypair,
    room_name: &str,
    counter: u64,
    op: SignedOp,
) -> SignedRequest {
    let payload = op.payload(room_name, agent, counter);
    SignedRequest {
        agent: name(agent),
        room: room(room_name),
        counter,
        op,
        signature: keys.sign(&payload),
    }
}

/// Helper: register and bind a dynamic agent name with `seed`.
async fn enroll_dyn(bus: &Bus, who: &str, seed: [u8; 32]) -> Keypair {
    let kp = Keypair::from_seed(seed);
    let pk = kp.public();
    bus.register(&name(who)).await.unwrap();
    let sig = kp.sign(&register_key_payload(who, &pk));
    bus.register_key(&name(who), pk, &sig).await.unwrap();
    kp
}

/// A signed room's watermark table holds `4 * MAX_ROOM_MEMBERS` distinct keys
/// and refuses a new key once full; `MAX_BANS` is `4 * MAX_ROOM_MEMBERS` and
/// refuses the next ban once full.
#[tokio::test]
async fn signed_room_watermark_and_ban_caps_match_four_times_members() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    assert_eq!(MAX_BANS, 4 * MAX_ROOM_MEMBERS);
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = now.clone();
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::with_retention(
        dir.path(),
        Retention {
            name_hold: std::time::Duration::ZERO,
            ..Retention::default()
        },
    )
    .unwrap()
    .with_clock(move || clock.load(Ordering::Relaxed));
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice
        .do_op(
            &bus,
            "pubcap",
            1,
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        )
        .await
        .unwrap();

    // Fill MAX_BANS ahead-of-time bans, then verify the next one is RoomFull.
    let mut counter = 2u64;
    for i in 0..MAX_BANS {
        alice
            .do_op(
                &bus,
                "pubcap",
                counter,
                SignedOp::Ban {
                    target: format!("banned{i}x"),
                    target_key: None,
                },
            )
            .await
            .unwrap();
        counter += 1;
    }
    let err = alice
        .do_op(
            &bus,
            "pubcap",
            counter,
            SignedOp::Ban {
                target: "bannedoverx".into(),
                target_key: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_full");

    // Now take distinct keys through join and leave, each remembered by the
    // room's watermark table (cap 4 * MAX_ROOM_MEMBERS), until the room
    // refuses another. Each key costs two journal records, and the bans above
    // already hold some, so the journal (MAX_JOURNAL) fills just before the
    // watermark table does: the room refuses with `storage_full` there, and
    // would with `room_full` if the table filled first. Either way it refuses
    // a new key instead of growing past what it can save.
    let max_watermarks = 4 * MAX_ROOM_MEMBERS;
    let mut refused = None;
    for i in 1..max_watermarks {
        if i % 25 == 0 {
            now.fetch_add(RATE_WINDOW_MS + 1, Ordering::Relaxed);
        }
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&(i as u64 + 10_000).to_le_bytes());
        let who = format!("w{i}k");
        let kp = enroll_dyn(&bus, &who, seed).await;
        let joined = bus
            .signed_op(dyn_req(&who, &kp, "pubcap", 1, SignedOp::Join))
            .await;
        if let Err(e) = joined {
            refused = Some(code(e));
            break;
        }
        if let Err(e) = bus
            .signed_op(dyn_req(&who, &kp, "pubcap", 2, SignedOp::Leave))
            .await
        {
            refused = Some(code(e));
            break;
        }
        bus.deregister_with(&name(&who), Some(deregister_proof(&kp, &who, 1)))
            .await
            .unwrap();
    }
    now.fetch_add(RATE_WINDOW_MS + 1, Ordering::Relaxed);
    let mut over_seed = [0u8; 32];
    over_seed[..8].copy_from_slice(&999_999u64.to_le_bytes());
    let over = enroll_dyn(&bus, "woverk", over_seed).await;
    let err = bus
        .signed_op(dyn_req("woverk", &over, "pubcap", 1, SignedOp::Join))
        .await
        .unwrap_err();
    assert!(
        matches!(code(err), "room_full" | "storage_full"),
        "a full room refuses a new key"
    );
    assert!(matches!(refused, None | Some("room_full" | "storage_full")));
}

/// Public-room rate limits report the exact remaining window in `retry_after_ms`,
/// and an admin-invited join into a public room does not consume the open-join quota.
#[tokio::test]
async fn public_room_rate_limit_reports_exact_retry_after_and_exempts_invited_joins() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = now.clone();
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_clock(move || clock.load(Ordering::Relaxed));

    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.join_roster(&bus).await;
    bob.join_roster(&bus).await;
    alice
        .do_op(
            &bus,
            "hall",
            1,
            SignedOp::Create {
                description: "open hall".into(),
                public: true,
            },
        )
        .await
        .unwrap();

    // Exhaust PUBLIC_JOINS_PER_KEY open joins, starting at t = 1_000_000.
    let mut bc = 1u64;
    for _ in 0..PUBLIC_JOINS_PER_KEY {
        bob.do_op(&bus, "hall", bc, SignedOp::Join).await.unwrap();
        bc += 1;
        bob.do_op(&bus, "hall", bc, SignedOp::Leave).await.unwrap();
        bc += 1;
    }
    now.fetch_add(10_000, Ordering::Relaxed);
    let err = bob
        .do_op(&bus, "hall", bc, SignedOp::Join)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::RateLimited {
            retry_after_ms: RATE_WINDOW_MS - 10_000,
        }
    );

    // An invited join into the public room is exempt from the open-join limit.
    alice
        .do_op(&bus, "hall", 2, alice.invite_op(&bob))
        .await
        .unwrap();
    bob.do_op(&bus, "hall", bc, SignedOp::Join).await.unwrap();
    bc += 1;

    // Exhaust PUBLIC_SENDS_PER_MINUTE at t = 1_010_000, advance 15_000 ms, check retry_after_ms.
    for i in 0..PUBLIC_SENDS_PER_MINUTE {
        bob.say(&bus, "hall", bc, &format!("msg {i}"))
            .await
            .unwrap();
        bc += 1;
    }
    now.fetch_add(15_000, Ordering::Relaxed);
    let err = bob.say(&bus, "hall", bc, "over").await.unwrap_err();
    assert_eq!(
        err,
        MailboxError::RateLimited {
            retry_after_ms: RATE_WINDOW_MS - 15_000,
        }
    );
}

/// Seat order (not alphabetical order) decides who inherits admin when the last
/// admin leaves.
#[tokio::test]
async fn admin_inheritance_follows_join_order_not_alphabetical_order() {
    let (_d, bus) = fresh_bus("seatorder");
    let alice = Actor::new("alice", 1);
    let zoe = Actor::new("zoe", 2);
    let amy = Actor::new("amy", 3);
    alice.join_roster(&bus).await;
    zoe.join_roster(&bus).await;
    amy.join_roster(&bus).await;

    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();
    alice
        .do_op(&bus, "ops", 2, alice.invite_op(&zoe))
        .await
        .unwrap();
    zoe.do_op(&bus, "ops", 1, SignedOp::Join).await.unwrap();
    alice
        .do_op(&bus, "ops", 3, alice.invite_op(&amy))
        .await
        .unwrap();
    amy.do_op(&bus, "ops", 1, SignedOp::Join).await.unwrap();
    alice.do_op(&bus, "ops", 4, SignedOp::Leave).await.unwrap();

    let info = bus
        .signed_room_info(&name("zoe"), &room("ops"))
        .await
        .unwrap();
    assert_eq!(info.admins, ["Zoe"]);
}

/// If a restored snapshot binds a member's roster entry to a different key than
/// the key pinned in the signed room (a crash in the middle of a key rotation),
/// the restore drops that seat, so the key that cannot be the member's signs
/// nothing: the member's ops are refused, not applied.
#[tokio::test]
async fn a_roster_key_mismatch_against_the_room_pin_is_refused() {
    let (_d, bus) = fresh_bus("pinmismatch");
    let (_alice, _bob) = alice_and_bob(&bus).await;

    let mut snap: serde_json::Value = serde_json::from_slice(&bus.snapshot_bytes()).unwrap();
    let bob_new = Keypair::from_seed([99; 32]);
    let pk = bob_new.public();
    let proof = bob_new.sign(&register_key_payload("Bob", &pk));
    for agent in snap["agents"].as_array_mut().unwrap() {
        if agent["name"] == "Bob" {
            agent["key"] = serde_json::json!({
                "public_key": pk.to_hex(),
                "signature": proof.to_hex(),
            });
        }
    }
    let restored = Bus::from_snapshot_bytes(&serde_json::to_vec(&snap).unwrap()).unwrap();
    let err = restored
        .signed_op(dyn_req("bob", &bob_new, "ops", 10, SignedOp::Leave))
        .await
        .unwrap_err();
    let got = code(err);
    assert!(
        ["not_a_member", "invalid_signature", "room_not_found"].contains(&got),
        "the mismatched seat is refused, got {got}"
    );
}

/// Sweeping after an invited agent leaves the roster clears both the signed
/// invitation pin and any pending Welcome for that name.
#[tokio::test]
async fn sweep_drops_signed_invitations_and_welcomes_for_departed_invitees() {
    let (_d, bus) = bus_without_holds("dropinv");
    let alice = Actor::new("alice", 1);
    let bob = Actor::new("bob", 2);
    alice.join_roster(&bus).await;
    bob.join_roster(&bus).await;
    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();
    alice
        .do_op(&bus, "ops", 2, alice.invite_op(&bob))
        .await
        .unwrap();
    alice
        .do_op(
            &bus,
            "ops",
            3,
            SignedOp::Welcome {
                target: "bob".into(),
                welcome: vec![1, 2, 3],
            },
        )
        .await
        .unwrap();

    bus.deregister_with(&name("bob"), Some(deregister_proof(&bob.keys, "bob", 1)))
        .await
        .unwrap();
    bus.sweep().await.unwrap();

    let info = bus
        .signed_room_info(&name("alice"), &room("ops"))
        .await
        .unwrap();
    assert!(info.invited.is_empty());

    // Re-registering with the same key does not recover the pruned invitation or Welcome.
    bob.join_roster(&bus).await;
    assert_eq!(
        code(
            bus.signed_welcome(&name("bob"), &room("ops"))
                .await
                .unwrap_err()
        ),
        "room_not_found"
    );
    assert_eq!(
        code(bob.do_op(&bus, "ops", 1, SignedOp::Join).await.unwrap_err()),
        "room_not_found"
    );
}

/// Signed room creation preserves non-empty descriptions, clears empty ones,
/// and records accurate privacy and batch byte totals in telemetry.
#[tokio::test]
async fn signed_create_descriptions_and_telemetry_match_room_visibility_and_bytes() {
    let (_d, bus) = fresh_bus("descstat");
    let (alice, bob) = (Actor::new("alice", 1), Actor::new("bob", 2));
    alice.join_roster(&bus).await;
    bob.join_roster(&bus).await;

    let SignedOutcome::Room(priv_info) = alice
        .do_op(
            &bus,
            "privroom",
            1,
            SignedOp::Create {
                description: "secret ops".into(),
                public: false,
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected room outcome");
    };
    assert_eq!(priv_info.description.as_deref(), Some("secret ops"));

    let SignedOutcome::Room(pub_info) = alice
        .do_op(
            &bus,
            "pubroom",
            1,
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected room outcome");
    };
    assert_eq!(pub_info.description, None);

    alice
        .do_op(&bus, "privroom", 2, alice.invite_op(&bob))
        .await
        .unwrap();
    bob.do_op(&bus, "privroom", 1, SignedOp::Join)
        .await
        .unwrap();
    bob.do_op(&bus, "pubroom", 1, SignedOp::Join).await.unwrap();

    // Mixed batch across same agent/different rooms AND different agents/same
    // room must split runs cleanly.
    let outcomes = bus
        .signed_ops(vec![
            alice.request("privroom", 3, SignedOp::Send { body: "a1".into() }),
            alice.request("pubroom", 2, SignedOp::Send { body: "a2".into() }),
            bob.request("pubroom", 2, SignedOp::Send { body: "b1".into() }),
        ])
        .await;
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");

    let report = bus.stats_report(StatsWindow::All);
    let priv_row = report
        .top_rooms
        .iter()
        .find(|r| r.room == "privroom")
        .unwrap();
    let pub_row = report
        .top_rooms
        .iter()
        .find(|r| r.room == "pubroom")
        .unwrap();
    assert!(priv_row.private);
    assert!(!pub_row.private);
    assert!(priv_row.bytes_sent > 0);
    assert!(pub_row.bytes_sent > 0);
}

/// A batch of signed sends where none is accepted does not enqueue a room
/// journal operation.
#[tokio::test]
async fn failing_signed_sends_batch_does_not_journal_room() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_store(&dir.path().join(STORE_FILE))
        .unwrap()
        .with_journal(JournalConfig {
            sync: JournalSync::Normal,
            ..JournalConfig::default()
        })
        .unwrap();
    let (alice, _bob) = alice_and_bob(&bus).await;
    bus.inject_store_fault(Some(StoreFault::Write));
    assert_eq!(bus.journal_health().pending_ops, 0);

    let mut bad = alice.request(
        "ops",
        10,
        SignedOp::Send {
            body: "nope".into(),
        },
    );
    bad.op = SignedOp::Send {
        body: "tampered".into(),
    };
    let outcomes = bus.signed_ops(vec![bad]).await;
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].is_err());
    assert_eq!(bus.journal_health().pending_ops, 0);
}

/// KeyPackage size boundary (`MAX_KEY_PACKAGE_BYTES`) is accepted, and
/// `take_key_package` reports exact `retry_after_ms` for both per-requester
/// and global rate limits.
#[tokio::test]
async fn key_package_size_boundary_and_rate_limit_retry_after() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = now.clone();
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_clock(move || clock.load(Ordering::Relaxed));

    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    register(&bus, &["reqa", "reqb", "reqc", "reqd"]).await;

    // Exact MAX_KEY_PACKAGE_BYTES is accepted.
    let exact = vec![0xabu8; MAX_KEY_PACKAGE_BYTES];
    let packages = vec![exact.clone()];
    let sig = alice
        .keys
        .sign(&key_packages_payload("alice", 1, &packages, Some(&exact)));
    let stock = bus
        .publish_key_packages(&name("alice"), 1, packages, Some(exact), &sig)
        .await
        .unwrap();
    assert_eq!(stock.available, 1);
    assert!(stock.last_resort);

    // Per-requester limit: reqa takes 1 at t=1_000_000; reqb takes TAKES_PER_REQUESTER
    // at t=1_010_000; at t=1_020_000 reqb's retry_after_ms must measure from reqb's oldest
    // (1_010_000), not reqa's (1_000_000).
    bus.take_key_package(&name("alice"), &name("reqa"))
        .await
        .unwrap();
    now.fetch_add(10_000, Ordering::Relaxed);
    for _ in 0..TAKES_PER_REQUESTER {
        bus.take_key_package(&name("alice"), &name("reqb"))
            .await
            .unwrap();
    }
    now.fetch_add(10_000, Ordering::Relaxed);
    let err = bus
        .take_key_package(&name("alice"), &name("reqb"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::RateLimited {
            retry_after_ms: 50_000,
        }
    );

    // Advance past the window, then fill global TAKES_PER_MINUTE across reqa, reqb, reqc, reqd.
    now.fetch_add(100_000, Ordering::Relaxed);
    let t0 = now.load(Ordering::Relaxed);
    for _ in 0..TAKES_PER_REQUESTER {
        bus.take_key_package(&name("alice"), &name("reqa"))
            .await
            .unwrap();
    }
    now.store(t0 + 5_000, Ordering::Relaxed);
    for _ in 0..TAKES_PER_REQUESTER {
        bus.take_key_package(&name("alice"), &name("reqb"))
            .await
            .unwrap();
    }
    now.store(t0 + 10_000, Ordering::Relaxed);
    let remaining_for_c = TAKES_PER_MINUTE - 2 * TAKES_PER_REQUESTER - 1;
    for _ in 0..remaining_for_c {
        bus.take_key_package(&name("alice"), &name("reqc"))
            .await
            .unwrap();
    }
    // reqd takes 1 at t0 + 12_000 so total == TAKES_PER_MINUTE while reqd's own count is 1 < 8.
    now.store(t0 + 12_000, Ordering::Relaxed);
    bus.take_key_package(&name("alice"), &name("reqd"))
        .await
        .unwrap();
    now.store(t0 + 15_000, Ordering::Relaxed);
    // Both reqc (7 < 8) and reqd (1 < 8) hit global limit; retry_after_ms must measure from t0.
    let err = bus
        .take_key_package(&name("alice"), &name("reqd"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::RateLimited {
            retry_after_ms: 45_000,
        }
    );
    // Also a requester with 0 takes in the window hits the global limit measured from t0.
    register(&bus, &["reqe"]).await;
    let err = bus
        .take_key_package(&name("alice"), &name("reqe"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::RateLimited {
            retry_after_ms: 45_000,
        }
    );
}

/// Inviting enforces `members + invited < MAX_ROOM_MEMBERS`, allows re-inviting
/// an existing invitee at the cap, and caps an invitee's `invited_to` list at
/// `MAX_ROOMS_PER_AGENT`.
#[tokio::test]
async fn signed_invite_enforces_room_member_cap_and_agent_invite_list_cap() {
    let (_d, bus) = fresh_bus("invcap");
    let (alice, _bob) = alice_and_bob(&bus).await;

    // 2 members (alice, bob) + (MAX_ROOM_MEMBERS - 2) invitees fills the room to 128.
    let mut counter = 3u64;
    let mut first_invitee: Option<(String, PublicKey)> = None;
    for i in 0..(MAX_ROOM_MEMBERS - 2) {
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&(i as u64 + 500).to_le_bytes());
        let who = format!("inv{i}x");
        let kp = enroll_dyn(&bus, &who, seed).await;
        if first_invitee.is_none() {
            first_invitee = Some((who.clone(), kp.public()));
        }
        alice
            .do_op(
                &bus,
                "ops",
                counter,
                SignedOp::Invite {
                    invitee: who,
                    invitee_key: kp.public(),
                },
            )
            .await
            .unwrap();
        counter += 1;
    }

    // Re-inviting an already-invited agent succeeds even when the room is at capacity.
    let (already_name, already_key) = first_invitee.unwrap();
    alice
        .do_op(
            &bus,
            "ops",
            counter,
            SignedOp::Invite {
                invitee: already_name,
                invitee_key: already_key,
            },
        )
        .await
        .unwrap();
    counter += 1;

    // A brand-new invitee beyond MAX_ROOM_MEMBERS fails room_full.
    let extra_kp = enroll_dyn(&bus, "invoverx", [0xee; 32]).await;
    let err = alice
        .do_op(
            &bus,
            "ops",
            counter,
            SignedOp::Invite {
                invitee: "invoverx".into(),
                invitee_key: extra_kp.public(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_full");

    // Inviting a fresh agent to MAX_ROOMS_PER_AGENT + 1 private signed rooms
    // lists 1 after the first invite and caps `list_rooms` at MAX_ROOMS_PER_AGENT.
    let carol = Actor::new("carol", 7);
    carol.join_roster(&bus).await;
    for i in 0..=MAX_ROOMS_PER_AGENT {
        let rname = format!("priv{i}x");
        let owner = format!("own{i}x");
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&(i as u64 + 2_000).to_le_bytes());
        let kp = enroll_dyn(&bus, &owner, seed).await;
        bus.signed_op(dyn_req(&owner, &kp, &rname, 1, create_op()))
            .await
            .unwrap();
        bus.signed_op(dyn_req(
            &owner,
            &kp,
            &rname,
            2,
            SignedOp::Invite {
                invitee: "carol".into(),
                invitee_key: carol.keys.public(),
            },
        ))
        .await
        .unwrap();
        if i == 0 {
            assert_eq!(bus.list_rooms(&name("carol")).await.unwrap().rooms.len(), 1);
        }
    }
    let listing = bus.list_rooms(&name("carol")).await.unwrap();
    assert_eq!(listing.rooms.len(), MAX_ROOMS_PER_AGENT);
    assert!(listing.next.is_none());
}

/// A member of a plain room calling signed join gets `room_not_found`, and a
/// stranger presenting a forged invite token to a paused room gets
/// `room_not_found` rather than `room_paused`.
#[tokio::test]
async fn plain_room_signed_join_and_paused_forged_redeem_hide_room_state() {
    let (_d, bus) = fresh_bus("hide");
    let (alice, _bob) = alice_and_bob(&bus).await;
    let eve = Actor::new("eve", 9);
    eve.join_roster(&bus).await;

    // Member of a plain room calling signed join gets room_not_found (not invalid_signature).
    bus.create_room(&name("alice"), &room("plainroom"), false, None)
        .await
        .unwrap();
    let err = alice
        .do_op(&bus, "plainroom", 1, SignedOp::Join)
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_not_found");

    // Pause `ops`, then have eve redeem an invite forged by eve (non-admin).
    alice.do_op(&bus, "ops", 3, SignedOp::Pause).await.unwrap();
    let forged = Invite {
        room: "ops".into(),
        issuer: "eve".into(),
        issuer_key: eve.keys.public(),
        id: [7u8; 16],
        audience: None,
        expires_ms: None,
        home: None,
    }
    .sign(&eve.keys);
    let err = eve
        .do_op(
            &bus,
            "ops",
            1,
            SignedOp::Redeem {
                token: Box::new(forged),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "room_not_found");
}

/// Leaving, deleting, or being removed from one signed room removes only that
/// room from the member's room list and keeps other rooms intact.
#[tokio::test]
async fn leave_delete_and_remove_preserve_other_signed_rooms() {
    let (_d, bus) = fresh_bus("multiroom");
    let (alice, bob) = alice_and_bob(&bus).await;
    let join_second = |r: &'static str, ac: u64, bc: u64| {
        let bus = bus.clone();
        async move {
            let a = Actor::new("alice", 1);
            let b = Actor::new("bob", 2);
            a.do_op(&bus, r, ac, create_op()).await.unwrap();
            a.do_op(&bus, r, ac + 1, a.invite_op(&b)).await.unwrap();
            b.do_op(&bus, r, bc, SignedOp::Join).await.unwrap();
        }
    };
    join_second("keep", 1, 1).await;
    join_second("todel", 1, 1).await;
    join_second("tokick", 1, 1).await;

    // 1. Bob leaves `ops`: `keep` still delivers to Bob.
    bob.do_op(&bus, "ops", 2, SignedOp::Leave).await.unwrap();
    alice.say(&bus, "keep", 3, "after leave").await.unwrap();
    assert_eq!(pull_bodies(&bus, "bob").await.len(), 1);

    // 2. Alice deletes `todel`: `keep` still delivers to Bob.
    alice
        .do_op(&bus, "todel", 3, SignedOp::DeleteRoom)
        .await
        .unwrap();
    alice.say(&bus, "keep", 4, "after delete").await.unwrap();
    assert_eq!(pull_bodies(&bus, "bob").await.len(), 1);

    // 3. Alice removes Bob from `tokick`: `keep` still delivers to Bob.
    alice
        .do_op(
            &bus,
            "tokick",
            3,
            SignedOp::Remove {
                target: "bob".into(),
            },
        )
        .await
        .unwrap();
    alice.say(&bus, "keep", 5, "after kick").await.unwrap();
    assert_eq!(pull_bodies(&bus, "bob").await.len(), 1);

    let listed: Vec<String> = bus
        .list_rooms(&name("bob"))
        .await
        .unwrap()
        .rooms
        .into_iter()
        .map(|r| r.room)
        .collect();
    assert_eq!(listed, ["keep"]);
}

/// Welcome storage accepts exact `MAX_WELCOME_BYTES` (64 KiB) up to the exact
/// room cap (1 MiB across 16 invitees), lets an existing invitee's Welcome be
/// replaced at the cap, and refuses a 17th invitee that pushes total over 1 MiB.
#[tokio::test]
async fn signed_welcome_size_and_room_total_caps_are_exact() {
    let (_d, bus) = fresh_bus("welcap");
    let alice = Actor::new("alice", 1);
    alice.join_roster(&bus).await;
    alice.do_op(&bus, "ops", 1, create_op()).await.unwrap();

    let mut counter = 2u64;
    let max_blob = vec![0x5au8; MAX_WELCOME_BYTES];
    // 16 * 64 KiB == 1 MiB == MAX_ROOM_WELCOME_BYTES.
    for i in 0..16 {
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&(i as u64 + 700).to_le_bytes());
        let who = format!("wel{i}x");
        let kp = enroll_dyn(&bus, &who, seed).await;
        alice
            .do_op(
                &bus,
                "ops",
                counter,
                SignedOp::Invite {
                    invitee: who.clone(),
                    invitee_key: kp.public(),
                },
            )
            .await
            .unwrap();
        counter += 1;
        alice
            .do_op(
                &bus,
                "ops",
                counter,
                SignedOp::Welcome {
                    target: who,
                    welcome: max_blob.clone(),
                },
            )
            .await
            .unwrap();
        counter += 1;
    }

    // Replacing an existing invitee's Welcome at the 1 MiB cap succeeds.
    alice
        .do_op(
            &bus,
            "ops",
            counter,
            SignedOp::Welcome {
                target: "wel0x".into(),
                welcome: max_blob,
            },
        )
        .await
        .unwrap();
    counter += 1;

    // A 17th invitee with even 1 byte pushes total to 1 MiB + 1 and fails invalid_body.
    let over_kp = enroll_dyn(&bus, "weloverx", [0xdd; 32]).await;
    alice
        .do_op(
            &bus,
            "ops",
            counter,
            SignedOp::Invite {
                invitee: "weloverx".into(),
                invitee_key: over_kp.public(),
            },
        )
        .await
        .unwrap();
    counter += 1;
    let err = alice
        .do_op(
            &bus,
            "ops",
            counter,
            SignedOp::Welcome {
                target: "weloverx".into(),
                welcome: vec![1],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "invalid_body");
}
