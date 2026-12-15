//! SQLite write failures on required mutations are caller-visible, move the
//! persistence health, reconcile on recovery and leave restarts consistent.

mod common;

use common::{name, room};
use mentischat::bus::{Bus, PersistenceStatus, StoreFault, STORE_FILE};
use mentischat::errors::MailboxError;

const FAULTS: [StoreFault; 3] = [StoreFault::Busy, StoreFault::DiskFull, StoreFault::Write];

fn open(data: &std::path::Path) -> Bus {
    Bus::new(data)
        .unwrap()
        .with_store(&data.join(STORE_FILE))
        .unwrap()
}

/// A failed room create reports the failure, leaves no room behind and a
/// retry after recovery succeeds instead of hitting `room_exists`.
#[tokio::test]
async fn a_failed_create_is_reported_rolled_back_and_safe_to_retry() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        let bus = open(dir.path());
        bus.register(&name("Orion")).await.unwrap();
        assert_eq!(bus.persistence_health().status, PersistenceStatus::Healthy);

        bus.inject_store_fault(Some(fault));
        let err = bus
            .create_room(&name("Orion"), &room("lab"), false, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, MailboxError::StorageUnavailable { .. }),
            "{fault:?}: {err:?}"
        );
        assert!(bus
            .list_rooms(&name("Orion"))
            .await
            .unwrap()
            .rooms
            .is_empty());
        let health = bus.persistence_health();
        assert_eq!(health.status, PersistenceStatus::Degraded, "{fault:?}");
        assert_eq!(health.last_failure, Some(fault));

        bus.inject_store_fault(None);
        bus.create_room(&name("Orion"), &room("lab"), false, None)
            .await
            .unwrap();
        assert_eq!(bus.persistence_health().status, PersistenceStatus::Healthy);
    }
}

/// An update that cannot be saved stays applied in memory, degrades health,
/// and reconciling after recovery writes it so a restart sees it.
#[tokio::test]
async fn a_failed_update_degrades_health_and_reconciles_to_restart() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        {
            let bus = open(dir.path());
            bus.register(&name("Orion")).await.unwrap();
            bus.register(&name("Agy")).await.unwrap();
            bus.create_room(&name("Orion"), &room("lab"), false, None)
                .await
                .unwrap();

            bus.inject_store_fault(Some(fault));
            bus.join_room(&name("Agy"), &room("lab")).await.unwrap();
            let degraded = bus.persistence_health();
            assert_eq!(degraded.status, PersistenceStatus::Degraded, "{fault:?}");
            assert!(degraded.dirty_entities >= 1);
            assert!(degraded.failed_writes >= 1);
            // Still failing: reconcile cannot clear it.
            assert_eq!(
                bus.reconcile_persistence().status,
                PersistenceStatus::Degraded
            );

            bus.inject_store_fault(None);
            let healed = bus.reconcile_persistence();
            assert_eq!(healed.status, PersistenceStatus::Healthy, "{fault:?}");
            assert_eq!(healed.dirty_entities, 0);
            bus.close().await;
        }
        let bus = open(dir.path());
        let rooms = bus.list_rooms(&name("Agy")).await.unwrap();
        assert!(rooms.rooms.iter().any(|r| r.room == "lab"), "{fault:?}");
    }
}

/// A failed delete is reconciled too: the room does not come back at restart
/// once the store recovers.
#[tokio::test]
async fn a_failed_delete_reconciles_and_the_room_stays_gone() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        {
            let bus = open(dir.path());
            bus.register(&name("Orion")).await.unwrap();
            bus.create_room(&name("Orion"), &room("lab"), false, None)
                .await
                .unwrap();
            bus.inject_store_fault(Some(fault));
            bus.leave_room(&name("Orion"), &room("lab")).await.unwrap();
            assert_eq!(
                bus.persistence_health().status,
                PersistenceStatus::Degraded,
                "{fault:?}"
            );
            bus.inject_store_fault(None);
            assert_eq!(
                bus.reconcile_persistence().status,
                PersistenceStatus::Healthy
            );
            bus.close().await;
        }
        let bus = open(dir.path());
        assert!(bus
            .list_rooms(&name("Orion"))
            .await
            .unwrap()
            .rooms
            .is_empty());
    }
}

