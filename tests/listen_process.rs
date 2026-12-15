//! `mentischat client listen` as users run it: the built binary against a
//! built daemon on an ephemeral port, with temporary data and key
//! directories. Covers the exit statuses, the dedup state file, both wake
//! modes as two synthetic agents, and a persisted daemon restart while a
//! listener is waiting.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use common::process::{command, http, Running, BIN};

/// A daemon that takes unsigned sends, on a port chosen by the OS.
fn daemon(dir: &Path) -> (Running, u16) {
    Running::start_on_free_port(dir, |cmd| {
        cmd.env("MENTISCHAT_UNSIGNED", "1");
    })
}

/// A daemon on `port` again, over the same data directory.
fn daemon_on(dir: &Path, port: u16) -> Running {
    let mut cmd = command(dir);
    cmd.env("MENTISCHAT_UNSIGNED", "1")
        .env("MENTISCHAT_LISTEN_PORT", port.to_string());
    Running::start(cmd)
}

fn register(addr: SocketAddr, agent: &str) {
    let body = format!(r#"{{"agent":"{agent}"}}"#);
    assert_eq!(http(addr, "POST", "/agents", Some(&body)).0, 200);
}

fn send(addr: SocketAddr, from: &str, to: &str, body: &str) {
    let json = serde_json::json!({"from": from, "to": to, "body": body}).to_string();
    let (status, reply) = http(addr, "POST", "/messages", Some(&json));
    assert_eq!(status, 200, "{reply}");
}

/// `mentischat client listen` for `agent` against `port`, not yet started.
fn listen_cmd(keys: &Path, agent: &str, port: u16, extra: &[&str]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(["client", "listen", "--agent", agent])
        .args(["--addr", &format!("127.0.0.1:{port}")])
        .args(extra)
        .env("MENTISCHAT_CLIENT_DIR", keys)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn init_key(keys: &Path, agent: &str) {
    let status = Command::new(BIN)
        .args(["client", "key", "init", "--agent", agent])
        .env("MENTISCHAT_CLIENT_DIR", keys)
        .stdout(Stdio::null())
        .status()
        .expect("key init");
    assert!(status.success());
}

fn lines(out: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON message per line"))
        .collect()
}

async fn finish(cmd: Command) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut cmd = cmd;
        cmd.spawn().expect("spawn listen").wait_with_output()
    })
    .await
    .expect("joined")
    .expect("listen output")
}

/// Mail is printed one JSON message per line with status 0, an empty inbox
/// ends with status 3 once the timeout passes, and a bad flag is a usage
/// error.
#[tokio::test]
async fn listen_prints_mail_and_reports_idle_with_its_exit_status() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (d, port) = daemon(dir.path());
    for who in ["Vega", "Orion"] {
        register(d.addr, who);
    }
    init_key(keys.path(), "Orion");
    send(d.addr, "Vega", "Orion", "hello orion");

    let out = finish(listen_cmd(keys.path(), "Orion", port, &["--timeout", "10"])).await;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let got = lines(&out);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0]["body"].as_str(), got[0]["from"].as_str()),
        (Some("hello orion"), Some("Vega"))
    );

    let out = finish(listen_cmd(keys.path(), "Orion", port, &["--timeout", "1"])).await;
    assert_eq!(out.status.code(), Some(3), "idle: {out:?}");
    assert!(out.stdout.is_empty());

    let out = finish(listen_cmd(keys.path(), "Orion", port, &["--wake", "push"])).await;
    assert_eq!(out.status.code(), Some(2), "usage: {out:?}");
}

/// The state file remembers what was printed (0600, atomic) and a damaged one
/// is refused rather than ignored.
#[tokio::test]
async fn the_state_file_is_written_private_and_a_damaged_one_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (d, port) = daemon(dir.path());
    for who in ["Vega", "Orion"] {
        register(d.addr, who);
    }
    init_key(keys.path(), "Orion");
    let state = keys.path().join("orion.state");
    let state_arg = state.to_str().unwrap();
    send(d.addr, "Vega", "Orion", "one");
    send(d.addr, "Vega", "Orion", "two");

    let args = [
        "--timeout",
        "10",
        "--wake",
        "poll",
        "--state-file",
        state_arg,
    ];
    let out = finish(listen_cmd(keys.path(), "Orion", port, &args)).await;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out).len(), 2);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(saved["seen"].as_array().unwrap().len(), 2);
    assert_eq!(
        std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        !keys.path().join("orion.state.tmp").exists(),
        "renamed into place"
    );

    std::fs::write(&state, b"not json").unwrap();
    let out = finish(listen_cmd(keys.path(), "Orion", port, &args)).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("listen state file"));
}

/// Two synthetic agents, one woken by the watch and one polling, each receive
/// their own mail, through the real binary.
#[tokio::test]
async fn two_agents_with_and_without_wake_each_get_their_mail() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (d, port) = daemon(dir.path());
    for who in ["Vega", "Orion", "Lyra"] {
        register(d.addr, who);
    }
    for who in ["Orion", "Lyra"] {
        init_key(keys.path(), who);
    }
    let watcher = tokio::spawn(finish(listen_cmd(
        keys.path(),
        "Orion",
        port,
        &["--timeout", "30", "--wake", "watch"],
    )));
    let poller = tokio::spawn(finish(listen_cmd(
        keys.path(),
        "Lyra",
        port,
        &["--timeout", "30", "--wake", "poll"],
    )));
    // Whether these land before, while or after each listener connects, both
    // must get theirs: that is the startup race.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(d.addr, "Vega", "Orion", "for the watcher");
    send(d.addr, "Vega", "Lyra", "for the poller");
    let (watcher, poller) = (watcher.await.unwrap(), poller.await.unwrap());
    assert_eq!(watcher.status.code(), Some(0), "{watcher:?}");
    assert_eq!(poller.status.code(), Some(0), "{poller:?}");
    assert_eq!(lines(&watcher)[0]["body"], "for the watcher");
    assert_eq!(lines(&poller)[0]["body"], "for the poller");
}

/// A daemon that is stopped and started again over the same data (and the
/// same port) while a listener waits: the listener retries inside its timeout
/// and prints the mail the restarted daemon still has.
#[tokio::test]
async fn a_persisted_daemon_restart_is_ridden_out() {
    for wake in ["watch", "poll"] {
        let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (first, port) = daemon(dir.path());
        for who in ["Vega", "Orion"] {
            register(first.addr, who);
        }
        init_key(keys.path(), "Orion");
        send(first.addr, "Vega", "Orion", "survives the restart");
        let stopped = tokio::task::spawn_blocking(move || first.terminate())
            .await
            .unwrap();
        assert_eq!(stopped.code(), Some(0));

        let listening = tokio::spawn(finish(listen_cmd(
            keys.path(),
            "Orion",
            port,
            &["--timeout", "60", "--wake", wake],
        )));
        tokio::time::sleep(Duration::from_millis(400)).await;
        let dir_path = dir.path().to_path_buf();
        let second = tokio::task::spawn_blocking(move || daemon_on(&dir_path, port))
            .await
            .unwrap();
        let out = listening.await.unwrap();
        assert_eq!(out.status.code(), Some(0), "{wake}: {out:?}");
        assert_eq!(lines(&out)[0]["body"], "survives the restart", "{wake}");
        drop(second);
    }
}
