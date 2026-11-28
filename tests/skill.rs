//! The MentisChat skill: embedded at build time, served as an MCP resource by
//! the daemon and by the client proxy, and pointed to by both `initialize`
//! instructions.

mod common;

use std::sync::Arc;

use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::skill::{skill_version, SKILL, SKILL_URI};
use serde_json::{json, Value};
use tower::ServiceExt;

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("skill")).unwrap());
    let router = mentischat::build_router(bus).layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 51_234)),
    ));
    (dir, router)
}

async fn rpc(app: &Router, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let req = http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The skill is the file at the repository root, with a name and a version,
/// and says what an agent must be told: startup, signing and `verified`,
/// roles, the room commands and the limits.
#[test]
fn the_skill_is_embedded_and_covers_the_essentials() {
    assert!(SKILL.starts_with("---\nname: mentischat\n"));
    assert!(skill_version() >= 1);
    for phrase in [
        "MANDATORY STARTUP",
        "verified: false",
        "Waiting for your reply",
        "/notify?agent=",
        "**Admins**",
        "/promote NAME",
        "60 sends per minute",
        "rate_limited",
        "secure: true",
        "operator",
    ] {
        assert!(SKILL.contains(phrase), "{phrase:?}");
    }
}

/// The daemon lists the skill as a resource and reads it back whole; an
/// unknown URI fails; `initialize` advertises resources and says to read the
/// skill first.
#[tokio::test]
async fn the_daemon_serves_the_skill_over_mcp() {
    let (_d, app) = app();
    let init = rpc(
        &app,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
    )
    .await;
    assert!(
        init["result"]["capabilities"]["resources"].is_object(),
        "{init}"
    );
    let text = init["result"]["instructions"].as_str().unwrap();
    assert!(text.starts_with("READ THIS FIRST") && text.contains(SKILL_URI));

    let list = rpc(&app, "resources/list", json!({})).await;
    let first = &list["result"]["resources"][0];
    assert_eq!(first["uri"], SKILL_URI);
    assert_eq!(first["mimeType"], "text/markdown");

    let read = rpc(&app, "resources/read", json!({ "uri": SKILL_URI })).await;
    assert_eq!(read["result"]["contents"][0]["text"], SKILL);
    let bad = rpc(
        &app,
        "resources/read",
        json!({ "uri": "mentischat://nope" }),
    )
    .await;
    assert!(bad["error"].is_object() || bad["result"].is_null(), "{bad}");
}
