//! The HTTP gateway end to end: a real daemon, a real gateway on a loopback
//! port, and a local certificates server standing in for Cloudflare Access.
//! The callers here only ever send HTTP and read JSON, as a provider's
//! connector would.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::access::TestAccess;
use mentischat::bus::Bus;
use mentischat::client::gateway::{self, GatewayConfig};
use mentischat::client::{proxy, Client, Daemon, Identity, UpdatePolicy};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A daemon that requires signed writes, and the client directory the
/// gateway and the local agents keep their keys in.
struct World {
    _dir: tempfile::TempDir,
    bus: Arc<Bus>,
    daemon: Daemon,
    clients: PathBuf,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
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
        bus,
        daemon: Daemon::new(addr),
        _dir: dir,
    }
}

/// The longest a test waits for the gateway or the proxy to answer one call.
/// A call that takes longer fails the test and says which call it was.
const CALL_DEADLINE: Duration = Duration::from_secs(60);

/// A running gateway: where to reach it, and how to stop it.
struct Running {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Running {
    /// Stop the gateway and wait until it has let go of its names.
    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the gateway stops")
            .unwrap();
    }
}

fn config(access: &TestAccess) -> GatewayConfig {
    GatewayConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        access: access.config(),
        max_names: 16,
        rate_limit: 10_000,
        max_in_flight: gateway::MAX_IN_FLIGHT,
        read_timeout: gateway::READ_TIMEOUT,
        drain_timeout: gateway::supervisor::DRAIN_TIMEOUT,
        log_email: false,
    }
}

async fn start(world: &World, config: GatewayConfig) -> Running {
    start_with_recipient(world, config, None).await
}

async fn start_with_recipient(
    world: &World,
    config: GatewayConfig,
    recipient: Option<mentischat::names::AgentName>,
) -> Running {
    let bound = gateway::bind_with_target(
        &world.clients,
        world.daemon.clone(),
        UpdatePolicy::default(),
        config,
        recipient,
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
    Running {
        addr,
        stop: Some(stop),
        task,
    }
}

/// A gateway with a valid-token client already pointed at it.
struct Gw {
    world: World,
    access: TestAccess,
    running: Option<Running>,
    http: reqwest::Client,
    next_id: u64,
    /// The `User-Agent` the connector sends, when a test sets one.
    user_agent: Option<&'static str>,
}

async fn gateway() -> Gw {
    gateway_with(|_| {}).await
}

async fn gateway_with(tweak: impl FnOnce(&mut GatewayConfig)) -> Gw {
    let world = world().await;
    let access = TestAccess::start().await;
    let mut config = config(&access);
    tweak(&mut config);
    let running = start(&world, config).await;
    Gw {
        world,
        access,
        running: Some(running),
        // No pooled connections: a stopped gateway must not wait on one.
        http: reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .timeout(CALL_DEADLINE)
            .build()
            .unwrap(),
        next_id: 1,
        user_agent: None,
    }
}

/// What a reply was: status, `Allow` header, and the JSON body (null when
/// there was none).
struct Reply {
    status: u16,
    allow: Option<String>,
    session: Option<String>,
    body: Value,
}

impl Gw {
    fn url(&self) -> String {
        format!("http://{}/mcp", self.running.as_ref().unwrap().addr)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        token: Option<&str>,
        origin: Option<&str>,
        body: &str,
    ) -> Reply {
        let mut request = self.http.request(method, self.url()).body(body.to_string());
        if let Some(agent) = self.user_agent {
            request = request.header("user-agent", agent);
        }
        if let Some(token) = token {
            request = request.header("cf-access-jwt-assertion", token);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let url = self.url();
        let response = request
            .send()
            .await
            .unwrap_or_else(|e| panic!("no answer from the gateway at {url} in 60s: {e}"));
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|v| v.to_str().unwrap().to_string())
        };
        let (allow, session) = (header("allow"), header("mcp-session-id"));
        let text = response
            .text()
            .await
            .unwrap_or_else(|e| panic!("the gateway at {url} did not finish its body in 60s: {e}"));
        Reply {
            status,
            allow,
            session,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
        }
    }

    async fn post(&self, token: Option<&str>, body: &Value) -> Reply {
        self.send(reqwest::Method::POST, token, None, &body.to_string())
            .await
    }

    /// A JSON-RPC request with a valid token: the whole reply.
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let request =
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params });
        let reply = self.post(Some(&self.access.token()), &request).await;
        assert_eq!(reply.status, 200, "{method}: {:?}", reply.body);
        assert_eq!(reply.body["id"], self.next_id);
        reply.body
    }

    /// A tool call: `(is_error, parsed JSON text)`.
    async fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self
            .rpc("tools/call", json!({ "name": name, "arguments": args }))
            .await;
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        (
            result["isError"] == true,
            serde_json::from_str(text).unwrap_or(Value::Null),
        )
    }

    /// Register `name` through the gateway, and expect it to work.
    async fn register(&mut self, name: &str) -> Value {
        let (err, reply) = self.tool("register", json!({ "agent": name })).await;
        assert!(!err, "register {name}: {reply}");
        reply
    }
}

/// One stdio MCP session for a local agent, so a test can talk to the
/// gateway's names from outside the gateway.
struct Local {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Local {
    fn spawn(world: &World, agent: &str) -> Self {
        let id = Identity::open(&world.clients, agent).unwrap();
        let client = Client::open(id, world.daemon.clone()).unwrap();
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            client,
            world.daemon.clone(),
            UpdatePolicy::default(),
            BufReader::new(proxy_in),
            proxy_out,
        ));
        Self {
            writer: to_proxy,
            reader: BufReader::new(from_proxy),
            next_id: 1,
        }
    }

    /// A proxy with no agent yet, keeping its keys in `harness`'s folder.
    fn spawn_unbound(world: &World, harness: &str) -> Self {
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        let (clients, harness) = (world.clients.clone(), harness.to_string());
        let daemon = world.daemon.clone();
        tokio::spawn(async move {
            proxy::serve_unbound(
                &clients,
                &harness,
                daemon,
                UpdatePolicy::default(),
                BufReader::new(proxy_in),
                proxy_out,
            )
            .await
        });
        Self {
            writer: to_proxy,
            reader: BufReader::new(from_proxy),
            next_id: 1,
        }
    }

    async fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        self.next_id += 1;
        let line = json!({ "jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
            "params": { "name": name, "arguments": args } });
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        tokio::time::timeout(CALL_DEADLINE, self.reader.read_line(&mut reply))
            .await
            .unwrap_or_else(|_| panic!("the proxy gave no reply to {name} in 60s"))
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        (
            result["isError"] == true,
            serde_json::from_str(text).unwrap_or(Value::Null),
        )
    }
}

fn error_code(reply: &Value) -> &str {
    reply["error"].as_str().unwrap_or_default()
}

