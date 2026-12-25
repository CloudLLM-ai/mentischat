//! A key registry that cannot be written: the operator's Delete and an
//! ordinary signed deregistration both fail `storage_unavailable`, change
//! nothing (the agent stays registered and bound, its proof counter is not
//! spent) and succeed when repeated once the registry works. Needs the
//! `test-faults` feature (`cargo test --all-features`).
#![cfg(feature = "test-faults")]

mod common;

use std::path::Path;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::errors::{MailboxError, TakenReason};

/// A signed bus with a key registry under `dir` (and no store, so a reopened
/// bus starts with an empty roster and only the registry remembers names).
fn open(dir: &Path) -> Arc<Bus> {
    let (bus, _) = Bus::new(&dir.join("mail"))
        .unwrap()
        .with_signatures_required()
        .with_key_registry(&dir.join("keys.jsonl"))
        .unwrap();
    Arc::new(bus)
}

/// Whether a fresh bus over `dir` finds `Orion` reserved for a key.
async fn registry_binds_orion(dir: &Path) -> bool {
    let bus = open(dir);
    match bus.register(&common::name("Orion")).await {
        Ok(_) => false,
        Err(MailboxError::NameTaken {
            reason: TakenReason::Bound { .. },
            ..
        }) => true,
        Err(other) => panic!("unexpected {other:?}"),
    }
}

/// Orion, registered and bound to a key made from `seed`.
async fn orion_bound(bus: &Bus, seed: u8) -> mentischat::signed::Keypair {
    bus.register(&common::name("Orion")).await.unwrap();
    common::bind_key(bus, "Orion", seed).await
}

/// Delete with an unwritable registry fails, changes nothing, and can be
/// repeated once the registry works.
#[tokio::test]
async fn test_delete_fails_when_the_key_release_cannot_be_written_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    let orion = common::name("Orion");
    orion_bound(&bus, 6).await;
    bus.inject_key_registry_fault(true);
    let err = bus.operator_deregister(&orion, true).await.unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    assert!(bus.whois(&orion).await.unwrap().public_key.is_some());
    bus.inject_key_registry_fault(false);
    bus.operator_deregister(&orion, true).await.expect("retry");
    assert!(bus.register(&orion).await.is_ok(), "the name is free now");
}

/// A signed deregistration whose registry release fails is refused, not
/// reported as done: the roster entry and the binding stay (also in the
/// registry a reopened bus reads), the proof's counter is not spent, and the
/// same signed request succeeds once the registry works, after which the
/// name is held for its key.
#[tokio::test]
async fn test_signed_deregister_fails_when_the_key_release_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    let orion = common::name("Orion");
    let keys = orion_bound(&bus, 7).await;
    bus.inject_key_registry_fault(true);
    let proof = || Some(common::deregister_proof(&keys, "Orion", 20));
    let err = bus.deregister_with(&orion, proof()).await.unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    assert!(
        bus.whois(&orion).await.unwrap().public_key.is_some(),
        "still registered and bound"
    );
    // No clean stop: the next bus starts with an empty roster.
    drop(bus);
    assert!(registry_binds_orion(dir.path()).await, "the binding stayed");

    let bus = open(dir.path());
    bus.register_with(&orion, common::proven_reclaim(&keys, "Orion", 6))
        .await
        .expect("the owner takes its name back");
    bus.inject_key_registry_fault(true);
    let err = bus.deregister_with(&orion, proof()).await.unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    bus.inject_key_registry_fault(false);
    bus.deregister_with(&orion, proof())
        .await
        .expect("the same proof works on retry: its counter was not spent");
    assert!(
        bus.register_with(&orion, common::proven_reclaim(&keys, "Orion", 25))
            .await
            .is_ok(),
        "held for its key"
    );
}
