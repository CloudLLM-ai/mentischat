//! Recovery of the proxy's `/ws` pull (`check_inbox`, #37): what happens to
//! mail when verification fails, an ack is rejected, the socket drops either
//! side of the ack, a pushed item is malformed or the output is interrupted.
//!
//! The client talks to a real daemon through a fault-injecting front: it
//! relays `/ws` frames and HTTP unchanged until a test arms a fault.
//! Every wait is bounded; no assertion depends on wall-clock timing.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mentischat::bus::Bus;
use mentischat::client::stream::contiguous_ack;
use mentischat::client::{proxy, stream, Client, Daemon, Identity, UpdatePolicy};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as Ws;

/// How the front treats the next `ack` frame it sees from the client.
#[derive(Clone, Copy, Debug)]
enum AckFault {
    /// Answer with an `error` frame; the daemon never hears of the ack.
    Reject,
    /// Close both sockets without forwarding the ack.
    DropBefore,
    /// Forward the ack, then close the client's socket instead of relaying
    /// the daemon's `acked` reply.
    DropAfter,
}

#[derive(Default)]
struct FaultState {
    ack: Option<AckFault>,
    /// Items spliced in front of the items of the next `messages` push.
    inject: Vec<Value>,
}

/// Handle on the front: arm faults, cut HTTP.
#[derive(Clone)]
struct Front {
    state: Arc<Mutex<FaultState>>,
    http_down: watch::Sender<bool>,
    addr: SocketAddr,
}

impl Front {
    fn arm_ack(&self, fault: AckFault) {
        self.state.lock().unwrap().ack = Some(fault);
    }
    fn inject(&self, items: Vec<Value>) {
        self.state.lock().unwrap().inject = items;
    }
    /// Refuse every HTTP connection (and cut the open ones): the daemon's
    /// key lookups fail while `/ws` keeps working.
    fn cut_http(&self, down: bool) {
        self.http_down.send_replace(down);
    }
    fn daemon(&self) -> Daemon {
        Daemon::new(self.addr)
    }
}

async fn front(target: SocketAddr) -> Front {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(FaultState::default()));
    let (http_down, _) = watch::channel(false);
    let handle = Front {
        state: state.clone(),
        http_down: http_down.clone(),
        addr,
    };
    tokio::spawn(async move {
        loop {
            let Ok((inbound, _)) = listener.accept().await else {
                return;
            };
            let (state, down) = (state.clone(), http_down.clone());
            tokio::spawn(async move {
                let mut first = [0u8; 16];
                let Ok(n) = inbound.peek(&mut first).await else {
                    return;
                };
                if first[..n].starts_with(b"GET /ws") {
                    relay_ws(inbound, target, state).await;
                } else {
                    relay_http(inbound, target, down).await;
                }
            });
        }
    });
    handle
}

async fn relay_http(
    mut inbound: tokio::net::TcpStream,
    target: SocketAddr,
    down: watch::Sender<bool>,
) {
    let mut rx = down.subscribe();
    if *rx.borrow() {
        return;
    }
    let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await else {
        return;
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
        _ = rx.wait_for(|d| *d) => {}
    }
}

async fn relay_ws(
    inbound: tokio::net::TcpStream,
    target: SocketAddr,
    state: Arc<Mutex<FaultState>>,
) {
    let mut path = String::new();
    let client_ws = tokio_tungstenite::accept_hdr_async(
        inbound,
        |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
         resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
            path = req
                .uri()
                .path_and_query()
                .map(ToString::to_string)
                .unwrap_or_default();
            Ok(resp)
        },
    )
    .await;
    let Ok(client_ws) = client_ws else { return };
    let Ok((daemon_ws, _)) = tokio_tungstenite::connect_async(format!("ws://{target}{path}")).await
    else {
        return;
    };
    let (mut to_client, mut from_client) = client_ws.split();
    let (mut to_daemon, mut from_daemon) = daemon_ws.split();
    let mut drop_on_acked = false;
    loop {
        tokio::select! {
            frame = from_client.next() => {
                let Some(Ok(frame)) = frame else { return };
                if let Ws::Text(text) = &frame {
                    let v: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                    if v["type"] == "ack" {
                        let fault = state.lock().unwrap().ack.take();
                        match fault {
                            Some(AckFault::Reject) => {
                                let reply = json!({"type":"error","ref":v["ref"],"error":"shutting_down"});
                                let _ = to_client.send(Ws::Text(reply.to_string().into())).await;
                                continue;
                            }
                            Some(AckFault::DropBefore) => return,
                            Some(AckFault::DropAfter) => drop_on_acked = true,
                            None => {}
                        }
                    }
                }
                if to_daemon.send(frame).await.is_err() { return }
            }
            frame = from_daemon.next() => {
                let Some(Ok(mut frame)) = frame else { return };
                if let Ws::Text(text) = &frame {
                    let mut v: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                    if v["type"] == "acked" && drop_on_acked {
                        return;
                    }
                    let extra = std::mem::take(&mut state.lock().unwrap().inject);
                    if v["type"] == "messages" && !extra.is_empty() {
                        let mut items = extra;
                        items.extend(v["messages"].as_array().cloned().unwrap_or_default());
                        v["messages"] = json!(items);
                        frame = Ws::Text(v.to_string().into());
                    } else if !extra.is_empty() {
                        state.lock().unwrap().inject = extra;
                    }
                }
                if to_client.send(frame).await.is_err() { return }
            }
        }
    }
}

