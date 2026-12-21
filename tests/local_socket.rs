//! The local Unix socket and the shared ring, end to end: a daemon router
//! served on both loopback TCP and a socket in a temp folder, reached through
//! the real client (`Daemon`, `ClientStream`).
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mentischat::bus::Bus;
use mentischat::client::stream::ClientStream;
use mentischat::client::Daemon;
use mentischat::local::{LocalListener, LocalTransport};
use mentischat::names::{AgentName, RoomName};
use mentischat::ring::{RingWriter, MIN_CAPACITY};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMessage;

struct Local {
    _dir: tempfile::TempDir,
    bus: Arc<Bus>,
    tcp: SocketAddr,
    socket: PathBuf,
    ring: Option<Arc<RingWriter>>,
    local_task: tokio::task::JoinHandle<()>,
}

impl Local {
    /// A daemon router on TCP and on a socket, with a shared ring of
    /// `ring_capacity` bytes (none for `None`).
    async fn start(ring_capacity: Option<u64>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
        let app = mentischat::build_router(bus.clone());

        let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp = tcp_listener.local_addr().unwrap();
        let tcp_app = app.clone();
        tokio::spawn(async move {
            axum::serve(
                mentischat::low_latency_listener(tcp_listener),
                tcp_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let socket = dir.path().join("m.sock");
        let ring = ring_capacity.map(|capacity| {
            Arc::new(RingWriter::create(&dir.path().join("m.ring"), capacity, 77).unwrap())
        });
        let local_task = serve_socket(&socket, app, ring.clone());
        Self {
            _dir: dir,
            bus,
            tcp,
            socket,
            ring,
            local_task,
        }
    }

    fn daemon(&self) -> Daemon {
        Daemon::new(self.tcp).with_socket(&self.socket)
    }

    async fn register(&self, names: &[&str]) {
        for n in names {
            self.bus.register(&agent(n)).await.unwrap();
        }
    }
}

fn serve_socket(
    path: &Path,
    app: axum::Router,
    ring: Option<Arc<RingWriter>>,
) -> tokio::task::JoinHandle<()> {
    let listener = LocalListener::bind(path).unwrap();
    let app = app
        .layer(axum::Extension(LocalTransport { ring }))
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener.into_serve(), app).await;
    })
}

fn agent(s: &str) -> AgentName {
    AgentName::parse(s).unwrap()
}

fn room(s: &str) -> RoomName {
    RoomName::parse(s).unwrap()
}

/// Pull until `n` messages arrived (or 5 s passed).
async fn pull_n(stream: &mut ClientStream, n: usize) -> Vec<Value> {
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while got.len() < n && tokio::time::Instant::now() < deadline {
        let batch = stream.pull(64, Duration::from_millis(500)).await.unwrap();
        got.extend(batch.messages);
    }
    got
}

#[tokio::test]
async fn http_calls_prefer_the_socket_and_fall_back_to_tcp_when_it_is_gone() {
    let local = Local::start(None).await;
    let daemon = local.daemon();
    assert_eq!(
        daemon.transport().await,
        format!("unix:{}", local.socket.display())
    );
    let health = daemon.call("GET", "/health", None).await.unwrap();
    assert_eq!(health["ok"], true);

    local.local_task.abort();
    let _ = local.local_task.await;
    mentischat::local::remove_socket(&local.socket);
    assert_eq!(daemon.transport().await, format!("tcp:{}", local.tcp));
    let health = daemon.call("GET", "/health", None).await.unwrap();
    assert_eq!(health["ok"], true);
}

#[tokio::test]
async fn the_socket_alone_serves_every_route_as_loopback() {
    let local = Local::start(None).await;
    // A TCP address nobody listens on: only the socket can answer.
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let daemon = Daemon::new(dead).with_socket(&local.socket);
    let reply = daemon
        .call("POST", "/agents", Some(&json!({"agent": "Sockie"})))
        .await
        .unwrap();
    assert_eq!(reply["agent"], "Sockie");
    let agents = daemon.call("GET", "/agents", None).await.unwrap();
    assert!(agents.to_string().contains("Sockie"), "{agents}");
    // Without the socket the same daemon is unreachable.
    assert!(Daemon::new(dead)
        .call("GET", "/health", None)
        .await
        .is_err());
}