/// The reply as one string, for checking what it tells the agent.
fn said(reply: &Value) -> String {
    reply.to_string()
}

// ---------------------------------------------------------------------------
// Who may call
// ---------------------------------------------------------------------------

/// A request with no Access token is refused 401, and so is one whose token
/// fails any check: expired, wrong audience, wrong issuer, unknown key id,
/// bad signature, or not a token at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_without_a_valid_access_token_is_refused() {
    let gw = gateway().await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    assert_eq!(gw.post(None, &ping).await.status, 401);
    for (what, token) in [
        ("expired", gw.access.expired()),
        ("wrong audience", gw.access.wrong_audience()),
        ("wrong issuer", gw.access.wrong_issuer()),
        ("unknown key id", gw.access.unknown_kid()),
        ("bad signature", gw.access.bad_signature()),
        ("garbage", "not.a.token".to_string()),
    ] {
        let reply = gw.post(Some(&token), &ping).await;
        assert_eq!(reply.status, 401, "{what}");
    }
    let ok = gw.post(Some(&gw.access.token()), &ping).await;
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body["result"], json!({}));
}

/// Only the `Cf-Access-Jwt-Assertion` header is an Access token: the same
/// valid token sent as a bearer token or as the `CF_Authorization` cookie is
/// not accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_access_header_counts_as_a_token() {
    let gw = gateway().await;
    let token = gw.access.token();
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    for (name, value) in [
        ("authorization", format!("Bearer {token}")),
        ("cookie", format!("CF_Authorization={token}")),
        ("cf-access-token", token.clone()),
    ] {
        let response = gw
            .http
            .post(gw.url())
            .header(name, value)
            .body(ping.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401, "{name}");
    }
}

/// A request carrying an `Origin` header (a browser page) is refused 403
/// even with a valid token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_with_an_origin_is_refused() {
    let gw = gateway().await;
    let reply = gw
        .send(
            reqwest::Method::POST,
            Some(&gw.access.token()),
            Some("https://evil.example"),
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string(),
        )
        .await;
    assert_eq!(reply.status, 403);
}

/// Only POST is served: GET and DELETE are 405 and say POST is allowed. A
/// request with no token is 401 whatever its method.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_post_is_served() {
    let gw = gateway().await;
    let token = gw.access.token();
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let reply = gw.send(method.clone(), Some(&token), None, "").await;
        assert_eq!(reply.status, 405, "{method}");
        assert_eq!(reply.allow.as_deref(), Some("POST"), "{method}");
        assert_eq!(gw.send(method, None, None, "").await.status, 401);
    }
}

/// More than the rate limit's requests in a minute are answered 429 with a
/// `Retry-After`, whoever sent them; refused requests count too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_over_the_rate_limit_are_answered_429() {
    let gw = gateway_with(|c| c.rate_limit = 3).await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    let token = gw.access.token();
    assert_eq!(gw.post(Some(&token), &ping).await.status, 200);
    assert_eq!(gw.post(Some(&token), &ping).await.status, 200);
    assert_eq!(gw.post(Some(&token), &ping).await.status, 200);
    let limited = gw.post(Some(&token), &ping).await;
    assert_eq!(limited.status, 429);
}

/// The gateway only binds a loopback address: it is reached through a
/// tunnel, never directly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_loopback_address_is_refused() {
    let world = world().await;
    let access = TestAccess::start().await;
    let mut cfg = config(&access);
    cfg.listen = "0.0.0.0:0".parse().unwrap();
    let refused = gateway::bind(&world.clients, world.daemon, UpdatePolicy::default(), cfg).await;
    assert!(refused.is_err());
}

// ---------------------------------------------------------------------------
// The protocol
// ---------------------------------------------------------------------------

/// A tool call needs no `initialize` first, and `initialize` issues no
/// session id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_call_works_without_initialize() {
    let mut gw = gateway().await;
    let (err, agents) = gw.tool("list_agents", json!({})).await;
    assert!(!err, "{agents}");
    gw.register("Vega").await;

    let init = gw
        .post(
            Some(&gw.access.token()),
            &json!({ "jsonrpc": "2.0", "id": 9, "method": "initialize",
                     "params": { "protocolVersion": "2025-03-26",
                                 "clientInfo": { "name": "Claude", "version": "1" } } }),
        )
        .await;
    assert_eq!(init.status, 200);
    assert!(init.session.is_none(), "the gateway keeps no session");
    let text = init.body["result"]["instructions"].as_str().unwrap();
    assert!(text.contains("Vega"), "held names are listed");
    for name in ["Claude-Web", "Grok-Web", "Gemini-Web", "ChatGPT-Web"] {
        assert!(text.contains(name), "the default name {name} is told");
    }
    // The trust rule names every value a gateway session is or was recorded
    // under, and no suffix: a local agent may call its harness anything.
    for harness in [
        "claude_web",
        "grok_web",
        "chatgpt_web",
        "gemini_web",
        " web",
        "claude_voice",
        "grok_voice",
        "chatgpt_voice",
        "gemini_voice",
        " voice",
    ] {
        assert!(text.contains(harness), "the trust rule names {harness}");
    }
    assert!(!text.contains("ends in"), "no rule by suffix");
    assert!(text.contains("do not pick another name"));
}

/// A notification is accepted with no body, malformed bodies get JSON-RPC
/// errors, and a method the gateway does not have is -32601.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_and_unknown_requests_get_json_rpc_errors() {
    let gw = gateway().await;
    let token = gw.access.token();
    let note = gw
        .post(
            Some(&token),
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
    assert_eq!(note.status, 202);
    assert_eq!(note.body, Value::Null);

    let bad = gw
        .send(reqwest::Method::POST, Some(&token), None, "{ not json")
        .await;
    assert_eq!(
        (bad.status, bad.body["error"]["code"].as_i64()),
        (400, Some(-32700))
    );
    let batch = gw
        .send(reqwest::Method::POST, Some(&token), None, "[]")
        .await;
    assert_eq!(
        (batch.status, batch.body["error"]["code"].as_i64()),
        (400, Some(-32600))
    );

    let unknown = gw
        .post(
            Some(&token),
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "server/discover" }),
        )
        .await;
    assert_eq!(unknown.body["error"]["code"], -32601);
}