struct Harness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Harness {
    fn spawn(client: Client, daemon: Daemon) -> Self {
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            client,
            daemon,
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

    async fn ok(&mut self, name: &str, args: Value) -> Value {
        self.next_id += 1;
        let line = json!({"jsonrpc":"2.0","id":self.next_id,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut reply))
            .await
            .expect("reply within 20 s")
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        assert!(result["isError"] != true, "{name} failed: {text}");
        serde_json::from_str(text).unwrap()
    }
}

struct World {
    dir: tempfile::TempDir,
    bus: Arc<Bus>,
    daemon: Daemon,
    front: Front,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
        front: front(addr).await,
        daemon: Daemon::new(addr),
        bus,
        dir,
    }
}

impl World {
    fn client(&self, agent: &str, daemon: Daemon) -> Client {
        let id = Identity::open(&self.dir.path().join("clients"), agent).unwrap();
        Client::open(id, daemon).unwrap()
    }

    /// Alice (straight to the daemon) and Bob (through the front), both
    /// registered.
    async fn pair(&self) -> (Harness, Harness) {
        let mut alice = Harness::spawn(
            self.client("alice", self.daemon.clone()),
            self.daemon.clone(),
        );
        let mut bob = Harness::spawn(self.client("bob", self.front.daemon()), self.front.daemon());
        alice.ok("register", json!({"agent":"alice"})).await;
        bob.ok("register", json!({"agent":"bob"})).await;
        (alice, bob)
    }
}

async fn tell(alice: &mut Harness, body: &str) {
    alice
        .ok(
            "send_message",
            json!({"from":"alice","to":"bob","body":body}),
        )
        .await;
}

async fn inbox(bob: &mut Harness, wait_ms: u64) -> Value {
    bob.ok("check_inbox", json!({"agent":"bob","wait_ms":wait_ms}))
        .await
}

fn bodies(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| m["body"].as_str().unwrap_or("").to_string())
        .collect()
}

fn warnings(page: &Value) -> String {
    page["warnings"].to_string()
}

/// Drain until quiet; every body ever handed out, in order.
async fn drain(bob: &mut Harness) -> Vec<String> {
    let mut all = Vec::new();
    for _ in 0..3 {
        all.extend(bodies(&inbox(bob, 300).await));
    }
    all
}

/// A key lookup that fails is not a failed signature: the mail is held (not
/// acknowledged, not handed over as `verified: false`) and arrives verified
/// once the daemon can be asked again.
#[tokio::test]
async fn a_key_lookup_outage_holds_the_mail_until_it_can_be_verified() {
    let w = world().await;
    let (mut alice, mut bob) = w.pair().await;
    inbox(&mut bob, 0).await; // open Bob's stream before the outage
    w.front.cut_http(true);
    tell(&mut alice, "No reply needed: m1").await;

    let page = inbox(&mut bob, 3000).await;
    assert!(
        !bodies(&page).iter().any(|b| b.ends_with("m1")),
        "unverifiable mail must not be handed over as if checked: {page}"
    );
    assert!(warnings(&page).contains("held"), "{page}");

    w.front.cut_http(false);
    let got = drain(&mut bob).await;
    assert_eq!(
        got,
        vec!["No reply needed: m1".to_string()],
        "once, verified"
    );
    let again = inbox(&mut bob, 0).await;
    assert!(bodies(&again).is_empty(), "{again}");
}

/// The delivered page says so when the daemon refuses the ack, and the
/// redelivered copy that follows is not handed over twice.
#[tokio::test]
async fn a_rejected_ack_is_reported_and_the_redelivery_is_deduplicated() {
    let w = world().await;
    let (mut alice, mut bob) = w.pair().await;
    inbox(&mut bob, 0).await;
    w.front.arm_ack(AckFault::Reject);
    tell(&mut alice, "No reply needed: m1").await;

    let page = inbox(&mut bob, 3000).await;
    assert_eq!(bodies(&page), vec!["No reply needed: m1"]);
    assert_eq!(page["messages"][0]["verified"], true, "{page}");
    assert!(warnings(&page).contains("ack_failed"), "{page}");

    assert!(
        drain(&mut bob).await.is_empty(),
        "redelivery handed out twice"
    );
}

/// The socket dies before the daemon hears the ack: the daemon returns the
/// lease, the client has already delivered it, and it is not delivered again.
#[tokio::test]
async fn a_disconnect_before_the_ack_delivers_the_mail_once() {
    let w = world().await;
    let (mut alice, mut bob) = w.pair().await;
    inbox(&mut bob, 0).await;
    w.front.arm_ack(AckFault::DropBefore);
    tell(&mut alice, "No reply needed: m1").await;

    let page = inbox(&mut bob, 3000).await;
    assert_eq!(bodies(&page), vec!["No reply needed: m1"]);
    assert!(warnings(&page).contains("ack_failed"), "{page}");
    assert!(drain(&mut bob).await.is_empty());
}

