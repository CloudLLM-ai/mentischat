//! Agent journeys: what an agent is promised, driven through the real daemon
//! over every transport an agent can use.
//!
//! Each journey is one function that takes the transport, and each cell of
//! the matrix below is one test that runs it, so a new transport is one more
//! column and a new journey is one more row. A cell is left out only when the
//! journey cannot happen on that transport, and the reason is in the comment
//! above the row.
//!
//! | journey                                          | rest | stream | proxy | gateway | daemon gateway |
//! |--------------------------------------------------|------|--------|-------|---------|----------------|
//! | `direct_mail`: send, read, history               | yes  | yes    | yes   | yes     | yes            |
//! | `wake`: a watcher is woken, then the agent reads | yes  | yes    | yes   | no      | no             |
//! | `wake_while_held`: same, a stream holds the mail | no   | yes    | yes   | no      | no             |
//! | `room_wake`: a room post wakes and reads once    | yes  | yes    | yes   | no      | no             |
//! | `dropped_stream`: a drop before the ack          | no   | yes    | no    | no      | no             |
//! | `restart`: a restart between the send and read   | yes  | yes    | yes   | yes     | yes            |
//! | `forged_send`: a forged or unsigned write        | yes  | yes    | no    | no      | no             |
//!
//! The columns:
//!
//! - **rest**: the agent reads with `GET /inboxes/NAME` and checks the
//!   signature on each message itself.
//! - **stream**: `mentischat client stream`, the `/ws` bridge, as a child
//!   process.
//! - **proxy**: `mentischat client run`, the stdio MCP proxy, as a child
//!   process. It keeps a `/ws` stream open, as every client does.
//! - **gateway**: the HTTP gateway and the Access token it requires. It runs
//!   in this process, because the binary fetches Access's certificates from
//!   Cloudflare and has no way to point at the local stand-in in
//!   `tests/common/access.rs`. The daemon it talks to is the real binary.
//! - **daemon gateway**: the same calls through the daemon supervisor.
//!   A child of this test runs the daemon entry point with the local
//!   certificate server. Only test builds have that override.
//!
//! The rows left out, and why: the gateway has no `/notify`, so no wake row
//! has a gateway cell; REST holds no stream, so the rows about a held or a
//! dropped stream have no REST cell; the proxy and the gateway sign for the
//! caller, so a forged or unsigned write cannot be sent through them, and a
//! dropped stream cannot be made through a client that acknowledges on
//! receipt, so those two rows use the wire protocol directly (the `stream`
//! cell).
//!
//! The sender is always the same: an enrolled agent, Bravo, that signs with
//! the client library. The receiver, Alpha, is the one that changes.
//!
//! Waits are on events with a timeout: a frame, a line, a reply. The one
//! thing polled is read state, which has no event, and it is polled with a
//! deadline.
#![cfg(feature = "e2e")]

mod common;

// The binary CLI is unused when starting the daemon inside the test child.
#[allow(dead_code)]
#[path = "../src/main.rs"]
mod daemon;

/// Child entry point. An ordinary test run has no fixture and starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_child() {
    if std::env::var_os("JOURNEY_CERTS_URL").is_some() {
        assert_eq!(
            daemon::journey_daemon().await,
            std::process::ExitCode::SUCCESS
        );
    }
}

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::access::TestAccess;
use common::process::{command, Running, BIN};
use futures_util::{SinkExt, StreamExt};
use mentischat::client::gateway::{self, GatewayConfig};
use mentischat::client::{Client, Daemon, Identity, UpdatePolicy};
use mentischat::signed::{direct_payload, Binding, Envelope, HomeId, Keypair, PublicKey};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

/// How long any one event may take before a journey fails.
const WAIT: Duration = Duration::from_secs(20);
/// How often read state is checked while waiting for it.
const TICK: Duration = Duration::from_millis(10);

const RECEIVER: &str = "Alpha";
const SENDER: &str = "Bravo";
const ROOM: &str = "journeyroom";

/// The ways an agent reaches the daemon.
#[derive(Clone, Copy, Debug)]
enum Transport {
    Rest,
    Stream,
    Proxy,
    Gateway,
    DaemonGateway,
}

type Wire = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

// ---------------------------------------------------------------------------
// The daemon.
// ---------------------------------------------------------------------------

/// A real daemon binary with its own data and client directories.
struct World {
    dir: tempfile::TempDir,
    daemon: Option<Running>,
    addr: SocketAddr,
    http: reqwest::Client,
    access: Option<std::sync::Arc<TestAccess>>,
}

