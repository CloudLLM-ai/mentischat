//! What the gateway's request log says about a caller: a keyed id by default,
//! and the Access token's email only when the operator asks. These tests read
//! this thread's log, so they live apart from the tests that run many gateways
//! at once.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use common::access::{claims_without, sign, TestAccess, KEY_A_DER, KID};
use mentischat::bus::Bus;
use mentischat::client::gateway::{self, GatewayConfig};
use mentischat::client::{Daemon, UpdatePolicy};
use mentischat::tui::LogBuffer;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A daemon that requires signed writes, and the folder the gateway keeps
/// its files in.
struct World {
    _dir: tempfile::TempDir,
    daemon: Daemon,
    clients: std::path::PathBuf,
}

async fn new_world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    World {
        clients: dir.path().join("clients"),
        daemon: Daemon::new(addr),
        _dir: dir,
    }
}

fn config(access: &TestAccess, log_email: bool) -> GatewayConfig {
    GatewayConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        access: access.config(),
        max_names: 16,
        rate_limit: 10_000,
        max_in_flight: mentischat::client::gateway::MAX_IN_FLIGHT,
        read_timeout: mentischat::client::gateway::READ_TIMEOUT,
        drain_timeout: mentischat::client::gateway::supervisor::DRAIN_TIMEOUT,
        log_email,
    }
}

/// A gateway on a loopback port, and how to stop it.
struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Running {
    async fn stop(self) {
        let _ = self.stop.send(());
        tokio::time::timeout(std::time::Duration::from_secs(5), self.task)
            .await
            .expect("the gateway did not stop in 5s")
            .unwrap();
    }
}

async fn start(world: &World, config: GatewayConfig) -> Running {
    let bound = gateway::bind(
        &world.clients,
        world.daemon.clone(),
        UpdatePolicy::default(),
        config,
    )
    .await
    .unwrap();
    let addr = bound.addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        bound
            .run_until(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    Running { addr, stop, task }
}

/// A ping with `token`: the status.
async fn ping(gateway: &Running, token: &str) -> u16 {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap()
        .post(format!("http://{}/mcp", gateway.addr))
        .header("cf-access-jwt-assertion", token)
        .body(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("no answer to the ping from {} in 30s: {e}", gateway.addr))
        .status()
        .as_u16()
}

/// The `gateway request` lines logged so far.
fn requests(logs: &LogBuffer) -> Vec<String> {
    logs.lines()
        .into_iter()
        .filter(|l| l.contains("gateway request"))
        .collect()
}

/// The caller id of a request line.
fn caller(line: &str) -> String {
    line.split("caller=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no caller in {line}"))
        .to_string()
}

#[tokio::test]
async fn the_log_names_a_caller_by_a_keyed_id_and_not_by_email() {
    let (logs, _guard) = common::capture_logs();
    let (world, access) = (new_world().await, TestAccess::start().await);
    let first = start(&world, config(&access, false)).await;
    assert_eq!(ping(&first, &access.token()).await, 200);
    assert_eq!(ping(&first, &access.token()).await, 200);
    let lines = requests(&logs);
    assert_eq!(lines.len(), 2, "{:?}", logs.lines());
    let id = caller(&lines[0]);
    assert_eq!(id, caller(&lines[1]), "one person, one id");
    assert_eq!(id.len(), 12, "{id}");
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
    let text = logs.lines().join("\n");
    assert!(!text.contains("someone@example.com"), "{text}");
    assert!(!text.contains("email="), "{text}");
    first.stop().await;

    // The key is kept in the gateway's folder: a gateway started later there
    // gives the same person the same id.
    let again = start(&world, config(&access, false)).await;
    assert_eq!(ping(&again, &access.token()).await, 200);
    assert_eq!(
        caller(&requests(&logs)[2]),
        id,
        "the key survives a restart"
    );
    again.stop().await;

    // Another install has another key, so another id for the same address.
    let (other_world, other_access) = (new_world().await, TestAccess::start().await);
    let other = start(&other_world, config(&other_access, false)).await;
    assert_eq!(ping(&other, &other_access.token()).await, 200);
    assert_ne!(
        caller(&requests(&logs)[3]),
        id,
        "the id is keyed per install"
    );
    other.stop().await;
}

#[tokio::test]
async fn the_address_is_logged_beside_the_id_when_the_operator_asks() {
    let (logs, _guard) = common::capture_logs();
    let (world, access) = (new_world().await, TestAccess::start().await);
    let gateway = start(&world, config(&access, true)).await;
    assert_eq!(ping(&gateway, &access.token()).await, 200);
    let lines = requests(&logs);
    assert_eq!(lines.len(), 1, "{:?}", logs.lines());
    assert!(
        lines[0].contains("email=someone@example.com"),
        "{}",
        lines[0]
    );
    assert_ne!(caller(&lines[0]), "someone@example.com", "{}", lines[0]);
    gateway.stop().await;
}

