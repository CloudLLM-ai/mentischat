//! The live event stream with two dashboard listeners on one bus (the
//! loopback dashboard and the remote one each build their own router): the
//! message tap stays on until the last stream on either has closed, and the
//! stream cap is one count for the whole daemon.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::dashboard::DashboardConfig;
use serde_json::Value;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const PIN: &str = "424242";
const EVENTS: &str = "/dashboard/api/events";

/// Two routers over one bus, each with its own dashboard directory, so each
/// has its own session store and its own stream hub.
fn two_listeners() -> (tempfile::TempDir, Arc<Bus>, Router, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let router = |name: &str| {
        let config = DashboardConfig {
            pin: Some(PIN.to_string()),
            dir: Some(dir.path().join(name)),
            secure_cookies: false,
            ..Default::default()
        };
        mentischat::build_router_with(bus.clone(), config)
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
    };
    let (a, b) = (router("a"), router("b"));
    (dir, bus, a, b)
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
    let set = resp.headers()["set-cookie"].to_str().unwrap();
    set.split(';').next().unwrap().to_string()
}

async fn open(app: &Router, cookie: &str) -> http::Response<Body> {
    let req = http::Request::builder()
        .uri(EVENTS)
        .header("host", HOST)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

/// Read event blocks from `body` until one is named `event`; its data.
async fn until(body: &mut Body, event: &str) -> Value {
    let mut buf = String::new();
    loop {
        while let Some(at) = buf.find("\n\n") {
            let block: String = buf.drain(..at + 2).collect();
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map(|v| v.trim_start().to_string())
            };
            if field("event:").as_deref() == Some(event) {
                return serde_json::from_str(&field("data:").unwrap()).unwrap();
            }
        }
        let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
            .await
            .expect("an event within 10 s")
            .expect("the stream to stay open")
            .unwrap();
        if let Ok(data) = frame.into_data() {
            buf.push_str(&String::from_utf8_lossy(&data));
        }
    }
}

/// Wait (by yielding, not sleeping) until the bus counts `n` open streams.
async fn streams_settle_at(bus: &Bus, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while bus.live_streams() != n {
        assert!(
            Instant::now() < deadline,
            "streams stuck at {}",
            bus.live_streams()
        );
        tokio::task::yield_now().await;
    }
}

/// Closing the last stream of one listener must not switch off the message
/// tap for a stream still open on the other, in either order of closing.
#[tokio::test]
async fn test_closing_one_listener_keeps_messages_for_the_other() {
    let (_d, bus, app_a, app_b) = two_listeners();
    common::register(&bus, &["A", "B"]).await;
    let (cookie_a, cookie_b) = (login(&app_a).await, login(&app_b).await);
    for close_a_first in [true, false] {
        let mut on_a = open(&app_a, &cookie_a).await.into_body();
        let on_b = open(&app_b, &cookie_b).await.into_body();
        let mut on_b = Some(on_b);
        until(&mut on_a, "snapshot").await;
        streams_settle_at(&bus, 2).await;
        // Close the stream that is NOT the one we keep reading from.
        let (mut keep, dropped) = if close_a_first {
            (on_b.take().unwrap(), on_a)
        } else {
            (on_a, on_b.take().unwrap())
        };
        drop(dropped);
        streams_settle_at(&bus, 1).await;
        // Give the closed side's idle hub every chance to turn the tap off.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        bus.send(&common::name("A"), &common::name("B"), "still here".into())
            .await
            .unwrap();
        let got = until(&mut keep, "message").await;
        assert_eq!(got["from"], "A");
        drop(keep);
        streams_settle_at(&bus, 0).await;
    }
}

/// With every stream on both listeners closed the tap is off again: nothing
/// is queued for a message sent afterwards.
#[tokio::test]
async fn test_tap_is_off_after_the_last_stream_on_any_listener() {
    let (_d, bus, app_a, app_b) = two_listeners();
    common::register(&bus, &["A", "B"]).await;
    let (cookie_a, cookie_b) = (login(&app_a).await, login(&app_b).await);
    let on_a = open(&app_a, &cookie_a).await.into_body();
    let on_b = open(&app_b, &cookie_b).await.into_body();
    streams_settle_at(&bus, 2).await;
    drop(on_a);
    drop(on_b);
    streams_settle_at(&bus, 0).await;
    let mut tap = bus.live_messages();
    bus.send(&common::name("A"), &common::name("B"), "x".into())
        .await
        .unwrap();
    assert!(tap.try_recv().is_err());
}

/// The cap of 16 streams is daemon-wide: streams on both listeners count
/// together, and a slot freed on one is usable from the other.
#[tokio::test]
async fn test_stream_cap_is_shared_by_both_listeners() {
    let (_d, bus, app_a, app_b) = two_listeners();
    let (cookie_a, cookie_b) = (login(&app_a).await, login(&app_b).await);
    let mut held = Vec::new();
    for i in 0..16 {
        let (app, cookie) = if i % 2 == 0 {
            (&app_a, &cookie_a)
        } else {
            (&app_b, &cookie_b)
        };
        let resp = open(app, cookie).await;
        assert_eq!(resp.status(), 200);
        held.push(resp.into_body());
    }
    assert_eq!(open(&app_a, &cookie_a).await.status(), 429);
    assert_eq!(open(&app_b, &cookie_b).await.status(), 429);
    drop(held.pop());
    streams_settle_at(&bus, 15).await;
    assert_eq!(open(&app_a, &cookie_a).await.status(), 200);
}