async fn spawn_daemon(
    data: PathBuf,
    port: u16,
    access: Option<std::sync::Arc<TestAccess>>,
) -> Running {
    tokio::task::spawn_blocking(move || {
        let mut cmd = if let Some(access) = access {
            let exe = std::env::current_exe().expect("journeys");
            let mut child =
                common::process::isolated_command(std::process::Command::new(exe), &data);
            child
                .args(["--exact", "gateway_child", "--nocapture"])
                .env(
                    "MENTISCHAT_GATEWAY_ADDR",
                    SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)).to_string(),
                )
                .env("MENTISCHAT_ACCESS_TEAM", common::access::TEAM)
                .env("MENTISCHAT_ACCESS_AUD", common::access::AUDIENCE)
                .env("MENTISCHAT_CLIENT_DIR", data.join("gateway"))
                .env(
                    "JOURNEY_CERTS_URL",
                    access.config().certs_url.expect("fixture").as_str(),
                );
            child
        } else {
            command(&data)
        };
        cmd.env("MENTISCHAT_LISTEN_PORT", port.to_string());
        Running::start(cmd)
    })
    .await
    .expect("the daemon starts")
}

impl World {
    async fn start() -> Self {
        Self::for_transport(Transport::Rest).await
    }

    async fn for_transport(transport: Transport) -> Self {
        let access = if matches!(transport, Transport::DaemonGateway) {
            Some(std::sync::Arc::new(TestAccess::start().await))
        } else {
            None
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = spawn_daemon(dir.path().join("data"), 0, access.clone()).await;
        Self {
            access,
            addr: daemon.addr,
            daemon: Some(daemon),
            dir,
            // No pooled connections: a stopped daemon must not wait on one.
            http: reqwest::Client::builder()
                .timeout(WAIT)
                .pool_max_idle_per_host(0)
                .build()
                .expect("http client"),
        }
    }

    fn clients(&self) -> PathBuf {
        self.dir.path().join("clients")
    }

    /// Stop the daemon with SIGTERM, as a service manager does, and start it
    /// again on the same address and data directory.
    async fn restart(&mut self) {
        let daemon = self.daemon.take().expect("a running daemon");
        let status = tokio::task::spawn_blocking(move || daemon.terminate())
            .await
            .expect("the daemon stops");
        assert_eq!(status.code(), Some(0), "a clean stop exits zero");
        let again = spawn_daemon(
            self.dir.path().join("data"),
            self.addr.port(),
            self.access.clone(),
        )
        .await;
        assert_eq!(again.addr, self.addr, "the daemon came back on its address");
        self.daemon = Some(again);
    }

    /// A client for `name` with its key in this world's client directory.
    fn client(&self, name: &str) -> Client {
        let identity = Identity::open(&self.clients(), name).expect("identity");
        Client::open(identity, Daemon::new(self.addr)).expect("client")
    }

    /// `name` registered and with its key bound.
    async fn enrolled(&self, name: &str) -> Client {
        let mut client = self.client(name);
        client.register(true).await.expect("register");
        client.enroll().await.expect("enroll");
        client
    }

    async fn get(&self, path: &str) -> Value {
        let reply = self
            .http
            .get(format!("http://{}{path}", self.addr))
            .send()
            .await
            .expect("the daemon answers");
        assert_eq!(reply.status(), 200, "GET {path}");
        reply.json().await.expect("JSON")
    }

    /// How many `/ws` streams the daemon holds open for `agent`.
    async fn streams(&self, agent: &str) -> u64 {
        let roster = self.get("/agents").await;
        roster["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["name"] == agent)
            .and_then(|a| a["presence"]["streams"].as_u64())
            .unwrap_or(0)
    }

    /// The messages the daemon holds unread, across every agent.
    async fn pending(&self) -> u64 {
        self.get("/health").await["pending"]
            .as_u64()
            .expect("pending")
    }

    /// Wait until `ok` holds, checking every [`TICK`] until [`WAIT`] has run
    /// out. For read state, which has no event to wait on.
    async fn until<F, Fut>(&self, what: &str, mut ok: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = Instant::now() + WAIT;
        while !ok().await {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(TICK).await;
        }
    }

    /// An open `/notify` socket for `agent`: the watcher an agent arms to be
    /// woken when mail arrives.
    async fn watcher(&self, agent: &str) -> Wire {
        let url = format!("ws://{}/notify?agent={agent}", self.addr);
        tokio::time::timeout(WAIT, connect_async(url))
            .await
            .expect("socket upgrade timed out")
            .expect("notify upgrade")
            .0
    }

    /// An open `/ws` socket for `agent`, speaking the stream protocol.
    async fn wire(&self, agent: &str) -> Wire {
        let url = format!("ws://{}/ws?agent={agent}", self.addr);
        tokio::time::timeout(WAIT, connect_async(url))
            .await
            .expect("socket upgrade timed out")
            .expect("ws upgrade")
            .0
    }
}

/// The next text frame of a socket as JSON, or a failure after [`WAIT`].
async fn frame(socket: &mut Wire, what: &str) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(left, socket.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .unwrap_or_else(|| panic!("the socket closed while waiting for {what}"))
            .expect("a readable frame");
        if let Message::Text(text) = item {
            return serde_json::from_str(text.as_str()).expect("a JSON frame");
        }
    }
}

/// The wake-up frame the watcher is sent, once there is mail.
async fn woken(watcher: &mut Wire) -> Value {
    let wake = frame(watcher, "the watcher to be woken").await;
    assert_eq!(wake["type"], "mail", "{wake}");
    wake
}

// ---------------------------------------------------------------------------
// The receiver, on each transport.
// ---------------------------------------------------------------------------

/// A child process the receiver talks to, with the lines it prints.
struct Process {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::UnboundedReceiver<String>,
}

impl Process {
    fn spawn(world: &World, args: &[&str]) -> Self {
        let mut child = Command::new(BIN)
            .args(args)
            .args(["--addr", &world.addr.to_string()])
            .env("MENTISCHAT_CLIENT_DIR", world.clients())
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn mentischat");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    /// The next line that parses as JSON, or a failure after [`WAIT`].
    async fn line(&mut self, what: &str) -> Value {
        let line = tokio::time::timeout(WAIT, self.lines.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .unwrap_or_else(|| panic!("the process ended while waiting for {what}"));
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"))
    }

    async fn stop(mut self) {
        let _ = self.child.kill().await;
    }
}

/// The stdio proxy, with the MCP calls an agent's harness makes.
struct Proxy {
    child: Process,
    next_id: u64,
}

impl Proxy {
    async fn start(world: &World, agent: &str) -> Self {
        let mut proxy = Self {
            child: Process::spawn(world, &["client", "run", "--agent", agent]),
            next_id: 0,
        };
        let init = proxy
            .request(
                "initialize",
                json!({"protocolVersion": "2025-03-26", "capabilities": {},
                       "clientInfo": {"name": "journeys", "version": "0"}}),
            )
            .await;
        assert!(init["result"].is_object(), "{init}");
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        proxy
            .child
            .stdin
            .write_all(format!("{note}\n").as_bytes())
            .await
            .expect("write");
        proxy
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let line =
            json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params});
        self.child
            .stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("write");
        loop {
            let reply = self.child.line(method).await;
            if reply["id"] == self.next_id {
                return reply;
            }
        }
    }