#[tokio::test]
async fn a_stream_over_the_socket_takes_its_messages_from_the_ring() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    local.register(&["Orion", "Agy"]).await;
    let mut stream = ClientStream::connect(&local.daemon(), "Agy").await.unwrap();
    assert_eq!(stream.transport(), "unix");
    // The ring is switched on by the hello, which is the first frame.
    for i in 0..20 {
        if stream.reads_ring() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10 * i)).await;
    }
    assert!(stream.reads_ring());
    // Give `ring_ready` time to reach the daemon before the sends.
    tokio::time::sleep(Duration::from_millis(50)).await;

    for i in 0..5 {
        local
            .bus
            .send(
                &agent("Orion"),
                &agent("Agy"),
                format!("hello {i} \u{1F600} \"quoted\""),
            )
            .await
            .unwrap();
    }
    let got = pull_n(&mut stream, 5).await;
    let bodies: Vec<&str> = got.iter().map(|m| m["body"].as_str().unwrap()).collect();
    assert_eq!(
        bodies,
        (0..5)
            .map(|i| format!("hello {i} \u{1F600} \"quoted\""))
            .collect::<Vec<_>>()
    );
    assert_eq!(stream.ring_reads(), 5);
    let up_to = got
        .iter()
        .map(|m| m["id"].as_str().unwrap().parse::<u64>().unwrap())
        .max()
        .unwrap();
    stream.ack_confirmed(up_to).await.unwrap();
    let history = local.bus.history(&agent("Agy"), None, None).await.unwrap();
    assert!(
        history.messages.iter().all(|m| m.read_at.is_some()),
        "acked mail read from the ring is marked read"
    );
}

#[tokio::test]
async fn a_room_message_is_written_to_the_ring_once_for_every_member() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    let members = ["Ann", "Ben", "Cid", "Dot"];
    local.register(&members).await;
    local
        .bus
        .create_room(&agent("Ann"), &room("lobby"), false, None)
        .await
        .unwrap();
    for m in &members[1..] {
        local
            .bus
            .join_room(&agent(m), &room("lobby"))
            .await
            .unwrap();
    }
    let mut streams = Vec::new();
    for m in &members[1..] {
        let s = ClientStream::connect(&local.daemon(), m).await.unwrap();
        streams.push(s);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    for s in &streams {
        assert!(s.reads_ring());
    }
    let ring = local.ring.as_ref().unwrap();
    let before = ring.written();
    local
        .bus
        .send_room(&agent("Ann"), &room("lobby"), "to everyone".into())
        .await
        .unwrap();
    for s in &mut streams {
        let got = pull_n(s, 1).await;
        assert_eq!(got[0]["body"], "to everyone");
        assert_eq!(s.ring_reads(), 1);
    }
    let one_record = ring.written() - before;
    assert!(one_record > 0);
    assert!(
        one_record < 200,
        "three members, one record of {one_record} bytes"
    );
}

#[tokio::test]
async fn a_message_too_big_for_the_ring_arrives_inline() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    local.register(&["Orion", "Agy"]).await;
    let mut stream = ClientStream::connect(&local.daemon(), "Agy").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(stream.reads_ring());
    let big = "x".repeat(mentischat::ring::max_payload(MIN_CAPACITY) + 1);
    local
        .bus
        .send(&agent("Orion"), &agent("Agy"), big.clone())
        .await
        .unwrap();
    let got = pull_n(&mut stream, 1).await;
    assert_eq!(got[0]["body"].as_str().unwrap().len(), big.len());
    assert_eq!(stream.ring_reads(), 0, "sent inline, not through the ring");
}

#[tokio::test]
async fn a_daemon_without_a_ring_still_streams_over_the_socket() {
    let local = Local::start(None).await;
    local.register(&["Orion", "Agy"]).await;
    let mut stream = ClientStream::connect(&local.daemon(), "Agy").await.unwrap();
    local
        .bus
        .send(&agent("Orion"), &agent("Agy"), "plain".into())
        .await
        .unwrap();
    let got = pull_n(&mut stream, 1).await;
    assert_eq!(got[0]["body"], "plain");
    assert_eq!(stream.transport(), "unix");
    assert!(!stream.reads_ring());
}

