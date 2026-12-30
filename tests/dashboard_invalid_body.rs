//! A malformed request to any dashboard route is answered with the
//! documented JSON error, `400 {"error":"invalid_body"}`, never with axum's
//! plain-text 415 or 422: a wrong or missing content type, a body that does
//! not parse, a missing field, an oversized body, and a typed query or path
//! value that does not fit. Found by the `rest_http` fuzz target, which
//! sent a JSON content type to `/dashboard/login`.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("dash")).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".to_string()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        setup_secret: Some("test-setup-code".to_string()),
        ..Default::default()
    };
    let router = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    (dir, router)
}

/// What the dashboard said: status, content type and body.
struct Reply {
    status: u16,
    is_json: bool,
    body: Vec<u8>,
    cookie: Option<String>,
}

async fn send(app: &Router, req: http::Request<Body>) -> Reply {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let is_json = resp
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"application/json"));
    let cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|c| c.split(';').next())
        .filter(|c| c.starts_with(SESSION_COOKIE))
        .map(str::to_string);
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        is_json,
        body,
        cookie,
    }
}

async fn login(app: &Router) -> String {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("pin=424242"))
        .unwrap();
    send(app, req).await.cookie.expect("a session cookie")
}

/// A `POST` with an optional content type and a raw body, signed in when
/// `cookie` is given.
fn post(path: &str, cookie: Option<&str>, ctype: Option<&str>, body: &str) -> http::Request<Body> {
    let mut b = http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("x-mentischat-dashboard", "1");
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    if let Some(t) = ctype {
        b = b.header("content-type", t);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn get(path: &str, cookie: &str) -> http::Request<Body> {
    http::Request::builder()
        .uri(path)
        .header("host", HOST)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap()
}

fn assert_invalid_body(r: &Reply, what: &str) {
    assert_eq!(r.status, 400, "{what}");
    assert!(r.is_json, "{what}: not JSON: {:?}", r.body);
    let v: Value = serde_json::from_slice(&r.body).expect("JSON body");
    assert_eq!(v["error"], "invalid_body", "{what}");
}

const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";

/// The login and setup forms refuse a JSON content type (the fuzzer's
/// crash), a missing one, and a form without the field.
#[tokio::test]
async fn login_and_setup_answer_a_malformed_form_in_json() {
    let (_dir, app) = app();
    for path in ["/dashboard/login", "/dashboard/setup"] {
        let wrong = send(&app, post(path, None, Some(JSON), r#"{"pin":"1"}"#)).await;
        assert_invalid_body(&wrong, &format!("{path} json content type"));
        let none = send(&app, post(path, None, None, "pin=1")).await;
        assert_invalid_body(&none, &format!("{path} no content type"));
        let missing = send(&app, post(path, None, Some(FORM), "other=1")).await;
        assert_invalid_body(&missing, &format!("{path} missing field"));
    }
}

/// Signed-in JSON routes refuse a wrong content type, unparsable JSON and a
/// missing field in JSON.
#[tokio::test]
async fn signed_in_json_routes_answer_a_malformed_body_in_json() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    for path in [
        "/dashboard/api/rooms",
        "/dashboard/api/direct",
        "/dashboard/api/direct/all",
        "/dashboard/api/pin",
        "/dashboard/api/gateway",
        "/dashboard/api/previews",
        "/dashboard/api/env",
        "/dashboard/api/prompt",
        "/dashboard/api/rooms/lobby/read",
        "/dashboard/api/rooms/lobby/invites",
    ] {
        let wrong = send(&app, post(path, Some(&cookie), Some(FORM), "a=1")).await;
        assert_invalid_body(&wrong, &format!("{path} form content type"));
        let garbage = send(&app, post(path, Some(&cookie), Some(JSON), "{not json")).await;
        assert_invalid_body(&garbage, &format!("{path} unparsable"));
    }
    for path in [
        "/dashboard/api/rooms",
        "/dashboard/api/direct",
        "/dashboard/api/direct/all",
        "/dashboard/api/pin",
        "/dashboard/api/gateway",
        "/dashboard/api/previews",
        "/dashboard/api/rooms/lobby/read",
    ] {
        let missing = send(&app, post(path, Some(&cookie), Some(JSON), "{}")).await;
        assert_invalid_body(&missing, &format!("{path} missing field"));
    }
}

/// A body larger than the limit is refused in JSON, not as a plain 413.
#[tokio::test]
async fn an_oversized_body_is_answered_in_json() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    let big = json!({ "room": "x".repeat(4 << 20) }).to_string();
    let r = send(
        &app,
        post("/dashboard/api/rooms", Some(&cookie), Some(JSON), &big),
    )
    .await;
    assert_invalid_body(&r, "oversized body");
}

/// An invalid typed query or path value is answered in JSON.
#[tokio::test]
async fn a_bad_typed_query_or_path_is_answered_in_json() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    for path in [
        "/dashboard/api/messages/not-a-number",
        "/dashboard/api/activity?after=abc",
        "/dashboard/api/mail?before=abc",
        "/dashboard/api/rooms/lobby/messages?before=abc",
    ] {
        let r = send(&app, get(path, &cookie)).await;
        assert_invalid_body(&r, path);
    }
}

/// The room action takes no body at all, but refuses one it cannot read.
#[tokio::test]
async fn a_room_action_needs_no_body_but_refuses_an_unreadable_one() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    let bare = send(
        &app,
        post("/dashboard/api/rooms/lobby/leave", Some(&cookie), None, ""),
    )
    .await;
    assert_ne!(bare.status, 415);
    assert!(bare.is_json, "{:?}", bare.body);
    let bad = send(
        &app,
        post(
            "/dashboard/api/rooms/lobby/send",
            Some(&cookie),
            Some(JSON),
            "{nope",
        ),
    )
    .await;
    assert_invalid_body(&bad, "unreadable room action body");
}

/// The refusals that come before the extractor are unchanged: no session is
/// 401 and a foreign origin is 403, whatever the body.
#[tokio::test]
async fn the_session_and_origin_checks_still_come_first() {
    let (_dir, app) = app();
    let r = send(&app, post("/dashboard/api/rooms", None, Some(FORM), "x")).await;
    assert_eq!(r.status, 401);
    let mut req = post("/dashboard/api/rooms", None, Some(FORM), "x");
    req.headers_mut()
        .insert("origin", "http://evil.example".parse().unwrap());
    assert_eq!(send(&app, req).await.status, 403);
}