    /// A tool call: `(is_error, parsed JSON text)`.
    async fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self
            .request("tools/call", json!({"name": name, "arguments": args}))
            .await;
        tool_result(&reply)
    }
}

fn tool_result(reply: &Value) -> (bool, Value) {
    let result = &reply["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text content: {reply}"));
    (
        result["isError"] == true,
        serde_json::from_str(text).unwrap_or(Value::Null),
    )
}

/// A gateway in this process or in the daemon, with a stand-in for Access.
struct GatewayHost {
    addr: SocketAddr,
    access: std::sync::Arc<TestAccess>,
    standalone: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
    next_id: u64,
}

impl GatewayHost {
    async fn start(world: &World) -> Self {
        if let Some(access) = &world.access {
            let line = world
                .daemon
                .as_ref()
                .expect("daemon")
                .wait_for_log("gateway listening");
            let addr = line
                .split_once("addr=")
                .expect("address")
                .1
                .split_whitespace()
                .next()
                .expect("socket")
                .parse()
                .expect("gateway address");
            return Self {
                addr,
                access: access.clone(),
                standalone: None,
                next_id: 0,
            };
        }
        let access = std::sync::Arc::new(TestAccess::start().await);
        let config = GatewayConfig {
            listen: "127.0.0.1:0".parse().expect("address"),
            access: access.config(),
            max_names: 16,
            rate_limit: 10_000,
            max_in_flight: gateway::MAX_IN_FLIGHT,
            read_timeout: gateway::READ_TIMEOUT,
            drain_timeout: gateway::supervisor::DRAIN_TIMEOUT,
            log_email: false,
        };
        let bound = gateway::bind(
            &world.clients(),
            Daemon::new(world.addr),
            UpdatePolicy::default(),
            config,
        )
        .await
        .expect("the gateway binds");
        let addr = bound.addr().expect("gateway address");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            bound
                .run_until(async {
                    let _ = stopped.await;
                })
                .await
                .expect("the gateway runs");
        });
        Self {
            addr,
            access,
            standalone: Some((stop, task)),
            next_id: 0,
        }
    }

    /// A tool call with a valid Access token: `(is_error, parsed JSON text)`.
    async fn tool(&mut self, world: &World, name: &str, args: Value) -> (bool, Value) {
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
            "params": {"name": name, "arguments": args}});
        let reply = world
            .http
            .post(format!("http://{}/mcp", self.addr))
            .header("cf-access-jwt-assertion", self.access.token())
            .body(request.to_string())
            .send()
            .await
            .expect("the gateway answers");
        assert_eq!(reply.status(), 200, "{name}");
        let body: Value = reply.json().await.expect("JSON-RPC reply");
        tool_result(&body)
    }

    /// Stop the gateway and wait until it has let go of its names.
    async fn stop(self) {
        let Some((stop, task)) = self.standalone else {
            return;
        }; // The daemon owns its gateway.
        let _ = stop.send(());
        tokio::time::timeout(WAIT, task)
            .await
            .expect("the gateway stops")
            .expect("the gateway task");
    }
}