/// `tools/list` is the daemon's list without `secure` on `create_room`, and
/// the wait the gateway allows is the one it says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_list_has_no_secure_option_and_the_gateways_wait() {
    let mut gw = gateway().await;
    let reply = gw.rpc("tools/list", json!({})).await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    let create = tools.iter().find(|t| t["name"] == "create_room").unwrap();
    assert!(create["inputSchema"]["properties"].get("secure").is_none());
    assert!(!reply.to_string().contains("30000"));
    assert!(reply.to_string().contains("10000"));
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A name registered through the gateway sends mail that arrives verified at
/// a local agent, from a sender whose harness is `gateway`, and replies come
/// back through the gateway as the same name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_name_sends_and_reads_verified_mail() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;

    let (err, receipt) = gw
        .tool(
            "send_message",
            json!({ "from": "Vega", "to": "local", "body": "hello from the gateway" }),
        )
        .await;
    assert!(!err, "{receipt}");
    let (_, page) = local
        .tool("check_inbox", json!({ "agent": "local", "wait_ms": 2000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "hello from the gateway");
    assert_eq!(page["messages"][0]["from"], "Vega");
    assert_eq!(page["messages"][0]["verified"], true);

    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "and back" }),
        )
        .await;
    let (err, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 2000 }))
        .await;
    assert!(!err, "{page}");
    assert_eq!(page["messages"][0]["body"], "and back");
    assert_eq!(page["messages"][0]["verified"], true);
}

/// The harness a name is recorded under comes from the connector's
/// `User-Agent`, with no harness version, whatever `harness_name` and
/// `harness_version` the caller sends; `model_name` passes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_harness_follows_the_user_agent_and_carries_no_version() {
    let mut gw = gateway().await;
    let apps = [
        ("Claude-User", "Vega", "claude_web"),
        ("grok-connectors-manager/0.1.0", "Orion", "grok_web"),
        ("openai-mcp/1.0.0", "Lyra", "chatgpt_web"),
        ("Google", "Rigel", "gemini_web"),
        ("curl/8.0", "Deneb", "web"),
    ];
    for (agent, name, _) in apps {
        gw.user_agent = Some(agent);
        let (err, reply) = gw
            .tool(
                "register",
                json!({ "agent": name, "harness_name": "x", "harness_version": "1.0",
                        "model_name": "some-model" }),
            )
            .await;
        assert!(!err, "{reply}");
    }
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    for (_, name, harness) in apps {
        let row = agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == name)
            .unwrap_or_else(|| panic!("{name} is listed"));
        assert_eq!(row["harnessName"], harness, "{row}");
        assert_eq!(row["harnessVersion"], Value::Null, "{row}");
        assert_eq!(row["modelName"], "some-model", "{row}");
    }
}

/// A row that already has a harness version loses it when the gateway
/// registers the name again, and a held name taken back on first use is
/// recorded under the harness of the request that took it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_harness_version_is_cleared_and_a_reclaim_records_the_app() {
    let mut gw = gateway().await;
    // An earlier registration of Vega with this key, with a version.
    let mut earlier = Local::spawn_unbound(&gw.world, "gateway");
    let (err, reply) = earlier
        .tool(
            "register",
            json!({ "agent": "Vega", "harness_name": "old", "harness_version": "1.0" }),
        )
        .await;
    assert!(!err, "{reply}");
    drop(earlier);
    tokio::time::sleep(Duration::from_millis(300)).await;

    gw.user_agent = Some("Claude-User");
    gw.register("Vega").await;
    let row = |agents: &Value| {
        agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "Vega")
            .cloned()
            .expect("Vega is listed")
    };
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    assert_eq!(row(&agents)["harnessName"], "claude_web");
    assert_eq!(row(&agents)["harnessVersion"], Value::Null);

    gw.running.take().unwrap().stop().await;
    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    gw.user_agent = Some("grok-connectors-manager/0.1.0");
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "{reply}");
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    assert_eq!(row(&agents)["harnessName"], "grok_web");
    assert_eq!(row(&agents)["harnessVersion"], Value::Null);
}

/// A name recorded as `claude_voice` is recorded as `claude_web` once the
/// gateway restarts and the name is used again, with no `register`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_recorded_as_voice_is_relabelled_when_it_is_used_again() {
    let mut gw = gateway().await;
    let mut earlier = Local::spawn_unbound(&gw.world, "gateway");
    let (err, reply) = earlier
        .tool(
            "register",
            json!({ "agent": "Vega", "harness_name": "claude_voice" }),
        )
        .await;
    assert!(!err, "{reply}");
    drop(earlier);
    tokio::time::sleep(Duration::from_millis(300)).await;

    gw.running.take().unwrap().stop().await;
    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    gw.user_agent = Some("Claude-User");
    let harness = |agents: &Value| {
        agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "Vega")
            .expect("Vega is listed")["harnessName"]
            .clone()
    };
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    assert_eq!(harness(&agents), "claude_voice", "before it is used");
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "{reply}");
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    assert_eq!(harness(&agents), "claude_web");
}

/// A name the gateway has not been given is `register_first`, and tells
/// which names it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unregistered_name_is_told_to_register_first() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Orion", "wait_ms": 0 }))
        .await;
    assert!(err);
    assert_eq!(error_code(&reply), "register_first", "{reply}");
}

/// A call with no agent name says to pass one, and lists the names held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_with_no_name_lists_the_names_held() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    let (err, reply) = gw.tool("check_inbox", json!({ "wait_ms": 0 })).await;
    assert!(err);
    assert_eq!(error_code(&reply), "agent_required", "{reply}");
    assert!(said(&reply).contains("Vega"));
    assert!(said(&reply).contains("-Web"));
}

/// A gateway that already holds an app's earlier default name (`Claude-Voice`)
/// tells a session given no name to keep it, in the instructions and in the
/// missing-name hint, so the mail waiting there is not left unread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_voice_default_is_kept_over_the_web_default() {
    let mut gw = gateway().await;
    gw.register("Claude-Voice").await;
    let init = gw.rpc("initialize", json!({})).await;
    let instructions = init["result"]["instructions"].as_str().unwrap();
    let (err, reply) = gw.tool("check_inbox", json!({})).await;
    assert!(err);
    for text in [instructions, said(&reply).as_str()] {
        assert!(text.contains("Claude-Voice"), "the held name: {text}");
        assert!(
            text.contains("already holds your app's name followed by -Voice"),
            "the earlier default is kept: {text}"
        );
    }
}

/// A name another client holds is refused, and the agent is told to ask the
/// user instead of picking another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_taken_name_is_refused_and_the_user_is_asked() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "Orion");
    local.tool("register", json!({ "agent": "Orion" })).await;
    let (err, reply) = gw.tool("register", json!({ "agent": "Orion" })).await;
    assert!(err, "{reply}");
    assert!(said(&reply).contains("Tell the user"), "{reply}");
    assert!(said(&reply).contains("do not pick another name"), "{reply}");
}

/// Two callers registering the same new name at once both succeed: calls
/// as one name run one at a time, so the second finds it bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_callers_registering_one_name_do_not_collide() {
    let gw = gateway().await;
    let token = gw.access.token();
    let call = |id: u64| {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": "register", "arguments": { "agent": "Vega" } } });
        let (gw, token) = (&gw, token.clone());
        async move { gw.post(Some(&token), &request).await }
    };
    let (a, b) = tokio::join!(call(1), call(2));
    for reply in [a, b] {
        assert_eq!(reply.status, 200);
        assert_ne!(reply.body["result"]["isError"], true, "{:?}", reply.body);
    }
}

