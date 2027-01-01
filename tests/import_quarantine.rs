//! Importing state (a legacy `snapshot.json`, or the live tables after a
//! crash) must never be the step that loses the only copy of a room: what
//! cannot be restored is set aside in `quarantined_rooms` before anything is
//! deleted, the keys of every source are merged before a room is replayed,
//! and an obsolete grant in `snapshot.json` is refused like one in the
//! database. (Third review of the operator feature.)

mod common;

use common::{name, register, room};
use mentischat::bus::SignedRequest;
use mentischat::bus::{Bus, Role, StoreError, STORE_FILE};
use mentischat::dashboard::operator::Operator;
use mentischat::signed::{hex_encode, register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};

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

/// A legacy snapshot with alice's room `lobby` and the operator seated in it.
async fn legacy_snapshot() -> Vec<u8> {
    let (_d, bus) = common::fresh_bus("import-q");
    register(&bus, &["alice", "bob"]).await;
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
    op.adopt_pending(&bus).await.unwrap();
    bus.snapshot_bytes()
}

/// The same snapshot with its list of operator keys emptied, as an import
/// whose room cannot verify on its own.
fn without_keys(bytes: &[u8]) -> Vec<u8> {
    let mut snap: Value = serde_json::from_slice(bytes).unwrap();
    snap["operator_keys"] = json!([]);
    snap.to_string().into_bytes()
}

fn quarantined(dir: &std::path::Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(dir.join(STORE_FILE)).unwrap();
    let mut stmt = conn
        .prepare("SELECT name, record_json FROM quarantined_rooms ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    rows
}

async fn boss_is_seated(bus: &Bus) -> bool {
    bus.signed_room_info(&name("alice"), &room("lobby"))
        .await
        .map(|info| {
            info.members.iter().any(|m| {
                m.agent == "Boss"
                    && matches!(m.role, Role::Operator | Role::Admin | Role::Participant)
            })
        })
        .unwrap_or(false)
}

/// A legacy snapshot whose room cannot be verified keeps that room in the
/// quarantine table when the file is imported and removed: the file was the
/// only copy.
#[tokio::test]
async fn test_a_legacy_import_quarantines_a_room_that_fails_verification() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("snapshot.json"),
        without_keys(&legacy_snapshot().await),
    )
    .unwrap();
    let bus = open(dir.path()).unwrap();
    // Without operator keys neither the lobby adoption nor the system
    // rooms' founder can be confirmed.
    assert_eq!(bus.quarantined_rooms(), 3);
    bus.close().await;
    let kept = quarantined(dir.path());
    assert_eq!(kept.len(), 3);
    for room in ["lobby", "chiefs-mansion", "leaders-league"] {
        assert!(kept
            .iter()
            .any(|(name, raw)| name == room && raw.contains(room)));
    }
    assert!(!dir.path().join("snapshot.json").exists());
}

/// Operator keys only the database knows are merged before the snapshot's
/// rooms are replayed, so a room whose `adopt` needs one verifies.
#[tokio::test]
async fn test_a_legacy_import_uses_the_keys_the_database_already_holds() {
    let bytes = legacy_snapshot().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    open(dir.path()).unwrap().close().await;
    // A later start finds an old file whose key list lacks the key; the
    // database (kept) has it.
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    for table in ["rooms", "agents", "state_snapshot"] {
        conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
    }
    drop(conn);
    std::fs::write(dir.path().join("snapshot.json"), without_keys(&bytes)).unwrap();
    let bus = open(dir.path()).unwrap();
    assert_eq!(bus.quarantined_rooms(), 0);
    assert!(boss_is_seated(&bus).await);
}

/// A repeat of the same failed import does not pile up duplicate rows.
#[tokio::test]
async fn test_quarantine_is_idempotent_across_repeated_starts() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = without_keys(&legacy_snapshot().await);
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    open(dir.path()).unwrap();
    // The crash left the file and the row; the same import runs again.
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    open(dir.path()).unwrap();
    let mut names: Vec<_> = quarantined(dir.path())
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    names.sort();
    assert_eq!(names, ["chiefs-mansion", "leaders-league", "lobby"]);
}

/// Push an unsigned `operator` grant record into the journal of the room
/// called `room` in the snapshot `snap`.
fn add_unsigned_grant(snap: &mut Value, room: &str) {
    let rooms = snap["rooms"].as_array_mut().unwrap();
    let found = rooms.iter_mut().find(|r| r["name"] == room).unwrap();
    found["signed"]["journal"].as_array_mut().unwrap().push(
        json!({"agent": "boss", "key": Keypair::from_seed([9; 32]).public().to_hex(),
                 "counter": 0, "signature": "", "kind": "operator"}),
    );
}

/// An obsolete unsigned grant in `snapshot.json` is refused like one in the
/// database: nothing is opened, copied or removed.
#[tokio::test]
async fn test_a_legacy_snapshot_with_an_unsigned_grant_is_refused_untouched() {
    let mut snap: Value = serde_json::from_slice(&legacy_snapshot().await).unwrap();
    add_unsigned_grant(&mut snap, "lobby");
    let bytes = snap.to_string().into_bytes();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), &bytes).unwrap();
    let err = open(dir.path()).err().expect("refused");
    assert!(
        matches!(&err, StoreError::DevelopmentGrants { rooms } if rooms == &["lobby"]),
        "{err:?}"
    );
    assert_eq!(
        std::fs::read(dir.path().join("snapshot.json")).unwrap(),
        bytes
    );
    assert!(!dir.path().join(STORE_FILE).exists(), "no database made");
}