/// How the receiver is connected right now.
enum Session {
    Closed,
    Rest,
    Stream(Process),
    Proxy(Proxy),
    Gateway(GatewayHost),
}

/// The agent that receives, reached by one transport.
struct Agent {
    transport: Transport,
    session: Session,
    /// The sender's key, which a received message must be signed by.
    sender_key: PublicKey,
    /// The daemon's home id, which its v2 signatures name.
    home: Option<HomeId>,
}

impl Agent {
    /// The receiver, registered where the transport needs it to be already.
    /// The gateway registers when it connects.
    async fn new(world: &World, transport: Transport, sender: &Client) -> Self {
        if !matches!(transport, Transport::Gateway | Transport::DaemonGateway) {
            world.enrolled(RECEIVER).await;
        }
        Self {
            transport,
            session: Session::Closed,
            sender_key: sender.public_key(),
            home: sender.binding().await.ok().and_then(Binding::home),
        }
    }

    /// Connect: start the child process or the gateway.
    async fn connect(&mut self, world: &World) {
        self.session = match self.transport {
            Transport::Rest => Session::Rest,
            Transport::Stream => {
                let mut child = Process::spawn(world, &["client", "stream", "--agent", RECEIVER]);
                let ready = child.line("the stream to be ready").await;
                assert_eq!(ready["type"], "ready", "{ready}");
                Session::Stream(child)
            }
            Transport::Proxy => Session::Proxy(Proxy::start(world, RECEIVER).await),
            Transport::Gateway | Transport::DaemonGateway => {
                let mut host = GatewayHost::start(world).await;
                let (err, reply) = host
                    .tool(
                        world,
                        "register",
                        json!({"agent": RECEIVER, "reclaim": true}),
                    )
                    .await;
                assert!(!err, "register {RECEIVER}: {reply}");
                Session::Gateway(host)
            }
        };
    }

    /// Disconnect: end the child process or stop the gateway. The daemon
    /// keeps the name.
    async fn disconnect(&mut self) {
        match std::mem::replace(&mut self.session, Session::Closed) {
            Session::Stream(child) => child.stop().await,
            Session::Proxy(proxy) => proxy.child.stop().await,
            Session::Gateway(host) => host.stop().await,
            Session::Rest | Session::Closed => {}
        }
    }

    /// Join a room the sender created.
    async fn join(&mut self, world: &World, room: &str) {
        match &mut self.session {
            Session::Gateway(host) => {
                let (err, reply) = host
                    .tool(world, "join_room", json!({"agent": RECEIVER, "room": room}))
                    .await;
                assert!(!err, "join {room}: {reply}");
            }
            Session::Proxy(proxy) => {
                let (err, reply) = proxy
                    .tool("join_room", json!({"agent": RECEIVER, "room": room}))
                    .await;
                assert!(!err, "join {room}: {reply}");
            }
            _ => {
                let mut client = world.client(RECEIVER);
                client.join_signed(room).await.expect("join the room");
            }
        }
    }