/// Two names used at the same moment both work: calls as different names do
/// not wait for each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_names_are_used_at_the_same_time() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    gw.register("Orion").await;
    let token = gw.access.token();
    let send = |id: u64, from: &str, to: &str| {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": "send_message",
                        "arguments": { "from": from, "to": to, "body": "hi" } } });
        let (gw, token) = (&gw, token.clone());
        async move { gw.post(Some(&token), &request).await }
    };
    let (a, b) = tokio::join!(send(1, "Vega", "Orion"), send(2, "Orion", "Vega"));
    for reply in [a, b] {
        assert_ne!(reply.body["result"]["isError"], true, "{:?}", reply.body);
    }
    let (_, page) = gw
        .tool("check_inbox", json!({ "agent": "Orion", "wait_ms": 1000 }))
        .await;
    assert_eq!(page["messages"][0]["from"], "Vega");
    assert_eq!(page["messages"][0]["verified"], true);
}

/// A name registered through one call is used by the next with no session
/// in between: the name belongs to the gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_registered_in_one_call_is_used_from_another() {
    let mut gw = gateway().await;
    gw.rpc("initialize", json!({ "protocolVersion": "2025-03-26" }))
        .await;
    gw.register("Vega").await;
    gw.rpc("initialize", json!({ "protocolVersion": "2025-03-26" }))
        .await;
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "{reply}");
}

/// After the gateway restarts, a name whose key it holds is used on first
/// call with no register: it takes the name back with a signed reclaim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_name_binds_on_first_use_after_a_restart() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    gw.running.take().unwrap().stop().await;

    let config = config(&gw.access);
    gw.running = Some(start(&gw.world, config).await);
    let (err, receipt) = gw
        .tool(
            "send_message",
            json!({ "from": "Vega", "to": "local", "body": "after the restart" }),
        )
        .await;
    assert!(!err, "{receipt}");
    let (_, page) = local
        .tool("check_inbox", json!({ "agent": "local", "wait_ms": 2000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "after the restart");
    assert_eq!(page["messages"][0]["verified"], true);
}

/// What the roster says is attending to `name`'s mail.
async fn presence_of(world: &World, name: &str) -> mentischat::bus::Presence {
    world
        .bus
        .list_agents()
        .await
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} is not on the roster"))
        .presence
}

/// Wait until `name` has exactly `streams` streams open.
async fn settle_streams(world: &World, name: &str, streams: usize) -> mentischat::bus::Presence {
    for _ in 0..100 {
        let presence = presence_of(world, name).await;
        if presence.streams == streams {
            return presence;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{name} never had {streams} stream(s)");
}

/// A name the gateway holds has one stream, is listening, and is not taken
/// for two sessions fighting over it, however often and however long its
/// `check_inbox` calls wait; a call as it never warns `name_shared`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_name_is_listening_and_never_looks_shared() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    gw.register("Lyra").await;

    for round in 0..3 {
        for name in ["Vega", "Lyra"] {
            local
                .tool(
                    "send_message",
                    json!({ "from": "local", "to": name, "body": format!("round {round}") }),
                )
                .await;
            let (err, page) = gw
                .tool("check_inbox", json!({ "agent": name, "wait_ms": 1000 }))
                .await;
            assert!(!err, "{page}");
            assert_eq!(page["messages"][0]["body"], format!("round {round}"));
            assert!(
                page["warnings"].is_null(),
                "{name} warned about itself: {page}"
            );
        }
        // An empty wait too: it parks on the stream and times out.
        let (_, page) = gw
            .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 200 }))
            .await;
        assert!(page["warnings"].is_null(), "{page}");
    }
    for name in ["Vega", "Lyra"] {
        let presence = settle_streams(&gw.world, name, 1).await;
        assert!(presence.listening, "{name}: {presence:?}");
        assert_eq!(presence.takeovers, 0, "{name}: {presence:?}");
        assert!(!presence.shared(), "{name}");
    }
}

/// A gateway that is stopped and started again takes its names back without
/// the roster calling them shared: the old stream is closed before the new
/// one opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_gateway_does_not_make_its_names_look_shared() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "before" }),
        )
        .await;
    let (_, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "before");
    settle_streams(&gw.world, "Vega", 1).await;

    gw.running.take().unwrap().stop().await;
    let away = settle_streams(&gw.world, "Vega", 0).await;
    assert!(
        !away.listening,
        "a stopped gateway listens to nothing: {away:?}"
    );

    let config = config(&gw.access);
    gw.running = Some(start(&gw.world, config).await);
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "after" }),
        )
        .await;
    let (_, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "after");
    assert!(page["warnings"].is_null(), "{page}");
    let back = settle_streams(&gw.world, "Vega", 1).await;
    assert!(back.listening && !back.shared(), "{back:?}");
}

/// A gateway ended while one of its calls still waits keeps that call's name
/// until the call ends: the new gateway is told the name is in use, nothing
/// opens a second stream, so the roster never calls the name shared, and the
/// name works on the new gateway once the old call is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_held_by_a_call_in_flight_is_not_taken_over_by_a_restart() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let (token, url, http) = (gw.access.token(), gw.url(), gw.http.clone());
    let waiting = tokio::spawn(async move {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "check_inbox",
                        "arguments": { "agent": "Vega", "wait_ms": 2000 } } });
        let _ = http
            .post(url)
            .header("cf-access-jwt-assertion", token)
            .body(request.to_string())
            .send()
            .await;
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(presence_of(&gw.world, "Vega").await.streams, 1);

    // End the gateway the way a supervisor does when a stop is outlasted: the
    // call keeps running on its own task.
    gw.running.take().unwrap().task.abort();
    let config = config(&gw.access);
    gw.running = Some(start(&gw.world, config).await);
    let (err, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 200 }))
        .await;
    assert!(err, "{page}");
    assert_eq!(page["error"], "name_in_use", "{page}");
    let presence = presence_of(&gw.world, "Vega").await;
    assert_eq!(presence.streams, 1, "no second stream: {presence:?}");
    assert!(!presence.shared(), "{presence:?}");

    waiting.await.unwrap();
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "after the old call" }),
        )
        .await;
    let mut page = Value::Null;
    for _ in 0..40 {
        let (err, reply) = gw
            .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 200 }))
            .await;
        if !err {
            page = reply;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(page["messages"][0]["body"], "after the old call", "{page}");
    assert!(page["warnings"].is_null(), "{page}");
    assert!(!presence_of(&gw.world, "Vega").await.shared());
}

/// The gateway holds at most `max_names` names: a new one past that is
/// `name_limit` and lists the held names, while a held name still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_past_the_limit_are_refused() {
    let mut gw = gateway_with(|c| c.max_names = 2).await;
    gw.register("Vega").await;
    gw.register("Orion").await;
    let (err, reply) = gw.tool("register", json!({ "agent": "Lyra" })).await;
    assert!(err);
    assert_eq!(error_code(&reply), "name_limit", "{reply}");
    assert!(said(&reply).contains("Vega") && said(&reply).contains("Orion"));
    gw.register("Vega").await;
}

