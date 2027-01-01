//! Restoring rooms that hold the operator's signed `adopt`: the list of
//! operator keys they need is validated strictly, made durable together with
//! the imported rooms, and a room that still fails verification is set aside,
//! never lost with the next save. (Second review of the operator feature.)

mod common;

use common::{name, register, room};
use mentischat::bus::SignedRequest;
use mentischat::bus::{Bus, Role, StoreError, STORE_FILE};
use mentischat::dashboard::operator::Operator;
use mentischat::signed::{hex_encode, register_key_payload, Keypair, SignedOp};

fn open(dir: &std::path::Path) -> Result<Bus, StoreError> {
    Bus::new(dir).unwrap().with_store(&dir.join(STORE_FILE))
}

fn operator() -> (tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{}\n", hex_encode(&[9; 32]))).unwrap();
    std::fs::set_permissions(&seed, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    (dir, op)
}

/// A store-less bus with alice's room `lobby` and the operator seated in it,
/// as a legacy `snapshot.json` (which carries the list of operator keys).
async fn legacy_snapshot_with_an_adopted_room() -> Vec<u8> {
    let (_d, bus) = common::fresh_bus("restore-legacy");
    register(&bus, &["alice"]).await;
    let alice = Keypair::from_seed([1; 32]);
    let key = alice.public();
    let sig = alice.sign(&register_key_payload("alice", &key));
    bus.register_key(&name("alice"), key, &sig).await.unwrap();
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let signature = alice.sign(&create.payload("lobby", "alice", 1));
    bus.signed_op(SignedRequest {
        agent: name("alice"),
        room: room("lobby"),
        counter: 1,
        op: create,
        signature,
    })
    .await
    .unwrap();
    let (_k, op) = operator();
    op.present(&bus).await.unwrap();
    assert_eq!(op.adopt_pending(&bus).await.unwrap(), 0, "already seated");
    bus.snapshot_bytes()
}

async fn boss_is_seated_in_lobby(bus: &Bus) -> bool {
    let info = bus
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .unwrap();
    info.members.iter().any(|m| {
        m.agent == "Boss" && matches!(m.role, Role::Operator | Role::Admin | Role::Participant)
    })
}

fn meta_keys(dir: &std::path::Path) -> String {
    rusqlite::Connection::open(dir.join(STORE_FILE))
        .unwrap()
        .query_row(
            "SELECT value FROM meta WHERE key = 'operator_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// Importing a legacy snapshot saves its operator keys with the rooms, so a
/// crash straight after the import (no clean stop) still verifies the
/// operator's `adopt`, and so does every later restart.
#[tokio::test]
async fn test_an_import_makes_the_operator_keys_durable_with_the_rooms() {
    let bytes = legacy_snapshot_with_an_adopted_room().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    let imported = open(dir.path()).unwrap();
    assert!(boss_is_seated_in_lobby(&imported).await);
    // Crash: no close, so no clean-stop snapshot is written.
    drop(imported);
    let (_k, op) = operator();
    assert!(meta_keys(dir.path()).contains(&op.public_key().to_hex()));
    let crashed = open(dir.path()).unwrap();
    assert!(
        boss_is_seated_in_lobby(&crashed).await,
        "the crash path verified the adopt with the saved keys"
    );
    crashed.close().await;
    let second = open(dir.path()).unwrap();
    assert!(boss_is_seated_in_lobby(&second).await);
    assert_eq!(second.quarantined_rooms(), 0);
}

/// A damaged operator-key list stops the start and changes nothing: not an
/// empty list that would make every adopted room fail and vanish.
#[tokio::test]
async fn test_a_damaged_operator_key_list_stops_the_start_and_changes_nothing() {
    for bad in ["not json", r#"["zz"]"#, r#"{"a":1}"#] {
        let bytes = legacy_snapshot_with_an_adopted_room().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
        open(dir.path()).unwrap().close().await;
        let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
        conn.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'operator_keys'",
            [bad],
        )
        .unwrap();
        let rooms_before: i64 = conn
            .query_row("SELECT count(*) FROM rooms", [], |r| r.get(0))
            .unwrap();
        drop(conn);
        let err = open(dir.path()).err().expect("refused");
        assert!(matches!(err, StoreError::Corrupt(_)), "{bad}: {err}");
        // The advice names the copy the upgrade logged: the numbers alone do not say which.
        let text = err.to_string();
        for part in ["backup=", "registry_backup=", "not always the latest"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
        let rooms_after: i64 = conn
            .query_row("SELECT count(*) FROM rooms", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rooms_before, rooms_after, "{bad}");
        let value: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'operator_keys'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, bad, "the damaged row is kept as evidence");
    }
}

/// A current-version store whose operator-key row is gone is damaged, not
/// "a first upgrade": the start is refused instead of dropping the rooms.
#[tokio::test]
async fn test_a_missing_operator_key_row_in_a_current_store_is_refused() {
    let bytes = legacy_snapshot_with_an_adopted_room().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    open(dir.path()).unwrap().close().await;
    rusqlite::Connection::open(dir.path().join(STORE_FILE))
        .unwrap()
        .execute("DELETE FROM meta WHERE key = 'operator_keys'", [])
        .unwrap();
    let err = open(dir.path()).err().expect("refused");
    assert!(matches!(err, StoreError::Corrupt(_)), "{err}");
}

/// A room that cannot be verified (here its operator key was removed from the
/// list and the clean-stop snapshot is gone) is set aside whole in the store,
/// and survives later clean stops there; it is not served.
#[tokio::test]
async fn test_a_room_that_fails_verification_is_quarantined_not_lost() {
    let bytes = legacy_snapshot_with_an_adopted_room().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    open(dir.path()).unwrap().close().await;
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    conn.execute(
        "UPDATE meta SET value = '[]' WHERE key = 'operator_keys'",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM state_snapshot", []).unwrap();
    drop(conn);
    let bus = open(dir.path()).unwrap();
    assert_eq!(bus.quarantined_rooms(), 3);
    assert!(bus
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .is_err());
    bus.close().await;
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    for room in ["lobby", "chiefs-mansion", "leaders-league"] {
        let kept: String = conn
            .query_row(
                "SELECT record_json FROM quarantined_rooms WHERE name = ?1",
                [room],
                |r| r.get(0),
            )
            .unwrap();
        assert!(kept.contains(room));
    }
}