    /// Read until the message whose body is `body` arrives, and return it as
    /// `{from, body, room?, verified}`.
    async fn read_until(&mut self, world: &World, body: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "no message {body:?} arrived");
            let page = match &mut self.session {
                Session::Closed => panic!("the receiver is not connected"),
                Session::Rest => {
                    let inbox = world
                        .get(&format!("/inboxes/{RECEIVER}?wait_ms=1000&limit=8"))
                        .await;
                    inbox["messages"]
                        .as_array()
                        .expect("messages")
                        .iter()
                        .map(|m| self.checked(m))
                        .collect()
                }
                Session::Stream(child) => {
                    let line = child.line("a pushed message").await;
                    if line["type"] == "message" {
                        vec![line]
                    } else {
                        Vec::new()
                    }
                }
                Session::Proxy(proxy) => {
                    let (err, reply) = proxy
                        .tool(
                            "check_inbox",
                            json!({"agent": RECEIVER, "limit": 8, "wait_ms": 1000}),
                        )
                        .await;
                    assert!(!err, "{reply}");
                    reply["messages"]
                        .as_array()
                        .expect("inbox messages")
                        .clone()
                }
                Session::Gateway(host) => {
                    let (err, reply) = host
                        .tool(
                            world,
                            "check_inbox",
                            json!({"agent": RECEIVER, "limit": 8, "wait_ms": 1000}),
                        )
                        .await;
                    assert!(!err, "{reply}");
                    reply["messages"]
                        .as_array()
                        .expect("inbox messages")
                        .clone()
                }
            };
            if !page.is_empty() {
                assert_eq!(page.len(), 1, "unexpected or duplicate mail: {page:?}");
                let message = page.into_iter().next().expect("nonempty page");
                assert_eq!(message["body"], body, "{message}");
                return message;
            }
        }
    }

    /// A second pull must be empty even if history deduplicates by id.
    /// The stream CLI pushes instead of pulling. Its ack is checked by settled.
    async fn assert_consumed(&mut self, world: &World) {
        let args = json!({"agent": RECEIVER, "wait_ms": 0});
        let (err, page) = match &mut self.session {
            Session::Rest => (
                false,
                world.get(&format!("/inboxes/{RECEIVER}?wait_ms=0")).await,
            ),
            Session::Proxy(proxy) => proxy.tool("check_inbox", args).await,
            Session::Gateway(host) => host.tool(world, "check_inbox", args).await,
            Session::Stream(_) => return,
            Session::Closed => panic!("receiver disconnected before checking for duplicates"),
        };
        assert!(!err, "{page}");
        assert_eq!(page["messages"], json!([]), "redelivered mail: {page}");
    }

    /// A message a REST agent read, with its signature checked the way a
    /// client checks it: the header's key must be the sender's, and it must
    /// have signed this body for this conversation.
    fn checked(&self, message: &Value) -> Value {
        let text = message["body"].as_str().expect("body");
        let from = message["from"].as_str().expect("from");
        let envelope = Envelope::parse(text).expect("a signed envelope");
        let signed = match message["room"].as_str() {
            Some(room) => envelope.verify_in(self.home, room, from),
            None => envelope.verify_direct_in(self.home, from, RECEIVER),
        };
        let mut shown = message.clone();
        shown["body"] = json!(envelope.body);
        shown["verified"] = json!(signed.is_ok() && envelope.key == self.sender_key);
        shown
    }

    /// Wait until history shows exactly `expected` (each message once) and
    /// the daemon holds nothing unread. Reading marks mail, and the mark has
    /// no event to wait on, so this checks every [`TICK`] until [`WAIT`].
    async fn settled(&mut self, world: &World, expected: &[&str]) {
        let deadline = Instant::now() + WAIT;
        loop {
            let read = self.history(world).await;
            if read == expected && world.pending().await == 0 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "history is {read:?}, wanted {expected:?} with nothing unread"
            );
            tokio::time::sleep(TICK).await;
        }
    }

    /// The bodies of the mail the receiver has read, oldest first, as the
    /// transport reports them where it can.
    async fn history(&mut self, world: &World) -> Vec<String> {
        let page = match &mut self.session {
            Session::Proxy(proxy) => {
                let (err, reply) = proxy
                    .tool("history", json!({"agent": RECEIVER, "limit": 50}))
                    .await;
                assert!(!err, "{reply}");
                reply
            }
            Session::Gateway(host) => {
                let (err, reply) = host
                    .tool(world, "history", json!({"agent": RECEIVER, "limit": 50}))
                    .await;
                assert!(!err, "{reply}");
                reply
            }
            _ => world.get(&format!("/history/{RECEIVER}")).await,
        };
        let from_the_daemon = !matches!(self.session, Session::Proxy(_) | Session::Gateway(_));
        let mut bodies: Vec<String> = page["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| {
                let text = m["body"].as_str().expect("body");
                if from_the_daemon {
                    Envelope::parse(text).map_or_else(|_| text.into(), |e| e.body.to_string())
                } else {
                    text.to_string()
                }
            })
            .collect();
        bodies.sort();
        bodies
    }
}

