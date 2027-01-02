//! End to end cost of an inbox pull over secure rooms (#40): the daemon counts
//! the HTTP calls a pull makes, at 1, 10 and 100 rooms, idle and with one
//! active room, and the failure paths (a dropped hint, an offline change, a
//! refresh that fails and is retried) still deliver.
//!
//! Call counts are exact while a world is younger than the reconcile interval
//! (60 s). On a machine so slow that it is older, rooms come due for their
//! background reconcile, and the counts allow the documented maximum of those.
//! Latency is printed (`--nocapture`), not asserted.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::response::IntoResponse;
use mentischat::bus::Bus;
use mentischat::client::refresh::{MAX_BACKGROUND_PER_PULL, RECONCILE_EVERY};
use mentischat::client::{proxy, Client, Daemon, Identity, UpdatePolicy};
use mentischat::names::{AgentName, RoomName};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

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
        tokio::time::timeout(Duration::from_secs(60), self.reader.read_line(&mut reply))
            .await
            .expect("reply within 60 s")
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
    calls: Arc<AtomicUsize>,
    /// The daemon's clock in ms; setup moves it so key-package rate limits
    /// never make a test sleep.
    clock: Arc<AtomicU64>,
    /// How many more non-`/ws` requests the daemon answers `503` without
    /// running them (armed by a test to fail a refresh call).
    fail_next: Arc<AtomicUsize>,
    /// How many requests `fail_next` has failed so far.
    failed: Arc<AtomicUsize>,
}

/// A daemon whose router counts every HTTP request except the `/ws` upgrade.
async fn world() -> World {
    world_with(mentischat::bus::DEFAULT_ROOM_CAPACITY).await
}

/// A [`world`] whose rooms keep only their last `capacity` messages.
async fn world_with(capacity: usize) -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let tick = clock.clone();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_clock(move || tick.load(Ordering::Relaxed))
            .with_signatures_required()
            .with_room_capacity(capacity),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let fail_next = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let (arm, hit) = (fail_next.clone(), failed.clone());
    let app = mentischat::build_router(bus.clone()).layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let counter = counter.clone();
            let (arm, hit) = (arm.clone(), hit.clone());
            async move {
                if req.uri().path() != "/ws" {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let n = arm.load(Ordering::SeqCst);
                    let armed = n > 0
                        && arm
                            .compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok();
                    if armed {
                        hit.fetch_add(1, Ordering::SeqCst);
                        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                }
                next.run(req).await
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
        daemon: Daemon::new(addr),
        dir,
        bus,
        calls,
        clock,
        fail_next,
        failed,
    }
}

