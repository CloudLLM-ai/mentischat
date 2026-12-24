//! A start that is refused after the daemon bound its sockets leaves the store
//! as it found it, and nothing is served before the readiness commit. (Fourth
//! review of the operator feature: staging used to publish store changes and
//! live listeners before startup succeeded.) The documented exceptions are the
//! verified upgrade copy, which only adds a file, and tightening the folder's
//! mode.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::process::{command, free_port, wait_exit};
use common::{name, register, room};
use mentischat::bus::{Bus, JournalConfig, KEY_REGISTRY_FILE, STORE_FILE};
use mentischat::signed::{hex_encode, register_key_payload, Keypair};

const MAIL: &str = "unread-before-the-late-refusal";

fn db(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE)
}

fn version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

/// A 0.5-shaped store (schema 2) with unread mail, a room, the registry that
/// binds the operator, and the seed that matches.
fn store_like_0_5() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bus = Bus::new(dir.path())
            .unwrap()
            .with_key_registry(&dir.path().join(KEY_REGISTRY_FILE))
            .unwrap()
            .0
            .with_journaled_store(&db(dir.path()), JournalConfig::default())
            .unwrap();
        register(&bus, &["alice", "bob", "Operator"]).await;
        let keys = Keypair::from_seed([77; 32]);
        let key = keys.public();
        let sig = keys.sign(&register_key_payload("Operator", &key));
        bus.register_key(&name("Operator"), key, &sig)
            .await
            .unwrap();
        bus.send(&name("alice"), &name("bob"), MAIL.into())
            .await
            .unwrap();
        bus.create_room(&name("alice"), &room("lab"), false, None)
            .await
            .unwrap();
        bus.close().await;
    });
    let conn = rusqlite::Connection::open(db(dir.path())).unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute("DELETE FROM meta WHERE key = 'operator_keys'", [])
        .unwrap();
    drop(conn);
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{}\n", hex_encode(&[77; 32]))).unwrap();
    std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

fn exit_code(mut cmd: Command) -> Option<i32> {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_exit(&mut child).code()
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The remote port is taken: bound sockets exist by the time that fails, and
/// the 0.5 store is still byte for byte what it was, schema 2, with its
/// registry; only the verified upgrade copy is new.
#[test]
fn test_a_late_bind_failure_leaves_a_0_5_store_byte_identical() {
    let dir = store_like_0_5();
    let before_db = std::fs::read(db(dir.path())).unwrap();
    let before_registry = std::fs::read(dir.path().join(KEY_REGISTRY_FILE)).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for _ in 0..2 {
        let mut cmd = command(dir.path());
        cmd.env("MENTISCHAT_JOURNAL", "1")
            .env(
                "MENTISCHAT_REMOTE_ADDR",
                taken.local_addr().unwrap().to_string(),
            )
            .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
        assert_ne!(exit_code(cmd), Some(0));
        assert_eq!(std::fs::read(db(dir.path())).unwrap(), before_db);
        assert_eq!(
            std::fs::read(dir.path().join(KEY_REGISTRY_FILE)).unwrap(),
            before_registry
        );
        assert_eq!(version(&db(dir.path())), 2, "a 0.5 reader still opens it");
        let extra: Vec<String> = files(dir.path())
            .into_iter()
            .filter(|f| f.contains("pre-0.6.0"))
            .collect();
        assert!(
            extra
                .iter()
                .all(|f| f.starts_with("mentischat.db.pre-0.6.0")
                    || f.starts_with("keys.jsonl.pre-0.6.0")),
            "{extra:?}"
        );
    }
}

/// A legacy `snapshot.json` is not replaced by a refused start.
#[test]
fn test_a_late_bind_failure_keeps_the_legacy_snapshot_file() {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bus = Bus::new(dir.path()).unwrap();
        register(&bus, &["alice", "bob"]).await;
        bus.send(&name("alice"), &name("bob"), MAIL.into())
            .await
            .unwrap();
        bus.close().await;
    });
    let file = dir.path().join("snapshot.json");
    let before = std::fs::read(&file).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(dir.path());
    cmd.env(
        "MENTISCHAT_REMOTE_ADDR",
        taken.local_addr().unwrap().to_string(),
    )
    .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    assert_ne!(exit_code(cmd), Some(0));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let rows: i64 = rusqlite::Connection::open(db(dir.path()))
        .unwrap()
        .query_row("SELECT count(*) FROM agents", [], |r| r.get(0))
        .unwrap_or(0);
    assert_eq!(rows, 0, "nothing of the import was committed");
}

