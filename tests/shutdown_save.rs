//! A clean stop that cannot save its unread mail must not look clean: it
//! retries for a bounded time, and if the database stays locked it logs how
//! many unread messages were lost (a count only) and exits non-zero. A lock
//! that clears in time costs nothing. Hermetic: temp dir, OS-chosen port, the
//! write lock is held by this test.

mod common;

use std::time::{Duration, Instant};

use common::process::{command, http, Running};
use mentischat::bus::STORE_FILE;
use serde_json::{json, Value};

/// A daemon whose clean stop retries a refused save for `retry_ms` (the
/// production eight seconds, shortened through the environment).
fn start(dir: &std::path::Path, retry_ms: u64) -> Running {
    let mut cmd = command(dir);
    cmd.env("MENTISCHAT_UNSIGNED", "1")
        .env(
            mentischat::timing::SHUTDOWN_SAVE_RETRY_VAR,
            retry_ms.to_string(),
        )
        .env_remove("MENTISCHAT_JOURNAL");
    Running::start(cmd)
}

fn post(daemon: &Running, path: &str, body: Value) {
    let (status, text) = http(daemon.addr, "POST", path, Some(&body.to_string()));
    assert_eq!(status, 200, "{path}: {text}");
}

fn two_agents_one_unread(daemon: &Running) {
    for who in ["Ann", "Bob"] {
        post(daemon, "/agents", json!({ "agent": who }));
    }
    post(
        daemon,
        "/messages",
        json!({ "from": "Ann", "to": "Bob", "body": "unread at stop" }),
    );
}

fn inbox(daemon: &Running) -> String {
    http(daemon.addr, "GET", "/inboxes/Bob", None).1
}

/// The write lock held for the whole stop: the daemon logs the count of lost
/// unread messages (and nothing else about them) and exits non-zero.
#[test]
fn a_stop_that_never_saves_exits_non_zero_and_counts_the_lost_mail() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start(dir.path(), 1_000);
    two_agents_one_unread(&daemon);
    let lock = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    lock.busy_timeout(Duration::from_secs(60)).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (status, log) = daemon.terminate_with_log();
    drop(lock);
    assert_eq!(status.code(), Some(1), "{log:?}");
    let line = log
        .iter()
        .find(|l| l.contains("unread message"))
        .unwrap_or_else(|| panic!("a count is logged: {log:?}"));
    assert!(line.contains('1'), "{line}");
    assert!(
        !log.iter().any(|l| l.contains("unread at stop")),
        "no bodies"
    );
}

/// The lock released while the stop is retrying: the snapshot is saved, the
/// daemon exits 0 and the mail is there after the restart.
#[test]
fn a_lock_released_midway_lets_the_stop_save_and_exit_zero() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start(dir.path(), 3_000);
    two_agents_one_unread(&daemon);
    let lock = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    lock.busy_timeout(Duration::from_secs(60)).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let releaser = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(lock);
    });
    let (status, log) = daemon.terminate_with_log();
    releaser.join().unwrap();
    assert_eq!(status.code(), Some(0), "{log:?}");

    let daemon = start(dir.path(), 3_000);
    assert!(inbox(&daemon).contains("unread at stop"));
}
