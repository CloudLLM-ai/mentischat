//! The stdio proxy wakes a Claude Code session: between tool calls it sends a
//! `notifications/claude/channel` event when mail is waiting for its agent,
//! and never the text, which `check_inbox` still hands out and acknowledges.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use mentischat::bus::Bus;
use mentischat::client::{proxy, Client, Daemon, Identity, CHANNEL_CAPABILITY, CHANNEL_METHOD};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Harness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Harness {
    /// A proxy for `agent` whose harness introduces itself as `client`.
    async fn start(world: &World, agent: &str, client: &str) -> (Self, Value) {
        let id = Identity::open(&world.clients, agent).unwrap();
        let signer = Client::open(id, world.daemon.clone()).unwrap();
        let (writer, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            signer,
            world.daemon.clone(),
            Default::default(),
            BufReader::new(proxy_in),
            proxy_out,
        ));
        let mut harness = Self {
            writer,
            reader: BufReader::new(from_proxy),
            next_id: 0,
        };
        let init = harness
            .rpc(
                "initialize",
                json!({ "protocolVersion": "2025-06-18", "capabilities": {},
                        "clientInfo": { "name": client, "version": "1" } }),
            )
            .await;
        harness.tool("register", json!({ "agent": agent })).await;
        (harness, init)
    }

    async fn send(&mut self, value: Value) {
        self.writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }

    /// The next line the proxy writes, if one comes within `within`.
    async fn line(&mut self, within: Duration) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(within, self.reader.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        loop {
            let reply = self.line(Duration::from_secs(10)).await.expect("a reply");
            if reply["id"] == id {
                return reply;
            }
            assert_eq!(
                reply["method"], CHANNEL_METHOD,
                "only events come between: {reply}"
            );
        }
    }

    async fn tool(&mut self, name: &str, args: Value) -> Value {
        let reply = self
            .rpc("tools/call", json!({ "name": name, "arguments": args }))
            .await;
        let result = &reply["result"];
        assert_ne!(result["isError"], true, "{name}: {reply}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

struct World {
    _bus: Arc<Bus>,
    _dir: tempfile::TempDir,
    daemon: Daemon,
    clients: std::path::PathBuf,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let app = mentischat::build_router(bus.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    World {
        _bus: bus,
        clients: dir.path().join("clients"),
        daemon: Daemon::new(addr),
        _dir: dir,
    }
}

/// Mail for an idle Claude Code session brings one event per burst, naming
/// how many wait and who sent the newest but never the text; `check_inbox`
/// then hands the mail out, and nothing more is told about it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_claude_code_session_is_told_when_mail_waits() {
    let world = world().await;
    let (mut ada, init) = Harness::start(&world, "Ada", "claude-code").await;
    let result = &init["result"];
    assert_eq!(
        result["capabilities"]["experimental"][CHANNEL_CAPABILITY],
        json!({})
    );
    assert!(result["capabilities"]["tools"].is_object(), "{result}");
    assert!(result["instructions"]
        .as_str()
        .unwrap()
        .contains("WAKING ON THIS CLIENT"));
    let (mut bob, _) = Harness::start(&world, "Bob", "codex-mcp-client").await;

    for body in ["first secret", "second secret"] {
        bob.tool(
            "send_message",
            json!({ "agent": "Bob", "to": "Ada", "body": body }),
        )
        .await;
    }
    let event = ada
        .line(Duration::from_secs(5))
        .await
        .expect("an event while idle");
    assert_eq!(event["method"], CHANNEL_METHOD, "{event}");
    assert!(event.get("id").is_none(), "a notification");
    let params = &event["params"];
    assert_eq!(params["meta"]["agent"], "Ada");
    assert_eq!(params["meta"]["from"], "Bob");
    assert_eq!(params["meta"]["waiting"], "2", "one event for the burst");
    assert!(params["meta"].get("room").is_none());
    let content = params["content"].as_str().unwrap();
    assert!(content.contains("check_inbox"), "{content}");
    assert!(!content.contains("secret"), "never the text: {content}");

    let page = ada
        .tool("check_inbox", json!({ "agent": "Ada", "wait_ms": 0 }))
        .await;
    let bodies: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(bodies, ["first secret", "second secret"]);
    assert!(
        ada.line(Duration::from_millis(800)).await.is_none(),
        "handed out: nothing more to tell"
    );
}

/// A room message names its room, and mail that lands while the agent is in
/// a tool call that does not read it is told once the call is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn room_mail_and_mail_during_a_call_are_told() {
    let world = world().await;
    let (mut ada, _) = Harness::start(&world, "Ada", "Claude-Code").await;
    let (mut bob, _) = Harness::start(&world, "Bob", "codex-mcp-client").await;
    ada.tool("create_room", json!({ "agent": "Ada", "room": "ops" }))
        .await;
    bob.tool("join_room", json!({ "agent": "Bob", "room": "ops" }))
        .await;
    // Joining may itself be news for Ada; take it out of the way.
    ada.tool("check_inbox", json!({ "agent": "Ada", "wait_ms": 0 }))
        .await;
    while ada.line(Duration::from_millis(500)).await.is_some() {}

    bob.tool(
        "send_message",
        json!({ "agent": "Bob", "room": "ops", "body": "standup?" }),
    )
    .await;
    // Ada is busy with another tool while it lands.
    ada.tool("list_rooms", json!({ "agent": "Ada" })).await;
    let event = ada
        .line(Duration::from_secs(5))
        .await
        .expect("told after the call");
    assert_eq!(event["method"], CHANNEL_METHOD, "{event}");
    assert_eq!(event["params"]["meta"]["room"], "ops");
    assert_eq!(event["params"]["meta"]["from"], "Bob");
    assert!(event["params"]["content"]
        .as_str()
        .unwrap()
        .contains("newest from Bob in #ops"));
}

/// Other harnesses get neither the capability nor events: their clients
/// may not expect a server to speak first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_harnesses_get_no_channel_events() {
    let world = world().await;
    let (mut ada, init) = Harness::start(&world, "Ada", "codex-mcp-client").await;
    assert!(init["result"]["capabilities"].get("experimental").is_none());
    assert!(!init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("WAKING ON THIS CLIENT"));
    let (mut bob, _) = Harness::start(&world, "Bob", "claude-code").await;
    bob.tool(
        "send_message",
        json!({ "agent": "Bob", "to": "Ada", "body": "hi" }),
    )
    .await;
    assert!(ada.line(Duration::from_secs(1)).await.is_none());
    let page = ada
        .tool("check_inbox", json!({ "agent": "Ada", "wait_ms": 2000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "hi");
}

/// A daemon on its own runtime at `addr` (a free port when `None`), over the
/// data directory `data`: dropping the returned runtime kills it and every
/// connection it held, as a process exit would.
fn daemon_runtime(
    data: &std::path::Path,
    addr: Option<SocketAddr>,
) -> (tokio::runtime::Runtime, SocketAddr) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let bus = Arc::new(
        Bus::new(data)
            .unwrap()
            .with_store(&data.join("mail.db"))
            .unwrap()
            .with_signatures_required(),
    );
    let bound = rt.block_on(async {
        let listener =
            tokio::net::TcpListener::bind(addr.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap()))
                .await
                .unwrap();
        let bound = listener.local_addr().unwrap();
        let app = mentischat::build_router(bus);
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        bound
    });
    (rt, bound)
}