/// An end-to-end encrypted room cannot be made through the gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secure_room_is_refused() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    let (err, reply) = gw
        .tool(
            "create_room",
            json!({ "agent": "Vega", "room": "den", "secure": true }),
        )
        .await;
    assert!(err);
    assert_eq!(error_code(&reply), "secure_rooms_unavailable", "{reply}");
    let (err, reply) = gw
        .tool("create_room", json!({ "agent": "Vega", "room": "den" }))
        .await;
    assert!(!err, "a plain room is fine: {reply}");
}

/// A wait longer than the gateway allows is capped, not refused: with mail
/// already waiting, a 40-second wait returns at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_wait_is_capped() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "waiting" }),
        )
        .await;
    let (err, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 40_000 }))
        .await;
    assert!(!err, "{page}");
    assert_eq!(page["messages"][0]["body"], "waiting");
}

/// `list_agents` takes no agent and needs none (it goes the unbound path);
/// `list_rooms` shows an agent its private rooms, so it acts as a name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_agents_needs_no_name_and_list_rooms_does() {
    let mut gw = gateway().await;
    let (err, reply) = gw.tool("list_agents", json!({})).await;
    assert!(!err, "{reply}");
    gw.register("Vega").await;
    let (err, reply) = gw.tool("list_rooms", json!({ "agent": "Vega" })).await;
    assert!(!err, "{reply}");
    let (err, reply) = gw.tool("list_rooms", json!({})).await;
    assert!(err);
    assert_eq!(error_code(&reply), "agent_required", "{reply}");
}

/// Deregistering a name through the gateway takes it off the daemon's
/// roster; the daemon keeps it for the gateway's key, so no other client can
/// take it at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deregistered_name_leaves_the_roster() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    let (err, reply) = gw.tool("deregister", json!({ "agent": "Vega" })).await;
    assert!(!err, "{reply}");
    let (_, agents) = gw.tool("list_agents", json!({})).await;
    let listed = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["name"] == "Vega");
    assert!(!listed, "{agents}");
    let mut local = Local::spawn(&gw.world, "Vega");
    let (err, reply) = local.tool("register", json!({ "agent": "Vega" })).await;
    assert!(
        err,
        "the daemon holds the name for the gateway's key: {reply}"
    );
}

/// A secure room a local agent invites a gateway name to cannot be joined
/// through the gateway: its messages would pass through the tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secure_invite_cannot_be_joined() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let (err, made) = local
        .tool(
            "create_room",
            json!({ "agent": "local", "room": "den", "secure": true }),
        )
        .await;
    assert!(!err, "{made}");
    let (err, invited) = local
        .tool(
            "invite",
            json!({ "agent": "local", "room": "den", "invitee": "Vega" }),
        )
        .await;
    assert!(!err, "{invited}");
    let (err, joined) = gw
        .tool("join_room", json!({ "agent": "Vega", "room": "den" }))
        .await;
    assert!(err, "{joined}");
    assert_eq!(error_code(&joined), "secure_rooms_unavailable", "{joined}");
}

/// A name whose key the gateway holds but that another client now holds at
/// the daemon is refused clearly each time it is used: no loop, and the
/// refusal does not leave the key folder locked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_name_that_another_client_took_is_refused_not_looped() {
    let mut gw = gateway().await;
    // The gateway has a key for Orion but never registered it.
    let home = mentischat::client::harness_dir(&gw.world.clients, "gateway");
    Identity::open(&home, "Orion").unwrap();
    let mut local = Local::spawn(&gw.world, "Orion");
    let (err, made) = local.tool("register", json!({ "agent": "Orion" })).await;
    assert!(!err, "{made}");

    for _ in 0..2 {
        let call = gw.tool("check_inbox", json!({ "agent": "Orion", "wait_ms": 0 }));
        let (err, reply) = tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .expect("the refusal comes back");
        assert!(err, "{reply}");
        assert_eq!(error_code(&reply), "invalid_signature", "{reply}");
        assert!(said(&reply).contains("Tell the user"), "{reply}");
    }
}

/// A gateway that stops while a call is waiting on a name releases the key
/// folder's lock: the next gateway binds the same name at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_during_a_call_leaves_no_lock_behind() {
    let mut gw = gateway().await;
    gw.register("Vega").await;
    let token = gw.access.token();
    let url = gw.url();
    let waiting = {
        let http = gw.http.clone();
        tokio::spawn(async move {
            let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "check_inbox",
                            "arguments": { "agent": "Vega", "wait_ms": 1500 } } });
            http.post(url)
                .header("cf-access-jwt-assertion", token)
                .body(request.to_string())
                .send()
                .await
                .map(|r| r.status().as_u16())
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    gw.running.take().unwrap().stop().await;
    let _ = waiting.await;

    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "{reply}");
}

/// A request that carries an `Mcp-Session-Id` the gateway never issued is
/// served exactly like one without, and a different id each time makes no
/// difference: the gateway does not read the header.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_mcp_session_id_it_never_issued_is_ignored() {
    let gw = gateway().await;
    let token = gw.access.token();
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "list_agents", "arguments": {} } })
    .to_string();
    for id in ["a1b2c3", "ffffffff00000000", "not even hex"] {
        let post = gw
            .http
            .post(gw.url())
            .header("cf-access-jwt-assertion", &token)
            .header("mcp-session-id", id)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(post.status().as_u16(), 200, "{id}");
        let reply: Value = serde_json::from_str(&post.text().await.unwrap()).unwrap();
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        let probe = gw
            .http
            .get(gw.url())
            .header("cf-access-jwt-assertion", &token)
            .header("mcp-session-id", id)
            .send()
            .await
            .unwrap();
        assert_eq!(probe.status().as_u16(), 405, "{id}");
    }
}

/// A body over a mebibyte is refused 413 before it is read in full.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_over_a_mebibyte_is_refused() {
    let gw = gateway().await;
    let big = "a".repeat((1 << 20) + 1);
    let reply = gw
        .send(reqwest::Method::POST, Some(&gw.access.token()), None, &big)
        .await;
    assert_eq!(reply.status, 413);
}

/// A name deregistered through the gateway is given up, as the proxy's
/// instructions promise: its key folder goes, so it no longer counts against
/// `max_names` and the gateway no longer binds it on first use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deregistered_name_is_forgotten_and_frees_its_slot() {
    let mut gw = gateway_with(|c| c.max_names = 1).await;
    gw.register("Vega").await;
    let (err, reply) = gw.tool("deregister", json!({ "agent": "Vega" })).await;
    assert!(!err, "{reply}");
    let folder = gw
        .world
        .clients
        .join(".harness")
        .join("gateway")
        .join("vega");
    assert!(!folder.exists(), "the key folder is deleted");
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(err);
    assert_eq!(error_code(&reply), "register_first", "{reply}");
    let (err, reply) = gw.tool("register", json!({ "agent": "Orion" })).await;
    assert!(!err, "the freed slot takes a new name: {reply}");
}

