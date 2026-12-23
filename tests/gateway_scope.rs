//! The supervised gateway's stop, over real HTTP: a tool call that is waiting
//! for mail when the gateway is switched off is not cut off, and the gateway
//! is not reported stopped until that call has ended. A call that is still
//! alive holds its name, so the next generation's call as that name is refused
//! (`name_in_use`) until it has ended: the test reads the new generation to
//! tell.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::access::TestAccess;
use mentischat::bus::Bus;
use mentischat::client::gateway::supervisor::{serve, DRAIN_TIMEOUT};
use mentischat::client::gateway::GatewayConfig;
use mentischat::gateway_link::{GatewayLink, GatewayState};
use serde_json::{json, Value};

/// A daemon on a loopback port and a folder for the gateway's keys.
struct World {
    dir: tempfile::TempDir,
    bus: Arc<Bus>,
    daemon: SocketAddr,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    World { dir, bus, daemon }
}

fn config(access: &TestAccess) -> GatewayConfig {
    GatewayConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        access: access.config(),
        max_names: 16,
        rate_limit: 10_000,
        max_in_flight: mentischat::client::gateway::MAX_IN_FLIGHT,
        read_timeout: mentischat::client::gateway::READ_TIMEOUT,
        drain_timeout: mentischat::client::gateway::supervisor::DRAIN_TIMEOUT,
        log_email: false,
    }
}

/// The state once `pred` holds.
async fn until(link: &GatewayLink, pred: impl Fn(&GatewayState) -> bool) -> GatewayState {
    let mut state = link.subscribe();
    let found = tokio::time::timeout(Duration::from_secs(60), state.wait_for(|s| pred(s)))
        .await
        .expect("the state was never reached")
        .expect("the link closed");
    found.clone()
}

fn serving_at(state: &GatewayState) -> SocketAddr {
    match state {
        GatewayState::Serving { addr } => *addr,
        other => panic!("not serving: {other:?}"),
    }
}

/// The result of a spawned call, once it ends: the test fails after 30 seconds
/// and names the call that never ended.
async fn ended<T>(call: tokio::task::JoinHandle<T>, what: &str) -> T {
    tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .unwrap_or_else(|_| panic!("{what} did not end in 30s"))
        .unwrap()
}

/// One tool call through the gateway at `addr`: the HTTP status, whether the
/// tool reported an error, and its JSON answer.
async fn call(addr: SocketAddr, token: &str, tool: &str, args: Value) -> (u16, bool, Value) {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": args } });
    let response = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
        .post(format!("http://{addr}/mcp"))
        .header("cf-access-jwt-assertion", token)
        .body(request.to_string())
        .send()
        .await
        .unwrap_or_else(|e| panic!("no answer to {tool} from {addr} in 30s: {e}"));
    let status = response.status().as_u16();
    let reply: Value = response.json().await.unwrap_or(Value::Null);
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or("null");
    (
        status,
        result["isError"] == true,
        serde_json::from_str(text).unwrap_or(Value::Null),
    )
}

