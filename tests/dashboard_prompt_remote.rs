//! The "copy agent prompt" text over each listener: the loopback dashboard
//! advertises the daemon's local address, and the remote dashboard advertises
//! the address the browser reached it at, with `--server https://HOST:PORT`
//! and, for a self-signed certificate, the certificate and `--ca-file`.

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

const PIN: &str = "424242";
const LOCAL_URL: &str = "http://127.0.0.1:9480/dashboard";

fn config(dir: &std::path::Path, cert: Option<std::path::PathBuf>) -> DashboardConfig {
    DashboardConfig {
        pin: Some(PIN.to_string()),
        dir: Some(dir.join("dash")),
        url: Some(LOCAL_URL.to_string()),
        remote_cert: cert,
        ..Default::default()
    }
}

fn bus(dir: &std::path::Path) -> Arc<Bus> {
    Arc::new(
        Bus::new(&dir.join("dash"))
            .unwrap()
            .with_signatures_required(),
    )
}

fn local(dir: &std::path::Path) -> Router {
    mentischat::build_router_with(bus(dir), config(dir, None))
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
}

fn remote(dir: &std::path::Path, cert: Option<std::path::PathBuf>) -> Router {
    let addr: SocketAddr = "0.0.0.0:9481".parse().unwrap();
    mentischat::build_remote_router(bus(dir), addr, Some(config(dir, cert)))
        .layer(MockConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))))
}

async fn call(app: &Router, req: http::Request<Body>) -> (u16, http::HeaderMap, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn login(app: &Router, host: &str, scheme: &str) -> String {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", host)
        .header("origin", format!("{scheme}://{host}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("pin={PIN}")))
        .unwrap();
    let (status, headers, _) = call(app, req).await;
    assert_eq!(status, 303);
    let set = headers["set-cookie"].to_str().unwrap();
    let pair = set.split(';').next().unwrap();
    assert!(pair.starts_with(SESSION_COOKIE));
    pair.to_string()
}

async fn prompt(
    app: &Router,
    host: &str,
    scheme: &str,
    cookie: &str,
    body: Value,
) -> (u16, String) {
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/api/prompt")
        .header("host", host)
        .header("origin", format!("{scheme}://{host}"))
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, _, text) = call(app, req).await;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (
        status,
        v["prompt"].as_str().map_or(text.clone(), str::to_string),
    )
}

/// The loopback dashboard keeps today's prompt: the daemon's local address,
/// no `--server`.
#[tokio::test]
async fn test_local_prompt_names_the_local_address() {
    let d = tempfile::tempdir().unwrap();
    let app = local(d.path());
    let cookie = login(&app, "127.0.0.1:9480", "http").await;
    let (status, text) = prompt(&app, "127.0.0.1:9480", "http", &cookie, json!({})).await;
    assert_eq!(status, 200);
    assert!(
        text.contains("The server is at http://127.0.0.1:9480."),
        "{text}"
    );
    assert!(!text.contains("--server"), "{text}");
}

/// Over the remote listener the prompt names the host the browser used and
/// connects with `--server https://HOST:PORT`, for a plain register prompt and
/// for a room prompt alike.
#[tokio::test]
async fn test_remote_prompt_names_the_address_the_browser_used() {
    let d = tempfile::tempdir().unwrap();
    let app = remote(d.path(), None);
    let host = "203.0.113.10:9481";
    let cookie = login(&app, host, "https").await;
    let (status, text) = prompt(&app, host, "https", &cookie, json!({})).await;
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains("The server is at https://203.0.113.10:9481."),
        "{text}"
    );
    assert!(
        text.contains("--server https://203.0.113.10:9481"),
        "{text}"
    );
    assert!(!text.contains("127.0.0.1"), "{text}");
    assert!(
        !text.contains("BEGIN CERTIFICATE"),
        "no certificate configured: {text}"
    );
}

/// A remote `Host` that is not a host name or address with an optional port
/// is refused, not copied into a prompt.
#[tokio::test]
async fn test_remote_prompt_refuses_a_malformed_host() {
    let d = tempfile::tempdir().unwrap();
    let app = remote(d.path(), None);
    let cookie = login(&app, "203.0.113.10:9481", "https").await;
    for host in [
        "evil.example/path",
        "a b",
        "user@evil.example",
        "",
        "x:notaport",
        "ev!l.example:9481",
    ] {
        let (status, text) = prompt(&app, host, "https", &cookie, json!({})).await;
        assert_eq!(status, 400, "{host:?}: {text}");
        assert!(text.contains("invalid_host"), "{host:?}: {text}");
    }
}

/// With a self-signed certificate the prompt carries it and tells the agent to
/// pass `--ca-file`; a certificate issued by another one is not embedded.
#[tokio::test]
async fn test_remote_prompt_carries_a_self_signed_certificate() {
    let d = tempfile::tempdir().unwrap();
    let made = rcgen::generate_simple_self_signed(vec!["203.0.113.10".to_string()]).unwrap();
    let path = d.path().join("cert.pem");
    std::fs::write(&path, made.cert.pem()).unwrap();
    let app = remote(d.path(), Some(path));
    let host = "203.0.113.10:9481";
    let cookie = login(&app, host, "https").await;
    let (status, text) = prompt(&app, host, "https", &cookie, json!({})).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("-----BEGIN CERTIFICATE-----"), "{text}");
    assert!(text.contains("--ca-file"), "{text}");
    assert!(
        text.contains("--server https://203.0.113.10:9481"),
        "{text}"
    );
}

