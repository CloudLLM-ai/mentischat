//! `GET /dashboard/api/messages/{id}`: one message whole, for the Activity
//! feed's reader and the World's replies tray, through the daemon's real
//! router. The text comes back exactly as written (every line, every space),
//! only behind the dashboard session and only while message previews are on;
//! an end-to-end encrypted message never shows more than that it exists; a
//! message the feed no longer holds is still found in a room the operator
//! sits in; and one found nowhere is `404 message_gone`.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::{Bus, SignedRequest};
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use mentischat::signed::{direct_payload, register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const PIN: &str = "424242";
/// A body whose lines, indentation and trailing spaces must all survive.
const LONG: &str = "hello Orion\n\n  indented line  \n<b>not markup</b> & more\nlast";

fn app() -> (tempfile::TempDir, Arc<Bus>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let config = DashboardConfig {
        pin: Some(PIN.into()),
        dir: Some(dir.path().join("dash")),
        setup_secret: Some("test-setup-code".into()),
        secure_cookies: false,
        ..Default::default()
    };
    let router = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    (dir, bus, router)
}

async fn call(app: &Router, req: http::Request<axum::body::Body>) -> (u16, Value, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let cookie = headers
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or("")
        .to_string();
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, body, if status == 303 { cookie } else { text })
}

fn get(path: &str, cookie: Option<&str>) -> http::Request<axum::body::Body> {
    let mut b = http::Request::builder().uri(path).header("host", HOST);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

fn post(path: &str, cookie: &str, body: Value) -> http::Request<axum::body::Body> {
    http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

async fn login(app: &Router) -> String {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!("pin={PIN}")))
        .unwrap();
    let (status, _, cookie) = call(app, req).await;
    assert_eq!(status, 303);
    assert!(
        cookie.starts_with(&format!("{SESSION_COOKIE}=")),
        "{cookie}"
    );
    cookie
}

/// Vega and Orion with bound keys in the public room `lobby`; Vega posts an
/// encrypted (MLS) message there and sends Orion the signed direct message
/// [`LONG`]. Returns the direct message's id.
async fn traffic(bus: &Bus) -> String {
    let (vega, orion) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    for (name, k) in [("Vega", &vega), ("Orion", &orion)] {
        common::register(bus, &[name]).await;
        bus.register_key(
            &common::name(name),
            k.public(),
            &k.sign(&register_key_payload(name, &k.public())),
        )
        .await
        .unwrap();
    }
    let op = |k: &Keypair, who: &str, counter, op: SignedOp| SignedRequest {
        agent: common::name(who),
        room: common::room("lobby"),
        counter,
        signature: k.sign(&op.payload("lobby", who, counter)),
        op,
    };
    let create = SignedOp::Create {
        description: "the lobby".into(),
        public: true,
    };
    bus.signed_op(op(&vega, "Vega", 1, create)).await.unwrap();
    bus.signed_op(op(&orion, "Orion", 1, SignedOp::Join))
        .await
        .unwrap();
    bus.signed_op(op(
        &vega,
        "Vega",
        2,
        SignedOp::Send {
            body: "mls/1 app 0 beef".into(),
        },
    ))
    .await
    .unwrap();
    let direct = bus
        .send_signed(
            &common::name("Vega"),
            &common::name("Orion"),
            LONG.into(),
            1,
            &vega.sign(&direct_payload("Vega", "Orion", 1, LONG)),
        )
        .await
        .unwrap();
    direct.id
}

