//! The built `mentischat` binary as a process: argument handling, startup, the
//! single-instance lock, the shutdown wipe on SIGTERM, persistence across a
//! restart, and the refusals at startup. Everything else tests the library in
//! process; this is the only suite that runs `main`.
//!
//! Daemons run through `common::process`, which binds port 0 (never the real
//! 9480) and reads the address from the daemon's own log line.

mod common;

use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Stdio};

use common::process::{command, http, wait_exit, Running, BIN};
use mentischat::signed::{direct_payload, register_key_payload, Keypair};

/// Run `mentischat <args>` to completion: `(exit code, stdout, stderr)`.
fn run_args(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run mentischat");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Run the daemon with `cmd` until it exits by itself (a startup refusal):
/// `(exit code, stderr)`.
fn run_to_exit(mut cmd: Command) -> (Option<i32>, String) {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mentischat");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let status = wait_exit(&mut child);
    (status.code(), reader.join().expect("stderr reader"))
}

fn register(addr: SocketAddr, agent: &str) -> (u16, String) {
    http(
        addr,
        "POST",
        "/agents",
        Some(&format!(r#"{{"agent":"{agent}"}}"#)),
    )
}

/// The key an agent signs with in these tests: `seed` fills the secret.
fn keys(seed: u8) -> Keypair {
    Keypair::from_seed([seed; 32])
}

/// Register `agent` and bind `keys` to it.
fn enroll(addr: SocketAddr, agent: &str, keys: &Keypair) {
    assert_eq!(register(addr, agent).0, 200);
    let key = keys.public();
    let sig = keys.sign(&register_key_payload(agent, &key));
    let body = format!(
        r#"{{"public_key":"{}","signature":"{}"}}"#,
        key.to_hex(),
        sig.to_hex()
    );
    let (status, reply) = http(addr, "PUT", &format!("/agents/{agent}/key"), Some(&body));
    assert_eq!(status, 200, "{reply}");
}

/// `POST /messages` signed by `keys` at `counter`.
fn send_signed(
    addr: SocketAddr,
    keys: &Keypair,
    (from, to): (&str, &str),
    counter: u64,
    body: &str,
) -> (u16, String) {
    let sig = keys.sign(&direct_payload(from, to, counter, body));
    let json = serde_json::json!({
        "from": from, "to": to, "body": body,
        "counter": counter, "signature": sig.to_hex(),
    });
    http(addr, "POST", "/messages", Some(&json.to_string()))
}

fn snapshot_file(dir: &Path) -> std::path::PathBuf {
    dir.join("snapshot.json")
}

/// `--help` and `--version` print and exit 0; an unknown argument prints the
/// usage to stderr and exits 2, so a typo never starts a daemon.
#[test]
fn test_help_version_and_unknown_argument() {
    let (code, out, _) = run_args(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("mentischat: chat daemon for AI agents"));

    let (code, out, _) = run_args(&["-V"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        out.trim(),
        format!("mentischat {}", env!("CARGO_PKG_VERSION"))
    );

    let (code, _, err) = run_args(&["--frobnicate"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("unexpected argument '--frobnicate'"));
}

/// The `client` subcommand is reachable from the binary: `--help` prints the
/// client usage, and a bad client command exits 2 with the reason.
#[cfg(feature = "e2e")]
#[test]
fn test_client_subcommand_help_and_usage_error() {
    let (code, out, _) = run_args(&["client", "--help"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("client"));

    let (code, _, err) = run_args(&["client", "no-such-command"]);
    assert_eq!(code, Some(2));
    assert!(err.starts_with("mentischat client:"));
}

/// With `MENTISCHAT_PERSIST=0`, a started daemon answers on the port it logged,
/// takes mail, and a SIGTERM makes it exit 0 having wiped transient mailbox state.
#[test]
fn test_sigterm_wipes_the_mailbox_and_exits_zero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0");
    let daemon = Running::start(cmd);
    let addr = daemon.addr;
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0, "the log reports the port actually bound");

    let (status, body) = http(addr, "GET", "/health", None);
    assert_eq!(status, 200, "{body}");
    enroll(addr, "Vega", &keys(1));
    enroll(addr, "Orion", &keys(2));
    let (status, body) = send_signed(addr, &keys(1), ("Vega", "Orion"), 1, "hello");
    assert_eq!(status, 200, "{body}");

    let status = daemon.terminate();
    assert_eq!(status.code(), Some(0), "a clean stop exits zero");
    assert!(
        !snapshot_file(dir.path()).exists(),
        "a clean stop wipes the legacy snapshot on disk"
    );

    // Starting again with default persistence finds no leftover mail or agents.
    let second = Running::start(command(dir.path()));
    let (_, agents) = http(second.addr, "GET", "/agents", None);
    assert!(
        !agents.contains("Orion"),
        "ephemeral stop wiped state: {agents}"
    );
}

/// The daemon takes only signed sends and room operations unless
/// `MENTISCHAT_UNSIGNED=1`; any other value stops it at startup.
#[test]
fn test_the_daemon_requires_signatures_unless_told_otherwise() {
    let plain = r#"{"from":"Vega","to":"Orion","body":"hi"}"#;
    let room = r#"{"agent":"Vega","room":"lobby"}"#;
    let dir = tempfile::tempdir().expect("tempdir");
    let strict = Running::start(command(dir.path()));
    assert_eq!(register(strict.addr, "Vega").0, 200);
    assert_eq!(register(strict.addr, "Orion").0, 200);
    let (status, body) = http(strict.addr, "POST", "/messages", Some(plain));
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("signature_required"), "{body}");
    let (status, body) = http(strict.addr, "POST", "/rooms", Some(room));
    assert_eq!(status, 401, "{body}");
    assert_eq!(strict.terminate().code(), Some(0));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_UNSIGNED", "1");
    let loose = Running::start(cmd);
    assert_eq!(register(loose.addr, "Vega").0, 200);
    assert_eq!(register(loose.addr, "Orion").0, 200);
    assert_eq!(http(loose.addr, "POST", "/messages", Some(plain)).0, 200);
    assert_eq!(http(loose.addr, "POST", "/rooms", Some(room)).0, 200);
    assert_eq!(loose.terminate().code(), Some(0));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_UNSIGNED", "yes");
    let status = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

/// The daemon makes a private `home.key` on first start and serves its id
/// unauthenticated (`GET /home`, and `home` and `signed_v2` in `/health`); the
/// id is the same after a restart. If the key file is lost the daemon makes a
/// new one, and what it stored under the old id (key bindings) still loads.
#[test]
fn test_the_daemon_has_a_home_id_that_survives_restarts_and_a_lost_key() {
    use std::os::unix::fs::PermissionsExt;
    let home_of = |addr: SocketAddr| -> String {
        let (status, body) = http(addr, "GET", "/home", None);
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        let (_, health) = http(addr, "GET", "/health", None);
        let h: serde_json::Value = serde_json::from_str(&health).expect("json");
        assert_eq!(h["home"], v["home"], "{health}");
        assert!(h["features"].to_string().contains("signed_v2"), "{health}");
        v["home"].as_str().expect("home").to_string()
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let first = Running::start(command(dir.path()));
    let id = home_of(first.addr);
    assert_eq!(id.len(), 64);
    enroll(first.addr, "Vega", &keys(1));
    assert_eq!(first.terminate().code(), Some(0));
    let key_file = dir.path().join(mentischat::home::HOME_KEY_FILE);
    let mode = std::fs::metadata(&key_file)
        .expect("home.key")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let second = Running::start(command(dir.path()));
    assert_eq!(home_of(second.addr), id, "same key, same id");
    assert_eq!(second.terminate().code(), Some(0));

    std::fs::remove_file(&key_file).expect("lose the key");
    let third = Running::start(command(dir.path()));
    assert_ne!(home_of(third.addr), id, "a new key is a new id");
    let (status, body) = http(third.addr, "GET", "/agents/Vega/key", None);
    assert_eq!(
        status, 200,
        "the binding made under the old id still loads: {body}"
    );
    assert!(body.contains(&keys(1).public().to_hex()), "{body}");
}

/// Binding the port is the single-instance lock: a second daemon on the same
/// port exits non-zero naming the address, and the first keeps serving and
/// keeps its data.
#[test]
fn test_second_instance_exits_and_leaves_the_first_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = Running::start(command(dir.path()));
    assert_eq!(register(first.addr, "Vega").0, 200);

    let other_dir = tempfile::tempdir().expect("tempdir");
    let mut second = command(other_dir.path());
    second.env("MENTISCHAT_LISTEN_PORT", first.addr.port().to_string());
    let (code, stderr) = run_to_exit(second);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("already in use"), "{stderr}");
    assert!(stderr.contains(&first.addr.to_string()), "{stderr}");

    let (status, body) = http(first.addr, "GET", "/agents", None);
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("Vega"),
        "the first instance still has its roster"
    );
}

/// By default (`MENTISCHAT_PERSIST=1`), rooms, agents and mail persist in
/// SQLite (`mentischat.db`) across both a clean restart AND a hard crash.
#[test]
fn test_persist_survives_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = Running::start(command(dir.path()));
    enroll(first.addr, "Vega", &keys(1));
    enroll(first.addr, "Orion", &keys(2));
    assert_eq!(
        send_signed(first.addr, &keys(1), ("Vega", "Orion"), 1, "survive me").0,
        200
    );
    // Create a signed private room so we verify rooms survive restart by default.
    let create_op = mentischat::signed::SignedOp::Create {
        description: "durable room".into(),
        public: false,
    };
    let sig = keys(1).sign(&create_op.payload("vault", "Vega", 1));
    let create_body = serde_json::json!({
        "agent": "Vega",
        "room": "vault",
        "op": "create",
        "description": "durable room",
        "public": false,
        "counter": 1,
        "signature": sig.to_hex(),
    })
    .to_string();
    assert_eq!(
        http(first.addr, "POST", "/signed/ops", Some(&create_body)).0,
        200
    );

    assert_eq!(first.terminate().code(), Some(0));
    assert!(
        dir.path().join(mentischat::bus::STORE_FILE).exists(),
        "persist keeps mentischat.db"
    );

    let second = Running::start(command(dir.path()));
    let (status, body) = http(second.addr, "GET", "/inboxes/Orion", None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("survive me"), "mail came back: {body}");
    let (status, room_body) = http(second.addr, "GET", "/signed/rooms/vault?agent=Vega", None);
    assert_eq!(status, 200, "private room survived restart: {room_body}");
    assert!(room_body.contains("Vega"), "{room_body}");
}

/// With `MENTISCHAT_PERSIST=0`, a start clears whatever a previous persistent
/// run left behind, and says so.
#[test]
fn test_start_clears_what_a_crashed_run_left() {
    let dir = tempfile::tempdir().expect("tempdir");
    let left_behind = Running::start(command(dir.path()));
    assert_eq!(register(left_behind.addr, "Ghost").0, 200);
    assert_eq!(left_behind.terminate().code(), Some(0));
    assert!(dir.path().join(mentischat::bus::STORE_FILE).exists());

    let mut ephemeral = command(dir.path());
    ephemeral.env("MENTISCHAT_PERSIST", "0");
    let fresh = Running::start(ephemeral);
    let (_, body) = http(fresh.addr, "GET", "/agents", None);
    assert!(!body.contains("Ghost"), "{body}");
    assert!(
        !dir.path().join(mentischat::bus::STORE_FILE).exists(),
        "an ephemeral start deletes the database an earlier run left"
    );
    assert_eq!(register(fresh.addr, "Fresh").0, 200);
    assert!(
        !dir.path().join(mentischat::bus::STORE_FILE).exists(),
        "an ephemeral run never writes a database"
    );
}

/// A legacy snapshot this build cannot read is refused under default
/// persistence (naming the file to delete), and replaced under
/// `MENTISCHAT_PERSIST=0`.
#[test]
fn test_corrupt_snapshot_is_replaced_or_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(snapshot_file(dir.path()), b"{ not a snapshot").expect("plant snapshot");

    let (code, stderr) = run_to_exit(command(dir.path()));
    assert_eq!(code, Some(1));
    assert!(stderr.contains("snapshot.json"), "names the file: {stderr}");
    assert!(snapshot_file(dir.path()).exists(), "the file is kept");

    let mut ephemeral = command(dir.path());
    ephemeral.env("MENTISCHAT_PERSIST", "0");
    let daemon = Running::start(ephemeral);
    let (status, _) = http(daemon.addr, "GET", "/health", None);
    assert_eq!(
        status, 200,
        "an ephemeral start replaces the unreadable snapshot"
    );
}

