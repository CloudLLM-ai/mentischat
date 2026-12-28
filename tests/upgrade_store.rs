//! Upgrading a 0.5 database: the copy made before anything is consumed, the
//! refusals that must leave the original alone, and the barrier that keeps a
//! 0.5 daemon from misreading the upgraded store. The second review of the
//! operator feature found a backup made after the clean-stop snapshot was
//! consumed (so it held none of the unread direct mail) and a startup that
//! could fail after consuming it.

mod common;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::process::{command, wait_exit, Running};
use common::{name, register};
use mentischat::bus::{Bus, JournalConfig, KEY_REGISTRY_FILE, STORE_FILE};
use mentischat::signed::{register_key_payload, Keypair};

const MAIL: &str = "hello-from-alice-before-the-upgrade";

/// A data folder shaped like a real 0.5 clean stop: two agents, unread direct
/// mail, a room, a name hold, the clean-stop snapshot (and, with `journal`, the
/// committed mail journal), schema version 2 and no operator-key metadata. It
/// is built by the current code and then made to look old, which is the only
/// 0.5-shaped store a test can make without a 0.5 binary.
fn store_like_0_5(journal: bool, registry_binds_operator: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut bus = Bus::new(dir.path()).unwrap();
        if registry_binds_operator {
            bus = bus
                .with_key_registry(&dir.path().join(KEY_REGISTRY_FILE))
                .unwrap()
                .0;
        }
        let path = dir.path().join(STORE_FILE);
        let bus = if journal {
            bus.with_journaled_store(&path, JournalConfig::default())
                .unwrap()
        } else {
            bus.with_store(&path).unwrap().with_journal_off().unwrap()
        };
        register(&bus, &["alice", "bob", "carol"]).await;
        if registry_binds_operator {
            register(&bus, &["Operator"]).await;
            let keys = Keypair::from_seed([77; 32]);
            let key = keys.public();
            let sig = keys.sign(&register_key_payload("Operator", &key));
            bus.register_key(&name("Operator"), key, &sig)
                .await
                .unwrap();
        }
        bus.send(&name("alice"), &name("bob"), MAIL.into())
            .await
            .unwrap();
        bus.create_room(&name("alice"), &common::room("lab"), false, None)
            .await
            .unwrap();
        bus.deregister(&name("carol")).await.unwrap();
        bus.close().await;
    });
    let conn = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute("DELETE FROM meta WHERE key = 'operator_keys'", [])
        .unwrap();
    drop(conn);
    dir
}

fn db(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE)
}

fn version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

/// The clean-stop snapshot payload of the database at `path`.
fn snapshot_payload(path: &Path) -> String {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT payload FROM state_snapshot WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap_or_default()
}

fn backups(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("mentischat.db.pre-0.6.0")
        })
        .collect();
    found.sort();
    found
}

fn run_to_exit(mut cmd: Command) -> (Option<i32>, String) {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let status = wait_exit(&mut child);
    (status.code(), reader.join().unwrap())
}

fn started(dir: &Path, journal: bool) -> Command {
    let mut cmd = command(dir);
    cmd.env("MENTISCHAT_JOURNAL", if journal { "1" } else { "0" });
    cmd
}

/// A start that is refused (an unusable operator key file, a name another key
/// holds) changes nothing: the database is byte for byte what it was, with
/// the unread mail still in its clean-stop snapshot and no copy needed.
#[test]
fn test_a_refused_start_leaves_the_0_5_database_untouched() {
    for journal in [false, true] {
        let dir = store_like_0_5(journal, false);
        std::fs::write(dir.path().join("operator.key"), "not a seed\n").unwrap();
        let before = std::fs::read(db(dir.path())).unwrap();
        let (code, err) = run_to_exit(started(dir.path(), journal));
        assert_eq!(code, Some(2), "journal {journal}: {err}");
        assert!(err.contains("key file"), "{err}");
        assert_eq!(std::fs::read(db(dir.path())).unwrap(), before);
        assert!(backups(dir.path()).is_empty());
        assert!(snapshot_payload(&db(dir.path())).contains(MAIL));

        let dir = store_like_0_5(journal, true);
        let before = std::fs::read(db(dir.path())).unwrap();
        let (code, err) = run_to_exit(started(dir.path(), journal));
        assert_eq!(code, Some(2), "journal {journal}: {err}");
        assert!(err.contains("another key holds it"), "{err}");
        assert_eq!(std::fs::read(db(dir.path())).unwrap(), before);
        assert!(snapshot_payload(&db(dir.path())).contains(MAIL));
    }
}