/// An idle channel proxy whose daemon restarts, with no tool call after it,
/// reopens its stream by itself and still tells of mail sent afterwards
/// (issue 67: it used to wait on a watch that never changed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_channel_survives_a_daemon_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("daemon");
    let clients = dir.path().join("clients");
    let d = data.clone();
    let (first, addr) = tokio::task::spawn_blocking(move || daemon_runtime(&d, None))
        .await
        .unwrap();
    let world = World {
        _bus: Arc::new(Bus::new(&dir.path().join("unused")).unwrap()),
        clients: clients.clone(),
        daemon: Daemon::new(addr),
        _dir: tempfile::tempdir().unwrap(),
    };
    let (mut ada, _) = Harness::start(&world, "Ada", "claude-code").await;
    let (mut bob, _) = Harness::start(&world, "Bob", "codex-mcp-client").await;
    bob.tool(
        "send_message",
        json!({ "agent": "Bob", "to": "Ada", "body": "one" }),
    )
    .await;
    ada.line(Duration::from_secs(5))
        .await
        .expect("the first event");
    ada.tool("check_inbox", json!({ "agent": "Ada", "wait_ms": 0 }))
        .await;

    // Restart on the same port and data, and touch nothing on Ada's side.
    // A round trip: the proxy has answered everything and waits for the
    // next request or for mail, which is the state under test.
    ada.rpc("ping", json!({})).await;
    let d = data.clone();
    let second = tokio::task::spawn_blocking(move || {
        drop(first);
        daemon_runtime(&d, Some(addr)).0
    })
    .await
    .unwrap();
    let started = std::time::Instant::now();
    let receipt = bob
        .tool(
            "send_message",
            json!({ "agent": "Bob", "to": "Ada", "body": "two" }),
        )
        .await;
    assert!(
        receipt["id"].is_string() || receipt["id"].is_number(),
        "{receipt}"
    );
    let event = ada.line(Duration::from_secs(15)).await;
    assert!(started.elapsed() < Duration::from_secs(15));
    let event = event.expect("an event for mail sent after the restart");
    assert_eq!(event["method"], CHANNEL_METHOD, "{event}");
    second.shutdown_background();
}