/// After a crash the live tables are the authority; a row that does not parse
/// is set aside as raw text, and is still there after the next clean stop
/// (which saves only what was restored).
#[tokio::test]
async fn test_a_malformed_crash_row_is_quarantined_as_raw_text() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).unwrap().close().await;
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    conn.execute("DELETE FROM state_snapshot", []).unwrap();
    conn.execute(
        "INSERT INTO agents(name_folded, name, record_json, updated_ms) VALUES('zed','Zed','{broken agent',1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO rooms(name_folded, name, private, signed, encrypted, description, record_json, created_ms, updated_ms)
         VALUES('lab','lab',0,1,0,'','{broken room',1,1)",
        [],
    )
    .unwrap();
    drop(conn);
    open(dir.path()).unwrap().close().await;
    open(dir.path()).unwrap().close().await;
    let kept = quarantined(dir.path());
    assert!(
        kept.iter()
            .any(|(n, raw)| n == "lab" && raw == "{broken room"),
        "{kept:?}"
    );
    assert!(
        kept.iter().any(|(_, raw)| raw == "{broken agent"),
        "{kept:?}"
    );
    assert_eq!(kept.len(), 2, "no duplicates: {kept:?}");
}

/// A store whose only agent row is damaged, with an intact plain room that
/// agent sat in, as a crash left it (no clean-stop snapshot).
async fn store_with_a_damaged_sole_agent() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path()).unwrap();
    register(&bus, &["alice"]).await;
    bus.create_room(&name("alice"), &room("lab"), false, None)
        .await
        .unwrap();
    bus.close().await;
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    conn.execute("DELETE FROM state_snapshot", []).unwrap();
    conn.execute(
        "UPDATE agents SET record_json = '{broken agent' WHERE name_folded = 'alice'",
        [],
    )
    .unwrap();
    store_room_survives(&conn);
    dir
}

fn store_room_survives(conn: &rusqlite::Connection) {
    let rows: i64 = conn
        .query_row(
            "SELECT count(*) FROM rooms WHERE name_folded = 'lab'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1, "the fixture has the room");
}

/// A room none of whose members could be restored (the roster lost its only
/// agent) is not deleted by the next save: it is set aside whole, and is
/// still there after a close and two more starts.
#[tokio::test]
async fn test_a_room_whose_members_were_all_lost_is_quarantined_not_deleted() {
    let dir = store_with_a_damaged_sole_agent().await;
    for _ in 0..3 {
        open(dir.path()).unwrap().close().await;
    }
    let kept = quarantined(dir.path());
    assert!(
        kept.iter()
            .any(|(n, raw)| n == "lab" && raw.contains("Alice")),
        "the room is kept whole: {kept:?}"
    );
    assert!(
        kept.iter().any(|(_, raw)| raw == "{broken agent"),
        "{kept:?}"
    );
}

/// A legacy file none of whose entities survive its replay (one room with an
/// invalid name) still has its failures set aside before the database's own
/// state replaces it.
#[tokio::test]
async fn test_a_legacy_file_with_no_surviving_entity_is_quarantined() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).unwrap().close().await;
    let mut snap: Value = serde_json::from_slice(&legacy_snapshot().await).unwrap();
    snap["agents"] = json!([]);
    snap["rooms"][0]["name"] = json!("bad name!");
    std::fs::write(dir.path().join("snapshot.json"), snap.to_string()).unwrap();
    let bus = open(dir.path()).unwrap();
    bus.close().await;
    let kept = quarantined(dir.path());
    assert!(
        kept.iter().any(|(n, _)| n == "bad name!"),
        "the file's room is kept: {kept:?}"
    );
    assert!(!dir.path().join("snapshot.json").exists());
}

/// A signed room whose journal still seats someone but whose saved member list
/// holds none of the seats is not a room that ended: it is set aside whole in
/// the quarantine table, and is still there after a close and two more starts
/// (it used to be restored empty and deleted by the next save).
#[tokio::test]
async fn test_a_pinned_room_with_an_empty_member_list_is_quarantined_not_deleted() {
    let mut snap: Value = serde_json::from_slice(&legacy_snapshot().await).unwrap();
    for r in snap["rooms"].as_array_mut().unwrap() {
        r["members"] = json!([]);
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), snap.to_string()).unwrap();
    for _ in 0..3 {
        open(dir.path()).unwrap().close().await;
    }
    let kept = quarantined(dir.path());
    assert!(
        kept.iter()
            .any(|(n, raw)| n == "lobby" && raw.contains("alice")),
        "the room is kept whole: {kept:?}"
    );
}

/// A system room's seats are derived from roles and never journaled, so the
/// development-grants check passes it over: a legacy snapshot that holds the
/// founded `leaders-league` (here with a stray grant record in its journal)
/// is imported, while the same record in a user room is still refused.
#[tokio::test]
async fn test_a_legacy_snapshot_with_the_leaders_league_is_imported_not_refused() {
    let mut snap: Value = serde_json::from_slice(&legacy_snapshot().await).unwrap();
    let names: Vec<&str> = snap["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["name"].as_str())
        .collect();
    assert!(names.contains(&"leaders-league"), "{names:?}");
    add_unsigned_grant(&mut snap, "leaders-league");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), snap.to_string()).unwrap();
    let bus = open(dir.path()).expect("the league's journal is not a development grant");
    assert!(bus
        .signed_room_info(&name("alice"), &room("lobby"))
        .await
        .is_ok());

    add_unsigned_grant(&mut snap, "lobby");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("snapshot.json"), snap.to_string()).unwrap();
    let err = open(dir.path())
        .err()
        .expect("a user room's grant is refused");
    assert!(
        matches!(&err, StoreError::DevelopmentGrants { rooms } if rooms == &["lobby"]),
        "{err:?}"
    );
}
