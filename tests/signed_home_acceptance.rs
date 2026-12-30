//! A request signed for one daemon is refused by another that binds the same
//! name to the same key: v2 signed payloads bind every signature to the
//! destination home (server) identity. Two buses stand for two daemons.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedRequest};
use mentischat::errors::MailboxError;
use mentischat::home::Origin;
use mentischat::signed::{
    direct_payload_for, register_key_payload_for, Binding, HomeId, Keypair, SignedOp,
};

const A: HomeId = HomeId::from_bytes_const([0xa1; 32]);
const B: HomeId = HomeId::from_bytes_const([0xb2; 32]);

fn keys(seed: u8) -> Keypair {
    Keypair::from_seed([seed; 32])
}

/// A daemon with home `home` and v1 over the remote listener on or off, with
/// `vega` and `orion` registered and keyed (each key bound as v2 for `home`).
async fn daemon(
    tag: &str,
    home: HomeId,
    accept_v1_remote: bool,
) -> (tempfile::TempDir, Bus, Keypair, Keypair) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(&dir.path().join(tag))
        .unwrap()
        .with_signatures_required()
        .with_home(home)
        .with_accept_v1_remote(accept_v1_remote);
    let (vega, orion) = (keys(1), keys(2));
    register(&bus, &["vega", "orion"]).await;
    for (who, k) in [("vega", &vega), ("orion", &orion)] {
        let sig = k.sign(&register_key_payload_for(
            Binding::V2(home),
            who,
            &k.public(),
        ));
        bus.register_key(&name(who), k.public(), &sig)
            .await
            .unwrap();
    }
    (dir, bus, vega, orion)
}

fn request(who: &str, k: &Keypair, binding: Binding, counter: u64, op: SignedOp) -> SignedRequest {
    SignedRequest {
        agent: name(who),
        room: room("den"),
        counter,
        signature: k.sign(&op.payload_for(binding, "den", who, counter)),
        op,
    }
}

fn code<T>(r: Result<T, MailboxError>) -> &'static str {
    r.map(drop).expect_err("must be refused").code()
}

/// A signed join, a signed room send and a signed direct message made for
/// daemon A are refused by daemon B, which holds the same name and key and a
/// lower watermark, whatever the origin or the v1 setting.
#[tokio::test]
async fn requests_signed_for_another_home_are_refused() {
    let (_da, a, vega_a, orion_a) = daemon("a", A, false).await;
    let (_db, b, vega_b, orion_b) = daemon("b", B, false).await;
    assert_eq!(vega_a.public(), vega_b.public());
    let create = request(
        "vega",
        &vega_a,
        Binding::V2(A),
        1,
        SignedOp::Create {
            description: String::new(),
            public: true,
        },
    );
    a.signed_op(create).await.unwrap();
    let create_b = request(
        "vega",
        &vega_b,
        Binding::V2(B),
        1,
        SignedOp::Create {
            description: String::new(),
            public: true,
        },
    );
    b.signed_op(create_b).await.unwrap();

    let join = request("orion", &orion_a, Binding::V2(A), 1, SignedOp::Join);
    let send = request(
        "vega",
        &vega_a,
        Binding::V2(A),
        2,
        SignedOp::Send { body: "hi".into() },
    );
    let direct_sig = vega_a.sign(&direct_payload_for(
        Binding::V2(A),
        "vega",
        "orion",
        3,
        "hello",
    ));
    // Daemon A accepts them.
    a.signed_op(join.clone()).await.unwrap();
    a.signed_op(send.clone()).await.unwrap();
    a.send_signed(
        &name("vega"),
        &name("orion"),
        "hello".into(),
        3,
        &direct_sig,
    )
    .await
    .unwrap();
    // The exact same requests at B, from either origin.
    for origin in [Origin::Local, Origin::Remote] {
        assert_eq!(
            code(origin.scope(b.signed_op(join.clone())).await),
            "invalid_signature"
        );
        assert_eq!(
            code(origin.scope(b.signed_op(send.clone())).await),
            "invalid_signature"
        );
        let (from, to) = (name("vega"), name("orion"));
        let direct = b.send_signed(&from, &to, "hello".into(), 3, &direct_sig);
        assert_eq!(code(origin.scope(direct).await), "invalid_signature");
    }
    let _ = orion_b;
}

/// v1 requests: accepted from a local caller, accepted remotely only while
/// the setting is on, and refused `signature_outdated` once it is off.
#[tokio::test]
async fn v1_requests_follow_the_remote_setting() {
    for (accept, remote_ok) in [(true, true), (false, false)] {
        let (_d, bus, vega, _orion) = daemon("v1", A, accept).await;
        let create = request(
            "vega",
            &vega,
            Binding::V1,
            1,
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        );
        bus.signed_op(create).await.unwrap(); // local: always
        let send = request(
            "vega",
            &vega,
            Binding::V1,
            2,
            SignedOp::Send { body: "x".into() },
        );
        let remote = Origin::Remote.scope(bus.signed_op(send)).await;
        if remote_ok {
            remote.unwrap();
        } else {
            assert_eq!(code(remote), "signature_outdated");
        }
    }
}

#[tokio::test]
async fn role_assignment_checks_home_and_caller_key() {
    use mentischat::bus::{AgentRole, KeyProof};
    use mentischat::signed::set_target_role_payload_for;
    let (_dir, bus, vega, orion) = daemon("roles", A, false).await;
    bus.operator_set_role(&name("vega"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    for (home, signer, expected) in [
        (B, &vega, Err("invalid_signature")),
        (A, &orion, Err("invalid_signature")),
        (A, &vega, Ok(())),
    ] {
        let payload = set_target_role_payload_for(Binding::V2(home), "vega", 1, "lead", "orion");
        let proof = KeyProof {
            counter: 1,
            signature: signer.sign(&payload),
        };
        let result = bus
            .set_role_for(
                &name("Vega"),
                Some(&name("Orion")),
                AgentRole::Lead,
                Some(proof),
            )
            .await;
        assert_eq!(result.map(drop).map_err(|e| e.code()), expected);
    }
}
