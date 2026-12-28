//! The dashboard's live event stream, `GET /dashboard/api/events`, through
//! the daemon's real router: the session it needs, the snapshot it opens
//! with, the events a room message, join, leave, presence change,
//! registration and pause produce in order, that an encrypted message carries
//! no body, that a slow client is told to resync instead of being buffered
//! without limit, the cap on streams, and that streams end on logout and on
//! daemon shutdown.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::{Bus, SignedRequest};
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const PIN: &str = "424242";
const EVENTS: &str = "/dashboard/api/events";

fn app(signed: bool) -> (tempfile::TempDir, Arc<Bus>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut bus = Bus::new(&dir.path().join("dash")).unwrap();
    if signed {
        bus = bus.with_signatures_required();
    }
    let bus = Arc::new(bus);
    let config = DashboardConfig {
        pin: Some(PIN.to_string()),
        dir: Some(dir.path().join("dash")),
        secure_cookies: false,
        ..Default::default()
    };
    let router = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    (dir, bus, router)
}

fn get(path: &str, cookie: Option<&str>) -> http::Request<Body> {
    let mut b = http::Request::builder().uri(path).header("host", HOST);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    b.body(Body::empty()).unwrap()
}

async fn login(app: &Router) -> String {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("pin={PIN}")))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 303);
    let set = resp.headers()["set-cookie"].to_str().unwrap().to_string();
    let pair = set.split(';').next().unwrap();
    assert!(pair.starts_with(SESSION_COOKIE));
    pair.to_string()
}

/// One server-sent event.
#[derive(Debug)]
struct Sse {
    id: u64,
    event: String,
    data: Value,
}

/// An open stream, read one event at a time.
struct Stream {
    body: Body,
    buf: String,
    ended: bool,
}

impl Stream {
    async fn open(app: &Router, cookie: &str) -> Stream {
        let resp = app
            .clone()
            .oneshot(get(EVENTS, Some(cookie)))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        Stream {
            body: resp.into_body(),
            buf: String::new(),
            ended: false,
        }
    }

