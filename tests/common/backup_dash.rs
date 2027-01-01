//! A dashboard over a persisted bus for the backup security tests: the same
//! bus served to a loopback peer and to a remote peer.
#![allow(dead_code)]

use axum::{extract::connect_info::MockConnectInfo, Router};
use http_body_util::BodyExt;
use mentischat::{bus::Bus, dashboard::DashboardConfig, home::Home};
use serde_json::Value;
use std::{net::SocketAddr, sync::Arc};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";

/// One dashboard served to two peers.
pub struct Dash {
    pub _root: tempfile::TempDir,
    pub local: Router,
    pub remote: Router,
    pub local_cookie: String,
    pub remote_cookie: String,
}

fn router(bus: &Arc<Bus>, dir: &std::path::Path, peer: [u8; 4]) -> Router {
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.join("dash")),
        secure_cookies: false,
        operator: None,
        setup_secret: Some("test-setup-code".to_string()),
        ..Default::default()
    };
    mentischat::dashboard::router(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from((peer, 40000))))
}

/// Build the two routers and sign both in.
pub async fn dash() -> Dash {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(
        Bus::new(&dir)
            .unwrap()
            .with_journaled_store(&dir.join(mentischat::bus::STORE_FILE), Default::default())
            .unwrap(),
    );
    let local = router(&bus, root.path(), [127, 0, 0, 1]);
    let remote = router(&bus, root.path(), [203, 0, 113, 9]);
    let local_cookie = login(&local).await;
    let remote_cookie = login(&remote).await;
    Dash {
        _root: root,
        local,
        remote,
        local_cookie,
        remote_cookie,
    }
}

async fn login(app: &Router) -> String {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status().as_u16(), 303, "login: {:?}", res.headers());
    let set = res.headers()["set-cookie"].to_str().unwrap().to_owned();
    set.split(';').next().unwrap().to_owned()
}

/// Call a dashboard backup route; returns the status and parsed JSON (or null).
pub async fn call(
    app: &Router,
    cookie: &str,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let req = http::Request::builder()
        .method(method)
        .uri(format!("/dashboard/api{path}"))
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("cookie", cookie)
        .header("x-mentischat-dashboard", "1")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(if body.is_null() {
            String::new()
        } else {
            body.to_string()
        }))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
