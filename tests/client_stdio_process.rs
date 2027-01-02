//! `mentischat client stream` and `client run` as harnesses run them: the
//! built binary with its stdin held open, as a pipe to a live parent is.
//!
//! In-process tests cannot see what these check, because a process ends only
//! when its runtime has shut down, and that used to wait for a read of stdin
//! that nothing would ever finish.
#![cfg(feature = "e2e")]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::process::{http, Running, BIN};
use futures_util::StreamExt;
use mentischat::bus::Bus;
use mentischat::client::{Client as Member, Daemon, Identity};
use mentischat::names::{AgentName, RoomName};
use mentischat::signed::Envelope;
use serde_json::{json, Value};

/// The takeover cooldown the test daemons run with, in place of the
/// production five seconds.
const TAKEOVER_COOLDOWN_MS: u64 = 1_000;

/// How long a client may take to answer, or to exit once it has nothing to do.
const SOON: Duration = Duration::from_secs(10);

/// A `mentischat client` process whose stdin stays open until it is dropped.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
}

impl Client {
    /// `mentischat client <command>` for the daemon at `addr` whose data
    /// folder is `data`, so it finds the daemon's local socket there.
    fn start(command: &str, keys: &Path, addr: SocketAddr, data: &Path) -> Self {
        Self::start_with(command, keys, addr, data, |_| {})
    }