/// The id of the newest sent message in the activity feed.
async fn newest_sent(app: &Router, cookie: &str, room: Option<&str>) -> u64 {
    let (_, a, _) = call(app, get("/dashboard/api/activity?after=0", Some(cookie))).await;
    a["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|e| e["kind"] == "sent" && e["room"].as_str() == room)
        .and_then(|e| e["id"].as_u64())
        .expect("a sent message in the feed")
}

#[tokio::test]
async fn a_message_from_the_feed_comes_back_whole_and_escaping_is_left_to_the_page() {
    let (_d, bus, app) = app();
    bus.watch_activity();
    let direct = traffic(&bus).await;
    let cookie = login(&app).await;

    // The feed's preview is cut to the first line ...
    let (_, a, _) = call(&app, get("/dashboard/api/activity?after=0", Some(&cookie))).await;
    assert!(a.to_string().contains("hello Orion…"));
    assert!(!a.to_string().contains("indented line"));

    // ... and the message itself is whole, byte for byte.
    let (status, m, body) = call(
        &app,
        get(&format!("/dashboard/api/messages/{direct}"), Some(&cookie)),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(m["id"], direct);
    assert_eq!(m["from"], "Vega");
    assert_eq!(m["to"], "Orion");
    assert_eq!(m["text"], LONG);
    assert_eq!(m["signed"], true);
    assert_eq!(m["verified"], true, "Vega's bound key signed it");
    assert_eq!(m["encrypted"], false);
    assert_eq!(m["hidden"], false);
    assert!(m["createdAt"].as_str().is_some_and(|t| t.ends_with('Z')));
    assert!(!body.contains("mentischat-signed/1"), "no envelope: {body}");
}

#[tokio::test]
async fn an_encrypted_message_shows_only_that_it_exists() {
    let (_d, bus, app) = app();
    bus.watch_activity();
    traffic(&bus).await;
    let cookie = login(&app).await;
    let id = newest_sent(&app, &cookie, Some("lobby")).await;
    let (status, m, body) = call(
        &app,
        get(&format!("/dashboard/api/messages/{id}"), Some(&cookie)),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(m["room"], "lobby");
    assert_eq!(m["encrypted"], true);
    assert_eq!(m["text"], Value::Null);
    assert!(!body.contains("beef"), "no ciphertext: {body}");
}

#[tokio::test]
async fn previews_off_hide_the_text_but_not_the_message() {
    let (_d, bus, app) = app();
    bus.watch_activity();
    let direct = traffic(&bus).await;
    let cookie = login(&app).await;
    let (status, _, _) = call(
        &app,
        post("/dashboard/api/previews", &cookie, json!({ "on": false })),
    )
    .await;
    assert_eq!(status, 200);
    let (status, m, body) = call(
        &app,
        get(&format!("/dashboard/api/messages/{direct}"), Some(&cookie)),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(m["from"], "Vega");
    assert_eq!(m["text"], Value::Null);
    assert_eq!(m["hidden"], true);
    assert!(!body.contains("hello Orion"), "{body}");
}

#[tokio::test]
async fn the_route_needs_a_session_and_an_unknown_id_is_gone() {
    let (_d, bus, app) = app();
    bus.watch_activity();
    let direct = traffic(&bus).await;
    let (status, _, _) = call(
        &app,
        get(&format!("/dashboard/api/messages/{direct}"), None),
    )
    .await;
    assert_eq!(status, 401);
    let cookie = login(&app).await;
    let (status, m, body) = call(
        &app,
        get("/dashboard/api/messages/987654321", Some(&cookie)),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(m["error"], "message_gone");
    assert!(m["message"].as_str().is_some_and(|s| !s.is_empty()));
}

/// A message sent while nobody watched the feed was never recorded there; in
/// a room the operator sits in, it is read from the room instead.
#[tokio::test]
async fn a_room_message_the_feed_never_saw_is_read_from_the_room() {
    let (_d, _bus, app) = app();
    let cookie = login(&app).await;
    let (status, _, body) = call(
        &app,
        post(
            "/dashboard/api/rooms",
            &cookie,
            json!({ "room": "ops", "description": "operations", "public": true }),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let text = "first line\nsecond line\n\tthird";
    let (status, sent, body) = call(
        &app,
        post(
            "/dashboard/api/rooms/ops/send",
            &cookie,
            json!({ "text": text }),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let id = sent["receipt"]["id"]
        .as_str()
        .or_else(|| sent["id"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| panic!("an id in {sent}"));

    // Without the room the feed is the only place to look, and it is empty.
    let (status, m, _) = call(
        &app,
        get(&format!("/dashboard/api/messages/{id}"), Some(&cookie)),
    )
    .await;
    assert_eq!((status, m["error"].clone()), (404, json!("message_gone")));

    let (status, m, body) = call(
        &app,
        get(
            &format!("/dashboard/api/messages/{id}?room=ops"),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(m["text"], text);
    assert_eq!(m["room"], "ops");
    assert_eq!(m["from"], "Operator");
    assert_eq!(m["verified"], true);

    // A room the operator is not in, or one that does not exist, finds nothing.
    let (status, m, _) = call(
        &app,
        get(
            &format!("/dashboard/api/messages/{id}?room=elsewhere"),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!((status, m["error"].clone()), (404, json!("message_gone")));
}

/// `GET /dashboard/api/agents/{agent}/unread`: what waits for an agent, direct
/// mail and room posts, oldest first, read-only, its text behind the same
/// previews setting, and only behind the session.
#[tokio::test]
async fn an_agents_unread_messages_are_listed_without_reading_them() {
    let (_d, bus, app) = app();
    let direct = traffic(&bus).await;
    let (status, _, _) = call(&app, get("/dashboard/api/agents/orion/unread", None)).await;
    assert_eq!(status, 401);
    let cookie = login(&app).await;

    let path = "/dashboard/api/agents/orion/unread";
    let (status, u, body) = call(&app, get(path, Some(&cookie))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(u["agent"], "Orion");
    assert_eq!(
        u["total"], 2,
        "the lobby post and the direct message: {body}"
    );
    let messages = u["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    // Oldest first: Vega's encrypted lobby post, then the signed direct message.
    assert_eq!(messages[0]["room"], "lobby");
    assert_eq!(messages[0]["encrypted"], true);
    assert_eq!(messages[0]["text"], Value::Null);
    assert!(!body.contains("beef"), "no ciphertext: {body}");
    assert_eq!(messages[1]["id"], direct);
    assert_eq!(messages[1]["text"], LONG);
    assert_eq!(messages[1]["verified"], true);
    assert_eq!(messages[1]["hidden"], false);

    // Looking read nothing.
    assert_eq!(
        bus.waiting(&common::name("Orion"), 10).await.unwrap().total,
        2
    );

    // With previews off the text is hidden, the message is not.
    call(
        &app,
        post("/dashboard/api/previews", &cookie, json!({ "on": false })),
    )
    .await;
    let (_, u, _) = call(&app, get(path, Some(&cookie))).await;
    assert_eq!(u["messages"][1]["text"], Value::Null);
    assert_eq!(u["messages"][1]["hidden"], true);
    assert_eq!(u["previews"], false);

    // An unknown agent is unregistered, a bad name invalid.
    let (status, e, _) = call(
        &app,
        get("/dashboard/api/agents/nobody/unread", Some(&cookie)),
    )
    .await;
    assert_eq!((status, e["error"].clone()), (404, json!("unregistered")));
}