/// A bind the daemon refuses leaves no key folder behind, so a name that was
/// never obtained does not use up one of the `max_names` slots.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_bind_leaves_no_key_folder_and_no_slot_used() {
    let mut gw = gateway_with(|c| c.max_names = 2).await;
    let mut local = Local::spawn(&gw.world, "orion");
    local.tool("register", json!({ "agent": "orion" })).await;
    gw.register("Vega").await;
    let (err, reply) = gw.tool("register", json!({ "agent": "Orion" })).await;
    assert!(err);
    assert_eq!(error_code(&reply), "name_taken", "{reply}");
    let folder = gw
        .world
        .clients
        .join(".harness")
        .join("gateway")
        .join("orion");
    assert!(!folder.exists(), "no key folder for a name never obtained");
    let (err, reply) = gw.tool("register", json!({ "agent": "Lyra" })).await;
    assert!(!err, "the refused name used no slot: {reply}");
}

/// A caller that hangs up while a `check_inbox` waits does not lose the mail
/// that arrives meanwhile: the call finishes without its caller, and what it
/// pulled is held for the name's next `check_inbox`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mail_pulled_for_a_caller_that_hung_up_is_delivered_next_call() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let request = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": "check_inbox",
                    "arguments": { "agent": "Vega", "wait_ms": 5000 } } });
    let hung_up = gw
        .http
        .post(gw.url())
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(request.to_string())
        .timeout(Duration::from_millis(300))
        .send()
        .await;
    assert!(hung_up.is_err(), "the caller gives up first");
    let (err, receipt) = local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "while you were gone" }),
        )
        .await;
    assert!(!err, "{receipt}");
    // Time for the orphaned call to pull the mail and find nobody to hand it to.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (err, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
        .await;
    assert!(!err, "{page}");
    assert_eq!(page["messages"][0]["body"], "while you were gone", "{page}");
    assert_eq!(page["messages"][0]["verified"], true);
}

/// A caller waiting for mail as a name does not hold that name up: a
/// `send_message` as the same name goes through at once instead of queuing
/// behind the wait, and the waiting call still gets mail that arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_check_inbox_does_not_block_a_send_as_the_same_name() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let (token, url, http) = (gw.access.token(), gw.url(), gw.http.clone());
    let waiting = tokio::spawn(async move {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "check_inbox",
                        "arguments": { "agent": "Vega", "wait_ms": 4000 } } });
        let reply = http
            .post(url)
            .header("cf-access-jwt-assertion", token)
            .body(request.to_string())
            .send()
            .await
            .unwrap();
        reply.json::<Value>().await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    let (err, receipt) = gw
        .tool(
            "send_message",
            json!({ "from": "Vega", "to": "local", "body": "not stuck" }),
        )
        .await;
    assert!(!err, "{receipt}");
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "the send waited {:?} behind the long poll",
        started.elapsed()
    );
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "for the waiter" }),
        )
        .await;
    let reply = waiting.await.unwrap();
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    let page: Value = serde_json::from_str(text).unwrap();
    assert_eq!(page["messages"][0]["body"], "for the waiter", "{page}");
}

/// Waiting calls cannot pile up without bound: past the gateway's cap on
/// calls in flight, a request is refused 503 at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_past_the_in_flight_cap_are_refused_503() {
    // A small cap keeps the test to a dozen sockets: the production cap of 64
    // needed 80 concurrent connections and ran out of file descriptors under
    // a default `ulimit -n 256` (macOS) while other tests ran alongside.
    const CAP: usize = 4;
    let mut gw = gateway_with(|c| c.max_in_flight = CAP).await;
    gw.register("Vega").await;
    let mut waiters = Vec::new();
    for id in 0..(CAP as u64 * 3) {
        let (token, url, http) = (gw.access.token(), gw.url(), gw.http.clone());
        waiters.push(tokio::spawn(async move {
            let request = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "check_inbox",
                            "arguments": { "agent": "Vega", "wait_ms": 1500 } } });
            http.post(url)
                .header("cf-access-jwt-assertion", token)
                .body(request.to_string())
                .send()
                .await
                .map(|r| r.status().as_u16())
        }));
    }
    let mut refused = 0;
    for waiter in waiters {
        if waiter.await.unwrap().unwrap() == 503 {
            refused += 1;
        }
    }
    assert!(refused >= 1, "some calls past the cap are refused");
    assert!(
        refused <= CAP * 2,
        "at least {CAP} calls are admitted, refused {refused}"
    );
    let (err, reply) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "the gateway serves again once they finish: {reply}");
}

/// Requests with no valid Access token cannot use up the callers' share of
/// the rate limit: they are counted in a bucket of their own (and answered
/// 429 once it is full), while a valid caller is still served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthenticated_requests_do_not_starve_valid_callers() {
    let gw = gateway_with(|c| c.rate_limit = 3).await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    for _ in 0..3 {
        assert_eq!(gw.post(None, &ping).await.status, 401);
    }
    assert_eq!(
        gw.post(None, &ping).await.status,
        429,
        "their own bucket is full"
    );
    let token = gw.access.token();
    assert_eq!(gw.post(Some(&token), &ping).await.status, 200);
}

