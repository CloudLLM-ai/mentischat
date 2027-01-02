//! A restore whose install fails is told to the daemon that restarts: it logs
//! the cause, lists it with the backups until it is dismissed or a later
//! restore installs, and no audit line calls it ok.
mod common;

use common::process::{command, http, http_with, Running};
use mentischat::{
    home::Home,
    remote::authorization_for,
    signed::{hex_decode, Binding, Keypair},
};
use serde_json::{json, Value};
use std::{fs, time::SystemTime};

#[test]
fn a_restore_that_cannot_install_is_reported_by_the_restarted_daemon() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("live");
    let (mut daemon, _) = Running::start_on_free_port(&dir, |cmd| {
        cmd.env("MENTISCHAT_OPERATOR", "Owner");
    });
    let keys = Keypair::from_seed(
        hex_decode(fs::read_to_string(dir.join("operator.key")).unwrap().trim()).unwrap(),
    );
    let binding = Binding::V2(Home::open(&dir).unwrap().id());
    let addr = daemon.addr.to_string();
    let call = |method: &str, path: &str, body: &str| {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let sig = authorization_for(
            binding,
            "Owner",
            &keys,
            (&addr, method, path),
            body.as_bytes(),
            (now, *uuid::Uuid::new_v4().as_bytes()),
        );
        let headers = [("Authorization", sig.as_str())];
        let (status, reply) = http_with(addr.parse().unwrap(), method, path, &headers, Some(body));
        assert_eq!(status, 200, "{method} {path} {reply}");
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    let saved = call("POST", "/backups", "{}");
    let restore = json!({"name": saved["name"]}).to_string();
    assert_eq!(call("GET", "/backups", "")["failed_restore"], Value::Null);
    let joined = r#"{"agent":"AfterSnapshot"}"#;
    assert_eq!(http(daemon.addr, "POST", "/agents", Some(joined)).0, 200);

    // A second shared lock on the data folder: the daemon stops and starts as
    // usual, but the install cannot take the folder for itself.
    let held = mentischat::backup::daemon_lock(&dir).unwrap();
    daemon.drain_log();
    call("POST", "/restore", &restore);
    // Every line from the accepted request to the restarted daemon.
    let mut log = Vec::new();
    while !log
        .last()
        .is_some_and(|l: &String| l.contains("serving MCP"))
    {
        log.push(daemon.wait_for_log(""));
    }
    for line in log.iter().filter(|l| l.contains("backup::audit")) {
        assert!(!line.contains("outcome=\"ok\""), "{line}");
    }
    assert!(
        log.iter().any(|l| l.contains("ERROR")
            && l.contains("outcome=\"restore_failed\"")
            && l.contains("a daemon is running on")),
        "{log:#?}"
    );
    // Nothing was installed, and the list says why.
    assert!(http(daemon.addr, "GET", "/agents", None)
        .1
        .contains("AfterSnapshot"));
    let failed = call("GET", "/backups", "")["failed_restore"].clone();
    assert!(
        failed["cause"]
            .as_str()
            .is_some_and(|c| c.contains("a daemon is running on")),
        "{failed}"
    );
    assert!(failed["time"].is_string(), "{failed}");

    // A later restore that installs takes the notice away.
    drop(held);
    daemon.drain_log();
    call("POST", "/restore", &restore);
    // The install is on record before the new daemon starts. The line of the
    // request itself, or of the listing before it, has more between the two.
    daemon.wait_for_log("action=\"restore\" outcome=\"ok\"");
    daemon.wait_for_log("serving MCP");
    assert!(!http(daemon.addr, "GET", "/agents", None)
        .1
        .contains("AfterSnapshot"));
    assert_eq!(call("GET", "/backups", "")["failed_restore"], Value::Null);
    assert!(daemon.terminate().success());
}

/// The record says that a restore failed even when what it says cannot be read,
/// as after it was cut short or its mode was changed by hand.
#[test]
fn a_record_that_cannot_be_read_is_still_reported() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    for (case, text, mode) in [("cut", "{\"time\":", 0o600), ("open", "{}", 0o644)] {
        let dir = root.path().join(case);
        Home::open(&dir).unwrap();
        let record = dir.join("restore-failed.json");
        fs::write(&record, text).unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(mode)).unwrap();
        let line = Running::start(command(&dir)).wait_for_log("outcome=\"restore_failed\"");
        assert!(line.contains("could not be read"), "{case}: {line}");
    }
}

/// A daemon that died in the middle of an install left only the record made
/// before it: the next start reports that.
#[test]
fn a_restore_cut_short_is_reported_by_the_next_start() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("live");
    Home::open(&dir).unwrap();
    let left = json!({"time":"2027-01-01T00:00:00Z","cause":"the restore did not finish"});
    mentischat::private::write_private_file(
        &dir.join("restore-failed.json"),
        left.to_string().as_bytes(),
    )
    .unwrap();
    let daemon = Running::start(command(&dir));
    let line = daemon.wait_for_log("outcome=\"restore_failed\"");
    assert!(line.contains("the restore did not finish"), "{line}");
}
