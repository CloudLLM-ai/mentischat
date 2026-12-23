//! The opt-in leased HTTP pull (`GET /inboxes/{agent}?lease_ms=`) and its
//! acknowledgement (`POST /inboxes/{agent}/ack`): the page is held, not read,
//! until acknowledged; unacknowledged mail returns when the lease lapses; and
//! the default pull is unchanged.
//!
//! Bus-level tests run on a hand-advanced clock so expiry is exact; one test
//! drives the REST routes themselves.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{bus_with_clock, name, register, room, ManualClock};
use http_body_util::BodyExt;
use mentischat::bus::{Bus, Retention, MAX_PULL_LEASE_MS};
use mentischat::errors::MailboxError;
use mentischat::rest;
use serde_json::{json, Value};
use tower::ServiceExt;

const LEASE_MS: u32 = 30_000;

/// A bus on a manual clock with `a` and `b` registered and `n` messages
/// `m0..` already sent from `a` to `b`.
async fn setup(n: usize) -> (tempfile::TempDir, Arc<Bus>, ManualClock) {
    let (dir, bus, clock) = bus_with_clock("pull_lease", Retention::default());
    register(&bus, &["a", "b"]).await;
    for i in 0..n {
        bus.send(&name("a"), &name("b"), format!("m{i}"))
            .await
            .unwrap();
    }
    (dir, bus, clock)
}

fn bodies(page: &mentischat::bus::InboxPage) -> Vec<&str> {
    page.messages.iter().map(|m| m.body.as_str()).collect()
}

async fn queued(bus: &Bus, who: &str) -> i64 {
    let overview = bus.overview().await.unwrap();
    let names: Vec<_> = overview.agents.iter().map(|a| a.name.clone()).collect();
    overview
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(who))
        .unwrap_or_else(|| panic!("{who} not in {names:?}"))
        .queued
}

async fn leased(bus: &Bus) -> mentischat::bus::InboxPage {
    bus.check_inbox_leased(&name("b"), 0, None, None, LEASE_MS)
        .await
        .unwrap()
}

/// The default pull is unchanged: it marks the page read and carries no
/// `lease` object.
#[tokio::test]
async fn test_default_pull_is_unchanged() {
    let (_d, bus, _c) = setup(2).await;
    let page = bus.check_inbox(&name("b"), 0).await.unwrap();
    assert_eq!(bodies(&page), ["m0", "m1"]);
    assert!(page.lease.is_none());
    let json = serde_json::to_value(&page).unwrap();
    assert!(json.get("lease").is_none(), "{json}");
    assert!(bus
        .check_inbox(&name("b"), 0)
        .await
        .unwrap()
        .messages
        .is_empty());
}

/// A leased page is held: the roster still counts it queued, a default pull
/// sees nothing, and `history` does not show it as read until acknowledged.
#[tokio::test]
async fn test_leased_page_stays_unread_until_acknowledged() {
    let (_d, bus, _c) = setup(2).await;
    let page = leased(&bus).await;
    assert_eq!(bodies(&page), ["m0", "m1"]);
    let lease = page.lease.clone().expect("a lease");
    assert_eq!(lease.ack, page.messages[1].id);
    assert_eq!(lease.expires_in_ms, u64::from(LEASE_MS));
    assert_eq!(queued(&bus, "b").await, 2, "leased mail still counts");
    assert!(bus
        .check_inbox(&name("b"), 0)
        .await
        .unwrap()
        .messages
        .is_empty());
    let seen = bus.history(&name("b"), None, None).await.unwrap();
    assert!(seen.messages.iter().all(|m| m.read_at.is_none()));

    let report = bus
        .ack_pull(&name("b"), None, lease.ack.parse().unwrap())
        .unwrap();
    assert_eq!((report.acked, report.uncommitted), (2, false));
    assert_eq!(queued(&bus, "b").await, 0);
    let seen = bus.history(&name("b"), None, None).await.unwrap();
    assert_eq!(seen.messages.len(), 2);
    assert!(seen.messages.iter().all(|m| m.read_at.is_some()));
}