impl World {
    fn harness(&self, agent: &str) -> Harness {
        let id = Identity::open(&self.dir.path().join("clients"), agent).unwrap();
        Harness::spawn(
            Client::open(id, self.daemon.clone()).unwrap(),
            self.daemon.clone(),
        )
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Alice and Bob, both in `n` secure rooms `r000`..; Bob has pulled once so
    /// his stream is open.
    async fn rooms(&self, n: usize) -> (Harness, Harness) {
        let (mut alice, mut bob) = (self.harness("alice"), self.harness("bob"));
        alice.ok("register", json!({"agent":"alice"})).await;
        bob.ok("register", json!({"agent":"bob"})).await;
        for i in 0..n {
            let room = format!("r{i:03}");
            self.clock.fetch_add(10_000, Ordering::SeqCst);
            alice
                .ok(
                    "create_room",
                    json!({"agent":"alice","room":room,"secure":true}),
                )
                .await;
            alice
                .ok(
                    "invite",
                    json!({"agent":"alice","room":room,"invitee":"bob"}),
                )
                .await;
            bob.ok("join_room", json!({"agent":"bob","room":room}))
                .await;
        }
        (alice, bob)
    }
}

async fn pull(bob: &mut Harness, wait_ms: u64) -> Value {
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

/// Pull until one makes no HTTP call (the reconnect sweep has finished).
async fn settle(w: &World, bob: &mut Harness) -> usize {
    for pulls in 1..=60 {
        let before = w.calls();
        pull(bob, 0).await;
        if w.calls() == before {
            return pulls;
        }
    }
    panic!("the sweep never settled");
}

/// Pull until `body` arrives; the pulls' call count and latencies.
async fn pull_until(w: &World, bob: &mut Harness, body: &str) -> (usize, Vec<Duration>) {
    let before = w.calls();
    let mut times = Vec::new();
    for _ in 0..40 {
        let t = Instant::now();
        let page = pull(bob, 300).await;
        times.push(t.elapsed());
        if bodies(&page).iter().any(|b| b == body) {
            return (w.calls() - before, times);
        }
    }
    panic!("{body} never arrived");
}

fn p100(times: &[Duration]) -> Duration {
    times.iter().copied().max().unwrap_or_default()
}

/// HTTP calls one room's refresh may make (3 today, with room for 2 more).
const CALLS_PER_REFRESH: usize = 5;

/// Idle pulls cost nothing once settled, and one active room costs the same at
/// 1, 10 and 100 rooms (before #40 both cost `rooms x calls`). Prints the table
/// the PR quotes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_and_single_active_pulls_cost_the_same_at_any_room_count() {
    for n in [1usize, 10, 100] {
        let born = Instant::now();
        let w = world().await;
        let (mut alice, mut bob) = w.rooms(n).await;
        let sweep = settle(&w, &mut bob).await;
        // Rooms that may reconcile in the background during `pulls` pulls.
        let background = |pulls: usize| {
            if born.elapsed() < RECONCILE_EVERY {
                0
            } else {
                pulls * MAX_BACKGROUND_PER_PULL
            }
        };

        let (before, t) = (w.calls(), Instant::now());
        for _ in 0..5 {
            pull(&mut bob, 0).await;
        }
        let (idle_calls, idle_each) = (w.calls() - before, t.elapsed() / 5);
        assert!(
            idle_calls <= background(5) * CALLS_PER_REFRESH,
            "{n} rooms: an idle pull makes no HTTP call, got {idle_calls}"
        );

        let body = format!("Reply when you can: ping {n}");
        alice
            .ok(
                "send_message",
                json!({"from":"alice","room":"r000","body":body}),
            )
            .await;
        let (active_calls, times) = pull_until(&w, &mut bob, &body).await;
        eprintln!(
            "rooms={n:3} settle_pulls={sweep:2} idle_calls={idle_calls} idle_pull={idle_each:?} \
             active_calls={active_calls} active_pull_max={:?}",
            p100(&times)
        );
        assert!(active_calls > 0, "the active room was refreshed");
        assert!(
            active_calls <= (1 + background(times.len())) * CALLS_PER_REFRESH,
            "{n} rooms: one active room costs one refresh, got {active_calls}"
        );
    }
}

/// A hint dropped on the way (no stub reaches the client) is caught by the next
/// reconnect's sweep, so the message still arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_made_while_offline_arrives_after_the_reconnect_sweep() {
    let w = world().await;
    let (mut alice, mut bob) = w.rooms(3).await;
    settle(&w, &mut bob).await;
    // Bob's proxy goes away; Alice speaks while he is offline.
    drop(bob);
    let body = "Reply when you can: sent while offline";
    alice
        .ok(
            "send_message",
            json!({"from":"alice","room":"r001","body":body}),
        )
        .await;
    let mut bob = w.harness("bob");
    let (calls, _) = pull_until(&w, &mut bob, body).await;
    assert!(calls > 0);
}

/// One refresh HTTP call fails (the daemon answers 503) while a room's message
/// is announced. The pull that hit it must not lose the message or
/// acknowledge past it: the room is retried by a later pull and the message
/// arrives, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_refresh_call_is_retried_and_the_message_still_arrives() {
    let w = world().await;
    let (mut alice, mut bob) = w.rooms(3).await;
    settle(&w, &mut bob).await;
    let body = "Reply when you can: first refresh call fails";
    alice
        .ok(
            "send_message",
            json!({"from":"alice","room":"r001","body":body}),
        )
        .await;
    // The next request the daemon sees is Bob's first refresh call.
    w.fail_next.store(1, Ordering::SeqCst);
    let (mut seen, mut pulls) = (0usize, 0usize);
    let deadline = Instant::now() + Duration::from_secs(30);
    while seen == 0 {
        assert!(Instant::now() < deadline, "{body} never arrived");
        let page = pull(&mut bob, 300).await;
        pulls += 1;
        seen += bodies(&page).iter().filter(|b| *b == body).count();
    }
    assert_eq!(
        w.failed.load(Ordering::SeqCst),
        1,
        "exactly the armed refresh call failed"
    );
    assert_eq!(w.fail_next.load(Ordering::SeqCst), 0);
    // Delivered once: later pulls do not hand it out again.
    for _ in 0..3 {
        assert!(!bodies(&pull(&mut bob, 0).await).iter().any(|b| b == body));
    }
    eprintln!("failed refresh: arrived after {pulls} pull(s)");
}