/// Held at the readiness point, the daemon has bound its port but answers no
/// request; once released it answers, and the commit has happened by then.
#[cfg(feature = "test-hooks")]
#[test]
fn test_a_request_before_readiness_is_not_served() {
    let dir = store_like_0_5();
    let gate = dir.path().join("ready.gate");
    let waiting = dir.path().join("ready.gate.waiting");
    let port = free_port();
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_JOURNAL", "1")
        .env("MENTISCHAT_LISTEN_PORT", port.to_string())
        .env("MENTISCHAT_TEST_READY_GATE", &gate);
    let mut child = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    while !waiting.exists() {
        let status = child.try_wait().unwrap();
        assert!(status.is_none(), "the daemon exited: {status:?}");
        std::thread::yield_now();
    }
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut buf = [0u8; 64];
    let early = client.read(&mut buf);
    assert!(
        early.is_err(),
        "nothing is answered before readiness: {early:?}"
    );
    assert_eq!(version(&db(dir.path())), 2, "nothing is committed yet");
    std::fs::write(&gate, "").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut reply = String::new();
    let _ = client.read_to_string(&mut reply);
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(version(&db(dir.path())) >= 3);
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    wait_exit(&mut child);
}

/// The registry is compacted only at readiness: a damaged line survives a
/// refused start and is gone after a good one.
#[test]
fn test_registry_compaction_waits_for_readiness() {
    let dir = store_like_0_5();
    let registry = dir.path().join(KEY_REGISTRY_FILE);
    let mut text = std::fs::read_to_string(&registry).unwrap();
    text.push_str("not json\n");
    std::fs::write(&registry, &text).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(dir.path());
    cmd.env(
        "MENTISCHAT_REMOTE_ADDR",
        taken.local_addr().unwrap().to_string(),
    )
    .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    assert_ne!(exit_code(cmd), Some(0));
    assert_eq!(std::fs::read_to_string(&registry).unwrap(), text);
    let daemon = common::process::Running::start(command(dir.path()));
    assert_eq!(daemon.terminate().code(), Some(0));
    assert!(!std::fs::read_to_string(&registry)
        .unwrap()
        .contains("not json"));
}

/// An ephemeral run's wipe also waits: a refused start keeps what the earlier
/// persisted run left.
#[test]
fn test_an_ephemeral_start_wipes_only_after_it_succeeds() {
    let dir = store_like_0_5();
    let before = std::fs::read(db(dir.path())).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0")
        .env(
            "MENTISCHAT_REMOTE_ADDR",
            taken.local_addr().unwrap().to_string(),
        )
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    assert_ne!(exit_code(cmd), Some(0));
    assert_eq!(std::fs::read(db(dir.path())).unwrap(), before);
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0");
    let daemon = common::process::Running::start(cmd);
    assert_eq!(daemon.terminate().code(), Some(0));
    assert!(
        !db(dir.path()).exists(),
        "the wipe happened once it started"
    );
}

/// An ephemeral start does not even read the old snapshot: one this build
/// cannot parse (a newer version) is kept byte for byte when the start is
/// refused afterwards (the remote port is taken).
#[test]
fn test_an_ephemeral_refusal_keeps_a_snapshot_it_could_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let newer = br#"{"version":9999,"next_id":1}"#;
    std::fs::write(dir.path().join("snapshot.json"), newer).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0")
        .env(
            "MENTISCHAT_REMOTE_ADDR",
            taken.local_addr().unwrap().to_string(),
        )
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    assert_ne!(exit_code(cmd), Some(0));
    assert_eq!(
        std::fs::read(dir.path().join("snapshot.json")).unwrap(),
        newer
    );
}

/// A wipe that fails after the readiness commit is reported precisely (the
/// start did commit; the named file was not removed) and the daemon does not
/// serve; once the obstacle is gone, a retry wipes it and starts.
#[test]
fn test_a_failed_ephemeral_wipe_is_reported_and_a_retry_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let obstacle = dir.path().join("snapshot.json");
    std::fs::create_dir(&obstacle).unwrap();
    std::fs::write(obstacle.join("inside"), "x").unwrap();
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let status = wait_exit(&mut child);
    let mut text = String::new();
    stderr.read_to_string(&mut text).unwrap();
    assert_ne!(status.code(), Some(0));
    assert!(text.contains("snapshot.json"), "{text}");
    assert!(!text.contains("nothing was changed"), "{text}");
    std::fs::remove_dir_all(&obstacle).unwrap();
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0");
    let daemon = common::process::Running::start(cmd);
    assert_eq!(daemon.terminate().code(), Some(0));
    assert!(!obstacle.exists());
}
