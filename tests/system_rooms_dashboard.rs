//! The Leaders-League Stadium through the dashboard: the overview and the
//! event stream tag it `system`, the Conductor posts in it, its name is
//! refused when the operator tries to create it, and none of the management
//! actions (kick, ban, invite, delete, ...) are taken for it.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::{AgentRole, Bus};
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use mentischat::signed::register_key_payload;
use mentischat::signed::Keypair;
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const PIN: &str = "424242";

fn app() -> (tempfile::TempDir, Arc<Bus>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("dash"))
            .unwrap()
            .with_signatures_required(),
    );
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

fn get(path: &str, cookie: &str) -> http::Request<Body> {
    http::Request::builder()
        .uri(path)
        .header("host", HOST)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap()
}

/// One dashboard action: the status and the JSON body.
async fn act(app: &Router, cookie: &str, path: &str, body: Value) -> (u16, Value) {
    let req = http::Request::builder()
        .method("POST")
        .uri(format!("/dashboard/api{path}"))
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("cookie", cookie)
        .header("x-mentischat-dashboard", "1")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn overview(app: &Router, cookie: &str) -> Value {
    let resp = app
        .clone()
        .oneshot(get("/dashboard/api/overview", cookie))
        .await
        .unwrap();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// A leader with a key.
async fn leader(bus: &Bus, name: &str, seed: u8) -> Keypair {
    let keys = Keypair::from_seed([seed; 32]);
    common::register(bus, &[name]).await;
    bus.register_key(
        &common::name(name),
        keys.public(),
        &keys.sign(&register_key_payload(name, &keys.public())),
    )
    .await
    .unwrap();
    bus.operator_set_role(&common::name(name), AgentRole::Lead)
        .await
        .unwrap();
    keys
}

/// The server-sent events of the stream, read until `done` says stop.
async fn events_until(
    app: &Router,
    cookie: &str,
    mut trigger: impl FnMut() -> tokio::task::JoinHandle<()>,
    done: impl Fn(&str, &Value) -> bool,
) -> Vec<(String, Value)> {
    let resp = app
        .clone()
        .oneshot(get("/dashboard/api/events", cookie))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let mut body = resp.into_body();
    let mut buf = String::new();
    let mut seen = Vec::new();
    let mut triggered = false;
    loop {
        while let Some(at) = buf.find("\n\n") {
            let block: String = buf.drain(..at + 2).collect();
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
            let event = field("event:");
            let data: Value = serde_json::from_str(&field("data:")).unwrap();
            if event == "snapshot" && !triggered {
                triggered = true;
                trigger();
            }
            let stop = done(&event, &data);
            seen.push((event, data));
            if stop {
                return seen;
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

/// The overview marks the league `system`, shows it private and signed, and
/// the Conductor posts in it from the dashboard like in any room.
#[tokio::test]
async fn test_overview_tags_the_league_and_the_conductor_posts() {
    let (_d, bus, app) = app();
    let cookie = login(&app).await;
    leader(&bus, "Ada", 1).await;
    // The first action brings the operator online, which founds the league.
    let (status, _) = act(&app, &cookie, "/rooms", json!({"room": "ops"})).await;
    assert_eq!(status, 200);
    let o = overview(&app, &cookie).await;
    let rooms = o["rooms"].as_array().unwrap();
    let mansion = rooms
        .iter()
        .find(|r| r["room"] == "chiefs-mansion")
        .unwrap();
    assert_eq!(mansion["system"], "chiefs-mansion");
    let league = rooms
        .iter()
        .find(|r| r["room"] == "leaders-league")
        .unwrap();
    assert_eq!(league["system"], "leaders-league");
    assert_eq!(league["public"], false);
    assert_eq!(league["encrypted"], false);
    let members: Vec<&str> = league["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["agent"].as_str().unwrap())
        .collect();
    assert_eq!(members, ["Ada", "Operator"]);
    let ops = rooms.iter().find(|r| r["room"] == "ops").unwrap();
    assert!(ops.get("system").is_none(), "ordinary rooms carry none");
    let (status, body) = act(
        &app,
        &cookie,
        "/rooms/leaders-league/send",
        json!({"text": "Leaders, assemble."}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let page = bus
        .room_history(&common::name("Ada"), &common::room("leaders-league"), None)
        .await
        .unwrap();
    assert!(page.messages[0].body.contains("Leaders, assemble."));
}

/// The operator cannot create the reserved name, nor manage the league by
/// hand: every action answers `system_room` (403), the name `room_exists`.
#[tokio::test]
async fn test_the_dashboard_refuses_to_manage_the_league() {
    let (_d, bus, app) = app();
    let cookie = login(&app).await;
    leader(&bus, "Ada", 1).await;
    act(&app, &cookie, "/rooms", json!({"room": "ops"})).await;
    for spelling in ["leaders-league", "Leaders-League"] {
        let (status, body) = act(&app, &cookie, "/rooms", json!({"room": spelling})).await;
        assert_eq!((status, &body["error"]), (409, &json!("room_exists")));
    }
    for action in [
        "join", "leave", "invite", "kick", "ban", "unban", "promote", "demote", "pause", "resume",
        "delete",
    ] {
        let (status, body) = act(
            &app,
            &cookie,
            &format!("/rooms/leaders-league/{action}"),
            json!({"agent": "Ada"}),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (403, &json!("system_room")),
            "{action}: {body}"
        );
    }
    let (status, body) = act(&app, &cookie, "/rooms/leaders-league/invites", json!({})).await;
    assert_eq!((status, &body["error"]), (403, &json!("system_room")));
    let o = overview(&app, &cookie).await;
    let league = o["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["room"] == "leaders-league")
        .unwrap();
    assert_eq!(league["members"].as_array().unwrap().len(), 2);
    assert_eq!(league["paused"], false);
}

/// The event stream's snapshot and its `created` event carry `system`, and an
/// ordinary room's carry `null`.
#[tokio::test]
async fn test_the_event_stream_carries_the_system_field() {
    let (_d, bus, app) = app();
    let cookie = login(&app).await;
    leader(&bus, "Ada", 1).await;
    // The stream opens before the operator founds the league, so the league
    // arrives as a `created` event.
    let trigger_app = app.clone();
    let trigger_cookie = cookie.clone();
    let seen = events_until(
        &app,
        &cookie,
        move || {
            let (app, cookie) = (trigger_app.clone(), trigger_cookie.clone());
            tokio::spawn(async move {
                act(&app, &cookie, "/rooms", json!({"room": "ops"})).await;
            })
        },
        |event, data| {
            event == "room" && data["room"] == "leaders-league" && data["change"] == "created"
        },
    )
    .await;
    let created = &seen.last().unwrap().1;
    assert_eq!(created["system"], "leaders-league");
    assert_eq!(created["private"], true);
    assert_eq!(created["secure"], false);
    // A second stream's snapshot has it.
    let resp = app
        .clone()
        .oneshot(get("/dashboard/api/events", &cookie))
        .await
        .unwrap();
    let mut body = resp.into_body();
    let mut buf = String::new();
    while !buf.contains("\n\n") {
        let frame = body.frame().await.unwrap().unwrap();
        if let Ok(data) = frame.into_data() {
            buf.push_str(&String::from_utf8_lossy(&data));
        }
    }
    let data = buf
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .unwrap()
        .trim();
    let snapshot: Value = serde_json::from_str(data).unwrap();
    let rooms = snapshot["rooms"].as_array().unwrap();
    let mansion = rooms
        .iter()
        .find(|r| r["room"] == "chiefs-mansion")
        .unwrap();
    assert_eq!(mansion["system"], "chiefs-mansion");
    let league = rooms
        .iter()
        .find(|r| r["room"] == "leaders-league")
        .unwrap();
    assert_eq!(league["system"], "leaders-league");
    assert_eq!(league["members"], json!(["Ada", "Operator"]));
    let ops = rooms.iter().find(|r| r["room"] == "ops").unwrap();
    assert!(ops["system"].is_null());
}