/// The raw `/ws` hello for `caps`, over the socket or over TCP.
async fn raw_hello(local: &Local, over_socket: bool, caps: &str) -> (Value, RawWs) {
    let url = format!("ws://{}/ws?agent=Agy&caps={caps}", local.tcp);
    let ws = if over_socket {
        let unix = tokio::net::UnixStream::connect(&local.socket)
            .await
            .unwrap();
        RawWs::Unix(tokio_tungstenite::client_async(url, unix).await.unwrap().0)
    } else {
        RawWs::Tcp(tokio_tungstenite::connect_async(url).await.unwrap().0)
    };
    let mut ws = ws;
    let hello = ws.next_json().await;
    (hello, ws)
}

enum RawWs {
    Unix(tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>),
    Tcp(
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ),
}

impl RawWs {
    async fn next_json(&mut self) -> Value {
        let next = tokio::time::timeout(Duration::from_secs(5), async {
            match self {
                Self::Unix(ws) => ws.next().await,
                Self::Tcp(ws) => ws.next().await,
            }
        })
        .await
        .expect("a frame within 5 s");
        match next {
            Some(Ok(WsMessage::Text(text))) => serde_json::from_str(text.as_str()).unwrap(),
            other => panic!("expected a text frame, got {other:?}"),
        }
    }

    async fn send_json(&mut self, value: Value) {
        let frame = WsMessage::Text(value.to_string().into());
        match self {
            Self::Unix(ws) => ws.send(frame).await.unwrap(),
            Self::Tcp(ws) => ws.send(frame).await.unwrap(),
        }
    }
}

#[tokio::test]
async fn the_ring_is_offered_on_the_socket_only_and_only_when_asked() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    local.register(&["Agy"]).await;

    let (hello, _ws) = raw_hello(&local, false, "ack_receipts,shared_ring").await;
    assert_eq!(
        hello["capabilities"],
        json!(["ack_receipts"]),
        "TCP: {hello}"
    );
    assert!(hello.get("ring").is_none());

    let (hello, _ws) = raw_hello(&local, true, "ack_receipts").await;
    assert!(hello.get("ring").is_none(), "not asked for: {hello}");

    let (hello, _ws) = raw_hello(&local, true, "ack_receipts,shared_ring").await;
    assert_eq!(
        hello["capabilities"],
        json!(["ack_receipts", "shared_ring"])
    );
    assert_eq!(hello["ring"]["generation"], "77");
    assert_eq!(hello["ring"]["capacity"], MIN_CAPACITY);
    assert!(hello["ring"]["path"].as_str().unwrap().ends_with("m.ring"));
}

#[tokio::test]
async fn ring_ready_for_another_generation_or_an_unoffered_ring_is_refused() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    local.register(&["Agy"]).await;

    let (_, mut ws) = raw_hello(&local, true, "ack_receipts,shared_ring").await;
    ws.send_json(json!({"type": "ring_ready", "generation": "78", "ref": 1}))
        .await;
    let reply = ws.next_json().await;
    assert_eq!(
        (reply["type"].as_str(), reply["ref"].as_u64()),
        (Some("error"), Some(1))
    );
    assert_eq!(reply["error"], "invalid_body");

    // Pushes after a refused ring_ready stay inline.
    local.register(&["Orion"]).await;
    local
        .bus
        .send(&agent("Orion"), &agent("Agy"), "still inline".into())
        .await
        .unwrap();
    let push = ws.next_json().await;
    assert_eq!(push["type"], "messages", "{push}");
    assert_eq!(push["messages"][0]["body"], "still inline");
    drop(ws);

    let (_, mut tcp) = raw_hello(&local, false, "ack_receipts,shared_ring").await;
    tcp.send_json(json!({"type": "ring_ready", "generation": "77", "ref": 2}))
        .await;
    // The unacknowledged "still inline" comes again first.
    let mut reply = tcp.next_json().await;
    while reply["type"] == "messages" {
        reply = tcp.next_json().await;
    }
    assert_eq!(reply["ref"], 2, "{reply}");
    assert_eq!(reply["error"], "invalid_body", "TCP was never offered it");
}

