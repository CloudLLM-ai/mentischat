//! The dashboard's agent actions, `POST /dashboard/api/agents/{agent}/{action}`:
//! disconnect, kick from every room, deregister and delete, who may call them
//! and what each leaves behind (who can take the name afterwards).

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::{Bus, SignedRequest};
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use mentischat::signed::{Keypair, SignedOp};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";

/// A signed daemon with a key registry (so a name can be bound and freed),
/// its dashboard behind PIN 424242, and a logged-in session cookie.
async fn setup() -> (tempfile::TempDir, Arc<Bus>, Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let (bus, _) = Bus::new(&dir.path().join("dash"))
        .unwrap()
        .with_signatures_required()
        .with_key_registry(&dir.path().join("keys.jsonl"))
        .unwrap();
    let bus = Arc::new(bus);
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let login = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    let resp = app.clone().oneshot(login).await.unwrap();
    let set = resp.headers()["set-cookie"].to_str().unwrap().to_string();
    let pair = set.split(';').next().unwrap();
    assert!(pair.starts_with(SESSION_COOKIE));
    (dir, bus, app, pair.to_string())
}

async fn post(
    app: &Router,
    cookie: Option<&str>,
    path: &str,
    body: Value,
    csrf: bool,
) -> (u16, Value) {
    let mut b = http::Request::builder()
        .method("POST")
        .uri(format!("/dashboard/api{path}"))
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    if csrf {
        b = b.header("x-mentischat-dashboard", "1");
    }
    let resp = app
        .clone()
        .oneshot(b.body(axum::body::Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn act(app: &Router, cookie: &str, path: &str) -> (u16, Value) {
    post(app, Some(cookie), path, json!({}), true).await
}

async fn overview(app: &Router, cookie: &str) -> Value {
    let req = http::Request::builder()
        .uri("/dashboard/api/overview")
        .header("host", HOST)
        .header("cookie", cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn has_agent(o: &Value, name: &str) -> bool {
    o["agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["name"] == name)
}

/// Vega and Orion registered with keys, both in the operator's public room
/// `ops` (and Orion with two waiting messages from Vega).
async fn party(bus: &Bus, app: &Router, cookie: &str) -> (Keypair, Keypair) {
    common::register(bus, &["Vega", "Orion"]).await;
    let vega = common::bind_key(bus, "Vega", 1).await;
    let orion = common::bind_key(bus, "Orion", 2).await;
    let (status, body) = post(
        app,
        Some(cookie),
        "/rooms",
        json!({ "room": "ops", "description": "ops", "public": true }),
        true,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    for (who, keys) in [("Vega", &vega), ("Orion", &orion)] {
        let op = SignedOp::Join;
        bus.signed_op(SignedRequest {
            agent: common::name(who),
            room: common::room("ops"),
            counter: 10,
            signature: keys.sign(&op.payload("ops", who, 10)),
            op,
        })
        .await
        .unwrap();
    }
    (vega, orion)
}

/// Every action needs the dashboard session and the same-origin header, like
/// the other posts.
#[tokio::test]
async fn test_agent_actions_need_a_session_and_the_csrf_header() {
    let (_d, bus, app, cookie) = setup().await;
    common::register(&bus, &["Vega"]).await;
    let (status, body) = post(&app, None, "/agents/Vega/deregister", json!({}), true).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (401, Some("login_required"))
    );
    let (status, body) = post(
        &app,
        Some(&cookie),
        "/agents/Vega/deregister",
        json!({}),
        false,
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("cross_origin"))
    );
    assert!(has_agent(&overview(&app, &cookie).await, "Vega"));
}

/// The operator agent is refused every action; an unknown agent and an
/// unknown action fail with the usual codes.
#[tokio::test]
async fn test_operator_is_refused_and_unknowns_fail_cleanly() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    for action in ["disconnect", "kick-all", "deregister", "delete"] {
        let (status, body) = act(&app, &cookie, &format!("/agents/Operator/{action}")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (403, Some("forbidden")),
            "{action}"
        );
        let (status, body) = act(&app, &cookie, &format!("/agents/nobody/{action}")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (404, Some("unregistered")),
            "{action}"
        );
    }
    let (status, body) = act(&app, &cookie, "/agents/Vega/explode").await;
    assert_eq!((status, body["error"].as_str()), (404, Some("not_found")));
    let (status, _) = act(&app, &cookie, "/agents/bad%20name/delete").await;
    assert_eq!(status, 400);
    assert_eq!(overview(&app, &cookie).await["you"]["name"], "Operator");
}

/// Disconnect ends the agent's stream and notify socket but leaves it
/// registered, in its rooms.
#[tokio::test]
async fn test_disconnect_closes_live_connections_and_keeps_the_agent() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    let orion = common::name("Orion");
    let stream = bus.open_stream(&orion).unwrap();
    let socket = bus.open_notify(&orion).unwrap();
    let mut closed = socket.disconnected();
    let (status, body) = act(&app, &cookie, "/agents/orion/disconnect").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (body["streams"].as_u64(), body["watchers"].as_u64()),
        (Some(1), Some(1))
    );
    assert!(stream.taken_over(), "its stream was ended");
    tokio::time::timeout(Duration::from_secs(2), closed.changed())
        .await
        .expect("the notify socket was told to close")
        .unwrap();
    let o = overview(&app, &cookie).await;
    assert!(has_agent(&o, "Orion"));
    // It can reconnect at once.
    assert!(bus.open_stream(&orion).is_ok());
}

/// Kick-all removes the agent from every room it is in and nothing else.
#[tokio::test]
async fn test_kick_all_removes_the_agent_from_its_rooms_only() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    let (status, body) = act(&app, &cookie, "/agents/Orion/kick-all").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["kicked"], json!(["ops"]));
    assert_eq!(body["skipped"], json!([]));
    let o = overview(&app, &cookie).await;
    let room = o["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["room"] == "ops")
        .unwrap();
    let members: Vec<&str> = room["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["agent"].as_str().unwrap())
        .collect();
    assert!(!members.contains(&"Orion") && members.contains(&"Vega"));
    assert!(has_agent(&o, "Orion"), "still registered");
}

/// Deregister drops the agent and its waiting mail; the name stays reserved
/// for its own key, which can take it back, and nobody else can.
#[tokio::test]
async fn test_deregister_reserves_the_name_for_its_own_key() {
    let (_d, bus, app, cookie) = setup().await;
    let (_vega, orion) = party(&bus, &app, &cookie).await;
    for body in ["one", "two"] {
        bus.send(&common::name("Vega"), &common::name("Orion"), body.into())
            .await
            .ok();
    }
    let (status, body) = act(&app, &cookie, "/agents/Orion/deregister").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nameFreed"], false);
    assert!(!has_agent(&overview(&app, &cookie).await, "Orion"));
    let orion_name = common::name("Orion");
    assert_eq!(
        bus.register(&orion_name).await.unwrap_err().code(),
        "name_taken"
    );
    let stranger = Keypair::from_seed([9; 32]);
    assert!(bus
        .register_with(&orion_name, common::proven_reclaim(&stranger, "Orion", 50))
        .await
        .is_err());
    assert!(bus
        .register_with(&orion_name, common::proven_reclaim(&orion, "Orion", 50))
        .await
        .is_ok());
}

/// Delete drops the agent and unbinds its key: another key can register the
/// name at once.
#[tokio::test]
async fn test_delete_frees_the_name_for_a_new_key() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    let (status, body) = act(&app, &cookie, "/agents/Orion/delete").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nameFreed"], true);
    assert!(!has_agent(&overview(&app, &cookie).await, "Orion"));
    let orion = common::name("Orion");
    bus.register(&orion).await.expect("the name is free");
    let newcomer = common::bind_key(&bus, "Orion", 7).await;
    assert!(newcomer.public().to_hex().len() > 8);
    let (status, _) = act(&app, &cookie, "/agents/Orion/deregister").await;
    assert_eq!(status, 200, "the new holder is a normal agent");
}

/// A long-poll `check_inbox` parked on an agent returns at once when the
/// operator disconnects that agent, instead of waiting out its timeout.
#[tokio::test]
async fn test_disconnect_ends_a_parked_long_poll() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    // Drain whatever the party left waiting, so the next pull parks.
    let orion = common::name("Orion");
    bus.check_inbox(&orion, 0).await.unwrap();
    let waiting = {
        let bus = bus.clone();
        let orion = orion.clone();
        tokio::spawn(async move { bus.check_inbox(&orion, 20_000).await })
    };
    // Parked, as the daemon reports it: no sleeping, just look.
    tokio::time::timeout(Duration::from_secs(5), async {
        while bus.whois(&orion).await.unwrap().presence.pulls != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the pull parked");
    let started = std::time::Instant::now();
    let (status, body) = act(&app, &cookie, "/agents/Orion/disconnect").await;
    assert_eq!(status, 200, "{body}");
    let page = tokio::time::timeout(Duration::from_secs(3), waiting)
        .await
        .expect("the parked pull ended")
        .unwrap();
    assert!(page.is_ok());
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// Deregister and Delete close the agent's `/notify` sockets (as Disconnect
/// does) instead of leaving them attached to a name that left the roster.
#[tokio::test]
async fn test_deregister_and_delete_close_notify_sockets() {
    for action in ["deregister", "delete"] {
        let (_d, bus, app, cookie) = setup().await;
        party(&bus, &app, &cookie).await;
        let socket = bus.open_notify(&common::name("Orion")).unwrap();
        let mut closed = socket.disconnected();
        let (status, body) = act(&app, &cookie, &format!("/agents/Orion/{action}")).await;
        assert_eq!(status, 200, "{body}");
        tokio::time::timeout(Duration::from_secs(2), closed.changed())
            .await
            .unwrap_or_else(|_| panic!("{action}: the notify socket was told to close"))
            .unwrap();
    }
}

/// When the key registry cannot be written, Delete says so (503
/// `storage_unavailable`, never `nameFreed: true`), the agent stays
/// registered and bound, and the same call works once the registry does.
#[cfg(feature = "test-faults")]
#[tokio::test]
async fn test_delete_reports_a_failed_key_release_and_can_be_retried() {
    let (_d, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    bus.inject_key_registry_fault(true);
    let (status, body) = act(&app, &cookie, "/agents/Orion/delete").await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"], "storage_unavailable");
    assert!(body.get("nameFreed").is_none(), "{body}");
    assert!(has_agent(&overview(&app, &cookie).await, "Orion"));
    bus.inject_key_registry_fault(false);
    let (status, body) = act(&app, &cookie, "/agents/Orion/delete").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nameFreed"], true);
    assert!(!has_agent(&overview(&app, &cookie).await, "Orion"));
}

/// `POST /direct/all` sends to every agent from the daemon's own roster, and
/// needs the session and the page's header like every other post.
#[tokio::test]
async fn a_message_to_all_reaches_every_agent_once() {
    let (_dir, bus, app, cookie) = setup().await;
    party(&bus, &app, &cookie).await;
    let body = json!({ "text": "maintenance at noon" });
    assert_eq!(
        post(&app, None, "/direct/all", body.clone(), true).await.0,
        401
    );
    assert_eq!(
        post(&app, Some(&cookie), "/direct/all", body.clone(), false)
            .await
            .0,
        403
    );
    let direct = |o: &Value| -> Vec<i64> {
        o["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["direct"].as_i64().unwrap())
            .collect()
    };
    let before = direct(&overview(&app, &cookie).await);

    let (status, report) = post(&app, Some(&cookie), "/direct/all", body, true).await;

    assert_eq!(status, 200, "{report}");
    assert_eq!(report, json!({ "sent": ["Orion", "Vega"], "failed": [] }));
    let after = overview(&app, &cookie).await;
    let expected: Vec<i64> = before.iter().map(|n| n + 1).collect();
    assert_eq!(direct(&after), expected);
    assert_eq!(after["you"]["direct"], 0);
}