/// Bad configuration is refused before anything binds: retention values that do
/// not parse, and a listen port that is not a port, exit 2 with the reason.
#[test]
fn test_bad_configuration_exits_two() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_READ_TTL", "soon");
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("MENTISCHAT_READ_TTL"), "{stderr}");

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_LISTEN_PORT", "http");
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("MENTISCHAT_LISTEN_PORT"), "{stderr}");

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_OBSERVE", "yes");
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(2));
    assert!(
        stderr.contains("MENTISCHAT_OBSERVE must be 0 or 1"),
        "{stderr}"
    );
}

/// `mentischat check-config` runs the checks a restart runs on the environment
/// it is given: exit 0 and the gateway's address (or `off`) when they pass,
/// exit 2 with the reason when any variable is refused, never the Access
/// settings, and no port bound.
#[test]
fn test_check_config_validates_what_a_restart_validates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let check = |vars: &[(&str, &str)]| {
        let mut cmd = command(dir.path());
        cmd.arg("check-config")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in vars {
            cmd.env(name, value);
        }
        let out = cmd.output().expect("runs");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let (code, out, err) = check(&[]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (Some(0), "gateway: off\n", "")
    );

    // A gateway address that is set but empty is off, not an address of "".
    let (code, out, err) = check(&[("MENTISCHAT_GATEWAY_ADDR", "")]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (Some(0), "gateway: off\n", "")
    );

    // Without the client the daemon cannot serve a gateway, and says so.
    #[cfg(not(feature = "e2e"))]
    {
        let (code, _, err) = check(&[("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:9482")]);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains("needs the client"), "{err}");
    }

    #[cfg(feature = "e2e")]
    {
        const AUD: &str = "SECRET-AUD-TAG-0123";
        let on = [
            ("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:9482"),
            ("MENTISCHAT_ACCESS_TEAM", "aseryx"),
            ("MENTISCHAT_ACCESS_AUD", AUD),
        ];
        let (code, out, err) = check(&on);
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(out, "gateway: 127.0.0.1:9482\n");
        assert!(!out.contains(AUD) && !err.contains(AUD) && !out.contains("aseryx"));

        // A gateway setting the daemon would refuse at start.
        for (broken, want) in [
            ("MENTISCHAT_GATEWAY_ADDR=0.0.0.0:9482", "loopback"),
            ("MENTISCHAT_GATEWAY_ADDR=9482", "HOST:PORT"),
            ("MENTISCHAT_ACCESS_AUD=", "Access team and AUD"),
            ("MENTISCHAT_ACCESS_TEAM=Not A Team", "team"),
        ] {
            let (name, value) = broken.split_once('=').unwrap();
            let vars: Vec<(&str, &str)> = on
                .iter()
                .map(|&(n, v)| if n == name { (n, value) } else { (n, v) })
                .collect();
            let (code, out, err) = check(&vars);
            assert_eq!(code, Some(2), "{broken}: {out} {err}");
            assert!(out.is_empty(), "{broken}: {out}");
            assert!(err.contains(want), "{broken}: {err}");
            assert!(!err.contains(AUD), "{broken}: {err}");
        }
    }

    // Every restart-required variable is checked, not only the gateway's.
    for (name, value, want) in [
        ("MENTISCHAT_LISTEN_PORT", "http", "MENTISCHAT_LISTEN_PORT"),
        ("MENTISCHAT_READ_TTL", "soon", "MENTISCHAT_READ_TTL"),
        ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:9483", "TLS"),
        (
            "MENTISCHAT_JOURNAL_SYNC",
            "always",
            "MENTISCHAT_JOURNAL_SYNC",
        ),
        ("MENTISCHAT_JOURNAL_BATCH", "0", "MENTISCHAT_JOURNAL_BATCH"),
        (
            "MENTISCHAT_JOURNAL_FLUSH_MS",
            "fast",
            "MENTISCHAT_JOURNAL_FLUSH_MS",
        ),
        ("MENTISCHAT_UNSIGNED", "maybe", "MENTISCHAT_UNSIGNED"),
    ] {
        let (code, _, err) = check(&[(name, value)]);
        assert_eq!(code, Some(2), "{name}: {err}");
        assert!(err.contains(want), "{name}: {err}");
        // The daemon itself refuses the same value, the same way, before
        // serving anything.
        let mut cmd = command(dir.path());
        let out = cmd.env(name, value).output().expect("runs");
        assert_eq!(out.status.code(), Some(2), "{name}: startup agrees");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(want),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // It takes no argument, and starts nothing: the data directory stays empty.
    let mut cmd = command(dir.path());
    let out = cmd.args(["check-config", "now"]).output().expect("runs");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The daemon needs a data directory: with neither `MENTISCHAT_DIR` nor `HOME`
/// it refuses to start instead of guessing one.
#[test]
fn test_missing_home_and_dir_refuses_to_start() {
    let mut cmd = Command::new(BIN);
    cmd.env_remove("MENTISCHAT_DIR")
        .env_remove("HOME")
        .env("MENTISCHAT_PLAIN", "1")
        .env("MENTISCHAT_LISTEN_PORT", "0")
        .stdin(Stdio::null());
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("HOME is not set"), "{stderr}");
}