#[tokio::test]
async fn a_token_with_no_email_has_no_caller_id() {
    let (logs, _guard) = common::capture_logs();
    let (world, access) = (new_world().await, TestAccess::start().await);
    let gateway = start(&world, config(&access, true)).await;
    let service = sign(KEY_A_DER, Some(KID), &claims_without("email"));
    assert_eq!(ping(&gateway, &service).await, 200);
    let lines = requests(&logs);
    assert_eq!(lines.len(), 1, "{:?}", logs.lines());
    assert_eq!(caller(&lines[0]), "-", "{}", lines[0]);
    assert!(lines[0].contains("email=-"), "{}", lines[0]);
    gateway.stop().await;
}

#[tokio::test]
async fn the_caller_key_is_private_to_the_user_and_a_loose_one_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let (world, access) = (new_world().await, TestAccess::start().await);
    start(&world, config(&access, false)).await.stop().await;
    let path = mentischat::client::harness_dir(&world.clients, "gateway").join("caller-id.key");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    // The key is not a name's key folder, so it takes no name's slot.
    assert!(!path.is_dir());

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let refused = gateway::bind(
        &world.clients,
        world.daemon.clone(),
        UpdatePolicy::default(),
        config(&access, false),
    )
    .await;
    let Err(error) = refused else {
        panic!("a key open to other users was accepted");
    };
    assert!(
        error.to_string().contains("accessible to other users"),
        "{error}"
    );
}

#[tokio::test]
async fn unreadable_caller_key_fails_bind_and_outcomes_and_ua_truncation_are_logged() {
    use std::os::unix::fs::PermissionsExt;

    // 1. An unreadable caller-id.key (mode 0000) returns Storage error, not NotFound.
    let (world, access) = (new_world().await, TestAccess::start().await);
    let key_path = mentischat::client::harness_dir(&world.clients, "gateway").join("caller-id.key");
    std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
    std::fs::write(&key_path, "00".repeat(32)).unwrap();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let refused = gateway::bind(
        &world.clients,
        world.daemon.clone(),
        UpdatePolicy::default(),
        config(&access, false),
    )
    .await;
    assert!(refused.is_err(), "unreadable caller-id.key must fail bind");
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::remove_file(&key_path).unwrap();

    // 2. Log lines record tool outcomes (is_error, tool_error), rpc_error, and exact 128-char User-Agent cutoff.
    let (logs, _guard) = common::capture_logs();
    let gateway = start(&world, config(&access, false)).await;
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap();
    let post = |body: serde_json::Value, ua: &str| {
        client
            .post(format!("http://{}/mcp", gateway.addr))
            .header("cf-access-jwt-assertion", access.token())
            .header("user-agent", ua)
            .body(body.to_string())
            .send()
    };

    // Successful tool call + exact 128-char User-Agent (not truncated).
    let ua_128 = "u".repeat(128);
    let resp = post(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "register", "arguments": { "agent": "Vega" } } }),
        &ua_128,
    )
    .await
    .unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    // Failing tool call (isError: true, error: register_first) + 129-char User-Agent (truncated with ...).
    let ua_129 = "v".repeat(129);
    let resp = post(
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "check_inbox", "arguments": { "agent": "Ghost" } } }),
        &ua_129,
    )
    .await
    .unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    // Unknown JSON-RPC method -> rpc_error=-32601 + 127-char User-Agent (not truncated).
    let ua_127 = "w".repeat(127);
    let resp = post(
        json!({ "jsonrpc": "2.0", "id": 3, "method": "no_such_method" }),
        &ua_127,
    )
    .await
    .unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    let lines = requests(&logs);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(
        lines[0].contains("is_error=false")
            && lines[0].contains("tool_error=-")
            && lines[0].contains(&format!("user_agent={ua_128}"))
            && !lines[0].contains("..."),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("is_error=true")
            && lines[1].contains("tool_error=register_first")
            && lines[1].contains(&format!("user_agent={}...", "v".repeat(128))),
        "{}",
        lines[1]
    );
    assert!(
        lines[2].contains("rpc_error=-32601")
            && lines[2].contains(&format!("user_agent={ua_127}"))
            && !lines[2].contains("..."),
        "{}",
        lines[2]
    );
    gateway.stop().await;
}