/// Pull latency percentiles (idle and one active room) at 1, 10 and 100
/// rooms. `LATENCY_SAMPLES` sets the samples per cell (default 10; the
/// recorded run used 300):
/// `LATENCY_SAMPLES=300 cargo test --release --features e2e --test client_refresh_sync pull_latency_percentiles -- --nocapture`
/// Numbers are printed (`LATENCY ...` lines), not asserted: only that every
/// message arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pull_latency_percentiles() {
    let samples: usize = std::env::var("LATENCY_SAMPLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    for n in [1usize, 10, 100] {
        let w = world().await;
        let (mut alice, mut bob) = w.rooms(n).await;
        settle(&w, &mut bob).await;
        let mut idle = Vec::with_capacity(samples);
        for _ in 0..samples {
            let t = Instant::now();
            pull(&mut bob, 0).await;
            idle.push(t.elapsed());
        }
        let mut active = Vec::with_capacity(samples);
        for i in 0..samples {
            let body = format!("Reply when you can: sample {i}");
            alice
                .ok(
                    "send_message",
                    json!({"from":"alice","room":"r000","body":body}),
                )
                .await;
            let t = Instant::now();
            pull_until(&w, &mut bob, &body).await;
            active.push(t.elapsed());
        }
        eprintln!(
            "LATENCY rooms={n:3} samples={samples} idle_pull {}",
            pcts(&mut idle)
        );
        eprintln!(
            "LATENCY rooms={n:3} samples={samples} send_to_delivery {}",
            pcts(&mut active)
        );
    }
}

/// `p50/p95/p99/max` of `times`, nearest-rank, as a string.
fn pcts(times: &mut [Duration]) -> String {
    times.sort();
    let at = |q: f64| times[((q * times.len() as f64).ceil() as usize).clamp(1, times.len()) - 1];
    format!(
        "p50={:?} p95={:?} p99={:?} max={:?}",
        at(0.50),
        at(0.95),
        at(0.99),
        times[times.len() - 1]
    )
}

/// A room's only admin that fell behind has no admin to ask: its proxy asks
/// the members, and a member's proxy adds it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_admin_behind_is_added_back_by_a_members_proxy() {
    let w = world_with(2).await;
    let (mut alice, mut bob) = w.rooms(1).await;
    let id = Identity::open(&w.dir.path().join("clients"), "carol").unwrap();
    let mut carol = Client::open(id, w.daemon.clone()).unwrap();
    carol.register(false).await.unwrap();
    carol.enroll().await.unwrap();
    alice
        .ok(
            "invite",
            json!({"agent":"alice","room":"r000","invitee":"carol"}),
        )
        .await;
    carol.join_room("r000").await.unwrap();
    // Carol's new keys push the Commits alice has not read out of the room.
    for _ in 0..3 {
        pull(&mut bob, 0).await;
        w.clock.fetch_add(10_000, Ordering::SeqCst);
        carol.self_update("r000").await.unwrap();
    }
    for _ in 0..20 {
        // Alice asks, bob answers, alice joins from the Welcome.
        alice
            .ok("check_inbox", json!({"agent":"alice","wait_ms":200}))
            .await;
        pull(&mut bob, 200).await;
        w.clock.fetch_add(70_000, Ordering::SeqCst);
    }
    // Only a member of the current group can read what is sent now.
    bob.ok(
        "send_message",
        json!({"from":"bob","room":"r000","body":"Reply when you can. back"}),
    )
    .await;
    let mut got = Vec::new();
    for _ in 0..20 {
        let page = alice
            .ok("check_inbox", json!({"agent":"alice","wait_ms":200}))
            .await;
        got.extend(bodies(&page));
        if got.iter().any(|b| b == "Reply when you can. back") {
            return;
        }
        w.clock.fetch_add(70_000, Ordering::SeqCst);
    }
    panic!("alice never read it: {got:?}");
}

/// A leaf left in the group after its member is gone is taken out by an
/// admin's proxy on its own, when it refreshes the room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admins_proxy_takes_a_leavers_leaf_out_by_itself() {
    let w = world().await;
    let (alice, mut bob) = w.rooms(1).await;
    drop(alice);
    bob.ok("leave_room", json!({"agent":"bob","room":"r000"}))
        .await;
    let (me, room) = (
        AgentName::parse("alice").unwrap(),
        RoomName::parse("r000").unwrap(),
    );
    let epoch = || async { w.bus.signed_room_info(&me, &room).await.unwrap().epoch };
    let before = epoch().await;
    // A new session refreshes every room on its first pull.
    let mut alice = w.harness("alice");
    alice
        .ok("register", json!({"agent":"alice","reclaim":true}))
        .await;
    for _ in 0..10 {
        alice
            .ok("check_inbox", json!({"agent":"alice","wait_ms":100}))
            .await;
        if epoch().await > before {
            return;
        }
    }
    panic!("the leaf stayed in the group");
}