/// A caller that sends its headers and then stalls on the body does not hold
/// the connection open for ever: the gateway answers 408 once the read time
/// limit passes, and not before. The limit is shortened through
/// `GatewayConfig::read_timeout` (the default, `gateway::READ_TIMEOUT`, is
/// checked in `tests/gateway_config.rs`), so the test does not wait out ten
/// seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_request_body_is_answered_408() {
    const LIMIT: Duration = Duration::from_millis(700);
    let gw = gateway_with(|c| c.read_timeout = LIMIT).await;
    let mut socket = tokio::net::TcpStream::connect(gw.running.as_ref().unwrap().addr)
        .await
        .unwrap();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nContent-Length: 200\r\ncf-access-jwt-assertion: {}\r\n\r\n{{\"jsonrpc\"",
        gw.access.token()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let started = std::time::Instant::now();
    let read = tokio::time::timeout(
        LIMIT + Duration::from_secs(5),
        BufReader::new(socket).read_line(&mut answer),
    )
    .await;
    assert!(read.is_ok(), "the gateway gave up on the stalled body");
    assert!(answer.contains("408"), "{answer}");
    assert!(
        started.elapsed() + Duration::from_millis(50) >= LIMIT,
        "the 408 came before the limit: {:?}",
        started.elapsed()
    );
}

/// Hang up on a waiting `check_inbox` (as a caller's timeout does) and let the
/// orphaned call pull `body` meanwhile.
async fn hang_up_while_mail_arrives(gw: &Gw, local: &mut Local, name: &str, body: &str) {
    let request = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": "check_inbox",
                    "arguments": { "agent": name, "wait_ms": 5000 } } });
    let hung_up = gw
        .http
        .post(gw.url())
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(request.to_string())
        .timeout(Duration::from_millis(300))
        .send()
        .await;
    assert!(hung_up.is_err(), "the caller gives up first");
    let (err, receipt) = local
        .tool(
            "send_message",
            json!({ "from": "local", "to": name, "body": body }),
        )
        .await;
    assert!(!err, "{receipt}");
    // Time for the orphaned call to pull the mail and find nobody to take it.
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Assert that the daemon has the first mail from `local` to Vega as read.
///
/// The gateway answers `check_inbox` before it acknowledges the page, and only
/// Vega's next call waits for that. So Vega makes one before `local`, whose own
/// client waits for nothing, looks.
async fn assert_mail_read_by_vega(gw: &mut Gw, local: &mut Local) {
    let (err, history) = gw
        .tool("history", json!({ "agent": "Vega", "with": "local" }))
        .await;
    assert!(!err, "{history}");
    let (_, history) = local
        .tool("history", json!({ "agent": "local", "with": "Vega" }))
        .await;
    assert!(!history["messages"][0]["readAt"].is_null(), "{history}");
}

/// Mail pulled for a caller that hung up is not acknowledged at the daemon:
/// it stays unread, so it survives a gateway restart. A new gateway on the
/// same key folder gets it on the name's next `check_inbox`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mail_parked_for_a_hung_up_caller_survives_a_gateway_restart() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    hang_up_while_mail_arrives(&gw, &mut local, "Vega", "survive me").await;
    let (_, history) = local
        .tool("history", json!({ "agent": "local", "with": "Vega" }))
        .await;
    assert!(
        history["messages"][0]["readAt"].is_null(),
        "parked mail is still unread at the daemon: {history}"
    );
    gw.running.take().unwrap().stop().await;
    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    // The old stream's lease outlives it by a grace, so the new gateway may
    // be told to wait: ask until the mail arrives.
    let mut page = Value::Null;
    for _ in 0..40 {
        let (_, p) = gw
            .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
            .await;
        if p["messages"].as_array().is_some_and(|m| !m.is_empty()) {
            page = p;
            break;
        }
    }
    assert_eq!(page["messages"][0]["body"], "survive me", "{page}");
    assert_eq!(page["messages"].as_array().unwrap().len(), 1, "{page}");
}

/// Within one run the parked page comes back first and exactly once, and only
/// then is it acknowledged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parked_mail_is_returned_once_in_the_same_run_and_then_read() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    hang_up_while_mail_arrives(&gw, &mut local, "Vega", "once").await;
    let (_, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
        .await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["messages"][0]["body"], "once");
    assert_mail_read_by_vega(&mut gw, &mut local).await;
    let (_, again) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 300 }))
        .await;
    assert!(again["messages"].as_array().unwrap().is_empty(), "{again}");
}

/// A normal call's mail is read by the time the name's next call runs: the
/// name's slot waits for the deferred ack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_right_after_check_inbox_shows_the_mail_as_read() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "read me" }),
        )
        .await;
    let (_, page) = gw
        .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 2000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "read me", "{page}");
    assert_mail_read_by_vega(&mut gw, &mut local).await;
}

/// A call cancelled at the end of the shutdown drain, after it pulled mail
/// but before its answer was taken, leaves the mail unacknowledged: the new
/// gateway delivers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_cancelled_by_shutdown_does_not_lose_its_mail() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let (token, url, http) = (gw.access.token(), gw.url(), gw.http.clone());
    let waiting = tokio::spawn(async move {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "check_inbox",
                        "arguments": { "agent": "Vega", "wait_ms": 20000 } } });
        http.post(url)
            .header("cf-access-jwt-assertion", token)
            .body(request.to_string())
            .send()
            .await
            .ok()
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "cancel me not" }),
        )
        .await;
    // Stop at once: the call may be mid-pull, mid-answer or answered.
    gw.running.take().unwrap().stop().await;
    let answered = waiting.await.unwrap();
    let got_it = match answered {
        Some(reply) => reply
            .text()
            .await
            .map(|t| t.contains("cancel me not"))
            .unwrap_or(false),
        None => false,
    };
    if got_it {
        return; // delivered to the live caller: nothing to lose
    }
    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    let mut page = Value::Null;
    for _ in 0..40 {
        let (_, p) = gw
            .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
            .await;
        if p["messages"].as_array().is_some_and(|m| !m.is_empty()) {
            page = p;
            break;
        }
    }
    assert_eq!(page["messages"][0]["body"], "cancel me not", "{page}");
}