    /// The next event, `None` when the stream ended; panics after 10 s.
    async fn next(&mut self) -> Option<Sse> {
        loop {
            if let Some(at) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..at + 2).collect();
                if block.starts_with(':') {
                    continue;
                }
                let field = |name: &str| {
                    block
                        .lines()
                        .find_map(|l| l.strip_prefix(name))
                        .map(|v| v.trim_start().to_string())
                        .unwrap_or_default()
                };
                return Some(Sse {
                    id: field("id:").parse().unwrap(),
                    event: field("event:"),
                    data: serde_json::from_str(&field("data:")).unwrap(),
                });
            }
            if self.ended {
                return None;
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                .await
                .expect("an event within 10 s");
            match frame {
                Some(Ok(f)) => {
                    if let Ok(data) = f.into_data() {
                        self.buf.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                _ => self.ended = true,
            }
        }
    }

    /// Events until one is named `event`; returns every one read.
    async fn until(&mut self, event: &str) -> Vec<Sse> {
        let mut seen = Vec::new();
        loop {
            let e = self.next().await.expect("the stream to stay open");
            let done = e.event == event;
            seen.push(e);
            if done {
                return seen;
            }
        }
    }
}

fn signed_op(k: &Keypair, who: &str, room: &str, counter: u64, op: SignedOp) -> SignedRequest {
    SignedRequest {
        agent: common::name(who),
        room: common::room(room),
        counter,
        signature: k.sign(&op.payload(room, who, counter)),
        op,
    }
}

async fn keyed(bus: &Bus, who: &str, k: &Keypair) {
    common::register(bus, &[who]).await;
    bus.register_key(
        &common::name(who),
        k.public(),
        &k.sign(&register_key_payload(who, &k.public())),
    )
    .await
    .unwrap();
}

/// Without a session the stream is refused like every other API route.
#[tokio::test]
async fn test_events_require_a_session() {
    let (_d, _bus, app) = app(false);
    let resp = app.clone().oneshot(get(EVENTS, None)).await.unwrap();
    assert_eq!(resp.status(), 401);
}

/// The stream opens with a snapshot of the rooms and agents, and a room
/// message, a join, a leave, a presence change, a registration and a pause
/// follow in order with increasing ids.
#[tokio::test]
async fn test_events_snapshot_then_changes_in_order() {
    let (_d, bus, app) = app(true);
    let (vega, orion) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    keyed(&bus, "Vega", &vega).await;
    keyed(&bus, "Orion", &orion).await;
    let create = SignedOp::Create {
        description: "lobby".into(),
        public: true,
    };
    bus.signed_op(signed_op(&vega, "Vega", "lobby", 1, create))
        .await
        .unwrap();
    let cookie = login(&app).await;
    let mut stream = Stream::open(&app, &cookie).await;

    let first = stream.next().await.unwrap();
    assert_eq!(first.event, "snapshot");
    let room = &first.data["rooms"][0];
    assert_eq!(room["room"], "lobby");
    assert_eq!(room["members"], json!(["Vega"]));
    assert_eq!(room["private"], false);
    assert_eq!(room["secure"], false);
    assert_eq!(room["paused"], false);
    let agents: Vec<&str> = first.data["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["agent"].as_str().unwrap())
        .collect();
    assert_eq!(agents, ["Orion", "Vega"]);

    bus.signed_op(signed_op(
        &vega,
        "Vega",
        "lobby",
        2,
        SignedOp::Send {
            body: "hello\nsecond".into(),
        },
    ))
    .await
    .unwrap();
    let got = stream.next().await.unwrap();
    assert_eq!(got.event, "message");
    assert_eq!(got.data["kind"], "room");
    assert_eq!(got.data["room"], "lobby");
    assert_eq!(got.data["from"], "Vega");
    assert_eq!(got.data["body"], "hello…", "the first line, cut marked");
    assert_eq!(got.data["verified"], true);
    assert!(got.id > first.id);
    let mut ids = vec![first.id, got.id];

    bus.signed_op(signed_op(&orion, "Orion", "lobby", 1, SignedOp::Join))
        .await
        .unwrap();
    let joined = stream.until("join").await;
    ids.extend(joined.iter().map(|e| e.id));
    assert_eq!(
        joined.last().unwrap().data,
        json!({"room": "lobby", "agent": "Orion"})
    );
    bus.signed_op(signed_op(&orion, "Orion", "lobby", 2, SignedOp::Leave))
        .await
        .unwrap();
    let left = stream.until("leave").await;
    ids.extend(left.iter().map(|e| e.id));
    assert_eq!(left.last().unwrap().data["agent"], "Orion");

    let wait = {
        let bus = bus.clone();
        tokio::spawn(async move { bus.check_inbox(&common::name("Orion"), 3000).await })
    };
    let presence = stream.until("presence").await;
    ids.extend(presence.iter().map(|e| e.id));
    let data = &presence.last().unwrap().data;
    assert_eq!(data["agent"], "Orion");
    assert_eq!(
        (data["listening"].as_bool(), data["watchers"].as_u64()),
        (Some(true), Some(0))
    );
    assert_eq!(data["awake"], true, "listening is awake");
    assert!(
        data["activeAgoSecs"].is_u64(),
        "the age of its last request"
    );
    wait.abort();

    common::register(&bus, &["Lyra"]).await;
    let reg = stream.until("agent").await;
    ids.extend(reg.iter().map(|e| e.id));
    assert_eq!(reg.last().unwrap().data["agent"], "Lyra");
    assert_eq!(reg.last().unwrap().data["change"], "registered");

    bus.signed_op(signed_op(&vega, "Vega", "lobby", 3, SignedOp::Pause))
        .await
        .unwrap();
    let paused = loop {
        let e = stream.next().await.unwrap();
        if e.event == "room" && e.data["change"] == "paused" {
            break e;
        }
    };
    assert_eq!(paused.data["room"], "lobby");
    ids.push(paused.id);
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
}

/// Each room's lot is in the snapshot and the `created` event and is the same
/// for two readers: rooms take lots as they were founded, a deleted room
/// frees its own and the next one takes it.
#[tokio::test]
async fn test_rooms_keep_their_lots_in_the_world() {
    let (_d, bus, app) = app(true);
    let vega = Keypair::from_seed([1; 32]);
    keyed(&bus, "Vega", &vega).await;
    let create = || SignedOp::Create {
        description: "x".into(),
        public: true,
    };
    // Founded in an order that is not the order of the names.
    for (room, counter) in [("zulu", 10), ("alpha", 20), ("mike", 30)] {
        bus.signed_op(signed_op(&vega, "Vega", room, counter, create()))
            .await
            .unwrap();
    }
    let cookie = login(&app).await;
    let (mut one, mut two) = tokio::join!(Stream::open(&app, &cookie), Stream::open(&app, &cookie));
    let lots = |snapshot: &Sse| -> Vec<(String, u64)> {
        snapshot.data["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["room"].as_str().unwrap().to_string(),
                    r["lot"].as_u64().unwrap(),
                )
            })
            .collect()
    };
    let expected = [("alpha", 1), ("mike", 2), ("zulu", 0)].map(|(n, l)| (n.to_string(), l));
    let (a, b) = tokio::join!(one.next(), two.next());
    assert_eq!(lots(&a.unwrap()), expected);
    assert_eq!(lots(&b.unwrap()), expected);