/// A later successful write of the same entity also clears its failure, with
/// no explicit reconcile.
#[tokio::test]
async fn a_later_successful_write_heals_the_entity() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Orion")).await.unwrap();
    bus.create_room(&name("Orion"), &room("lab"), false, None)
        .await
        .unwrap();
    bus.inject_store_fault(Some(StoreFault::Busy));
    bus.register(&name("Agy")).await.unwrap();
    assert_eq!(bus.persistence_health().status, PersistenceStatus::Degraded);
    bus.inject_store_fault(None);
    bus.leave_room(&name("Orion"), &room("lab")).await.unwrap();
    // Agy's row is still pending, so one reconcile is needed for it alone.
    assert_eq!(
        bus.reconcile_persistence().status,
        PersistenceStatus::Healthy
    );
}

/// Optional telemetry failures are counted apart and never degrade readiness.
#[tokio::test]
async fn telemetry_failures_are_counted_without_degrading_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Orion")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::DiskFull));
    bus.flush_stats();
    let health = bus.persistence_health();
    assert_eq!(health.status, PersistenceStatus::Healthy);
    assert!(health.telemetry_failures >= 1);
    assert_eq!(health.failed_writes, 0);
}

/// The error and health text carry the failure class only.
#[tokio::test]
async fn failure_reports_do_not_leak_names_or_paths() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Orion")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    let err = bus
        .create_room(&name("Orion"), &room("secret-lab"), true, None)
        .await
        .unwrap_err();
    let body = err.to_json().to_string();
    assert!(
        !body.contains("secret-lab") && !body.contains("Orion"),
        "{body}"
    );
    assert!(!body.contains(dir.path().to_str().unwrap()), "{body}");
    assert_eq!(err.code(), "storage_unavailable");
}

/// `/health` stays `ok` but reports `ready: false` and the failure class
/// while a required write is pending, and `ready: true` once reconciled.
#[tokio::test]
async fn health_endpoint_reports_degraded_readiness() {
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let bus = std::sync::Arc::new(open(dir.path()));
    bus.register(&name("Orion")).await.unwrap();
    let app = mentischat::rest::router(bus.clone());
    let get = |app: axum::Router| async move {
        let req = http::Request::builder()
            .uri("/health")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };

    assert_eq!(get(app.clone()).await["ready"], true);
    bus.inject_store_fault(Some(StoreFault::DiskFull));
    bus.register(&name("Agy")).await.unwrap();
    let body = get(app.clone()).await;
    assert_eq!(body["ok"], true);
    assert_eq!(body["ready"], false);
    assert_eq!(body["persistence"]["status"], "degraded");
    assert_eq!(body["persistence"]["last_failure"], "disk_full");
    assert!(!body.to_string().contains("Agy"), "{body}");
    bus.inject_store_fault(None);
    bus.reconcile_persistence();
    assert_eq!(get(app).await["ready"], true);
}

/// The daemon's periodic store maintenance (`Bus::maintain_store`) reconciles
/// a failed write nothing touches again, so `/health` does not stay degraded
/// forever.
#[tokio::test]
async fn periodic_maintenance_heals_a_write_nothing_touches_again() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path());
    bus.register(&name("Orion")).await.unwrap();
    bus.register(&name("Agy")).await.unwrap();
    bus.create_room(&name("Orion"), &room("lab"), false, None)
        .await
        .unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    bus.join_room(&name("Agy"), &room("lab")).await.unwrap();
    assert_eq!(bus.persistence_health().status, PersistenceStatus::Degraded);
    // Still failing: maintenance leaves it degraded.
    assert_eq!(bus.maintain_store().status, PersistenceStatus::Degraded);
    bus.inject_store_fault(None);
    assert_eq!(bus.maintain_store().status, PersistenceStatus::Healthy);
}

// ---- caller-visible persistence (#43): `persisted: false` on success replies

use mentischat::signed::{register_key_payload, Keypair, SignedOp};
use mentischat::{signed_api, tools};
use serde_json::{json, Value};

fn not_stored(v: &Value) -> bool {
    v.get("persisted") == Some(&json!(false))
}

/// Bind `keys` to `agent` so it can sign room operations.
async fn bind(bus: &Bus, agent: &str, seed: u8) -> Keypair {
    let keys = Keypair::from_seed([seed; 32]);
    let sig = keys.sign(&register_key_payload(agent, &keys.public()));
    bus.register_key(&name(agent), keys.public(), &sig)
        .await
        .unwrap();
    keys
}