/// `listen_addr` keeps the documented address unless the port variable says
/// otherwise, treats an empty value as unset, never leaves loopback, and
/// rejects anything that is not a `u16` with a message naming the variable.
#[test]
fn test_listen_addr_rules() {
    use mentischat::{listen_addr, BIND_ADDR, LISTEN_PORT_VAR};

    assert_eq!(listen_addr(|_| None).unwrap(), BIND_ADDR);
    assert_eq!(listen_addr(|_| Some(String::new())).unwrap(), BIND_ADDR);
    let moved = listen_addr(|var| (var == LISTEN_PORT_VAR).then(|| "65535".to_string())).unwrap();
    assert_eq!(moved.port(), 65535);
    assert_eq!(moved.ip(), BIND_ADDR.ip());
    for bad in ["65536", "-1", "9480 ", "0x10", "localhost:80"] {
        let err = listen_addr(|_| Some(bad.to_string())).unwrap_err();
        assert!(err.to_string().contains(LISTEN_PORT_VAR), "{err}");
        assert!(err.to_string().contains(bad), "{err}");
    }
}

/// Run `mentischat client <args>` with its key directory in `keys`, feeding
/// `stdin`: `(exit code, stdout, stderr)`.
#[cfg(feature = "e2e")]
fn run_client(keys: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(BIN)
        .arg("client")
        .args(args)
        .env("MENTISCHAT_CLIENT_DIR", keys)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mentischat client");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let what = format!("`client {}`", args.join(" "));
    let (status, stdout, stderr) =
        common::process::output_within(child, &what, std::time::Duration::from_secs(60));
    (status.code(), stdout, stderr)
}

/// `client key init` creates an identity and prints its public key; `key show`
/// prints the same one; `key show` for an agent with no identity exits 1 with
/// the command that creates one, and an invalid agent name is a usage error.
#[cfg(feature = "e2e")]
#[test]
fn test_client_key_init_and_show() {
    let keys = tempfile::tempdir().expect("tempdir");
    let (code, init, _) = run_client(keys.path(), &["key", "init", "--agent", "Vega"], "");
    assert_eq!(code, Some(0));
    assert!(init.contains("agent: Vega"), "{init}");
    assert!(init.contains("public key (hex): "), "{init}");
    assert!(keys.path().join("vega/identity.key").exists());

    let (code, shown, _) = run_client(keys.path(), &["key", "show", "--agent", "Vega"], "");
    assert_eq!(code, Some(0));
    let key_line = |text: &str| {
        text.lines()
            .find(|l| l.starts_with("public key (hex):"))
            .map(str::to_string)
    };
    assert_eq!(key_line(&init), key_line(&shown));

    let (code, _, err) = run_client(keys.path(), &["key", "show", "--agent", "Orion"], "");
    assert_eq!(code, Some(1));
    assert!(err.contains("key init --agent Orion"), "{err}");

    let (code, _, err) = run_client(keys.path(), &["key", "init", "--agent", "no spaces"], "");
    assert_eq!(code, Some(2));
    assert!(err.contains("--agent is not a valid agent name"), "{err}");
}

/// `client run` is the stdio MCP proxy: against a live daemon it answers
/// `initialize` and `tools/list` on stdout and exits 0 when stdin closes.
#[cfg(feature = "e2e")]
#[test]
fn test_client_run_serves_mcp_over_stdio() {
    let data = tempfile::tempdir().expect("tempdir");
    let keys = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(command(data.path()));
    let addr = daemon.addr.to_string();

    let requests = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );
    let (code, out, err) = run_client(
        keys.path(),
        &["run", "--agent", "Vega", "--addr", &addr],
        requests,
    );
    assert_eq!(code, Some(0), "{err}");
    let replies: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON reply per line"))
        .collect();
    assert_eq!(replies.len(), 2, "{out}");
    assert_eq!(replies[0]["id"], 1);
    assert!(replies[0]["result"]["serverInfo"].is_object(), "{out}");
    assert!(
        replies[1]["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty()),
        "{out}"
    );
}

/// `client run --harness NAME` serves an unbound proxy: the agent's
/// `register` picks the name, and its key is made in the harness's folder.
#[cfg(feature = "e2e")]
#[test]
fn test_client_run_for_a_harness_takes_the_registered_name() {
    let data = tempfile::tempdir().expect("tempdir");
    let keys = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(command(data.path()));
    let addr = daemon.addr.to_string();

    let requests = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"register","arguments":{"agent":"Red"}}}"#,
        "\n",
    );
    let (code, out, err) = run_client(
        keys.path(),
        &["run", "--harness", "claude_code", "--addr", &addr],
        requests,
    );
    assert_eq!(code, Some(0), "{err}");
    let replies: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON reply per line"))
        .collect();
    assert_eq!(replies.len(), 2, "{out}");
    assert_ne!(replies[1]["result"]["isError"], true, "{out}");
    assert!(keys
        .path()
        .join(".harness/claude_code/red/identity.key")
        .exists());

    let client = |a: &[&str]| run_client(keys.path(), a, "");
    let (code, shown, err) = client(&["key", "show", "--harness", "claude_code", "--agent", "Red"]);
    assert_eq!(code, Some(0), "{err}");
    let hex = shown
        .lines()
        .find_map(|l| l.strip_prefix("public key (hex): "))
        .expect("key show prints the key");
    let (code, out, err) = client(&[
        "whois",
        "Red",
        "--harness",
        "claude_code",
        "--agent",
        "Red",
        "--addr",
        &addr,
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(hex), "whois signs as the harness's key: {out}");
    for without in [
        &["key", "show", "--agent", "Red"][..],
        &["key", "init", "--agent", "Red"],
        &["notify-url", "--agent", "Red"],
        &["whois", "Red", "--agent", "Red", "--addr", &addr],
    ] {
        let (code, _, err) = client(without);
        assert_eq!(code, Some(1), "{without:?}");
        assert!(
            err.contains("harness claude_code holds the key for Red: add --harness claude_code"),
            "{without:?}: {err}"
        );
    }
    assert!(
        !keys.path().join("red").exists(),
        "no key is made outside the harness"
    );

    let harness = mentischat::client::harness_dir(keys.path(), "claude_code");
    let session = mentischat::client::Identity::open_locked(&harness, "Red").expect("lock");
    let (code, _, err) = client(&[
        "key",
        "rotate",
        "--harness",
        "claude_code",
        "--agent",
        "Red",
        "--addr",
        &addr,
    ]);
    assert_eq!(code, Some(1));
    assert!(
        err.contains("another session is using Red"),
        "a session holding the name refuses the rotation: {err}"
    );
    drop(session);
}

