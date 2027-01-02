//! A request that never finishes does not keep a stopping daemon alive: open
//! requests get a bounded time, a second stop signal ends them at once, and
//! the mailbox is saved before either.
mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::Command;

use common::process::{command, http, Running};
use serde_json::json;

fn start(dir: &std::path::Path) -> Running {
    let mut cmd = command(dir);
    cmd.env("MENTISCHAT_UNSIGNED", "1");
    Running::start(cmd)
}

/// A daemon holding one unread message and a request whose body never comes.
fn with_a_stuck_request(daemon: &Running) -> TcpStream {
    for who in ["Ann", "Bob"] {
        let body = json!({ "agent": who }).to_string();
        assert_eq!(http(daemon.addr, "POST", "/agents", Some(&body)).0, 200);
    }
    let mail = json!({"from":"Ann","to":"Bob","body":"unread at stop"}).to_string();
    assert_eq!(http(daemon.addr, "POST", "/messages", Some(&mail)).0, 200);
    let mut stuck = TcpStream::connect(daemon.addr).unwrap();
    write!(
        stuck,
        "POST /agents HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
         Content-Length: 100\r\nExpect: 100-continue\r\n\r\n",
        daemon.addr
    )
    .unwrap();
    // The server asks for the body once the request is being handled.
    let mut answer = String::new();
    BufReader::new(stuck.try_clone().unwrap())
        .read_line(&mut answer)
        .unwrap();
    assert!(answer.contains("100 Continue"), "{answer}");
    stuck
}

fn signal(daemon: &Running, name: &str) {
    let pid = daemon.child.id().to_string();
    let sent = Command::new("kill").args([name, &pid]).status().unwrap();
    assert!(sent.success());
}

fn mail_is_kept(dir: &std::path::Path) {
    let daemon = start(dir);
    let inbox = http(daemon.addr, "GET", "/inboxes/Bob", None).1;
    assert!(inbox.contains("unread at stop"), "{inbox}");
}

#[test]
fn an_unfinished_request_does_not_stop_the_daemon_from_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start(dir.path());
    let stuck = with_a_stuck_request(&daemon);
    let (status, log) = daemon.terminate_with_log();
    assert!(status.success(), "{log:#?}");
    assert!(
        log.iter().any(|l| l.contains("ending requests still open")),
        "{log:#?}"
    );
    drop(stuck);
    mail_is_kept(dir.path());
}

#[test]
fn a_second_stop_signal_ends_open_requests_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = start(dir.path());
    let stuck = with_a_stuck_request(&daemon);
    daemon.drain_log();
    signal(&daemon, "-TERM");
    daemon.wait_for_log("the mailbox is closed");
    signal(&daemon, "-INT");
    let line = daemon.wait_for_log("ending requests still open");
    assert!(line.contains("second stop signal"), "{line}");
    assert!(common::process::wait_exit(&mut daemon.child).success());
    drop(stuck);
    mail_is_kept(dir.path());
}