/// A `check_inbox` that waits for mail longer than the old five second stop
/// allowance is still alive when the gateway is switched off. It ends by
/// itself, answered and not cut off, before the gateway is reported stopped,
/// so the next generation can use the name at once and gets the mail sent to
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_waiting_when_the_gateway_is_switched_off_ends_before_stopped() {
    // The production drain is `DRAIN_TIMEOUT` (12 s, past the old five
    // second stop allowance); the test shortens it so the call waits
    // 2.5 s inside a 4 s drain: it outlives the stop signal and ends by
    // itself, answered, before the drain would cut it.
    const WAIT_MS: u64 = 2_500;
    const DRAIN: Duration = Duration::from_millis(4_000);
    assert!(Duration::from_millis(WAIT_MS) < DRAIN);
    assert!(DRAIN_TIMEOUT > Duration::from_secs(5));

    let world = world().await;
    let access = TestAccess::start().await;
    let mut settings = config(&access);
    settings.drain_timeout = DRAIN;
    let link = GatewayLink::new();
    let supervisor = serve(
        link.clone(),
        world.dir.path().join("clients"),
        world.daemon,
        settings,
    );
    let token = access.token();
    let first = serving_at(&until(&link, |s| matches!(s, GatewayState::Serving { .. })).await);
    for name in ["Vega", "Rigel"] {
        let (status, err, reply) = call(first, &token, "register", json!({ "agent": name })).await;
        assert_eq!((status, err), (200, false), "{reply}");
    }

    let waiting = {
        let token = token.clone();
        tokio::spawn(async move {
            call(
                first,
                &token,
                "check_inbox",
                json!({ "agent": "Vega", "wait_ms": WAIT_MS }),
            )
            .await
        })
    };
    // Let the call reach the gateway and park.
    tokio::time::sleep(Duration::from_millis(500)).await;

    link.set_wanted(false).unwrap();
    until(&link, |s| matches!(s, GatewayState::Stopped)).await;
    assert!(
        tokio::net::TcpStream::connect(first).await.is_err(),
        "the old listener is still open"
    );
    link.set_wanted(true).unwrap();
    let second = serving_at(&until(&link, |s| matches!(s, GatewayState::Serving { .. })).await);

    // The old call has let go of its name: the new generation uses it at once.
    let (status, err, sent) = call(
        second,
        &token,
        "send_message",
        json!({ "from": "Rigel", "to": "Vega", "body": "for the new generation" }),
    )
    .await;
    assert_eq!((status, err), (200, false), "{sent}");
    let (status, err, page) = call(
        second,
        &token,
        "check_inbox",
        json!({ "agent": "Vega", "wait_ms": 1000 }),
    )
    .await;
    assert_eq!(
        (status, err),
        (200, false),
        "the old call still held the name: {page}"
    );
    assert_eq!(
        page["messages"][0]["body"], "for the new generation",
        "{page}"
    );

    // The old call was answered, not cut off, and did not take the mail.
    let (status, err, old) = ended(waiting, "the old call").await;
    assert_eq!((status, err), (200, false), "{old}");
    assert_eq!(old["messages"], json!([]), "{old}");
    supervisor.shutdown().await;
}

/// The daemon stops its gateway with [`Supervisor::shutdown`] before it closes
/// the mailbox. A call waiting then ends cleanly: answered, with the mailbox
/// still open for as long as the gateway drains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_lets_a_waiting_call_end_while_the_mailbox_is_open() {
    const WAIT_MS: u64 = 2_000;
    let world = world().await;
    let access = TestAccess::start().await;
    let link = GatewayLink::new();
    let supervisor = serve(
        link.clone(),
        world.dir.path().join("clients"),
        world.daemon,
        config(&access),
    );
    let token = access.token();
    let addr = serving_at(&until(&link, |s| matches!(s, GatewayState::Serving { .. })).await);
    let (status, err, reply) = call(addr, &token, "register", json!({ "agent": "Vega" })).await;
    assert_eq!((status, err), (200, false), "{reply}");
    let waiting = {
        let token = token.clone();
        tokio::spawn(async move {
            call(
                addr,
                &token,
                "check_inbox",
                json!({ "agent": "Vega", "wait_ms": WAIT_MS }),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;

    let began = std::time::Instant::now();
    supervisor.shutdown().await;
    assert!(
        !world.bus.is_closed(),
        "the mailbox closed before the gateway stopped"
    );
    assert!(
        began.elapsed() >= Duration::from_millis(WAIT_MS - 700),
        "the shutdown did not wait for the call: {:?}",
        began.elapsed()
    );
    assert_eq!(link.state(), GatewayState::Stopped);
    let (status, err, page) = ended(waiting, "the waiting call").await;
    assert_eq!((status, err), (200, false), "{page}");
    assert_eq!(page["messages"], json!([]), "{page}");
    world.bus.close().await;
}

/// `Scope::len` and `Scope::is_empty` accurately count admitted work.
#[test]
fn scope_len_and_is_empty_track_admitted_work() {
    let scope = mentischat::client::gateway::scope::Scope::new();
    assert!(scope.is_empty());
    assert_eq!(scope.len(), 0);
    let first = scope.admit().expect("open scope admits");
    assert!(!scope.is_empty());
    assert_eq!(scope.len(), 1);
    let second = scope.admit().expect("open scope admits second");
    assert!(!scope.is_empty());
    assert_eq!(scope.len(), 2);
    drop(first);
    assert_eq!(scope.len(), 1);
    drop(second);
    assert!(scope.is_empty());
    assert_eq!(scope.len(), 0);
}