    bus.signed_op(signed_op(&vega, "Vega", "alpha", 40, SignedOp::Leave))
        .await
        .unwrap();
    let gone = one.until("room").await.pop().unwrap();
    assert_eq!(gone.data["change"], "deleted");
    bus.signed_op(signed_op(&vega, "Vega", "bravo", 50, create()))
        .await
        .unwrap();
    let made = one.until("room").await.pop().unwrap();
    assert_eq!(made.data["change"], "created");
    assert_eq!(made.data["lot"], 1);
    two.until("room").await;
    assert_eq!(two.until("room").await.pop().unwrap().data["lot"], 1);

    let resp = app
        .clone()
        .oneshot(get("/dashboard/api/overview", Some(&cookie)))
        .await
        .unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let overview: Value = serde_json::from_slice(&body).unwrap();
    let polled: Vec<(&str, u64)> = overview["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["room"].as_str().unwrap(), r["lot"].as_u64().unwrap()))
        .collect();
    assert_eq!(polled, [("bravo", 1), ("mike", 2), ("zulu", 0)]);
}

/// An end-to-end encrypted message shows that it happened and nothing of it.
#[tokio::test]
async fn test_encrypted_message_has_no_body() {
    let (_d, bus, app) = app(true);
    let vega = Keypair::from_seed([1; 32]);
    keyed(&bus, "Vega", &vega).await;
    let create = SignedOp::Create {
        description: "x".into(),
        public: true,
    };
    bus.signed_op(signed_op(&vega, "Vega", "lobby", 1, create))
        .await
        .unwrap();
    let cookie = login(&app).await;
    let mut stream = Stream::open(&app, &cookie).await;
    stream.next().await.unwrap();
    let body = "mls/1 app 0 beef";
    bus.signed_op(signed_op(
        &vega,
        "Vega",
        "lobby",
        2,
        SignedOp::Send { body: body.into() },
    ))
    .await
    .unwrap();
    let got = stream.until("message").await.pop().unwrap();
    let keys: Vec<&String> = got.data.as_object().unwrap().keys().collect();
    assert!(
        !keys.iter().any(|k| *k == "body" || *k == "verified"),
        "{keys:?}"
    );
    assert_eq!(got.data["room"], "lobby");
    assert!(!got.data.to_string().contains("beef"));
}

/// A client that does not read gets a `resync` and a fresh snapshot, not an
/// ever-growing queue.
#[tokio::test]
async fn test_slow_client_gets_resync() {
    let (_d, bus, app) = app(false);
    let names: Vec<String> = (0..30).map(|i| format!("Bot{i}")).collect();
    for n in &names {
        common::register(&bus, &[n]).await;
    }
    let cookie = login(&app).await;
    let mut stream = Stream::open(&app, &cookie).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for i in 0..1300usize {
        let (from, to) = (&names[i % 30], &names[(i + 1) % 30]);
        bus.send(&common::name(from), &common::name(to), format!("m{i}"))
            .await
            .unwrap();
        if i % 20 == 19 {
            bus.check_inbox(&common::name(to), 0).await.ok();
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = stream.until("resync").await;
    assert!(seen.len() < 1200, "the queue is bounded");
    let after = stream.next().await.unwrap();
    assert_eq!(after.event, "snapshot");
    assert!(after.id > seen.last().unwrap().id);
}

/// At most 16 streams are open; the next is refused `429`.
#[tokio::test]
async fn test_stream_cap() {
    let (_d, _bus, app) = app(false);
    let cookie = login(&app).await;
    let mut open = Vec::new();
    for _ in 0..16 {
        open.push(Stream::open(&app, &cookie).await);
    }
    let resp = app
        .clone()
        .oneshot(get(EVENTS, Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(resp.status(), 429);
    let body = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("too_many_streams"));
    drop(open.pop());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _again = Stream::open(&app, &cookie).await;
}

/// Daemon shutdown ends the stream.
#[tokio::test]
async fn test_shutdown_ends_the_stream() {
    let (_d, bus, app) = app(false);
    let cookie = login(&app).await;
    let mut stream = Stream::open(&app, &cookie).await;
    stream.next().await.unwrap();
    bus.close().await;
    while stream.next().await.is_some() {}
}

/// Logging out ends the stream, and a stream cannot be opened afterwards.
#[tokio::test]
async fn test_logout_ends_the_stream() {
    let (_d, _bus, app) = app(false);
    let cookie = login(&app).await;
    let mut stream = Stream::open(&app, &cookie).await;
    stream.next().await.unwrap();
    let out = http::Request::builder()
        .method("POST")
        .uri("/dashboard/logout")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(out).await.unwrap();
    while stream.next().await.is_some() {}
    let resp = app
        .clone()
        .oneshot(get(EVENTS, Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

/// With no stream open the tap is off: a message sent afterwards is not
/// queued for anyone.
#[tokio::test]
async fn test_tap_is_off_without_streams() {
    let (_d, bus, app) = app(false);
    common::register(&bus, &["A", "B"]).await;
    let cookie = login(&app).await;
    let stream = Stream::open(&app, &cookie).await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let mut tap = bus.live_messages();
    bus.send(&common::name("A"), &common::name("B"), "x".into())
        .await
        .unwrap();
    assert!(tap.try_recv().is_err());
}

#[tokio::test]
async fn verification_requires_signed_admission() {
    use mentischat::signed::{direct_payload, send_payload, Envelope};
    let (_dir, bus, app) = app(false);
    let cookie = login(&app).await;
    let sender = Keypair::from_seed([1; 32]);
    keyed(&bus, "Alice", &sender).await;
    let alice = common::name("Alice");
    let operator = common::name("Operator");
    let room = common::room("den");
    let path = "/dashboard/api/rooms/den/messages";
    // Bring the dashboard operator online before seating it.
    let _ = app.clone().oneshot(get(path, Some(&cookie))).await.unwrap();
    bus.create_room(&alice, &room, false, None).await.unwrap();
    bus.join_room(&operator, &room).await.unwrap();
    let mut stream = Stream::open(&app, &cookie).await;
    stream.until("snapshot").await;
    let unrelated = Keypair::from_seed([2; 32]);
    let plain = |payload: Vec<u8>| {
        Envelope::encode(1, &unrelated.public(), &unrelated.sign(&payload), "text")
    };
    bus.send_room(
        &alice,
        &room,
        plain(send_payload("den", "Alice", 1, "text")),
    )
    .await
    .unwrap();
    let direct = direct_payload("Alice", "Operator", 1, "text");
    bus.send(&alice, &operator, plain(direct.clone()))
        .await
        .unwrap();
    bus.send_signed(&alice, &operator, "text".into(), 1, &sender.sign(&direct))
        .await
        .unwrap();
    let mut flags = Vec::new();
    for _ in 0..3 {
        let events = stream.until("message").await;
        flags.push(events.last().unwrap().data["verified"].as_bool().unwrap());
    }
    let messages = bus.operator_room_messages(&room, 10).await.unwrap();
    flags.push(messages[0].verified);
    let response = app.oneshot(get(path, Some(&cookie))).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let page: Value = serde_json::from_slice(&bytes).unwrap();
    flags.push(page["messages"][0]["verified"].as_bool().unwrap());
    assert_eq!(flags, [false, false, true, false, false]);
}