// ---------------------------------------------------------------------------
// The journeys.
// ---------------------------------------------------------------------------

/// Promises 1 and 3: a message accepted for an agent arrives once, signed by
/// its sender, and history then shows it.
async fn direct_mail(transport: Transport) {
    let world = World::for_transport(transport).await;
    let mut bravo = world.enrolled(SENDER).await;
    let mut alpha = Agent::new(&world, transport, &bravo).await;
    alpha.connect(&world).await;

    bravo
        .send_direct(RECEIVER, "hello alpha")
        .await
        .expect("send");
    let message = alpha.read_until(&world, "hello alpha").await;
    assert_eq!(message["from"], SENDER, "{message}");
    assert_eq!(message["verified"], true, "{message}");

    // Read marks it, so history shows it, and nothing is left unread.
    alpha.settled(&world, &["hello alpha"]).await;
    alpha.assert_consumed(&world).await;
    alpha.disconnect().await;
}

/// Promise 2: an agent with a watcher is woken for mail waiting in its
/// queue, and then reads it. A client transport connects after the wake, so
/// no stream holds the mail.
async fn wake(transport: Transport) {
    let world = World::start().await;
    let mut bravo = world.enrolled(SENDER).await;
    let mut alpha = Agent::new(&world, transport, &bravo).await;
    let mut watcher = world.watcher(RECEIVER).await;

    bravo
        .send_direct(RECEIVER, "wake alpha")
        .await
        .expect("send");
    let wake = woken(&mut watcher).await;
    assert_eq!(wake["unread"], 1, "{wake}");
    assert_eq!(wake["from"][0], SENDER, "{wake}");

    alpha.connect(&world).await;
    let message = alpha.read_until(&world, "wake alpha").await;
    assert_eq!(message["verified"], true, "{message}");
    alpha.assert_consumed(&world).await;
    alpha.disconnect().await;
}

/// Promise 2 in the case that was broken: the agent's stream is already open
/// and takes the mail out of the queue the instant it arrives. The watcher
/// must still wake the agent, because the mail is unread until it is read.
///
/// The mail must still be unread when the watcher counts it, so the stream
/// is one that holds mail until told otherwise: the proxy keeps what its
/// stream took until the agent calls `check_inbox`, and the stream cell is the
/// wire protocol with no acknowledgement. `client stream` acknowledges the
/// moment it prints a message, which can be inside the watcher's settle
/// window, and then there is nothing left to be woken for.
///
/// Two watchers are checked. The first is armed before the send, so whether it
/// counts the message in the queue or in the stream's lease depends on how
/// quickly the stream takes it. The second is armed after the first has been
/// woken, when the stream holds the mail for certain, and the daemon announces
/// waiting mail to a watcher the moment it connects: a count of the queue
/// alone finds nothing to announce.
async fn wake_while_held(transport: Transport) {
    let world = World::start().await;
    let mut bravo = world.enrolled(SENDER).await;
    world.enrolled(RECEIVER).await;
    let mut proxy = match transport {
        Transport::Proxy => Some(Proxy::start(&world, RECEIVER).await),
        Transport::Stream => None,
        other => panic!("{other:?} holds no stream"),
    };
    let mut held = match transport {
        Transport::Stream => Some(world.wire(RECEIVER).await),
        _ => None,
    };
    if let Some(proxy) = proxy.as_mut() {
        // The proxy opens its stream with its first call; the mail must find
        // that stream open, or it waits in the queue and is not held at all.
        let (err, page) = proxy
            .tool("check_inbox", json!({"agent": RECEIVER, "limit": 8}))
            .await;
        assert!(!err, "{page}");
    }
    world
        .until("the daemon to hold the stream", || async {
            world.streams(RECEIVER).await == 1
        })
        .await;
    let mut watcher = world.watcher(RECEIVER).await;

    bravo
        .send_direct(RECEIVER, "held mail")
        .await
        .expect("send");
    if let Some(wire) = held.as_mut() {
        let pushed = frame(wire, "the stream to take the mail").await;
        assert_eq!(pushed["type"], "messages", "{pushed}");
        let text = pushed["messages"][0]["body"].as_str().expect("body");
        assert!(text.ends_with("held mail"), "{pushed}");
    }
    let wake = woken(&mut watcher).await;
    assert_eq!(wake["unread"], 1, "{wake}");
    assert_eq!(wake["from"][0], SENDER, "{wake}");

    let mut late = world.watcher(RECEIVER).await;
    let told = woken(&mut late).await;
    assert_eq!(told["unread"], 1, "{told}");
    assert_eq!(told["from"][0], SENDER, "{told}");

    if let Some(proxy) = proxy.as_mut() {
        let (err, page) = proxy
            .tool(
                "check_inbox",
                json!({"agent": RECEIVER, "limit": 8, "wait_ms": 1000}),
            )
            .await;
        assert!(!err, "{page}");
        assert_eq!(page["messages"][0]["body"], "held mail", "{page}");
        assert_eq!(page["messages"][0]["verified"], true, "{page}");
    }
}