/// The socket dies after the daemon applied the ack but before its reply: the
/// error is reported, nothing is redelivered, nothing is lost.
#[tokio::test]
async fn a_disconnect_after_the_ack_delivers_the_mail_once() {
    let w = world().await;
    let (mut alice, mut bob) = w.pair().await;
    inbox(&mut bob, 0).await;
    w.front.arm_ack(AckFault::DropAfter);
    tell(&mut alice, "No reply needed: m1").await;

    let page = inbox(&mut bob, 3000).await;
    assert_eq!(bodies(&page), vec!["No reply needed: m1"]);
    assert!(warnings(&page).contains("ack_failed"), "{page}");
    assert!(drain(&mut bob).await.is_empty());
}

/// Junk items in a push (not an object, no id) are dropped and counted; the
/// valid messages around them are delivered.
#[tokio::test]
async fn a_malformed_item_does_not_take_its_valid_neighbours() {
    let w = world().await;
    let (mut alice, mut bob) = w.pair().await;
    inbox(&mut bob, 0).await;
    w.front
        .inject(vec![json!(7), json!({"body":"no id"}), Value::Null]);
    tell(&mut alice, "No reply needed: m1").await;
    tell(&mut alice, "No reply needed: m2").await;

    let mut got = Vec::new();
    let mut malformed = 0;
    for _ in 0..3 {
        let page = inbox(&mut bob, 1000).await;
        malformed += page["malformed"].as_u64().unwrap_or(0);
        got.extend(bodies(&page));
    }
    assert_eq!(got, vec!["No reply needed: m1", "No reply needed: m2"]);
    assert_eq!(malformed, 3);
}

/// Output that cannot be written is not acknowledged: the same mail arrives on
/// the next stream.
#[tokio::test]
async fn interrupted_stdio_output_leaves_the_mail_unacknowledged() {
    let w = world().await;
    let mut alice = w.client("alice", w.daemon.clone());
    let mut bob = w.client("bob", w.daemon.clone());
    for c in [&mut alice, &mut bob] {
        c.register(true).await.unwrap();
        c.enroll().await.unwrap();
    }
    // Bob's first bridge has no reader on its stdout: the write fails.
    let (bridge_out, from_bridge) = tokio::io::duplex(64);
    drop(from_bridge);
    let first = tokio::spawn(stream::run_stdio(
        w.client("bob", w.daemon.clone()),
        w.daemon.clone(),
        UpdatePolicy::default(),
        BufReader::new(tokio::io::empty()),
        bridge_out,
    ));
    let ended = tokio::time::timeout(Duration::from_secs(5), first).await;
    assert!(ended.is_ok(), "bridge with a dead stdout ends");
    // The bridge has hung up, but the daemon sees its stream close a moment
    // later; until then the stream holds Bob's inbox and a second session is
    // refused `inbox_leased` (#39). Start the second once it has closed.
    let bob_name = mentischat::names::AgentName::parse("bob").unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while w.bus.whois(&bob_name).await.unwrap().presence.streams > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the daemon closes the first bridge's stream"
    );

    alice
        .send_direct("bob", "No reply needed: m1")
        .await
        .unwrap();
    let (out, from_second) = tokio::io::duplex(1 << 16);
    let (hold, input) = tokio::io::duplex(64);
    tokio::spawn(stream::run_stdio(
        w.client("bob", w.daemon.clone()),
        w.daemon.clone(),
        UpdatePolicy::default(),
        BufReader::new(input),
        out,
    ));
    let mut lines = BufReader::new(from_second).lines();
    let mut seen = false;
    while let Ok(Ok(Some(line))) =
        tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await
    {
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["type"] == "message" && v["body"] == "No reply needed: m1" {
            seen = true;
            break;
        }
    }
    drop(hold);
    assert!(seen, "mail not lost when the first output was interrupted");
}

/// Only ids below the lowest held id are acknowledged: an ack is cumulative,
/// so acknowledging past a held id would drop it.
#[test]
fn the_ack_point_stops_below_the_lowest_held_id() {
    assert_eq!(contiguous_ack(&[3, 4, 5], &[]), Some(5));
    assert_eq!(contiguous_ack(&[3, 4, 5], &[4]), Some(3));
    assert_eq!(contiguous_ack(&[3, 4, 5], &[3]), None);
    assert_eq!(contiguous_ack(&[3, 4, 5], &[5, 4]), Some(3));
    assert_eq!(contiguous_ack(&[], &[]), None);
    for ids in [vec![9u64, 2, 7, 5], vec![1], vec![]] {
        for held in [vec![], vec![7u64], vec![1, 9]] {
            if let Some(up_to) = contiguous_ack(&ids, &held) {
                assert!(held.iter().all(|h| *h > up_to), "{ids:?} {held:?} {up_to}");
                assert!(ids.contains(&up_to));
            }
        }
    }
}