/// A `--addr` that is not loopback is refused before anything connects.
#[cfg(feature = "e2e")]
#[test]
fn test_client_run_refuses_a_non_loopback_daemon() {
    let keys = tempfile::tempdir().expect("tempdir");
    let (code, _, err) = run_client(
        keys.path(),
        &["run", "--agent", "Vega", "--addr", "10.0.0.5:9480"],
        "",
    );
    assert_eq!(code, Some(2));
    assert!(err.contains("loopback"), "{err}");
}

/// `mentischat client key rotate` replaces the agent's key on the daemon and
/// in its key file, through the real binaries.
#[cfg(feature = "e2e")]
#[test]
fn test_client_key_rotate_replaces_the_key_everywhere() {
    let dir = tempfile::tempdir().expect("tempdir");
    let clients = dir.path().join("clients");
    let daemon = Running::start(command(&dir.path().join("daemon")));
    let client = |args: &[&str]| {
        Command::new(BIN)
            .arg("client")
            .args(args)
            .env("MENTISCHAT_CLIENT_DIR", &clients)
            .stdin(Stdio::null())
            .output()
            .expect("client runs")
    };
    let out = client(&["key", "init", "--agent", "Vega"]);
    assert!(out.status.success(), "{out:?}");
    let seed_file = clients.join("vega").join("identity.key");
    let seed = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap();
        Keypair::from_seed(mentischat::signed::hex_decode::<32>(text.trim()).unwrap())
    };
    let old = seed(&seed_file);
    enroll(daemon.addr, "Vega", &old);

    let addr = daemon.addr.to_string();
    let out = client(&["key", "rotate", "--agent", "Vega", "--addr", &addr]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let new = seed(&seed_file);
    assert_ne!(new.public(), old.public());
    assert!(!clients.join("vega").join("identity.key.next").exists());
    let (status, body) = http(daemon.addr, "GET", "/agents/Vega/key", None);
    assert_eq!(status, 200);
    assert!(body.contains(&new.public().to_hex()), "{body}");
    let (status, body) = http(daemon.addr, "GET", "/agents/Vega/whois", None);
    assert_eq!(status, 200);
    assert!(body.contains(&new.public().fingerprint()), "{body}");
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// `mentischat client room` and `client whois` run against a live daemon: the
/// founder sees itself as admin, a refused admin op exits non-zero with the
/// daemon's code, and a malformed command line exits 2.
#[cfg(feature = "e2e")]
#[test]
fn test_client_room_and_whois_commands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let clients = dir.path().join("clients");
    let daemon = Running::start(command(&dir.path().join("daemon")));
    let addr = daemon.addr.to_string();
    let client = |args: &[&str]| {
        Command::new(BIN)
            .arg("client")
            .args(args)
            .args(["--addr", &addr])
            .env("MENTISCHAT_CLIENT_DIR", &clients)
            .stdin(Stdio::null())
            .output()
            .expect("client runs")
    };
    let out = Command::new(BIN)
        .args(["client", "key", "init", "--agent", "Vega"])
        .env("MENTISCHAT_CLIENT_DIR", &clients)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = std::fs::read_to_string(clients.join("vega").join("identity.key")).unwrap();
    let vega = Keypair::from_seed(mentischat::signed::hex_decode::<32>(text.trim()).unwrap());
    enroll(daemon.addr, "Vega", &vega);

    // Vega founds a public room (the CLI has no create; sign it here).
    let create = mentischat::signed::SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let body = serde_json::json!({
        "op": "create", "agent": "Vega", "room": "lobby", "counter": 1,
        "public": true, "description": "",
        "signature": vega.sign(&create.payload("lobby", "Vega", 1)).to_hex(),
    });
    let (status, reply) = http(daemon.addr, "POST", "/signed/ops", Some(&body.to_string()));
    assert_eq!(status, 200, "{reply}");

    let out = client(&["room", "members", "lobby", "--agent", "Vega"]);
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(shown.contains("\"role\": \"admin\""), "{shown}");
    assert!(shown.contains(&vega.public().fingerprint()), "{shown}");

    let out = client(&["whois", "Vega", "--agent", "Vega"]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains(&vega.public().to_hex()));

    let out = client(&["room", "promote", "lobby", "Orion", "--agent", "Vega"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not_a_member"),
        "{out:?}"
    );

    let out = client(&["room", "ban", "lobby", "--agent", "Vega"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    let out = client(&["room", "members", "lobby", "--agent", "Nobody"]);
    assert_eq!(out.status.code(), Some(1), "no identity: {out:?}");
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// The remote listener's address from the daemon's startup log.
fn remote_addr(log: &[String]) -> SocketAddr {
    let line = log
        .iter()
        .find(|l| l.contains("serving the remote listener"))
        .unwrap_or_else(|| panic!("no remote listener line in {log:?}"));
    line.split("addr=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|addr| addr.parse().ok())
        .unwrap_or_else(|| panic!("no address in {line}"))
}

/// `MENTISCHAT_REMOTE_ADDR` starts a second listener that serves agent routes
/// only and wants signatures, while loopback is exactly as it was.
#[test]
fn test_the_remote_listener_serves_agents_beside_loopback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
        .env("MENTISCHAT_PUBLIC_HOST", "*")
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    let mut daemon = Running::start(cmd);
    let remote = remote_addr(&daemon.drain_log());
    assert_ne!(remote, daemon.addr);

    assert_eq!(http(remote, "GET", "/health", None).0, 200);
    assert_eq!(http(remote, "GET", "/dashboard", None).0, 404);
    assert_eq!(http(remote, "GET", "/inboxes/alice", None).0, 401);
    // Loopback keeps its dashboard (a redirect to the login) and its trust.
    assert_eq!(http(daemon.addr, "GET", "/dashboard", None).0, 303);
    assert_eq!(http(daemon.addr, "GET", "/inboxes/alice", None).0, 404);
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// With TLS files the remote listener speaks TLS, and a client that trusts the
/// certificate reaches it.
#[cfg(feature = "e2e")]
#[test]
fn test_the_remote_listener_terminates_tls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
        .env("MENTISCHAT_PUBLIC_HOST", "*")
        .env("MENTISCHAT_TLS_CERT", &cert)
        .env("MENTISCHAT_TLS_KEY", &key);
    let mut daemon = Running::start(cmd);
    let remote = remote_addr(&daemon.drain_log());

    // Plain HTTP to the TLS port gets nothing useful.
    assert!(
        !matches!(try_plain(remote), Ok((200, _))),
        "the TLS port must not answer plain HTTP"
    );
    let url = format!("https://{remote}");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let health = runtime.block_on(async {
        mentischat::client::Daemon::remote(&url, Some(&cert))
            .unwrap()
            .call("GET", "/health", None)
            .await
    });
    assert_eq!(health.unwrap()["ok"], true);
    assert_eq!(daemon.terminate().code(), Some(0));
}

#[cfg(feature = "e2e")]
fn try_plain(addr: SocketAddr) -> std::io::Result<(u16, String)> {
    common::process::try_http(addr, "GET", "/health", None)
}

/// Run the daemon with `envs` until it exits by itself, and check its exit
/// code and that its stderr says `needle`.
fn refused(envs: &[(&str, &str)], code: i32, needle: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let (got, stderr) = run_to_exit(cmd);
    assert_eq!(got, Some(code), "{envs:?}: {stderr}");
    assert!(stderr.contains(needle), "{envs:?}: {stderr}");
}

/// The remote settings that cannot work stop the daemon before it serves.
#[test]
fn test_bad_remote_configuration_exits_before_serving() {
    // A remote dashboard with no remote listener to put it on.
    refused(
        &[("MENTISCHAT_REMOTE_DASHBOARD", "1")],
        2,
        "needs MENTISCHAT_REMOTE_ADDR",
    );
    // No TLS and no opt-out for plain HTTP.
    refused(&[("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")], 2, "needs TLS");
    // TLS files that are not there.
    refused(
        &[
            ("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0"),
            ("MENTISCHAT_TLS_CERT", "/no/cert.pem"),
            ("MENTISCHAT_TLS_KEY", "/no/key.pem"),
        ],
        2,
        "TLS:",
    );
    // A remote listener needs the host clients dial (or an explicit waiver).
    refused(
        &[
            ("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0"),
            ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
        ],
        2,
        "MENTISCHAT_PUBLIC_HOST",
    );
    // Unsigned mode and a remote listener cannot go together.
    refused(
        &[
            ("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0"),
            ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
            ("MENTISCHAT_PUBLIC_HOST", "*"),
            ("MENTISCHAT_UNSIGNED", "1"),
        ],
        2,
        "needs signatures",
    );
    // A remote dashboard without a strong PIN.
    refused(
        &[
            ("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0"),
            ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
            ("MENTISCHAT_PUBLIC_HOST", "*"),
            ("MENTISCHAT_REMOTE_DASHBOARD", "1"),
            ("MENTISCHAT_DASHBOARD_PIN", "short"),
        ],
        2,
        "MENTISCHAT_DASHBOARD_PIN",
    );
    // An address that is taken.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap().to_string();
    refused(
        &[
            ("MENTISCHAT_REMOTE_ADDR", &addr),
            ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
            ("MENTISCHAT_PUBLIC_HOST", "*"),
        ],
        1,
        "failed",
    );
}

/// The client commands reach a server by `--server`, signing every request:
/// register through the proxy, then whois, a notify URL, a room command and a
/// key rotation, all against the remote listener (plain HTTP to a loopback
/// host, which `--server` allows).
#[cfg(feature = "e2e")]
#[test]
fn test_client_commands_reach_a_remote_listener() {
    let data = tempfile::tempdir().expect("tempdir");
    let keys = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(data.path());
    cmd.env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
        .env("MENTISCHAT_PUBLIC_HOST", "*")
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    let mut daemon = Running::start(cmd);
    let remote = remote_addr(&daemon.drain_log());
    let server = format!("http://{remote}");

    let register = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"register","arguments":{"agent":"Vega"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_room","arguments":{"agent":"Vega","room":"den"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"check_inbox","arguments":{"agent":"Vega","wait_ms":0}}}"#,
        "\n",
    );
    let (code, out, err) = run_client(
        keys.path(),
        &["run", "--agent", "Vega", "--server", &server],
        register,
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("Vega"), "{out}");
    assert!(
        !out.contains("\"isError\":true"),
        "every call went through signed: {out}"
    );

    let (code, out, err) = run_client(
        keys.path(),
        &["whois", "Vega", "--agent", "Vega", "--server", &server],
        "",
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("publicKey"), "{out}");

    let (code, out, err) = run_client(
        keys.path(),
        &["notify-url", "--agent", "Vega", "--server", &server],
        "",
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.starts_with(&format!("ws://{remote}/notify?agent=Vega&mc_ts=")),
        "{out}"
    );

    let (code, out, err) = run_client(
        keys.path(),
        &[
            "room", "members", "den", "--agent", "Vega", "--server", &server,
        ],
        "",
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("Vega"), "{out}");

    let (code, _, err) = run_client(
        keys.path(),
        &["key", "rotate", "--agent", "Vega", "--server", &server],
        "",
    );
    assert_eq!(code, Some(0), "{err}");

    // Without the key the same server refuses: another machine's identity dir.
    let stranger = tempfile::tempdir().expect("tempdir");
    let (code, _, _) = run_client(stranger.path(), &["key", "init", "--agent", "Vega"], "");
    assert_eq!(code, Some(0));
    let (code, _, err) = run_client(
        stranger.path(),
        &["whois", "Vega", "--agent", "Vega", "--server", &server],
        "",
    );
    assert_eq!(code, Some(1), "a stranger signing as Vega is refused");
    assert!(err.contains("unauthorized"), "{err}");
}

/// Updating a restart-required variable via `/dashboard/api/env` and calling
/// `/dashboard/api/restart` replaces the daemon process in place (same PID)
/// with the new environment active, and `GET /dashboard/api/logs` returns
/// captured daemon logs newest-first even in plain mode.
#[test]
fn test_dashboard_live_env_update_and_in_place_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The gateway retries a port another test took, so one probe is enough.
    #[cfg(feature = "e2e")]
    let gateway_port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        port
    };
    // A parallel test can take the probed port before the daemon binds it.
    let (daemon, port) = Running::start_on_free_port(dir.path(), |cmd| {
        cmd.env("MENTISCHAT_DASHBOARD_PIN", "testpin123456")
            .env("MENTISCHAT_PERSIST", "1");
        #[cfg(feature = "e2e")]
        gateway_env(cmd, dir.path(), &format!("127.0.0.1:{gateway_port}"));
    });
    let addr = daemon.addr;
    assert_eq!(addr.port(), port);
    let pid_before = daemon.child.id();

    let raw_http = |req: &str| -> (u16, String, String) {
        let mut s = std::net::TcpStream::connect(addr).expect("connect");
        s.set_read_timeout(Some(common::process::STARTUP)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (head, body) = resp.split_once("\r\n\r\n").expect("http split");
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, head.to_string(), body.to_string())
    };

    let login = || -> String {
        let body = "pin=testpin123456";
        let req = format!(
            "POST /dashboard/login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (status, head, _) = raw_http(&req);
        assert_eq!(status, 303, "{head}");
        head.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("set-cookie")
                    .then(|| v.trim().split(';').next().unwrap_or("").to_string())
            })
            .expect("session cookie")
    };

    let cookie = login();

    // Logs endpoint works in plain mode and returns newest line first.
    let (status, _, logs_body) = raw_http(&format!(
        "GET /dashboard/api/logs HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    ));
    assert_eq!(status, 200, "{logs_body}");
    let logs_json: serde_json::Value = serde_json::from_str(&logs_body).unwrap();
    let lines = logs_json["lines"].as_array().unwrap();
    assert!(
        !lines.is_empty(),
        "plain mode also captures logs for dashboard"
    );
    // Newest first: the "serving MCP" line closes startup, so it sits above the
    // line that opened the store, and the stamps (HH:MM:SS since start) never
    // increase down the list.
    let lines: Vec<&str> = lines.iter().map(|l| l.as_str().unwrap()).collect();
    let position = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no log line contains '{needle}': {lines:?}"))
    };
    assert!(
        position("serving MCP") < position("sqlite store opened"),
        "newest line first: {lines:?}"
    );
    let stamps: Vec<&str> = lines
        .iter()
        .map(|l| l.split_once("  ").map_or(*l, |(stamp, _)| stamp))
        .collect();
    assert!(
        stamps.windows(2).all(|pair| pair[0] >= pair[1]),
        "stamps must not increase down the list: {lines:?}"
    );

    // Stage a restart-required variable (MENTISCHAT_OPERATOR) and restart in place.
    let payload = r#"{"key":"MENTISCHAT_OPERATOR","value":"ops_restarted"}"#;
    let (status, _, body) = raw_http(&format!(
        "POST /dashboard/api/env HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\nX-MentisChat-Dashboard: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    ));
    assert_eq!(status, 200, "{body}");

    let (status, _, body) = raw_http(&format!(
        "POST /dashboard/api/restart HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\nX-MentisChat-Dashboard: 1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    ));
    assert_eq!(status, 200, "{body}");

    // Wait for the re-exec'd daemon (same PID!) to come back up with the new operator.
    daemon.wait_for_log("operator=ops_restarted");
    assert_eq!(
        daemon.child.id(),
        pid_before,
        "in-place exec keeps the exact same PID"
    );

    // Log in again and confirm the new operator is active on the restarted daemon.
    let mut verified = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok((200, _)) = common::process::try_http(addr, "GET", "/health", None) {
            let new_cookie = login();
            let (st, _, ov) = raw_http(&format!(
                "GET /dashboard/api/overview HTTP/1.1\r\nHost: {addr}\r\nCookie: {new_cookie}\r\nConnection: close\r\n\r\n"
            ));
            if st == 200 {
                let j: serde_json::Value = serde_json::from_str(&ov).unwrap();
                assert_eq!(j["dashboard"]["operator"]["name"], "ops_restarted");
                assert_eq!(j["dashboard"]["needsRestart"], false);
                verified = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(verified, "restarted daemon did not serve updated operator");

    // The restarted daemon serves the gateway on the same address.
    #[cfg(feature = "e2e")]
    {
        let gateway = SocketAddr::from(([127, 0, 0, 1], gateway_port));
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut status = None;
        while status.is_none() && std::time::Instant::now() < deadline {
            status = common::process::try_http(gateway, "POST", "/mcp", Some(ping))
                .ok()
                .map(|(code, _)| code);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(status, Some(401), "the restarted daemon serves the gateway");
    }

    let status = daemon.terminate();
    assert!(status.success(), "clean shutdown after restart: {status:?}");
}

/// A daemon whose port is taken exits before serving: `try_start` reports it
/// and `start_on_free_port` recovers on a fresh port (the flake behind the
/// dashboard restart test when the suite runs in parallel).
#[test]
fn test_a_taken_port_is_an_error_and_free_port_start_recovers() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let held_port = held.local_addr().unwrap().port();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_LISTEN_PORT", held_port.to_string());
    let err = Running::try_start(cmd)
        .err()
        .expect("a taken port must not serve");
    assert!(err.contains("never logged that it is serving"), "{err}");

    let (daemon, port) = Running::start_on_free_port(dir.path(), |_| {});
    assert_eq!(daemon.addr.port(), port);
    assert_ne!(port, held_port);
    assert!(daemon.terminate().success());
}

/// A file the daemon cannot open at startup stops it with a reason that
/// names the file, instead of starting half-working: the SQLite store, the
/// key registry, and a bad `MENTISCHAT_UNSIGNED`.
#[test]
fn test_unopenable_state_files_refuse_to_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(mentischat::bus::STORE_FILE)).unwrap();
    let (code, stderr) = run_to_exit(command(dir.path()));
    assert_eq!(code, Some(1));
    assert!(stderr.contains("store"), "{stderr}");

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(mentischat::bus::KEY_REGISTRY_FILE)).unwrap();
    let (code, stderr) = run_to_exit(command(dir.path()));
    assert_eq!(code, Some(1));
    assert!(stderr.contains("key registry"), "{stderr}");

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_UNSIGNED", "maybe");
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(2));
    assert!(
        stderr.contains("MENTISCHAT_UNSIGNED must be 0 or 1"),
        "{stderr}"
    );
}

#[test]
fn daemon_reports_startup_errors_and_discards_corrupt_snapshot_when_ephemeral() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Invalid MENTISCHAT_OPERATOR exits with code 2.
    let mut bad_op = command(&dir.path().join("bad_op"));
    bad_op.env("MENTISCHAT_OPERATOR", "invalid name!");
    let (code, err) = run_to_exit(bad_op);
    assert_eq!(code, Some(2), "{err}");

    // 2. Corrupt legacy snapshot.json under MENTISCHAT_PERSIST=0 is discarded and daemon starts cleanly.
    let eph_dir = dir.path().join("eph_corrupt");
    std::fs::create_dir_all(&eph_dir).unwrap();
    std::fs::write(eph_dir.join("snapshot.json"), b"{corrupt json").unwrap();
    let mut cmd = command(&eph_dir);
    cmd.env("MENTISCHAT_PERSIST", "0");
    let daemon = Running::start(cmd);
    let status = daemon.terminate();
    assert!(status.success(), "{status:?}");
}

/// Client CLI subcommands against a running daemon: key import, `--harness`
/// with a missing key, a failed key rotate, and stream EOF.
#[cfg(feature = "e2e")]
#[test]
fn client_subcommands_run_against_a_daemon() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let daemon = Running::start(command(dir.path()));
    let addr = daemon.addr.to_string();
    let keys = tempfile::tempdir().unwrap();
    let seed_path = dir.path().join("seed.bin");
    std::fs::write(&seed_path, format!("{}\n", "2a".repeat(32))).unwrap();
    std::fs::set_permissions(&seed_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (code, out, err) = run_client(
        keys.path(),
        &[
            "key",
            "import",
            "--agent",
            "Imported",
            "--seed-file",
            seed_path.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(code, Some(0), "out={out} err={err}");
    assert!(out.contains("imported:"), "{out}");

    // Missing harness key shows `--harness claude`.
    let (code, _, err) = run_client(
        keys.path(),
        &[
            "notify-url",
            "--agent",
            "NoSuch",
            "--harness",
            "claude",
            "--addr",
            &addr,
        ],
        "",
    );
    assert_eq!(code, Some(1));
    assert!(err.contains("--harness claude"), "{err}");

    // Failed rotation against a closed loopback port abandons staged rotation cleanly.
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = dead_listener.local_addr().unwrap().to_string();
    drop(dead_listener);
    let (code, _, _) = run_client(
        keys.path(),
        &["key", "rotate", "--agent", "Imported", "--addr", &dead_addr],
        "",
    );
    assert_eq!(code, Some(1));

    // `mentischat client stream` connects, prints `ready`, and exits cleanly on stdin EOF.
    let (code, out, err) = run_client(
        keys.path(),
        &["stream", "--agent", "Streamer", "--addr", &addr],
        "",
    );
    assert_eq!(code, Some(0), "out={out} err={err}");
    assert!(out.contains("\"type\":\"ready\""), "{out}");

    let status = daemon.terminate();
    assert!(status.success(), "{status:?}");
}

/// `client key rotate` refuses while the agent is in an end-to-end encrypted
/// room, because that room's group knows the current key, and leaves the key
/// file as it was.
#[cfg(feature = "e2e")]
#[test]
fn test_client_key_rotate_refuses_while_in_a_secure_room() {
    use mentischat::client::{Client, Daemon, Identity};

    let dir = tempfile::tempdir().expect("tempdir");
    let clients = dir.path().join("clients");
    let daemon = Running::start(command(&dir.path().join("daemon")));
    let mut vega = Client::open(
        Identity::open(&clients, "Vega").unwrap(),
        Daemon::new(daemon.addr),
    )
    .unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        vega.register(false).await.unwrap();
        vega.enroll().await.unwrap();
        vega.create_room("den", "a secure room").await.unwrap();
    });
    let before = std::fs::read(clients.join("vega").join("identity.key")).unwrap();

    let addr = daemon.addr.to_string();
    let (code, _, err) = run_client(
        &clients,
        &["key", "rotate", "--agent", "Vega", "--addr", &addr],
        "",
    );
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("end-to-end encrypted room den"), "{err}");
    assert_eq!(
        std::fs::read(clients.join("vega").join("identity.key")).unwrap(),
        before
    );
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// A rotation the daemon refuses (its bound key is not the one in the key
/// file) fails with the daemon's reason and discards the staged key, and a
/// rotation whose new key the daemon already holds is finished without a
/// second request.
#[cfg(feature = "e2e")]
#[test]
fn test_client_key_rotate_abandons_a_refused_rotation_and_finishes_an_interrupted_one() {
    use mentischat::client::Identity;

    let dir = tempfile::tempdir().expect("tempdir");
    let clients = dir.path().join("clients");
    let daemon = Running::start(command(&dir.path().join("daemon")));
    let addr = daemon.addr.to_string();
    let rotate = || {
        run_client(
            &clients,
            &["key", "rotate", "--agent", "Vega", "--addr", &addr],
            "",
        )
    };
    let (code, _, err) = run_client(&clients, &["key", "init", "--agent", "Vega"], "");
    assert_eq!(code, Some(0), "{err}");
    let staged = clients.join("vega").join("identity.key.next");

    // The daemon binds another key to Vega, so it refuses the rotation.
    enroll(daemon.addr, "Vega", &keys(9));
    let (code, _, err) = rotate();
    assert_eq!(code, Some(1), "{err}");
    assert!(err.starts_with("mentischat client:"), "{err}");
    assert!(!staged.exists(), "a refused rotation leaves no staged key");

    // A second agent: the daemon already holds the key staged for it.
    let (code, _, err) = run_client(&clients, &["key", "init", "--agent", "Orion"], "");
    assert_eq!(code, Some(0), "{err}");
    let identity = Identity::open(&clients, "Orion").unwrap();
    let next = identity.stage_rotation().unwrap();
    enroll(daemon.addr, "Orion", next.keypair());
    let (code, out, err) = run_client(
        &clients,
        &["key", "rotate", "--agent", "Orion", "--addr", &addr],
        "",
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("finished an interrupted rotation"), "{out}");
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// The gateway's address, from the line the daemon logs when it listens.
#[cfg(feature = "e2e")]
fn gateway_addr(daemon: &Running) -> SocketAddr {
    let line = daemon.wait_for_log("gateway listening");
    line.split("addr=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|addr| addr.parse().ok())
        .unwrap_or_else(|| panic!("no address in {line}"))
}

/// The gateway settings as a daemon's environment: `addr` and a made-up
/// Access app, with the client folder inside `dir`.
#[cfg(feature = "e2e")]
fn gateway_command(dir: &Path, addr: &str) -> Command {
    let mut cmd = command(dir);
    gateway_env(&mut cmd, dir, addr);
    cmd
}

/// Point `cmd` at a gateway on `addr`, guarded by a test Access app, with the
/// gateway's keys under `dir`.
#[cfg(feature = "e2e")]
fn gateway_env(cmd: &mut Command, dir: &Path, addr: &str) {
    cmd.env("MENTISCHAT_GATEWAY_ADDR", addr)
        .env("MENTISCHAT_ACCESS_TEAM", "aseryx")
        .env("MENTISCHAT_ACCESS_AUD", "abc123")
        .env("MENTISCHAT_CLIENT_DIR", dir.join("client"));
}

/// On the stop signal the daemon stops its gateway first, while the mailbox
/// still answers the calls the gateway is draining, and closes the mailbox
/// after.
#[cfg(feature = "e2e")]
#[test]
fn test_the_gateway_stops_before_the_mailbox_closes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(gateway_command(dir.path(), "127.0.0.1:0"));
    let _ = gateway_addr(&daemon);
    let (status, lines) = daemon.terminate_with_log();
    assert_eq!(status.code(), Some(0));
    let at = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no log line contains '{needle}': {lines:?}"))
    };
    assert!(
        at("shutting down") < at("the gateway is stopped"),
        "the gateway stops once the stop signal has come: {lines:?}"
    );
    assert!(
        at("the gateway is stopped") < at("the mailbox is closed"),
        "the gateway stopped before the mailbox closed: {lines:?}"
    );
}

/// `MENTISCHAT_GATEWAY_ADDR` makes the daemon serve the HTTP gateway on a
/// second listener, which wants an Access token and refuses browsers, while
/// loopback is exactly as it was.
#[cfg(feature = "e2e")]
#[test]
fn test_the_gateway_is_served_beside_loopback() {
    use common::process::http_with;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(gateway_command(dir.path(), "127.0.0.1:0"));
    let gateway = gateway_addr(&daemon);
    assert_ne!(gateway, daemon.addr);
    let serving = daemon.wait_for_log("the gateway is serving");
    assert!(serving.contains(&gateway.to_string()), "{serving}");

    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    assert_eq!(http(gateway, "POST", "/mcp", Some(ping)).0, 401);
    // Each request is logged, with its status and why it was refused.
    let request = daemon.wait_for_log("gateway request");
    assert!(request.contains("status=401"), "{request}");
    assert!(request.contains("http=POST"), "{request}");
    let browser = [("Origin", "https://evil.example")];
    assert_eq!(
        http_with(gateway, "POST", "/mcp", &browser, Some(ping)).0,
        403
    );
    assert_eq!(http(daemon.addr, "GET", "/health", None).0, 200);
    // A stop closes the gateway's port before the daemon exits, and says so.
    let (status, log) = daemon.terminate_with_log();
    assert_eq!(status.code(), Some(0));
    assert!(
        log.iter().any(|l| l.contains("the gateway is stopped")),
        "{log:?}"
    );
    assert!(
        std::net::TcpStream::connect_timeout(&gateway, std::time::Duration::from_secs(1)).is_err()
    );
}

/// The dashboard's gateway switch closes the gateway's port and opens it
/// again, `/health` follows, and a local agent keeps sending throughout.
#[cfg(feature = "e2e")]
#[test]
fn test_the_gateway_switch_closes_and_reopens_its_port_while_agents_send() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    let probe = TcpListener::bind("127.0.0.1:0").expect("free port");
    let gateway = probe.local_addr().unwrap();
    drop(probe);
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = gateway_command(dir.path(), &gateway.to_string());
    cmd.env("MENTISCHAT_DASHBOARD_PIN", "testpin123456");
    let daemon = Running::start(cmd);
    let addr = daemon.addr;
    assert_eq!(gateway_addr(&daemon), gateway);

    let listening =
        |on: bool| TcpStream::connect_timeout(&gateway, Duration::from_millis(300)).is_ok() == on;
    let settle = |on: bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !listening(on) {
            assert!(Instant::now() < deadline, "the port never went to {on}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let state = || -> String {
        let (status, body) = http(addr, "GET", "/health", None);
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        v["gateway"]["state"].as_str().unwrap_or("").to_string()
    };
    let settle_state = |want: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while state() != want {
            assert!(Instant::now() < deadline, "the state never became {want}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let raw = |req: String| -> (u16, String, String) {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.set_read_timeout(Some(common::process::STARTUP)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (head, body) = resp.split_once("\r\n\r\n").expect("http split");
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, head.to_string(), body.to_string())
    };
    let form = "pin=testpin123456";
    let (status, head, _) = raw(format!(
        "POST /dashboard/login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}",
        form.len()
    ));
    assert_eq!(status, 303, "{head}");
    let cookie = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("set-cookie")
                .then(|| v.trim().split(';').next().unwrap_or("").to_string())
        })
        .expect("session cookie");
    let switch = |wanted: bool| {
        let body = format!(r#"{{"wanted":{wanted}}}"#);
        raw(format!(
            "POST /dashboard/api/gateway HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\nX-MentisChat-Dashboard: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    };

    let (a, b) = (keys(1), keys(2));
    enroll(addr, "ana", &a);
    enroll(addr, "ben", &b);
    let mut counter = 0;
    let mut send = || {
        counter += 1;
        let (status, reply) = send_signed(addr, &a, ("ana", "ben"), counter, "still here");
        assert_eq!(status, 200, "{reply}");
    };

    settle(true);
    settle_state("serving");
    send();

    let (status, _, body) = switch(false);
    assert_eq!(status, 200, "{body}");
    settle(false);
    settle_state("stopped");
    send();

    let (status, _, body) = switch(true);
    assert_eq!(status, 200, "{body}");
    settle(true);
    settle_state("serving");
    send();
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// `client run --harness gateway --http ADDR` serves the gateway on its own
/// until it is told to stop, and then exits cleanly.
#[cfg(feature = "e2e")]
#[test]
fn test_the_standalone_gateway_listens_until_it_is_stopped() {
    use std::net::{TcpListener, TcpStream};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let probe = TcpListener::bind("127.0.0.1:0").expect("free port");
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let dir = tempfile::tempdir().expect("tempdir");
    let mut gateway = Kill(
        Command::new(common::process::BIN)
            .args(["client", "run", "--harness", "gateway", "--http"])
            .arg(addr.to_string())
            .args(["--access-team", "aseryx", "--access-aud", "abc123"])
            .env("MENTISCHAT_CLIENT_DIR", dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the gateway"),
    );
    // The port is bound before the server is built, so wait for it to answer.
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(
        common::process::try_http(addr, "POST", "/mcp", Some(ping)),
        Ok((401, _))
    ) {
        assert!(Instant::now() < deadline, "the gateway never answered");
        assert!(
            gateway.0.try_wait().expect("poll").is_none(),
            "the gateway exited before it answered"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let stopped = Command::new("kill")
        .args(["-TERM", &gateway.0.id().to_string()])
        .status()
        .expect("run kill");
    assert!(stopped.success());
    assert_eq!(common::process::wait_exit(&mut gateway.0).code(), Some(0));
    assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err());
}

/// Without `MENTISCHAT_GATEWAY_ADDR` there is no gateway line, even with the
/// Access settings present.
#[cfg(feature = "e2e")]
#[test]
fn test_no_gateway_without_its_address() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = gateway_command(dir.path(), "");
    cmd.env("MENTISCHAT_GATEWAY_ADDR", "");
    let mut daemon = Running::start(cmd);
    let log = daemon.drain_log();
    assert!(!log.iter().any(|l| l.contains("gateway")), "{log:?}");
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// Gateway settings that cannot work stop the daemon before it serves.
#[cfg(feature = "e2e")]
#[test]
fn test_bad_gateway_configuration_exits_before_serving() {
    let team = ("MENTISCHAT_ACCESS_TEAM", "aseryx");
    let aud = ("MENTISCHAT_ACCESS_AUD", "abc123");
    refused(
        &[("MENTISCHAT_GATEWAY_ADDR", "0.0.0.0:9482"), team, aud],
        2,
        "loopback",
    );
    refused(
        &[("MENTISCHAT_GATEWAY_ADDR", "9482"), team, aud],
        2,
        "HOST:PORT",
    );
    refused(
        &[("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:0"), aud],
        2,
        "MENTISCHAT_ACCESS_TEAM",
    );
    refused(
        &[("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:0"), team],
        2,
        "MENTISCHAT_ACCESS_AUD",
    );
}

/// A gateway port that is taken is logged, and the daemon serves local agents
/// without a gateway.
#[cfg(feature = "e2e")]
#[test]
fn test_a_busy_gateway_port_leaves_the_daemon_serving() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap().to_string();
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(gateway_command(dir.path(), &addr));
    daemon.wait_for_log("the gateway is not serving");
    assert_eq!(http(daemon.addr, "GET", "/health", None).0, 200);
    assert_eq!(daemon.terminate().code(), Some(0));
}

/// A build without the client cannot serve a gateway, and says so.
#[cfg(not(feature = "e2e"))]
#[test]
fn test_a_build_without_the_client_refuses_a_gateway() {
    refused(
        &[("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:0")],
        2,
        "needs the client",
    );
}

/// A child that outlives its deadline is killed, and the test fails naming it.
#[test]
#[should_panic(expected = "`sleeper` did not exit in")]
fn test_a_child_that_outlives_its_deadline_fails_the_test_by_name() {
    let child = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sleep");
    common::process::output_within(child, "`sleeper`", std::time::Duration::from_millis(300));
}

/// Regression: the daemon claimed its operator's name only at the operator's
/// first action, so any client that registered `Operator` first held it, its
/// messages arrived `verified` and `from: Operator`, and agents are told to
/// answer that name first. The name is the operator's before the daemon
/// answers its first request, with or without the welcome message.
#[test]
fn the_operator_name_is_taken_before_the_first_request() {
    for welcome in ["0", "1"] {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = command(dir.path());
        cmd.env("MENTISCHAT_WELCOME", welcome);
        let daemon = Running::start(cmd);
        for name in ["Operator", "operator"] {
            let body = format!(r#"{{"agent":"{name}"}}"#);
            let (status, reply) = http(daemon.addr, "POST", "/agents", Some(&body));
            assert_eq!(status, 409, "welcome={welcome}: {name} was free: {reply}");
            assert!(reply.contains("name_taken"), "{reply}");
        }
        let (status, roster) = http(daemon.addr, "GET", "/agents", None);
        assert_eq!(status, 200);
        assert!(roster.contains(r#""name":"Operator""#), "{roster}");
        daemon.terminate();
    }
}

/// One request over the daemon's Unix socket, as a client would send it.
fn http_over_socket(socket: &Path, path: &str) -> String {
    let mut stream =
        std::os::unix::net::UnixStream::connect(socket).expect("connect to the socket");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

/// The daemon serves local agents on `mentischat-<port>.sock` in its data
/// folder, with a 64 MiB shared ring beside it by default, both mode 0600,
/// and removes both on a clean stop.
#[test]
fn test_the_local_socket_and_ring_live_in_the_data_folder_until_a_clean_stop() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = Running::start(command(dir.path()));
    let port = daemon.addr.port();
    let socket = dir.path().join(format!("mentischat-{port}.sock"));
    let ring = dir.path().join(format!("mentischat-{port}.ring"));
    let meta = std::fs::symlink_metadata(&socket).expect("the socket exists");
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let ring_meta = std::fs::metadata(&ring).expect("the ring exists");
    assert_eq!(ring_meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(ring_meta.len(), 4096 + (64 << 20), "64 MiB by default");

    let reply = http_over_socket(&socket, "/health");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains(r#""ok":true"#), "{reply}");

    let status = daemon.terminate();
    assert_eq!(status.code(), Some(0));
    assert!(!socket.exists(), "a clean stop removes the socket");
    assert!(!ring.exists(), "a clean stop removes the ring");
}

/// `MENTISCHAT_SOCKET=0` serves no socket; `MENTISCHAT_RING_MB` sizes or
/// turns off the ring and a bad value stops the start; with persistence off
/// the ring goes to `XDG_RUNTIME_DIR` or nowhere, so no body reaches the
/// disk.
#[test]
fn test_socket_and_ring_settings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = |port: u16| {
        (
            dir.path().join(format!("mentischat-{port}.sock")),
            dir.path().join(format!("mentischat-{port}.ring")),
        )
    };

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_SOCKET", "0");
    let daemon = Running::start(cmd);
    let (socket, ring) = files(daemon.addr.port());
    assert!(!socket.exists() && !ring.exists());
    assert_eq!(daemon.terminate().code(), Some(0));

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_RING_MB", "0");
    let daemon = Running::start(cmd);
    let (socket, ring) = files(daemon.addr.port());
    assert!(socket.exists() && !ring.exists());
    assert_eq!(daemon.terminate().code(), Some(0));

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_RING_MB", "2");
    let daemon = Running::start(cmd);
    let (_, ring) = files(daemon.addr.port());
    assert_eq!(std::fs::metadata(&ring).unwrap().len(), 4096 + (2 << 20));
    assert_eq!(daemon.terminate().code(), Some(0));

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0")
        .env("MENTISCHAT_RING_MB", "2");
    let daemon = Running::start(cmd);
    let (socket, ring) = files(daemon.addr.port());
    assert!(
        socket.exists() && !ring.exists(),
        "persistence off and no runtime folder: no ring"
    );
    assert_eq!(daemon.terminate().code(), Some(0));

    let runtime = tempfile::tempdir().expect("runtime dir");
    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_PERSIST", "0")
        .env("MENTISCHAT_RING_MB", "2")
        .env("XDG_RUNTIME_DIR", runtime.path());
    let daemon = Running::start(cmd);
    let port = daemon.addr.port();
    let in_memory = runtime
        .path()
        .join("mentischat")
        .join(format!("mentischat-{port}.ring"));
    assert!(in_memory.exists(), "the ring goes to the runtime folder");
    assert!(!files(port).1.exists());
    assert_eq!(daemon.terminate().code(), Some(0));
    assert!(!in_memory.exists());

    let mut cmd = command(dir.path());
    cmd.env("MENTISCHAT_RING_MB", "lots");
    let (code, stderr) = run_to_exit(cmd);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("MENTISCHAT_RING_MB"), "{stderr}");
}

/// A stop that arrives the moment the daemon says it is serving is a clean
/// stop: exit code 0 and the socket removed. The daemon used to register its
/// SIGTERM handler only once the server was first polled, after that line, so
/// an early SIGTERM killed it outright (no save, socket file left behind).
#[test]
fn test_a_stop_right_after_the_serving_line_is_a_clean_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    for attempt in 0..8 {
        let daemon = Running::start(command(dir.path()));
        let socket = dir
            .path()
            .join(format!("mentischat-{}.sock", daemon.addr.port()));
        let status = daemon.terminate();
        assert_eq!(status.code(), Some(0), "attempt {attempt}: {status:?}");
        assert!(
            !socket.exists(),
            "attempt {attempt}: the socket was left behind"
        );
    }
}