/// One `tools/call` through an MCP proxy serving `agent` against `daemon`:
/// the tool's JSON result.
struct Proxy {
    writer: tokio::io::DuplexStream,
    reader: tokio::io::BufReader<tokio::io::DuplexStream>,
    next_id: u64,
    _keys: tempfile::TempDir,
}

impl Proxy {
    fn start(agent: &str, daemon: Daemon) -> Self {
        Self::start_with(agent, daemon, tempfile::tempdir().unwrap())
    }

    /// [`Proxy::start`] with the agent's keys in `keys`, so a second session
    /// can sign as the same agent.
    fn start_with(agent: &str, daemon: Daemon, keys: tempfile::TempDir) -> Self {
        use mentischat::client::{proxy, Client, Identity, UpdatePolicy};
        let id = Identity::open(keys.path(), agent).unwrap();
        let client = Client::open(id, daemon.clone()).unwrap();
        let (writer, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            client,
            daemon,
            UpdatePolicy::default(),
            tokio::io::BufReader::new(proxy_in),
            proxy_out,
        ));
        Self {
            writer,
            reader: tokio::io::BufReader::new(from_proxy),
            next_id: 0,
            _keys: keys,
        }
    }

    async fn ok(&mut self, tool: &str, args: Value) -> Value {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        self.next_id += 1;
        let call = json!({ "jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
                           "params": { "name": tool, "arguments": args } });
        self.writer
            .write_all(format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).await.unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        let result = &reply["result"];
        assert_ne!(result["isError"], true, "{tool}: {reply}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

/// Joining a room through `mentischat client run` on the daemon's machine
/// tells the agent where the socket is and that its stream already uses it,
/// with and without the shared ring.
#[tokio::test]
async fn a_room_briefing_from_the_proxy_says_the_stream_is_on_the_socket() {
    for ring in [None, Some(MIN_CAPACITY)] {
        let local = Local::start(ring).await;
        let mut ada = Proxy::start("Ada", local.daemon());
        ada.ok("register", json!({ "agent": "Ada" })).await;
        let joined = ada
            .ok("create_room", json!({ "agent": "Ada", "room": "bench" }))
            .await;
        let briefing = &joined["briefing"];
        let here = &briefing["transport"]["local"];
        assert_eq!(here["socketPath"], local.socket.display().to_string());
        assert_eq!(here["inUse"], "unix", "{here}");
        assert_eq!(here["readsRing"], ring.is_some(), "{here}");
        let status = here["status"].as_str().unwrap();
        assert!(status.starts_with("Already in place"), "{status}");
        assert_eq!(
            status.contains("reads pushed messages from the shared ring"),
            ring.is_some()
        );
        assert!(here["sharedRing"]["steps"]
            .as_array()
            .is_some_and(|s| s.len() == 5));
        assert!(briefing["summary"]
            .as_str()
            .unwrap()
            .contains("Unix socket"));
    }
}

/// When `join_room` is the proxy's first call (the agent registered in an
/// earlier session), the stream opens inside that call; the briefing still
/// reports the ring, because the proxy waits for the daemon's `hello` before
/// describing the stream. It used to report `readsRing: false` there.
#[tokio::test]
async fn a_first_call_join_briefing_already_reports_the_ring() {
    let local = Local::start(Some(MIN_CAPACITY)).await;
    let mut ada = Proxy::start("Ada", local.daemon());
    ada.ok("register", json!({ "agent": "Ada" })).await;
    ada.ok("create_room", json!({ "agent": "Ada", "room": "bench" }))
        .await;

    // Ben registers in one session, which then ends.
    let keys = tempfile::tempdir().unwrap();
    let ben_keys = keys.path().to_path_buf();
    let mut first = Proxy::start_with("Ben", local.daemon(), keys);
    first.ok("register", json!({ "agent": "Ben" })).await;
    let keys = std::mem::replace(&mut first._keys, tempfile::tempdir().unwrap());
    drop(first);
    assert!(ben_keys.exists());

    // The next session's first call is the join.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut ben = Proxy::start_with("Ben", local.daemon(), keys);
    let joined = ben
        .ok("join_room", json!({ "agent": "Ben", "room": "bench" }))
        .await;
    let here = &joined["briefing"]["transport"]["local"];
    assert_eq!(here["inUse"], "unix", "{here}");
    assert_eq!(here["readsRing"], true, "{here}");
}
