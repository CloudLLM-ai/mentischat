//! A start that is refused after the store was opened must leave the unread
//! mail and the name holds where they were. The third review of the operator
//! feature found refusals (an incompatible setting, a remote port that could
//! not be bound, a full roster) that came after the clean-stop snapshot and the
//! mail journal were consumed, so the next, valid start came up with no mail.
//! The daemon now stages: the store is opened and read, and what is consumed
//! is consumed only once the daemon is ready ([`Bus::commit_startup`]).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::process::{command, wait_exit, Running};
use common::{name, register};
use mentischat::bus::{Bus, JournalConfig, StoreFault, STORE_FILE};

const MAIL: &str = "unread-mail-from-alice-before-the-refusal";

/// A data folder a current daemon left after a clean stop: unread direct mail
/// (and a name hold), in the clean-stop snapshot and, with `journal`, in the
/// committed journal.
fn clean_stop(journal: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bus = Bus::new(dir.path()).unwrap();
        let path = dir.path().join(STORE_FILE);
        let bus = if journal {
            bus.with_journaled_store(&path, JournalConfig::default())
                .unwrap()
        } else {
            bus.with_store(&path).unwrap().with_journal_off().unwrap()
        };
        register(&bus, &["alice", "bob", "carol"]).await;
        bus.send(&name("alice"), &name("bob"), MAIL.into())
            .await
            .unwrap();
        bus.deregister(&name("carol")).await.unwrap();
        bus.close().await;
    });
    dir
}

fn db(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE)
}

fn query<T: rusqlite::types::FromSql>(dir: &Path, sql: &str) -> Option<T> {
    rusqlite::Connection::open(db(dir))
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .ok()
}

/// What a refused start must not change: the snapshot holding the mail, the
/// journal rows and the start counter.
fn fingerprint(dir: &Path) -> (String, i64, String) {
    (
        query::<String>(dir, "SELECT payload FROM state_snapshot WHERE id = 1").unwrap_or_default(),
        query::<i64>(dir, "SELECT count(*) FROM mail_journal").unwrap_or(-1),
        query::<String>(dir, "SELECT value FROM meta WHERE key = 'daemon_starts'")
            .unwrap_or_default(),
    )
}

fn started(dir: &Path, journal: bool) -> Command {
    let mut cmd = command(dir);
    cmd.env("MENTISCHAT_JOURNAL", if journal { "1" } else { "0" });
    cmd
}

fn exit_code(mut cmd: Command) -> Option<i32> {
    let mut child = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_exit(&mut child).code()
}

/// A normal start and clean stop that must still find the mail.
fn good_boot_keeps_mail(dir: &Path, journal: bool) {
    let daemon = Running::start(started(dir, journal));
    assert_eq!(daemon.terminate().code(), Some(0));
    assert!(
        fingerprint(dir).0.contains(MAIL),
        "journal {journal}: the mail is in the next clean-stop snapshot"
    );
}

/// Valid remote settings plus `MENTISCHAT_UNSIGNED=1` are refused, and the
/// refusal comes before anything is consumed: the same data folder then starts
/// normally, repeatedly, with its mail.
#[test]
fn test_a_late_configuration_refusal_keeps_the_mail_and_the_start_counter() {
    for journal in [false, true] {
        let dir = clean_stop(journal);
        let before = fingerprint(dir.path());
        assert!(before.0.contains(MAIL));
        for _ in 0..2 {
            let mut cmd = started(dir.path(), journal);
            cmd.env("MENTISCHAT_UNSIGNED", "1")
                .env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
                .env("MENTISCHAT_PUBLIC_HOST", "*")
                .env("MENTISCHAT_REMOTE_PLAINTEXT", "1")
                .env("MENTISCHAT_PUBLIC_HOST", "*");
            assert_eq!(exit_code(cmd), Some(2), "journal {journal}");
            assert_eq!(fingerprint(dir.path()), before, "journal {journal}");
        }
        good_boot_keeps_mail(dir.path(), journal);
        good_boot_keeps_mail(dir.path(), journal);
    }
}

/// A refusal that cannot be known before the store is read (the remote port
/// is taken) comes after the store was opened: the original must survive it.
#[test]
fn test_a_remote_listener_that_cannot_bind_keeps_the_mail() {
    for journal in [false, true] {
        let dir = clean_stop(journal);
        let before = fingerprint(dir.path());
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cmd = started(dir.path(), journal);
        cmd.env(
            "MENTISCHAT_REMOTE_ADDR",
            taken.local_addr().unwrap().to_string(),
        )
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1")
        .env("MENTISCHAT_PUBLIC_HOST", "*");
        assert_ne!(exit_code(cmd), Some(0), "journal {journal}");
        assert_eq!(fingerprint(dir.path()), before, "journal {journal}");
        good_boot_keeps_mail(dir.path(), journal);
    }
}

