//! A database written by the pre-release 0.6.0 build a5431f50, which recorded
//! the operator's authority as unsigned `operator` records. 0.6.0 does not
//! honor them, so rooms that depended on them would fail verification and be
//! lost on the first save: the store is refused, untouched, with instructions.

mod common;

use common::{name, register, room};
use mentischat::bus::{Bus, SignedRequest, StoreError, STORE_FILE};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};

/// A store shaped like a5431f50's: a signed room `lobby` whose journal holds
/// an unsigned `operator` record after its `create`, in the room row and in
/// the clean-stop snapshot, at schema version 2 with no operator-key row.
fn dev_store(snapshot_too: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bus = Bus::new(dir.path())
            .unwrap()
            .with_store(&dir.path().join(STORE_FILE))
            .unwrap();
        register(&bus, &["alice"]).await;
        let alice = Keypair::from_seed([1; 32]);
        let key = alice.public();
        let sig = alice.sign(&register_key_payload("alice", &key));
        bus.register_key(&name("alice"), key, &sig).await.unwrap();
        let op = SignedOp::Create {
            description: String::new(),
            public: true,
        };
        let signature = alice.sign(&op.payload("lobby", "alice", 1));
        bus.signed_op(SignedRequest {
            agent: name("alice"),
            room: room("lobby"),
            counter: 1,
            op,
            signature,
        })
        .await
        .unwrap();
        bus.close().await;
    });
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    let grant = json!({
        "agent": "boss", "key": Keypair::from_seed([9; 32]).public().to_hex(),
        "counter": 0, "signature": "", "kind": "operator"
    });
    let with_grant = |mut room: Value| {
        room["signed"]["journal"]
            .as_array_mut()
            .unwrap()
            .push(grant.clone());
        room
    };
    let raw: String = conn
        .query_row("SELECT record_json FROM rooms", [], |r| r.get(0))
        .unwrap();
    let patched = with_grant(serde_json::from_str(&raw).unwrap()).to_string();
    conn.execute("UPDATE rooms SET record_json = ?1", [&patched])
        .unwrap();
    if snapshot_too {
        let payload: String = conn
            .query_row("SELECT payload FROM state_snapshot", [], |r| r.get(0))
            .unwrap();
        let mut snap: Value = serde_json::from_str(&payload).unwrap();
        let room = snap["rooms"][0].take();
        snap["rooms"][0] = with_grant(room);
        conn.execute("UPDATE state_snapshot SET payload = ?1", [snap.to_string()])
            .unwrap();
    } else {
        conn.execute("DELETE FROM state_snapshot", []).unwrap();
    }
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute("DELETE FROM meta WHERE key = 'operator_keys'", [])
        .unwrap();
    drop(conn);
    dir
}

/// Both shapes (a clean stop and a crash) are refused with the room named
/// and the instructions, and nothing is changed or copied.
#[test]
fn test_a_development_store_is_refused_with_instructions_and_left_alone() {
    for snapshot_too in [true, false] {
        let dir = dev_store(snapshot_too);
        let db = dir.path().join(STORE_FILE);
        let before = std::fs::read(&db).unwrap();
        let err = Bus::new(dir.path())
            .unwrap()
            .with_store(&db)
            .err()
            .expect("refused");
        assert!(
            matches!(&err, StoreError::DevelopmentGrants { rooms } if rooms == &["lobby"]),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(
            text.contains("lobby") && text.contains("restore a copy"),
            "{text}"
        );
        assert_eq!(std::fs::read(&db).unwrap(), before, "untouched");
        let copies = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("pre-0.6.0")
            })
            .count();
        assert_eq!(copies, 0);
    }
}

/// A store without such records upgrades as usual.
#[test]
fn test_a_store_without_unsigned_grants_still_opens() {
    let dir = dev_store(true);
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    conn.execute("DELETE FROM rooms", []).unwrap();
    conn.execute("DELETE FROM state_snapshot", []).unwrap();
    drop(conn);
    let db = dir.path().join(STORE_FILE);
    Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
}
