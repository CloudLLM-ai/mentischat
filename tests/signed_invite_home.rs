//! v2 invites (`mci2.`) name the home (server) they are for inside the
//! issuer's signature; v1 invites (`mci1.`) still work.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedRequest};
use mentischat::invite::{random_id, Invite, SignedInvite};
use mentischat::signed::{register_key_payload_for, Binding, HomeId, Keypair, SignedOp};

const A: HomeId = HomeId::from_bytes_const([0xa1; 32]);
const B: HomeId = HomeId::from_bytes_const([0xb2; 32]);

fn invite(keys: &Keypair, home: Option<HomeId>) -> SignedInvite {
    Invite {
        room: "den".into(),
        issuer: "alice".into(),
        issuer_key: keys.public(),
        id: random_id().unwrap(),
        audience: None,
        expires_ms: None,
        home,
    }
    .sign(keys)
}

/// A v2 invite has the `mci2.` text and round-trips with its home; a v1
/// invite keeps `mci1.`; the prefix and the version byte must agree; and the
/// home is inside the signature.
#[test]
fn test_v2_invite_text_roundtrip_and_signature_covers_the_home() {
    let keys = Keypair::from_seed([1; 32]);
    let v2 = invite(&keys, Some(A));
    let text = v2.to_token();
    assert!(text.starts_with("mci2."));
    let back: SignedInvite = text.parse().unwrap();
    assert_eq!(back, v2);
    assert!(back.verify().is_ok());
    let v1 = invite(&keys, None);
    assert!(v1.to_token().starts_with("mci1."));
    assert_eq!(v1.to_token().parse::<SignedInvite>().unwrap(), v1);
    // Another prefix on the same bytes is refused.
    let swapped = text.replacen("mci2.", "mci1.", 1);
    assert!(swapped.parse::<SignedInvite>().is_err());
    // Naming another home under the same signature fails to verify.
    let mut forged = v2.clone();
    forged.invite.home = Some(B);
    assert!(forged.verify().is_err());
    // A v1 signature does not become a v2 invite.
    let mut upgraded = v1;
    upgraded.invite.home = Some(A);
    assert!(upgraded.verify().is_err());
}

async fn daemon(
    tag: &str,
    home: HomeId,
    alice: &Keypair,
    bob: &Keypair,
) -> (tempfile::TempDir, Bus) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(&dir.path().join(tag))
        .unwrap()
        .with_signatures_required()
        .with_home(home);
    register(&bus, &["alice", "bob"]).await;
    for (who, k) in [("alice", alice), ("bob", bob)] {
        let sig = k.sign(&register_key_payload_for(
            Binding::V2(home),
            who,
            &k.public(),
        ));
        bus.register_key(&name(who), k.public(), &sig)
            .await
            .unwrap();
    }
    let op = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    let signature = alice.sign(&op.payload_for(Binding::V2(home), "den", "alice", 1));
    bus.signed_op(SignedRequest {
        agent: name("alice"),
        room: room("den"),
        counter: 1,
        op,
        signature,
    })
    .await
    .unwrap();
    (dir, bus)
}

/// An invite made for daemon A is refused by daemon B (same room, same admin
/// key) with `invalid_invite` / `other_server`, and admits at A; a v1 invite
/// still admits.
#[tokio::test]
async fn test_an_invite_for_another_home_is_refused() {
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    let (_da, a) = daemon("a", A, &alice, &bob).await;
    let (_db, b) = daemon("b", B, &alice, &bob).await;
    let token = invite(&alice, Some(A));
    let op = SignedOp::Redeem {
        token: Box::new(token),
    };
    let sign =
        |home: HomeId, op: &SignedOp| bob.sign(&op.payload_for(Binding::V2(home), "den", "bob", 1));
    let at_b = b
        .signed_op(SignedRequest {
            agent: name("bob"),
            room: room("den"),
            counter: 1,
            signature: sign(B, &op),
            op: op.clone(),
        })
        .await
        .map(drop)
        .expect_err("refused");
    assert_eq!(at_b.code(), "invalid_invite");
    assert_eq!(at_b.to_json()["reason"], "other_server");
    a.signed_op(SignedRequest {
        agent: name("bob"),
        room: room("den"),
        counter: 1,
        signature: sign(A, &op),
        op,
    })
    .await
    .unwrap();

    let (_dc, c) = daemon("c", A, &alice, &bob).await;
    let v1 = SignedOp::Redeem {
        token: Box::new(invite(&alice, None)),
    };
    c.signed_op(SignedRequest {
        agent: name("bob"),
        room: room("den"),
        counter: 1,
        signature: sign(A, &v1),
        op: v1,
    })
    .await
    .unwrap();
}