/// A successful upgrade first copies the database as it was, privately and
/// whole, then marks the store with a schema version 0.5 refuses; the unread
/// mail is in the copy and in the next clean-stop snapshot.
#[test]
fn test_the_upgrade_copies_the_original_first_and_marks_the_store() {
    for journal in [false, true] {
        let dir = store_like_0_5(journal, false);
        assert_eq!(version(&db(dir.path())), 2);
        let daemon = Running::start(started(dir.path(), journal));
        assert_eq!(daemon.terminate().code(), Some(0));
        let copies = backups(dir.path());
        assert_eq!(copies.len(), 1, "journal {journal}: {copies:?}");
        let mode = std::fs::metadata(&copies[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(version(&copies[0]), 2, "the copy is the 0.5 store");
        assert!(snapshot_payload(&copies[0]).contains(MAIL));
        assert!(
            version(&db(dir.path())) >= 3,
            "0.5 reads up to 2 and refuses"
        );
        assert!(snapshot_payload(&db(dir.path())).contains(MAIL));
    }
}

/// Going back: the copy put in place of the store upgrades again (a fresh,
/// separate copy, never the old one overwritten or reused), and nothing is
/// lost in the round trip.
#[test]
fn test_a_rollback_and_a_second_upgrade_make_a_second_copy() {
    let dir = store_like_0_5(false, false);
    let first = Running::start(started(dir.path(), false));
    assert_eq!(first.terminate().code(), Some(0));
    let copy = backups(dir.path()).remove(0);
    // The owner restores the copy and uses 0.5 for a while.
    std::fs::copy(&copy, db(dir.path())).unwrap();
    for sidecar in ["-wal", "-shm"] {
        let mut s = db(dir.path()).into_os_string();
        s.push(sidecar);
        let _ = std::fs::remove_file(s);
    }
    let first_bytes = std::fs::read(&copy).unwrap();
    let second = Running::start(started(dir.path(), false));
    assert_eq!(second.terminate().code(), Some(0));
    let copies = backups(dir.path());
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert_eq!(std::fs::read(&copies[0]).unwrap(), first_bytes);
    assert!(snapshot_payload(&copies[1]).contains(MAIL));
}

/// A 0.5 store whose registry binds the operator's name, with the seed that
/// matches, so the upgrade proceeds.
fn upgradable_with_registry() -> tempfile::TempDir {
    let dir = store_like_0_5(false, true);
    let seed = dir.path().join("operator.key");
    std::fs::write(
        &seed,
        format!("{}\n", mentischat::signed::hex_encode(&[77; 32])),
    )
    .unwrap();
    std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

/// The upgrade copy of the key registry sits beside the database copy under
/// the same number, so a rollback restores the bindings the old database was
/// written with.
#[test]
fn test_the_upgrade_copies_the_key_registry_with_the_database() {
    let dir = upgradable_with_registry();
    let before = std::fs::read_to_string(dir.path().join(KEY_REGISTRY_FILE)).unwrap();
    let daemon = Running::start(started(dir.path(), false));
    assert_eq!(daemon.terminate().code(), Some(0));
    let copy = dir.path().join("keys.jsonl.pre-0.6.0");
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), before);
}

/// The rollback the README describes, run after the daemon was killed with
/// writes still in its write-ahead log: the database, its `-wal` and `-shm`
/// files move aside together, so the newer log is not applied to the restored
/// copy, which is the 0.5 store again with its unread mail.
#[test]
fn test_a_coordinated_rollback_does_not_apply_the_newer_wal() {
    let dir = upgradable_with_registry();
    let mut daemon = Running::start(started(dir.path(), false));
    // SIGKILL: no clean stop, no checkpoint.
    daemon.child.kill().unwrap();
    let _ = daemon.child.wait();
    let wal = |suffix: &str| {
        let mut s = db(dir.path()).into_os_string();
        s.push(suffix);
        PathBuf::from(s)
    };
    assert!(
        std::fs::metadata(wal("-wal")).is_ok_and(|m| m.len() > 0),
        "the killed daemon left an uncheckpointed log"
    );
    let copy = backups(dir.path()).remove(0);
    // The documented steps, with the daemon stopped.
    for suffix in ["", "-wal", "-shm"] {
        let from = wal(suffix);
        if from.exists() {
            let mut to = from.clone().into_os_string();
            to.push(".rolled-back");
            std::fs::rename(&from, to).unwrap();
        }
    }
    std::fs::copy(&copy, db(dir.path())).unwrap();
    std::fs::copy(
        dir.path().join("keys.jsonl.pre-0.6.0"),
        dir.path().join(KEY_REGISTRY_FILE),
    )
    .unwrap();
    assert!(!wal("-wal").exists());
    assert_eq!(version(&db(dir.path())), 2, "0.5 reads it again");
    assert!(snapshot_payload(&db(dir.path())).contains(MAIL));
}

/// A leftover registry copy (here without its database copy) is never
/// overwritten or removed: the upgrade reserves a free pair, so the new
/// database copy and the new registry copy share the number `.2`, and the
/// leftover stays as it was.
#[test]
fn test_a_registry_copy_alone_does_not_collide_with_the_next_pair() {
    let dir = upgradable_with_registry();
    let before = std::fs::read_to_string(dir.path().join(KEY_REGISTRY_FILE)).unwrap();
    let leftover = dir.path().join("keys.jsonl.pre-0.6.0");
    std::fs::write(&leftover, "an earlier copy, still wanted\n").unwrap();
    let daemon = Running::start(started(dir.path(), false));
    assert_eq!(daemon.terminate().code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(&leftover).unwrap(),
        "an earlier copy, still wanted\n"
    );
    assert!(dir.path().join("mentischat.db.pre-0.6.0.2").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keys.jsonl.pre-0.6.0.2")).unwrap(),
        before
    );
    assert!(!dir.path().join("mentischat.db.pre-0.6.0").exists());
}

/// The log line names the pair that was actually written: with no registry
/// there is no registry copy, and the line says so instead of promising one.
#[test]
fn test_the_upgrade_log_names_the_files_it_wrote() {
    let dir = store_like_0_5(false, false);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = started(dir.path(), false);
    cmd.env(
        "MENTISCHAT_REMOTE_ADDR",
        taken.local_addr().unwrap().to_string(),
    )
    .env("MENTISCHAT_REMOTE_PLAINTEXT", "1")
    .env("MENTISCHAT_PUBLIC_HOST", "*")
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("mentischat.db.pre-0.6.0"), "{text}");
    assert!(text.contains("no key registry to copy"), "{text}");
    assert!(!text.contains("keys.jsonl.pre-0.6.0"), "{text}");
}
