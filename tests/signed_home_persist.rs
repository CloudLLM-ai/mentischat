//! What a daemon stored from v2 signed payloads is read back after a restart,
//! including after its `home.key` was replaced: the home ids it has used are
//! kept in `homes.log`, so key bindings and rooms are not dropped.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedRequest};
use mentischat::signed::{register_key_payload_for, Binding, HomeId, Keypair, SignedOp};

const A: HomeId = HomeId::from_bytes_const([0xa1; 32]);
const B: HomeId = HomeId::from_bytes_const([0xb2; 32]);

/// Alice is registered, keyed and founds a signed room, all signed for `A`;
/// the bus is closed so its state is saved under `dir`.
async fn first_run(dir: &std::path::Path, alice: &Keypair) {
    let bus = Bus::new(dir)
        .unwrap()
        .with_signatures_required()
        .with_home(A);
    register(&bus, &["alice"]).await;
    let proof = alice.sign(&register_key_payload_for(
        Binding::V2(A),
        "alice",
        &alice.public(),
    ));
    bus.register_key(&name("alice"), alice.public(), &proof)
        .await
        .unwrap();
    let op = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let signature = alice.sign(&op.payload_for(Binding::V2(A), "den", "alice", 1));
    bus.signed_op(SignedRequest {
        agent: name("alice"),
        room: room("den"),
        counter: 1,
        signature,
        op,
    })
    .await
    .unwrap();
    bus.close().await;
}

/// The saved key binding and room come back for the same home, and for a
/// replacement home that has `A` in its `homes.log`.
#[tokio::test]
async fn test_v2_state_survives_a_restart_and_a_replaced_home_key() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let alice = Keypair::from_seed([7; 32]);
    first_run(&data, &alice).await;

    for home in [A, B] {
        let bus = Bus::new(&data).unwrap().with_home(home);
        let bound = bus.agent_key(&name("alice")).await.unwrap();
        assert_eq!(
            bound.map(|b| b.public_key),
            Some(alice.public().to_hex()),
            "key binding kept under {home}"
        );
        assert!(
            matches!(bus.room_signed(&room("den")), Ok(Some(true))),
            "room kept under {home}"
        );
        // Rewrite the snapshot so the next round reads what this one wrote.
        bus.close().await;
    }
    assert_eq!(mentischat::home::known_homes(&data), vec![A, B]);
}

/// Without the earlier home in `homes.log` a v2 binding does not verify, so it
/// is dropped (the check is real, not skipped).
#[tokio::test]
async fn test_v2_state_is_dropped_when_its_home_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    first_run(&data, &Keypair::from_seed([7; 32])).await;
    std::fs::remove_file(data.join(mentischat::home::HOMES_LOG_FILE)).unwrap();
    let bus = Bus::new(&data).unwrap().with_home(B);
    assert!(!matches!(bus.agent_key(&name("alice")).await, Ok(Some(_))));
}
