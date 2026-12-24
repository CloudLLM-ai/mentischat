//! The operator's Delete (remove the agent, unbind its key, drop the hold) is
//! one membership transition. These tests race it against the real owner
//! reclaiming the name and check that the live registration and the key
//! registry never disagree, also after the bus is closed and reopened with
//! SQLite persistence; and that a key registry that cannot be written makes
//! Delete fail loudly and leave everything as it was.

mod common;

use std::path::Path;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::errors::{MailboxError, TakenReason};
use mentischat::signed::Keypair;
use tokio::sync::Barrier;

/// A signed bus with SQLite persistence and a key registry under `dir`.
fn open(dir: &Path) -> Arc<Bus> {
    let (bus, _) = Bus::new(&dir.join("mail"))
        .unwrap()
        .with_store(&dir.join("mail.db"))
        .unwrap()
        .with_signatures_required()
        .with_key_registry(&dir.join("keys.jsonl"))
        .unwrap();
    Arc::new(bus)
}

/// Whether the key registry binds the name `Orion` right now, found by
/// taking the name off the roster (keeping its binding) and asking for it
/// without a proof: a bound name answers `Bound`, a merely held one `Held`.
/// Leaves the name off the roster and held.
async fn registry_binds_orion(bus: &Bus) -> bool {
    let orion = common::name("Orion");
    bus.operator_deregister(&orion, false).await.unwrap();
    match bus.register(&orion).await.unwrap_err() {
        MailboxError::NameTaken {
            reason: TakenReason::Bound { .. },
            ..
        } => true,
        MailboxError::NameTaken {
            reason: TakenReason::Held { .. },
            ..
        } => false,
        other => panic!("unexpected {other:?}"),
    }
}

/// Assert that the registry and the live registration of `Orion` agree, and
/// leave the name free (no registration, no binding, no hold).
async fn assert_agreement_and_reset(bus: &Bus) {
    let orion = common::name("Orion");
    let live_key = bus.whois(&orion).await.ok().map(|w| w.public_key);
    if let Some(key) = live_key {
        let bound = registry_binds_orion(bus).await;
        assert_eq!(
            key.is_some(),
            bound,
            "the live registration (key: {}) and the registry (bound: {bound}) disagree",
            key.is_some()
        );
    }
    // Free the name whatever is left (a no-op error if it is not registered).
    let _ = bus.operator_deregister(&orion, true).await;
    // Held names expire only with time: a Delete leaves no hold, but the
    // non-freeing probe above does, so clear it through a free removal of a
    // fresh registration.
    if bus.register(&orion).await.is_err() {
        let reclaimed = bus.register_with(&orion, common::reclaim()).await;
        assert!(reclaimed.is_ok(), "{reclaimed:?}");
        bus.operator_deregister(&orion, true).await.unwrap();
    } else {
        bus.operator_deregister(&orion, true).await.unwrap();
    }
}

/// Orion, registered and bound to a key, as it is before the operator acts.
async fn orion_bound(bus: &Bus, seed: u8) -> Keypair {
    bus.register(&common::name("Orion")).await.unwrap();
    common::bind_key(bus, "Orion", seed).await
}

/// Delete and the owner's reclaim released together from a barrier, many
/// times over, on several threads: whatever order they land in, the live
/// registration and the key registry agree afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_delete_racing_a_reclaim_leaves_registration_and_registry_in_agreement() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    for round in 0..150u64 {
        let keys = orion_bound(&bus, 2).await;
        let barrier = Arc::new(Barrier::new(2));
        let delete = {
            let (bus, barrier) = (bus.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                bus.operator_deregister(&common::name("Orion"), true).await
            })
        };
        let reclaim = {
            let (bus, barrier) = (bus.clone(), barrier.clone());
            let opts = common::proven_reclaim(&keys, "Orion", 10 + round);
            tokio::spawn(async move {
                barrier.wait().await;
                bus.register_with(&common::name("Orion"), opts).await
            })
        };
        delete.await.unwrap().ok();
        reclaim.await.unwrap().ok();
        assert_agreement_and_reset(&bus).await;
    }
}

/// The same race, then a clean stop and a reopen over the same SQLite store
/// and key registry: the restored state agrees too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_delete_racing_a_reclaim_agrees_after_reopening_with_persistence() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..20u64 {
        let bus = open(dir.path());
        let keys = orion_bound(&bus, 3).await;
        let barrier = Arc::new(Barrier::new(2));
        let delete = {
            let (bus, barrier) = (bus.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                bus.operator_deregister(&common::name("Orion"), true).await
            })
        };
        let reclaim = {
            let (bus, barrier) = (bus.clone(), barrier.clone());
            let opts = common::proven_reclaim(&keys, "Orion", 10 + round);
            tokio::spawn(async move {
                barrier.wait().await;
                bus.register_with(&common::name("Orion"), opts).await
            })
        };
        delete.await.unwrap().ok();
        reclaim.await.unwrap().ok();
        bus.close().await;
        drop(bus);
        let reopened = open(dir.path());
        assert_agreement_and_reset(&reopened).await;
        reopened.close().await;
    }
}

/// Delete in a known order: removal then reclaim gives a fresh, unbound
/// registration; reclaim then removal leaves a free name. Both agree.
#[tokio::test]
async fn test_delete_then_reclaim_and_reclaim_then_delete_both_agree() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    let orion = common::name("Orion");
    let keys = orion_bound(&bus, 4).await;
    bus.operator_deregister(&orion, true).await.unwrap();
    bus.register_with(&orion, common::proven_reclaim(&keys, "Orion", 50))
        .await
        .expect("the name is free, so the old owner registers it fresh");
    assert_eq!(bus.whois(&orion).await.unwrap().public_key, None);
    assert_agreement_and_reset(&bus).await;

    let keys = orion_bound(&bus, 5).await;
    bus.register_with(&orion, common::proven_reclaim(&keys, "Orion", 60))
        .await
        .expect("a live reclaim refreshes");
    bus.operator_deregister(&orion, true).await.unwrap();
    assert!(bus.whois(&orion).await.is_err());
    assert!(bus.register(&orion).await.is_ok(), "the name is free");
}

/// A key registry that cannot be written fails Delete with
/// `storage_unavailable`: the agent stays registered and bound, nothing is
/// held, and the same Delete succeeds once the registry works again.
#[tokio::test]
async fn test_delete_fails_when_the_key_release_cannot_be_written_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    let orion = common::name("Orion");
    orion_bound(&bus, 6).await;
    bus.inject_key_registry_fault(true);
    let err = bus.operator_deregister(&orion, true).await.unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    let still = bus.whois(&orion).await.expect("still registered");
    assert!(still.public_key.is_some(), "still bound");
    bus.inject_key_registry_fault(false);
    bus.operator_deregister(&orion, true).await.expect("retry");
    assert!(bus.register(&orion).await.is_ok(), "the name is free now");
}