#[tokio::test]
async fn remote_invite_names_the_https_server() {
    let dir = tempfile::tempdir().unwrap();
    let app = remote(dir.path(), None);
    let host = "chat.example.com:9481";
    let cookie = login(&app, host, "https").await;
    let request = |path: &str, body: Value| {
        http::Request::post(path)
            .header("host", host)
            .header("origin", format!("https://{host}"))
            .header("cookie", &cookie)
            .header("content-type", "application/json")
            .header("x-mentischat-dashboard", "1")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let create = request("/dashboard/api/rooms", json!({"room":"vault"}));
    assert_eq!(call(&app, create).await.0, 200);
    let invite = request("/dashboard/api/rooms/vault/invites", json!({}));
    let (status, _, body) = call(&app, invite).await;
    assert_eq!(status, 200);
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["server"], format!("https://{host}"));
}

#[tokio::test]
async fn local_controls_stay_local_behind_a_loopback_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let addr = "127.0.0.1:0".parse().unwrap();
    let app =
        mentischat::build_remote_router(bus(dir.path()), addr, Some(config(dir.path(), None)))
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50000))));
    let host = "chat.example.com";
    let cookie = login(&app, host, "https").await;
    for (method, path) in [
        ("GET", "env"),
        ("POST", "env"),
        ("POST", "restart"),
        ("POST", "gateway"),
    ] {
        let req = http::Request::builder()
            .method(method)
            .uri(format!("/dashboard/api/{path}"))
            .header("host", host)
            .header("origin", format!("https://{host}"))
            .header("cookie", &cookie)
            .header("content-type", "application/json")
            .header("x-mentischat-dashboard", "1")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(call(&app, req).await.0, 403, "{method} {path}");
    }
}

/// With `MENTISCHAT_PUBLIC_HOST` set, the remote dashboard refuses another
/// `Host` with `421` and derives its advertised URL, prompts and invites from
/// the configured public host rather than the raw `Host` header.
#[tokio::test]
async fn remote_dashboard_enforces_and_derives_urls_from_public_host() {
    let dir = tempfile::tempdir().unwrap();
    let b = Arc::new(
        Bus::new(&dir.path().join("dash"))
            .unwrap()
            .with_signatures_required()
            .with_public_host("chat.example.com:9481"),
    );
    let addr: SocketAddr = "0.0.0.0:9481".parse().unwrap();
    let app = mentischat::build_remote_router(b, addr, Some(config(dir.path(), None)))
        .layer(MockConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));

    // Wrong Host on dashboard routes is refused 421 before reaching login or API.
    let bad_login = http::Request::get("/dashboard/login")
        .header("host", "other.example.net")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, bad_login).await.0, 421);

    // Matching Host in uppercase / trailing-dot form is accepted, and all URLs
    // are derived from the configured normalized public host.
    let variant_host = "CHAT.EXAMPLE.COM.:9481";
    let cookie = login(&app, variant_host, "https").await;
    let (status, text) = prompt(&app, variant_host, "https", &cookie, json!({})).await;
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains("--server https://chat.example.com:9481"),
        "{text}"
    );
    assert!(!text.contains("CHAT.EXAMPLE.COM."), "{text}");

    let overview_req = http::Request::get("/dashboard/api/overview")
        .header("host", variant_host)
        .header("cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = call(&app, overview_req).await;
    assert_eq!(status, 200, "{body}");
    let overview: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        overview["dashboard"]["url"],
        "https://chat.example.com:9481/dashboard"
    );

    let create = http::Request::post("/dashboard/api/rooms")
        .header("host", variant_host)
        .header("origin", format!("https://{variant_host}"))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1")
        .body(Body::from(json!({ "room": "vault" }).to_string()))
        .unwrap();
    assert_eq!(call(&app, create).await.0, 200);
    let invite = http::Request::post("/dashboard/api/rooms/vault/invites")
        .header("host", variant_host)
        .header("origin", format!("https://{variant_host}"))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1")
        .body(Body::from("{}"))
        .unwrap();
    let (status, _, body) = call(&app, invite).await;
    assert_eq!(status, 200, "{body}");
    let invited: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(invited["server"], "https://chat.example.com:9481");
}