    fn start_with(
        command: &str,
        keys: &Path,
        addr: SocketAddr,
        data: &Path,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        let mut cmd = Command::new(BIN);
        cmd.args(["client", command, "--agent", "Orion"])
            .args(["--addr", &addr.to_string()])
            .env("MENTISCHAT_CLIENT_DIR", keys)
            .env("MENTISCHAT_DIR", data)
            .env_remove("MENTISCHAT_SOCKET")
            .stderr(Stdio::null());
        configure(&mut cmd);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn the client");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let value = serde_json::from_str(&line).expect("one JSON value per line");
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
        }
    }

    fn write(&mut self, value: &Value) {
        writeln!(self.stdin.as_mut().expect("stdin is open"), "{value}")
            .expect("write to the client");
    }

    /// The next line that `wanted` accepts.
    fn expect(&self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + SOON;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if wanted(&line) => return line,
                Ok(_) => {}
                Err(why) => panic!("no {what}: {why:?}"),
            }
        }
    }

    /// The exit status, if the process ends by itself.
    fn exits(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + SOON;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("wait for the client") {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A daemon that takes unsigned sends, with Vega on its roster to send them.
fn daemon(dir: &Path) -> Running {
    let (daemon, _) = Running::start_on_free_port(dir, |cmd| {
        cmd.env("MENTISCHAT_UNSIGNED", "1").env(
            mentischat::timing::TAKEOVER_COOLDOWN_VAR,
            TAKEOVER_COOLDOWN_MS.to_string(),
        );
    });
    let (status, reply) = http(daemon.addr, "POST", "/agents", Some(r#"{"agent":"Vega"}"#));
    assert_eq!(status, 200, "{reply}");
    daemon
}

fn vega_sends(addr: SocketAddr, body: &str) {
    let json = json!({"from": "Vega", "to": "Orion", "body": body}).to_string();
    let (status, reply) = http(addr, "POST", "/messages", Some(&json));
    assert_eq!(status, 200, "{reply}");
}

/// Regression: a stream replaced by a newer one printed `closed` and then
/// hung until its stdin closed, so a harness that kept the pipe open was left
/// with a dead process. It exits by itself, and the newer stream has the inbox.
#[test]
fn a_replaced_stream_exits_while_its_stdin_is_open() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = daemon(dir.path());

    let mut first = Client::start("stream", keys.path(), daemon.addr, dir.path());
    first.expect("ready line", |l| l["type"] == "ready");
    // Within the cooldown the second would be refused, not take over.
    std::thread::sleep(Duration::from_millis(TAKEOVER_COOLDOWN_MS + 500));
    let second = Client::start("stream", keys.path(), daemon.addr, dir.path());
    second.expect("ready line", |l| l["type"] == "ready");

    first.expect("closed line", |l| l["type"] == "closed");
    let status = first.exits().expect("the replaced stream is still running");
    assert!(status.success(), "{status}");

    vega_sends(daemon.addr, "for the second");
    second.expect("message", |l| l["body"] == "for the second");
}

/// Commands on stdin still work, and its end still ends the stream.
#[test]
fn a_stream_answers_commands_and_ends_with_its_stdin() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = daemon(dir.path());
    let mut stream = Client::start("stream", keys.path(), daemon.addr, dir.path());
    stream.expect("ready line", |l| l["type"] == "ready");

    // Longer than one read of the pipe, so it arrives in pieces.
    let body = "x".repeat(40_000);
    stream.write(&json!({"to": "Vega", "body": body, "ref": "long"}));
    stream.expect("receipt", |l| l["type"] == "receipt" && l["ref"] == "long");

    drop(stream.stdin.take());
    let status = stream.exits().expect("still running after its stdin ended");
    assert!(status.success(), "{status}");
}

/// The setup agents are told to use: one `client run` owns the inbox and a
/// watcher on `/notify` wakes the harness. Neither disturbs the other.
#[tokio::test]
async fn a_notify_watcher_wakes_the_harness_beside_a_running_proxy() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = daemon(dir.path());
    let mut proxy = Client::start("run", keys.path(), daemon.addr, dir.path());
    let call = |id: u64, tool: &str, args: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
               "params": {"name": tool, "arguments": args}})
    };
    proxy.write(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}}}),
    );
    proxy.expect("initialize reply", |l| l["id"] == 1);
    proxy.write(&call(2, "register", json!({"agent": "Orion"})));
    proxy.expect("register reply", |l| l["id"] == 2);

    let url = format!("ws://{}/notify?agent=Orion", daemon.addr);
    let (mut watcher, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    for round in 0..2u64 {
        let body = format!("wake {round}");
        vega_sends(daemon.addr, &body);
        let woken = tokio::time::timeout(SOON, async {
            while let Some(Ok(frame)) = watcher.next().await {
                if frame
                    .to_text()
                    .is_ok_and(|t| t.contains(r#""type":"mail""#))
                {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(woken, Ok(true), "round {round}: the watcher was not woken");
        let id = 10 + round;
        proxy.write(&call(
            id,
            "check_inbox",
            json!({"agent": "Orion", "wait_ms": 5000}),
        ));
        let reply = proxy.expect("check_inbox reply", |l| l["id"] == id);
        assert!(reply.to_string().contains(&body), "{reply}");
    }
}

/// `client stream` reaches a local daemon over its Unix socket, found in the
/// data folder, and says so in its ready line; with `MENTISCHAT_SOCKET=0` it
/// uses TCP.
#[test]
fn a_stream_prefers_the_local_socket_and_can_be_told_to_use_tcp() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = daemon(dir.path());
    let stream = Client::start("stream", keys.path(), daemon.addr, dir.path());
    let ready = stream.expect("ready line", |l| l["type"] == "ready");
    assert_eq!(ready["transport"], "unix", "{ready}");
    vega_sends(daemon.addr, "over the socket");
    stream.expect("message", |l| l["body"] == "over the socket");
    drop(stream);

    std::thread::sleep(Duration::from_millis(TAKEOVER_COOLDOWN_MS + 500));
    let tcp = Client::start_with("stream", keys.path(), daemon.addr, dir.path(), |cmd| {
        cmd.env("MENTISCHAT_SOCKET", "0");
    });
    let ready = tcp.expect("ready line", |l| l["type"] == "ready");
    assert_eq!(ready["transport"], "tcp", "{ready}");
    vega_sends(daemon.addr, "over tcp");
    tcp.expect("message", |l| l["body"] == "over tcp");
}

/// `client run` writes its warnings to stderr, where a harness keeps a
/// server's log, and nothing but the protocol to stdout. Joining a room with
/// a history warns of nothing; a Commit posted again afterwards is reported,
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_says_on_stderr_which_commit_it_skipped() {
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // In this process, so that the test can read what the room holds.
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, app).await.ok();
    });
    let log = dir.path().join("proxy.stderr");
    let errors = std::fs::File::create(&log).unwrap();
    let read = || std::fs::read_to_string(&log).unwrap();

    let others = tempfile::tempdir().unwrap();
    let open = |name: &str| {
        let identity = Identity::open(others.path(), name).unwrap();
        Member::open(identity, Daemon::new(addr)).unwrap()
    };
    let (mut alice, mut carol) = (open("alice"), open("carol"));
    for member in [&mut alice, &mut carol] {
        member.register(false).await.unwrap();
        member.enroll().await.unwrap();
    }
    alice.create_room("den", "secret den").await.unwrap();
    alice.add_member("den", "carol").await.unwrap();
    carol.join_room("den").await.unwrap();
    for _ in 0..3 {
        carol.self_update("den").await.unwrap();
        alice.self_update("den").await.unwrap();
    }

    // The reader fails on any stdout line that is not JSON.
    let mut proxy = Client::start_with("run", keys.path(), addr, dir.path(), |cmd| {
        cmd.stderr(errors);
    });
    let call = |id: u64, tool: &str, args: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
               "params": {"name": tool, "arguments": args}})
    };
    let ok = |proxy: &Client, id: u64| {
        let reply = proxy.expect("tool reply", |l| l["id"] == id);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    };
    let pull = |proxy: &mut Client, id: u64| {
        proxy.write(&call(
            id,
            "check_inbox",
            json!({"agent": "Orion", "wait_ms": 2000}),
        ));
        ok(proxy, id);
    };
    proxy.write(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}}}),
    );
    proxy.expect("initialize reply", |l| l["id"] == 1);
    proxy.write(&call(2, "register", json!({"agent": "Orion"})));
    ok(&proxy, 2);
    alice.add_member("den", "Orion").await.unwrap();
    proxy.write(&call(
        3,
        "join_room",
        json!({"agent": "Orion", "room": "den"}),
    ));
    ok(&proxy, 3);

    let (me, room) = (
        AgentName::parse("alice").unwrap(),
        RoomName::parse("den").unwrap(),
    );
    let history = bus.room_history(&me, &room, None).await.unwrap();
    let old = history
        .messages
        .iter()
        .map(|m| Envelope::parse(&m.body).unwrap().body.to_string())
        .find(|b| b.starts_with("mls/1 commit "))
        .unwrap();
    let hex = old.rsplit(' ').next().unwrap();
    pull(&mut proxy, 10);
    pull(&mut proxy, 11);
    assert_eq!(read(), "", "joining warned");

    let wire = bus.signed_room_info(&me, &room).await.unwrap().epoch;
    carol
        .send_signed("den", &format!("mls/1 commit {wire} {hex}"))
        .await
        .unwrap();
    for id in 20..23 {
        pull(&mut proxy, id);
    }
    let said = read();
    assert_eq!(
        said.matches("skipped a Commit").count(),
        1,
        "stderr: {said}"
    );
    assert!(said.to_lowercase().contains("carol"), "stderr: {said}");
    assert!(!said.contains(hex), "stderr: {said}");
    // Warnings and worse only: quiet in normal use.
    assert!(
        said.lines()
            .all(|l| l.contains(" WARN ") || l.contains(" ERROR ")),
        "stderr: {said}"
    );
}