/// Promises 2 and 7: a post to a room wakes a member, who then connects and
/// reads it once.
async fn room_wake(transport: Transport) {
    let world = World::start().await;
    let mut bravo = world.enrolled(SENDER).await;
    let mut alpha = Agent::new(&world, transport, &bravo).await;
    bravo
        .create_signed_room(ROOM, "journeys", true)
        .await
        .expect("create the room");
    alpha.join(&world, ROOM).await;
    let mut watcher = world.watcher(RECEIVER).await;

    bravo.send_signed(ROOM, "to the room").await.expect("post");
    let wake = woken(&mut watcher).await;
    assert_eq!(wake["rooms"][0], ROOM, "{wake}");

    alpha.connect(&world).await;
    let message = alpha.read_until(&world, "to the room").await;
    assert_eq!(message["room"], ROOM, "{message}");
    assert_eq!(message["verified"], true, "{message}");
    // Once: the sender's own post is not its mail, and the member's copy is
    // read, so nothing is left for anyone.
    world
        .until("the room message to be read and nothing unread", || async {
            world.pending().await == 0
        })
        .await;
    alpha.assert_consumed(&world).await;
    alpha.disconnect().await;
}

/// Promise 5: a stream that drops before it acknowledges hands its mail back,
/// and the next stream gets it. The wire protocol is used directly, because
/// the clients acknowledge on receipt.
async fn dropped_stream(_transport: Transport) {
    let world = World::start().await;
    let mut bravo = world.enrolled(SENDER).await;
    world.enrolled(RECEIVER).await;

    let mut first = world.wire(RECEIVER).await;
    bravo
        .send_direct(RECEIVER, "unacknowledged")
        .await
        .expect("send");
    let pushed = frame(&mut first, "the pushed message").await;
    assert_eq!(pushed["type"], "messages", "{pushed}");
    let id = pushed["messages"][0]["id"].clone();
    assert!(id.as_str().is_some_and(|id| !id.is_empty()), "{pushed}");
    // Dropped without an ack: the mail is not read.
    drop(first);

    let mut second = world.wire(RECEIVER).await;
    let again = frame(&mut second, "the mail to come back").await;
    assert_eq!(again["messages"][0]["id"], id, "{again}");
    second
        .send(Message::text(
            json!({"type": "ack", "upTo": id}).to_string(),
        ))
        .await
        .expect("ack");
    world
        .until("the acknowledged mail to be read", || async {
            world.pending().await == 0
        })
        .await;
}

/// Promise 1 across a restart: mail sent while the receiver is away survives
/// a clean stop of the daemon and is read once afterwards.
async fn restart(transport: Transport) {
    let mut world = World::for_transport(transport).await;
    let mut bravo = world.enrolled(SENDER).await;
    let mut alpha = Agent::new(&world, transport, &bravo).await;
    alpha.connect(&world).await;
    alpha.disconnect().await;

    bravo
        .send_direct(RECEIVER, "before the restart")
        .await
        .expect("send");
    world.restart().await;

    alpha.connect(&world).await;
    let message = alpha.read_until(&world, "before the restart").await;
    assert_eq!(message["from"], SENDER, "{message}");
    assert_eq!(message["verified"], true, "{message}");
    alpha.settled(&world, &["before the restart"]).await;
    alpha.assert_consumed(&world).await;
    alpha.disconnect().await;
}

