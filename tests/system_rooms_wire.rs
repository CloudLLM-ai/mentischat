//! The Leaders-League Stadium over REST and MCP: the reserved name, the
//! `system` field of `list_rooms`, and the refusals for members and outsiders,
//! with the same error codes on both surfaces.

mod common;

use std::sync::Arc;

use axum::Router;
use common::{bind_key, name};
use http_body_util::BodyExt;
use mentischat::bus::{AgentRole, Bus, Registration};
use mentischat::dashboard::operator::Operator;
use mentischat::signed::hex_encode;
use serde_json::{json, Value};
use tower::ServiceExt;

/// The REST and MCP routers over a bus whose operator founded the league and
/// where `Ada` is a Leader and `Max` a plain member.
async fn wire() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("wire")).unwrap());
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{}\n", hex_encode(&[9; 32]))).unwrap();
    std::fs::set_permissions(&seed, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    op.present(&bus).await.unwrap();
    let lead = Registration {
        role: Some(AgentRole::Lead),
        ..Registration::default()
    };
    bus.register_with(&name("Ada"), lead).await.unwrap();
    bind_key(&bus, "Ada", 1).await;
    bus.register(&name("Max")).await.unwrap();
    let router = mentischat::build_router(bus).layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 51_234)),
    ));
    (dir, router)
}

async fn rest(app: &Router, method: &str, uri: &str, body: Option<&str>) -> (u16, Value) {
    let req = http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            body.unwrap_or("").as_bytes().to_vec(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn tool(app: &Router, name: &str, arguments: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}});
    let req = http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    let rpc: Value = serde_json::from_slice(&bytes).unwrap();
    let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
    let mut out: Value = serde_json::from_str(text).unwrap();
    out["isError"] = rpc["result"]["isError"].clone();
    out
}

/// `list_rooms` shows the league to a Leader with `system`, and to nobody else.
#[tokio::test]
async fn test_list_rooms_tags_the_league_for_members_only() {
    let (_d, app) = wire().await;
    let (status, listed) = rest(&app, "GET", "/rooms?agent=Ada", None).await;
    assert_eq!(status, 200);
    assert_eq!(listed["rooms"][0]["room"], "leaders-league");
    assert_eq!(listed["rooms"][0]["system"], "leaders-league");
    assert_eq!(listed["rooms"][0]["joined"], true);
    let via_mcp = tool(&app, "list_rooms", json!({"agent": "Ada"})).await;
    assert_eq!(via_mcp["rooms"][0]["system"], "leaders-league");
    let (_, listed) = rest(&app, "GET", "/rooms?agent=Max", None).await;
    assert_eq!(listed["rooms"], json!([]));
}

/// Creating the reserved name is `room_exists` on both surfaces, in any case.
#[tokio::test]
async fn test_the_reserved_name_is_refused_over_rest_and_mcp() {
    let (_d, app) = wire().await;
    for room in ["leaders-league", "LEADERS-LEAGUE"] {
        let body = json!({"agent": "Max", "room": room}).to_string();
        let (status, err) = rest(&app, "POST", "/rooms", Some(&body)).await;
        assert_eq!((status, &err["error"]), (409, &json!("room_exists")));
        let err = tool(&app, "create_room", json!({"agent": "Max", "room": room})).await;
        assert_eq!(err["error"], "room_exists");
        assert_eq!(err["isError"], true);
    }
}

/// A member's join, leave and invite are `system_room`; an outsider's are
/// `room_not_found`, the answer of a private room it is not in.
#[tokio::test]
async fn test_management_is_refused_over_rest_and_mcp() {
    let (_d, app) = wire().await;
    let (status, err) = rest(
        &app,
        "POST",
        "/rooms/leaders-league/members",
        Some(r#"{"agent":"Ada"}"#),
    )
    .await;
    assert_eq!((status, &err["error"]), (403, &json!("system_room")));
    let (status, err) = rest(&app, "DELETE", "/rooms/leaders-league/members/Ada", None).await;
    assert_eq!((status, &err["error"]), (403, &json!("system_room")));
    let (status, err) = rest(
        &app,
        "POST",
        "/rooms/leaders-league/invitations",
        Some(r#"{"agent":"Ada","invitee":"Max"}"#),
    )
    .await;
    assert_eq!((status, &err["error"]), (403, &json!("system_room")));
    let err = tool(
        &app,
        "join_room",
        json!({"agent": "Ada", "room": "leaders-league"}),
    )
    .await;
    assert_eq!(err["error"], "system_room");
    let (status, err) = rest(
        &app,
        "POST",
        "/rooms/leaders-league/members",
        Some(r#"{"agent":"Max"}"#),
    )
    .await;
    assert_eq!((status, &err["error"]), (404, &json!("room_not_found")));
    let err = tool(
        &app,
        "join_room",
        json!({"agent": "Max", "room": "leaders-league"}),
    )
    .await;
    assert_eq!(err["error"], "room_not_found");
}
