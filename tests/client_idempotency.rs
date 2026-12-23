//! `idempotency_key` across versions (issue 66): a key is never silently
//! dropped. The daemon's own MCP schema does not advertise it (a 0.5 signing
//! proxy passes that schema through but cannot forward the key); the 0.6
//! client adds it to the schema it shows the model, and refuses an explicit
//! key when the daemon does not list the `idempotency` feature in `/health`.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::routing::get;
use mentischat::bus::Bus;
use mentischat::client::{proxy, Client, Daemon, Identity};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A proxy over in-memory pipes, speaking MCP lines.
struct Harness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Harness {
    fn start(daemon: &Daemon, clients: &std::path::Path, agent: &str) -> Self {
        let id = Identity::open(clients, agent).unwrap();
        let signer = Client::open(id, daemon.clone()).unwrap();
        let (writer, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            signer,
            daemon.clone(),
            Default::default(),
            BufReader::new(proxy_in),
            proxy_out,
        ));
        Self {
            writer,
            reader: BufReader::new(from_proxy),
            next_id: 0,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let request =
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params });
        self.writer
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(10), self.reader.read_line(&mut line))
            .await
            .expect("a reply in time")
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// A tool call's result: whether it failed, and its JSON text.
    async fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self
            .rpc("tools/call", json!({ "name": name, "arguments": args }))
            .await;
        let result = &reply["result"];
        let body = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        (result["isError"] == true, body)
    }
}

/// A signature-requiring daemon; with `old` it answers `/health` as a 0.5
/// daemon does, without `features`.
async fn daemon(old: bool) -> (Daemon, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let real = mentischat::build_router(bus);
    let app = if old {
        axum::Router::new()
            .route(
                "/health",
                get(|| async { axum::Json(json!({ "ok": true })) }),
            )
            .fallback_service(real)
    } else {
        real
    };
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
    (Daemon::new(addr), dir)
}

fn property_names(tools: &Value, tool: &str) -> Vec<String> {
    let tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == tool)
        .unwrap();
    tool["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

/// The daemon's own schema omits the key, so a 0.5 proxy passing it through
/// never offers a field it cannot forward; the 0.6 client adds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_new_client_advertises_the_key() {
    let (daemon, dir) = daemon(false).await;
    let raw = daemon
        .call(
            "POST",
            "/mcp",
            Some(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} })),
        )
        .await
        .unwrap();
    assert!(
        !property_names(&raw, "send_message").contains(&"idempotency_key".to_string()),
        "{raw}"
    );
    let mut ada = Harness::start(&daemon, &dir.path().join("clients"), "Ada");
    let listed = ada.rpc("tools/list", json!({})).await;
    assert!(property_names(&listed, "send_message").contains(&"idempotency_key".to_string()));
}

/// Against a current daemon a retried key delivers once and returns the
/// first receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_key_delivers_once_on_a_current_daemon() {
    let (daemon, dir) = daemon(false).await;
    let clients = dir.path().join("clients");
    let (mut ada, mut bob) = (
        Harness::start(&daemon, &clients, "Ada"),
        Harness::start(&daemon, &clients, "Bob"),
    );
    ada.tool("register", json!({ "agent": "Ada" })).await;
    bob.tool("register", json!({ "agent": "Bob" })).await;
    let send = json!({ "agent": "Ada", "from": "Ada", "to": "Bob", "body": "once", "idempotency_key": "job-1" });
    let (e1, first) = ada.tool("send_message", send.clone()).await;
    let (e2, second) = ada.tool("send_message", send).await;
    assert!(!e1 && !e2, "{first} {second}");
    assert_eq!(first["id"], second["id"]);
    let (_, page) = bob
        .tool("check_inbox", json!({ "agent": "Bob", "wait_ms": 0 }))
        .await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 1, "{page}");
}

/// A daemon that predates the feature would ignore the key: the client
/// refuses it with a clear error and delivers nothing, while a send without
/// a key still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_key_is_refused_by_a_daemon_without_the_feature() {
    let (daemon, dir) = daemon(true).await;
    let clients = dir.path().join("clients");
    let (mut ada, mut bob) = (
        Harness::start(&daemon, &clients, "Ada"),
        Harness::start(&daemon, &clients, "Bob"),
    );
    ada.tool("register", json!({ "agent": "Ada" })).await;
    bob.tool("register", json!({ "agent": "Bob" })).await;
    let keyed = json!({ "agent": "Ada", "from": "Ada", "to": "Bob", "body": "keyed", "idempotency_key": "job-1" });
    let (err, body) = ada.tool("send_message", keyed).await;
    assert!(err, "{body}");
    assert_eq!(body["error"], "idempotency_unsupported", "{body}");
    let plain = json!({ "agent": "Ada", "from": "Ada", "to": "Bob", "body": "plain" });
    let (err, body) = ada.tool("send_message", plain).await;
    assert!(!err, "ordinary sends keep working: {body}");
    let (_, page) = bob
        .tool("check_inbox", json!({ "agent": "Bob", "wait_ms": 0 }))
        .await;
    let bodies: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["plain"], "the keyed send delivered nothing");
}