/// Promises 4 and 6: a write signed by the wrong key for a name, or not
/// signed at all, is refused, and the name's owner receives nothing. The
/// transport is how the forger writes.
async fn forged_send(transport: Transport) {
    let world = World::start().await;
    let mut bravo = world.enrolled(SENDER).await;
    world.enrolled(RECEIVER).await;
    // A message from Bravo's own key, which is accepted, so the refusals
    // below are about the signature and not about the setup.
    bravo.send_direct(RECEIVER, "genuine").await.expect("send");

    let forger = Keypair::from_seed([99; 32]);
    let forged_sig = forger.sign(&direct_payload(SENDER, RECEIVER, 1_000, "forged"));
    match transport {
        Transport::Rest => {
            let refused = [
                json!({"from": SENDER, "to": RECEIVER, "body": "forged",
                       "counter": 1_000, "signature": forged_sig.to_hex()}),
                json!({"from": SENDER, "to": RECEIVER, "body": "unsigned"}),
            ];
            for (request, expected) in refused
                .into_iter()
                .zip(["invalid_signature", "signature_required"])
            {
                let reply = world
                    .http
                    .post(format!("http://{}/messages", world.addr))
                    .json(&request)
                    .send()
                    .await
                    .expect("the daemon answers");
                let status = reply.status();
                let refusal: Value = reply.json().await.expect("error body");
                assert_eq!(status, 401, "{refusal}");
                assert_eq!(refusal["error"], expected, "{refusal}");
            }
        }
        _ => {
            let mut socket = world.wire(SENDER).await;
            let request = json!({"type": "send", "ref": "1", "to": RECEIVER, "body": "forged",
                                 "counter": 1_000, "signature": forged_sig.to_hex()});
            socket
                .send(Message::text(request.to_string()))
                .await
                .expect("send");
            let reply = frame(&mut socket, "the refusal").await;
            assert_eq!(reply["type"], "error", "{reply}");
            assert_eq!(reply["error"], "invalid_signature", "{reply}");
            socket
                .send(Message::text(
                    json!({"type":"send", "ref":"2","to":RECEIVER,"body":"unsigned"}).to_string(),
                ))
                .await
                .expect("send");
            let reply = frame(&mut socket, "the unsigned refusal").await;
            assert_eq!(reply["type"], "error", "{reply}");
            assert_eq!(reply["error"], "signature_required", "{reply}");
        }
    }

    // Only the genuine message exists, and it is the only one that arrives.
    let inbox = world
        .get(&format!("/inboxes/{RECEIVER}?wait_ms=0&limit=8"))
        .await;
    let bodies: Vec<&str> = inbox["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| {
            Envelope::parse(m["body"].as_str().expect("body"))
                .expect("an envelope")
                .body
        })
        .collect();
    assert_eq!(bodies, ["genuine"], "only the signed message was accepted");
}

/// One test per cell of the matrix: the journey, run on the transport.
macro_rules! cells {
    ($journey:ident { $($test:ident => $transport:ident),+ $(,)? }) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $test() {
                tokio::time::timeout(WAIT * 3, $journey(Transport::$transport))
                    .await.expect("journey exceeded its deadline");
            }
        )+
    };
}

cells!(direct_mail {
    direct_mail_over_rest => Rest,
    direct_mail_over_stream => Stream,
    direct_mail_over_proxy => Proxy,
    direct_mail_over_gateway => Gateway,
    direct_mail_over_daemon_gateway => DaemonGateway,
});

// The gateway has no /notify, so it has no wake cell.
cells!(wake {
    wake_over_rest => Rest,
    wake_over_stream => Stream,
    wake_over_proxy => Proxy,
});

// REST holds no stream, and the gateway has no /notify.
cells!(wake_while_held {
    wake_while_a_stream_holds_the_mail => Stream,
    wake_while_the_proxy_holds_the_mail => Proxy,
});

cells!(room_wake {
    room_wake_over_rest => Rest,
    room_wake_over_stream => Stream,
    room_wake_over_proxy => Proxy,
});

// Only the wire protocol can drop a stream before it acknowledges.
cells!(dropped_stream {
    dropped_stream_returns_its_mail => Stream,
});

cells!(restart {
    restart_over_rest => Rest,
    restart_over_stream => Stream,
    restart_over_proxy => Proxy,
    restart_over_gateway => Gateway,
    restart_over_daemon_gateway => DaemonGateway,
});

// The proxy and the gateway sign for the caller, so only REST and the wire
// protocol can send a forged or unsigned write.
cells!(forged_send {
    forged_send_over_rest => Rest,
    forged_send_over_stream => Stream,
});