/// A lost reply is a retry: the same page comes back (same ids, lease
/// renewed), not the next one, so acknowledging it never covers a page the
/// caller did not get.
#[tokio::test]
async fn test_retry_returns_the_same_page_and_never_skips_one() {
    let (_d, bus, clock) = setup(12).await;
    let first = leased(&bus).await;
    assert_eq!(first.messages.len(), 8);
    clock.advance(Duration::from_millis(u64::from(LEASE_MS) - 1_000));
    let again = leased(&bus).await;
    assert_eq!(bodies(&again), bodies(&first), "the same page");
    assert_eq!(again.remaining, 4);
    // Renewed: still held after the first lease would have lapsed.
    clock.advance(Duration::from_millis(5_000));
    let other = bus.check_inbox(&name("b"), 0).await.unwrap();
    assert_eq!(
        bodies(&other),
        ["m8", "m9", "m10", "m11"],
        "page still held"
    );
    let ack = again.lease.unwrap().ack.parse().unwrap();
    assert_eq!(bus.ack_pull(&name("b"), None, ack).unwrap().acked, 8);
    assert!(leased(&bus).await.messages.is_empty());
}

/// Unacknowledged mail returns after the timeout, as unread, in order and
/// ahead of newer mail, and a default pull then reads it.
#[tokio::test]
async fn test_unacknowledged_mail_returns_after_the_timeout() {
    let (_d, bus, clock) = setup(2).await;
    let page = leased(&bus).await;
    bus.send(&name("a"), &name("b"), "m2".into()).await.unwrap();
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    let back = bus.check_inbox(&name("b"), 0).await.unwrap();
    assert_eq!(bodies(&back), ["m0", "m1", "m2"]);
    assert_eq!(back.messages[0].id, page.messages[0].id, "same ids");
    assert!(back.lease.is_none());
}

/// An acknowledgement is safe to repeat, and one that comes after the lease
/// lapsed acknowledges nothing and leaves the mail unread.
#[tokio::test]
async fn test_late_and_repeated_acknowledgements_do_nothing() {
    let (_d, bus, clock) = setup(1).await;
    let ack: u64 = leased(&bus).await.lease.unwrap().ack.parse().unwrap();
    assert_eq!(bus.ack_pull(&name("b"), None, ack).unwrap().acked, 1);
    assert_eq!(bus.ack_pull(&name("b"), None, ack).unwrap().acked, 0);

    bus.send(&name("a"), &name("b"), "m1".into()).await.unwrap();
    let ack: u64 = leased(&bus).await.lease.unwrap().ack.parse().unwrap();
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    assert_eq!(bus.ack_pull(&name("b"), None, ack).unwrap().acked, 0);
    assert_eq!(queued(&bus, "b").await, 1);
    assert_eq!(
        bodies(&bus.check_inbox(&name("b"), 0).await.unwrap()),
        ["m1"]
    );
}

/// Acknowledging an id below the page leaves the rest of it leased.
#[tokio::test]
async fn test_acknowledging_a_prefix_leaves_the_rest_leased() {
    let (_d, bus, clock) = setup(3).await;
    let page = leased(&bus).await;
    let first: u64 = page.messages[0].id.parse().unwrap();
    assert_eq!(bus.ack_pull(&name("b"), None, first).unwrap().acked, 1);
    assert!(bus
        .check_inbox(&name("b"), 0)
        .await
        .unwrap()
        .messages
        .is_empty());
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    assert_eq!(
        bodies(&bus.check_inbox(&name("b"), 0).await.unwrap()),
        ["m1", "m2"]
    );
}