/// The library side of the same rule: a staged store is read but not
/// consumed until `commit_startup`, and a write failure at the commit leaves
/// the original.
#[test]
fn test_commit_startup_is_the_only_step_that_consumes() {
    for journal in [false, true] {
        let dir = clean_stop(journal);
        let before = fingerprint(dir.path());
        let config = journal.then(JournalConfig::default);
        let open = |dir: &Path| {
            Bus::new(dir)
                .unwrap()
                .with_staged_store(&db(dir), config)
                .unwrap()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // Dropped without a commit: nothing changed.
            drop(open(dir.path()));
            assert_eq!(fingerprint(dir.path()), before);
            // The mail was read, though.
            let bus = open(dir.path());
            let bob = bus.check_inbox(&name("bob"), 0).await.unwrap();
            assert!(bob.messages.iter().any(|m| m.body.contains(MAIL)));
            // A failing commit changes nothing and may be retried.
            bus.inject_store_fault(Some(StoreFault::Write));
            assert!(bus.commit_startup().is_err());
            bus.inject_store_fault(None);
            assert_eq!(fingerprint(dir.path()).0, before.0);
            bus.commit_startup().unwrap();
            assert_ne!(fingerprint(dir.path()).2, before.2);
            // Committing twice is harmless.
            bus.commit_startup().unwrap();
        });
    }
}

/// A full roster refuses the operator's fresh name late (it is claimed after
/// the store is read); the unread mail survives that refusal, in the store.
#[test]
fn test_a_full_roster_refuses_the_operator_and_keeps_the_mail() {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bus = Bus::new(dir.path()).unwrap();
        for i in 0..mentischat::bus::MAX_ROSTER {
            bus.register(&name(&format!("agent{i}"))).await.unwrap();
        }
        bus.send(&name("agent1"), &name("agent2"), MAIL.into())
            .await
            .unwrap();
        bus.close().await;
    });
    for _ in 0..2 {
        assert_eq!(exit_code(started(dir.path(), false)), Some(2));
        let file = std::fs::read_to_string(dir.path().join("snapshot.json")).unwrap();
        assert!(file.contains(MAIL), "the legacy file is kept whole");
        assert_eq!(
            query::<String>(
                dir.path(),
                "SELECT value FROM meta WHERE key = 'daemon_starts'"
            ),
            None
        );
    }
}

/// The readiness commit is one transaction: a failure of its last metadata
/// write (here a trigger aborting `last_started_ms`) rolls everything back,
/// the same bus can retry, and a reopened store still has the snapshot, the
/// journal, the receipts, the unread mail and the name hold.
#[test]
fn test_a_failing_last_metadata_write_rolls_the_whole_commit_back() {
    for journal in [false, true] {
        let dir = clean_stop(journal);
        let before = fingerprint(dir.path());
        let hold = |dir: &Path| {
            Bus::new(dir)
                .unwrap()
                .with_staged_store(&db(dir), journal.then(JournalConfig::default))
                .unwrap()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        // The fault is in the database before the start opens it (the start's
        // transaction holds the write lock once it has).
        let conn = rusqlite::Connection::open(db(dir.path())).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER stop_start BEFORE INSERT ON meta WHEN NEW.key = 'last_started_ms' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        drop(conn);
        rt.block_on(async {
            let bus = hold(dir.path());
            assert!(bus.commit_startup().is_err());
            assert_eq!(fingerprint(dir.path()), before, "journal {journal}");
            // A reopened store still has the mail and the held name.
            drop(bus);
            let again = hold(dir.path());
            let inbox = again.check_inbox(&name("bob"), 0).await.unwrap();
            assert!(inbox.messages.iter().any(|m| m.body.contains(MAIL)));
            assert!(
                again.register(&name("carol")).await.is_err(),
                "carol's name is still held"
            );
            // Once the fault is gone, a start commits.
            drop(again);
            rusqlite::Connection::open(db(dir.path()))
                .unwrap()
                .execute_batch("DROP TRIGGER stop_start")
                .unwrap();
            let retry = hold(dir.path());
            retry.commit_startup().unwrap();
            assert_ne!(fingerprint(dir.path()).2, before.2);
            retry.commit_startup().unwrap();
        });
    }
}