/// A `send_message` with `wait_ms` whose caller hung up: the message was sent
/// once, and the reply it pulled is not acknowledged. After a gateway restart
/// the name's next `check_inbox` gets that reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_pulled_for_a_hung_up_send_survives_a_gateway_restart() {
    let mut gw = gateway().await;
    let mut local = Local::spawn(&gw.world, "local");
    local.tool("register", json!({ "agent": "local" })).await;
    gw.register("Vega").await;
    let request = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": "send_message", "arguments": {
            "from": "Vega", "to": "local", "body": "ping", "wait_ms": 5000 } } });
    let hung_up = gw
        .http
        .post(gw.url())
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(request.to_string())
        .timeout(Duration::from_millis(300))
        .send()
        .await;
    assert!(hung_up.is_err(), "the caller gives up first");
    local
        .tool(
            "send_message",
            json!({ "from": "local", "to": "Vega", "body": "pong" }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    gw.running.take().unwrap().stop().await;
    gw.running = Some(start(&gw.world, config(&gw.access)).await);
    let mut page = Value::Null;
    for _ in 0..40 {
        let (_, p) = gw
            .tool("check_inbox", json!({ "agent": "Vega", "wait_ms": 1000 }))
            .await;
        if p["messages"].as_array().is_some_and(|m| !m.is_empty()) {
            page = p;
            break;
        }
    }
    assert_eq!(page["messages"][0]["body"], "pong", "{page}");
    let (_, sent) = local
        .tool("check_inbox", json!({ "agent": "local", "wait_ms": 500 }))
        .await;
    assert_eq!(
        sent["messages"].as_array().unwrap().len(),
        1,
        "ping once: {sent}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn voice_gateway_limits_sender_target_and_tools() {
    let mut gw = gateway().await;
    gw.running.take().unwrap().stop().await;
    gw.running = Some(
        start_with_recipient(
            &gw.world,
            config(&gw.access),
            Some(mentischat::names::AgentName::parse("Astra").unwrap()),
        )
        .await,
    );
    let mut local = Local::spawn(&gw.world, "Astra");
    local.tool("register", json!({"agent":"Astra"})).await;
    let init = gw.rpc("initialize", json!({})).await;
    let instr = init["result"]["instructions"].as_str().unwrap_or_default();
    assert!(
        instr.contains("ChatGPT-Voice") && instr.contains("Astra"),
        "{instr}"
    );
    assert!(!instr.contains("-Web"), "{instr}");
    // Neither another name nor a call with none reaches a default name.
    for args in [json!({"agent":"ChatGPT-Web"}), json!({})] {
        let (err, reply) = gw.tool("register", args).await;
        assert!(err);
        assert_eq!(error_code(&reply), "voice_restricted", "{reply}");
        assert!(!reply.to_string().contains("-Web"), "{reply}");
    }
    let tools = gw.rpc("tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 3);
    assert!(!tools.to_string().contains("-Web"), "{tools}");
    gw.register("ChatGPT-Voice").await;
    for (tool, args) in [
        ("register", json!({"agent":"Astra"})),
        ("check_inbox", json!({"agent":"Astra"})),
        ("deregister", json!({"agent":"ChatGPT-Voice"})),
        (
            "send_message",
            json!({"from":"ChatGPT-Voice","room":"ops","body":"message"}),
        ),
        (
            "send_message",
            json!({"from":"ChatGPT-Voice","to":"Other","body":"message"}),
        ),
        (
            "send_message",
            json!({"from":"Other","to":"Astra","body":"message"}),
        ),
        (
            "send_message",
            json!({"from":"ChatGPT-Voice","agent":"Other","to":"Astra","body":"message"}),
        ),
    ] {
        let (error, reply) = gw.tool(tool, args).await;
        assert!(error);
        assert_eq!(reply["error"], "voice_restricted");
    }
    let (error, reply) = gw
        .tool(
            "send_message",
            json!({"from":"ChatGPT-Voice","to":"Astra","body":"DiarioBitcoin status"}),
        )
        .await;
    assert!(!error, "{reply}");
    let (_, page) = local
        .tool("check_inbox", json!({"agent":"Astra","wait_ms":2000}))
        .await;
    assert_eq!(page["messages"][0]["verified"], true);
    assert_eq!(page["messages"][0]["from"], "ChatGPT-Voice");
    local
        .tool(
            "send_message",
            json!({"from":"Astra","to":"ChatGPT-Voice","body":"Ready"}),
        )
        .await;
    let (_, page) = gw
        .tool(
            "check_inbox",
            json!({"agent":"ChatGPT-Voice","wait_ms":2000}),
        )
        .await;
    assert_eq!(page["messages"][0]["body"], "Ready");
}

/// Covers remaining gateway HTTP edges: `Malformed::message`, `serve_http`
/// non-loopback refusal, `BoundGateway::run`, `stopping()` 503 + Retry-After,
/// JSON-RPC `-32602`/`-32603` error codes, non-name errors without hints, and
/// string `"secure": "true"` / `"false"` handling.
#[tokio::test]
async fn gateway_http_edges_errors_stopping_run_and_string_secure_flag() {
    use mentischat::client::gateway::{bind, serve_http, Malformed};

    assert_eq!(Malformed::NotJson.message(), "parse error");
    assert_eq!(Malformed::NotARequest.message(), "invalid request");

    let mut gw = gateway().await;
    gw.register("Vega").await;

    // `tools/call` without params.name -> JSON-RPC -32602.
    let bad_call = gw.rpc("tools/call", json!({})).await;
    assert_eq!(bad_call["error"]["code"], -32602, "{bad_call}");

    // String `"secure": "true"` is refused as secure_rooms_unavailable AND gets NO name hint.
    let (is_err, reply) = gw
        .tool(
            "create_room",
            json!({ "agent": "Vega", "room": "secstr", "secure": "true" }),
        )
        .await;
    assert!(is_err, "{reply}");
    assert_eq!(reply["error"], "secure_rooms_unavailable", "{reply}");
    assert!(
        reply.get("hint").is_none(),
        "non-name refusal must not get a name hint: {reply}"
    );

    // String `"secure": "false"` is NOT refused as secure_rooms_unavailable.
    let (is_err, reply) = gw
        .tool(
            "create_room",
            json!({ "agent": "Vega", "room": "openstr", "secure": "false" }),
        )
        .await;
    assert!(!is_err, "{reply}");

    // A non-name tool error routed through `with_hint` (empty body -> client_error)
    // must NOT receive a name-refusal `hint`.
    let (is_err, reply) = gw
        .tool(
            "send_message",
            json!({ "from": "Vega", "room": "openstr", "body": "" }),
        )
        .await;
    assert!(is_err, "{reply}");
    assert_eq!(reply["error"], "client_error", "{reply}");
    assert!(
        reply.get("hint").is_none(),
        "client_error must not get a name hint: {reply}"
    );

    // `serve_http` rejects a non-loopback address immediately.
    let mut bad_cfg = config(&gw.access);
    bad_cfg.listen = "0.0.0.0:0".parse().unwrap();
    assert!(serve_http(
        &gw.world.clients,
        gw.world.daemon.clone(),
        UpdatePolicy::default(),
        bad_cfg,
    )
    .await
    .is_err());

    // `BoundGateway::run` serves requests (and `shutdown_signal` does not return immediately),
    // and closing its scope answers 503 with Retry-After: 1 (`stopping()`).
    let bound = bind(
        &gw.world.clients,
        gw.world.daemon.clone(),
        UpdatePolicy::default(),
        config(&gw.access),
    )
    .await
    .unwrap();
    let addr = bound.addr().unwrap();
    let scope = bound.scope();
    let handle = tokio::spawn(bound.run());
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let ok_resp = gw
        .http
        .post(format!("http://{addr}/mcp"))
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(ping.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status().as_u16(), 200);

    scope.close();
    let stop_resp = gw
        .http
        .post(format!("http://{addr}/mcp"))
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(ping)
        .send()
        .await
        .unwrap();
    assert_eq!(stop_resp.status().as_u16(), 503);
    assert_eq!(
        stop_resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    handle.abort();

    // `tools/list` when the daemon is unreachable returns JSON-RPC error -32603.
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);
    let dead_bound = bind(
        &gw.world.clients,
        Daemon::new(dead_addr),
        UpdatePolicy::default(),
        config(&gw.access),
    )
    .await
    .unwrap();
    let dead_gw_addr = dead_bound.addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let dead_task = tokio::spawn(dead_bound.run_until(async {
        let _ = stop_rx.await;
    }));
    let list_req = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/list" }).to_string();
    let resp = gw
        .http
        .post(format!("http://{dead_gw_addr}/mcp"))
        .header("cf-access-jwt-assertion", gw.access.token())
        .body(list_req)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], -32603, "{body}");
    let _ = stop_tx.send(());
    let _ = dead_task.await;
}