/// A pull parked on an empty inbox is woken when a lease lapses and gets the
/// mail without anyone pulling again.
#[tokio::test]
async fn test_lapsed_lease_wakes_a_parked_pull() {
    let (_d, bus, clock) = setup(1).await;
    let page = bus
        .check_inbox_leased(&name("b"), 0, None, None, 50)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    let waiting = {
        let bus = bus.clone();
        tokio::spawn(async move { bus.check_inbox(&name("b"), 10_000).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    clock.advance(Duration::from_secs(1));
    let woken = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("woken by the lapse")
        .unwrap();
    assert_eq!(bodies(&woken), ["m0"]);
}

/// Room mail is leased the same way: held while leased, and the member's
/// cursor winds back when the lease lapses.
#[tokio::test]
async fn test_room_mail_is_leased_and_returns() {
    let (_d, bus, clock) = bus_with_clock("pull_lease_room", Retention::default());
    register(&bus, &["a", "b"]).await;
    bus.create_room(&name("a"), &room("lobby"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("b"), &room("lobby")).await.unwrap();
    bus.send_room(&name("a"), &room("lobby"), "hi".into())
        .await
        .unwrap();
    let page = leased(&bus).await;
    assert_eq!(bodies(&page), ["hi"]);
    assert_eq!(queued(&bus, "b").await, 1);
    assert!(bus
        .check_inbox(&name("b"), 0)
        .await
        .unwrap()
        .messages
        .is_empty());
    clock.advance(Duration::from_millis(u64::from(LEASE_MS)));
    assert_eq!(
        bodies(&bus.check_inbox(&name("b"), 0).await.unwrap()),
        ["hi"]
    );

    let page = leased(&bus).await;
    assert_eq!(page.messages.len(), 0, "read by the default pull");
}

/// A stream opening or ending takes back only what a stream pushed: mail an
/// HTTP pull leased stays leased and can still be acknowledged.
#[tokio::test]
async fn test_a_stream_does_not_take_a_pull_lease() {
    let (_d, bus, _c) = setup(2).await;
    let page = leased(&bus).await;
    let stream = bus.open_stream(&name("b")).unwrap();
    assert!(
        bus.stream_push(&stream).unwrap().is_none(),
        "nothing for the stream"
    );
    drop(stream);
    let ack = page.lease.unwrap().ack.parse().unwrap();
    assert_eq!(bus.ack_pull(&name("b"), None, ack).unwrap().acked, 2);
}

/// `lease_ms` outside 1..=MAX_PULL_LEASE_MS is `invalid_lease`.
#[tokio::test]
async fn test_out_of_range_lease_is_rejected() {
    let (_d, bus, _c) = setup(1).await;
    for bad in [0, MAX_PULL_LEASE_MS + 1] {
        let err = bus
            .check_inbox_leased(&name("b"), 0, None, None, bad)
            .await
            .unwrap_err();
        assert_eq!(err, MailboxError::InvalidLease);
    }
    assert_eq!(
        bus.check_inbox_leased(&name("b"), 0, None, None, MAX_PULL_LEASE_MS)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            axum::body::Body::from(b.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The REST routes: a leased pull answers a `lease` object, the ack route
/// acknowledges it, and bad `lease_ms` / `up_to` values are `invalid_lease`.
#[tokio::test]
async fn test_rest_lease_and_ack_roundtrip() {
    let (_d, bus, clock) = setup(2).await;
    let app = rest::router(bus.clone());

    let (s, page) = call(&app, "GET", "/inboxes/b?lease_ms=30000", None).await;
    assert_eq!(s, 200, "{page}");
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    let ack = page["lease"]["ack"].as_str().unwrap().to_string();
    assert_eq!(page["lease"]["expiresInMs"], 30_000);
    assert_eq!(ack, page["messages"][1]["id"]);

    let (s, none) = call(&app, "GET", "/inboxes/b", None).await;
    assert_eq!((s, none["messages"].as_array().unwrap().len()), (200, 0));
    assert!(none.get("lease").is_none());
    let page_token = page["lease"]["page"]
        .as_str()
        .expect("a page generation")
        .to_string();
    let (_, other) = call(
        &app,
        "POST",
        "/inboxes/b/ack",
        Some(json!({ "up_to": ack, "page": "999999" })),
    )
    .await;
    assert_eq!(other["acked"], 0, "an ack for another page settles nothing");
    let (s, bad) = call(
        &app,
        "POST",
        "/inboxes/b/ack",
        Some(json!({ "up_to": ack, "page": "nope" })),
    )
    .await;
    assert_eq!((s, bad["error"].as_str()), (400, Some("invalid_lease")));

    let (s, done) = call(
        &app,
        "POST",
        "/inboxes/b/ack",
        Some(json!({ "up_to": ack, "page": page_token })),
    )
    .await;
    assert_eq!(s, 200, "{done}");
    assert_eq!(
        (done["acked"].clone(), done["upTo"].clone()),
        (json!(2), json!(ack))
    );
    let (_, again) = call(
        &app,
        "POST",
        "/inboxes/b/ack",
        Some(json!({ "up_to": ack })),
    )
    .await;
    assert_eq!(again["acked"], 0);

    for uri in [
        "/inboxes/b?lease_ms=0",
        "/inboxes/b?lease_ms=abc",
        "/inboxes/b?lease_ms=999999999",
    ] {
        let (s, v) = call(&app, "GET", uri, None).await;
        assert_eq!(
            (s, v["error"].as_str()),
            (400, Some("invalid_lease")),
            "{uri}"
        );
    }
    for body in [json!({}), json!({ "up_to": "x" }), json!({ "up_to": 0 })] {
        let (s, v) = call(&app, "POST", "/inboxes/b/ack", Some(body)).await;
        assert_eq!((s, v["error"].as_str()), (400, Some("invalid_lease")));
    }
    let (s, v) = call(
        &app,
        "POST",
        "/inboxes/ghost/ack",
        Some(json!({ "up_to": 1 })),
    )
    .await;
    assert_eq!((s, v["error"].as_str()), (404, Some("unregistered")));
    clock.advance(Duration::from_secs(1));
}