/// A signed-op request body, signed by `keys`.
fn signed(
    keys: &Keypair,
    agent: &str,
    room: &str,
    op: &str,
    counter: u64,
    parsed: &SignedOp,
) -> Value {
    let mut body = json!({
        "agent": agent, "room": room, "op": op, "counter": counter,
        "signature": keys.sign(&parsed.payload(room, agent, counter)).to_hex(),
    });
    if let SignedOp::Create {
        description,
        public,
    } = parsed
    {
        body["description"] = json!(description);
        body["public"] = json!(public);
    }
    body
}

/// A required write that fails after a register, join or leave leaves the
/// change applied and says so: the success reply carries `persisted: false`
/// for every fault class, and the field is absent once the store recovers.
#[tokio::test]
async fn unsigned_updates_and_deletes_report_persisted_false() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        let bus = open(dir.path());
        bus.register(&name("Orion")).await.unwrap();
        bus.register(&name("Agy")).await.unwrap();
        let made = tools::create_room(&bus, &json!({"agent": "Orion", "room": "lab"}))
            .await
            .unwrap();
        assert!(made.get("persisted").is_none(), "{fault:?}: {made}");

        bus.inject_store_fault(Some(fault));
        let joined = tools::join_room(&bus, &json!({"agent": "Agy", "room": "lab"}))
            .await
            .unwrap();
        assert!(not_stored(&joined), "{fault:?}: {joined}");
        let reg = tools::register_agent(&bus, &json!({"agent": "Zed"}))
            .await
            .unwrap();
        assert!(not_stored(&reg), "{fault:?}: {reg}");
        let left = tools::leave_room(&bus, &json!({"agent": "Agy", "room": "lab"}))
            .await
            .unwrap();
        assert!(not_stored(&left), "{fault:?}: {left}");
        let gone = tools::deregister(&bus, &json!({"agent": "Zed"}))
            .await
            .unwrap();
        assert!(not_stored(&gone), "{fault:?}: {gone}");
        // The unsigned create is refused outright, as before.
        let refused = tools::create_room(&bus, &json!({"agent": "Orion", "room": "lab2"})).await;
        assert!(refused.is_err(), "{fault:?}");

        bus.inject_store_fault(None);
        bus.reconcile_persistence();
        let again = tools::join_room(&bus, &json!({"agent": "Agy", "room": "lab"}))
            .await
            .unwrap();
        assert!(again.get("persisted").is_none(), "{fault:?}: {again}");
    }
}

/// The same for signed room operations: create, update (invite, join) and
/// delete (leave) succeed, are applied, and report `persisted: false` while
/// the write fails, one and many at a time.
#[tokio::test]
async fn signed_creates_updates_and_deletes_report_persisted_false() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        let bus = open(dir.path());
        bus.register(&name("Orion")).await.unwrap();
        bus.register(&name("Agy")).await.unwrap();
        let (ko, ka) = (bind(&bus, "Orion", 1).await, bind(&bus, "Agy", 2).await);

        bus.inject_store_fault(Some(fault));
        let create = SignedOp::Create {
            description: "d".into(),
            public: true,
        };
        let made = signed_api::signed_op(&bus, &signed(&ko, "Orion", "lab", "create", 1, &create))
            .await
            .unwrap();
        assert!(not_stored(&made), "{fault:?}: {made}");
        let join =
            signed_api::signed_op(&bus, &signed(&ka, "Agy", "lab", "join", 1, &SignedOp::Join))
                .await
                .unwrap();
        assert!(not_stored(&join), "{fault:?}: {join}");
        let leave = signed_api::signed_ops(
            &bus,
            &[signed(&ka, "Agy", "lab", "leave", 2, &SignedOp::Leave)],
        )
        .await
        .unwrap();
        assert!(not_stored(&leave[0]), "{fault:?}: {leave}");

        bus.inject_store_fault(None);
        bus.reconcile_persistence();
        let rejoin =
            signed_api::signed_op(&bus, &signed(&ka, "Agy", "lab", "join", 3, &SignedOp::Join))
                .await
                .unwrap();
        assert!(rejoin.get("persisted").is_none(), "{fault:?}: {rejoin}");
    }
}
