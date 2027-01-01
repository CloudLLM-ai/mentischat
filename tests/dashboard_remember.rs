//! "Keep me signed in on this device for 30 days" on the dashboard login: the
//! cookie's lifetime, what survives a restart, what ends a remembered session
//! (Log out, a PIN change, an expired or damaged file) and what the file holds.

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::config::RuntimeConfig;
use mentischat::dashboard::{DashboardConfig, SESSIONS_FILE, SESSION_COOKIE};
use serde_json::json;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const PIN: &str = "424242";

/// A data directory and the bus over it; every `start` is a daemon run.
struct Site {
    dir: tempfile::TempDir,
    bus: Arc<Bus>,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
        Self { dir, bus }
    }

    fn data(&self) -> std::path::PathBuf {
        self.dir.path().join("dash")
    }

    fn config(&self, pin: &str, shared: Option<&Arc<RuntimeConfig>>) -> DashboardConfig {
        DashboardConfig {
            pin: Some(pin.to_string()),
            dir: Some(self.data()),
            config: shared.cloned(),
            secure_cookies: false,
            ..Default::default()
        }
    }

    /// The local dashboard as a freshly started daemon builds it.
    fn start(&self, pin: &str) -> Router {
        mentischat::build_router_with(self.bus.clone(), self.config(pin, None))
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
    }

    /// Both listeners over one shared runtime configuration, as the daemon.
    fn start_both(&self) -> (Router, Router) {
        let cfg = Arc::new(RuntimeConfig::from_env(|_| None, false));
        let local = mentischat::build_router_with(self.bus.clone(), self.config(PIN, Some(&cfg)))
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        let remote = mentischat::build_remote_router(
            self.bus.clone(),
            HOST.parse().unwrap(),
            Some(self.config(PIN, Some(&cfg))),
        )
        .layer(MockConnectInfo(SocketAddr::from(([203, 0, 113, 9], 40000))));
        (local, remote)
    }
}

struct Reply {
    status: u16,
    set_cookie: Option<String>,
}

async fn send(app: &Router, req: http::Request<Body>) -> Reply {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .map(|v| v.to_str().unwrap().to_string());
    resp.into_body().collect().await.unwrap();
    Reply { status, set_cookie }
}

fn login_req(body: &str) -> http::Request<Body> {
    http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The `name=value` pair of a `Set-Cookie`, for the next request.
fn pair(reply: &Reply) -> String {
    let set = reply.set_cookie.as_deref().expect("a session cookie");
    set.split(';').next().unwrap().to_string()
}

fn max_age(reply: &Reply) -> u64 {
    reply
        .set_cookie
        .as_deref()
        .unwrap()
        .split("; ")
        .find_map(|p| p.strip_prefix("Max-Age="))
        .unwrap()
        .parse()
        .unwrap()
}

/// Whether the dashboard page is served (not redirected to the login).
async fn admitted(app: &Router, cookie: &str) -> bool {
    let req = http::Request::get("/dashboard")
        .header("host", HOST)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap();
    send(app, req).await.status == 200
}

async fn sign_in(app: &Router, remember: bool) -> String {
    let body = if remember {
        format!("pin={PIN}&remember=1")
    } else {
        format!("pin={PIN}")
    };
    let reply = send(app, login_req(&body)).await;
    assert_eq!(reply.status, 303);
    pair(&reply)
}

fn saved(site: &Site) -> String {
    std::fs::read_to_string(site.data().join(SESSIONS_FILE)).unwrap_or_default()
}

/// A remembered login lasts 30 days, a plain one keeps its 8 hours, and a
/// value other than a yes is a plain login.
#[tokio::test]
async fn remember_sets_a_thirty_day_cookie_and_plain_keeps_eight_hours() {
    let site = Site::new();
    let app = site.start(PIN);
    let plain = send(&app, login_req(&format!("pin={PIN}"))).await;
    assert_eq!(max_age(&plain), 28_800);
    for no in ["remember=0", "remember=", "remember=maybe"] {
        let r = send(&app, login_req(&format!("pin={PIN}&{no}"))).await;
        assert_eq!(max_age(&r), 28_800, "{no}");
    }
    let kept = send(&app, login_req(&format!("pin={PIN}&remember=1"))).await;
    assert_eq!(max_age(&kept), 2_592_000);
    assert!(kept.set_cookie.unwrap().starts_with(SESSION_COOKIE));
}

/// The first-PIN form signs the browser in and can remember it too.
#[tokio::test]
async fn first_pin_setup_can_remember_the_session() {
    let site = Site::new();
    let config = DashboardConfig {
        dir: Some(site.data()),
        secure_cookies: false,
        setup_secret: Some("setup-code".into()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(site.bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let req = http::Request::builder()
        .method("POST")
        .uri("/dashboard/setup")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "secret=setup-code&pin=hunter22&confirm=hunter22&remember=1",
        ))
        .unwrap();
    let reply = send(&app, req).await;
    assert_eq!(reply.status, 303);
    assert_eq!(max_age(&reply), 2_592_000);
}

/// A remembered session outlives a restart (a new dashboard on the same data
/// directory); a plain one does not.
#[tokio::test]
async fn a_remembered_session_survives_a_restart_and_a_plain_one_does_not() {
    let site = Site::new();
    let app = site.start(PIN);
    let kept = sign_in(&app, true).await;
    let plain = sign_in(&app, false).await;
    assert!(admitted(&app, &kept).await && admitted(&app, &plain).await);
    let again = site.start(PIN);
    assert!(admitted(&again, &kept).await);
    assert!(!admitted(&again, &plain).await);
}

/// A remembered session the file dates more than 30 days ago is gone at the
/// next start, while one still in its 30 days is kept.
#[tokio::test]
async fn an_expired_remembered_session_is_dropped_at_start() {
    let site = Site::new();
    let kept = sign_in(&site.start(PIN), true).await;
    let mut file: serde_json::Value = serde_json::from_str(&saved(&site)).unwrap();
    file["sessions"][0]["expires"] = json!(1);
    let path = site.data().join(SESSIONS_FILE);
    mentischat::private::write_private_file(&path, file.to_string().as_bytes()).unwrap();
    assert!(!admitted(&site.start(PIN), &kept).await);
}

/// Log out ends a remembered session, in memory and in the file.
#[tokio::test]
async fn logout_revokes_a_remembered_session() {
    let site = Site::new();
    let app = site.start(PIN);
    let kept = sign_in(&app, true).await;
    let req = http::Request::post("/dashboard/logout")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("cookie", &kept)
        .body(Body::empty())
        .unwrap();
    let out = send(&app, req).await;
    assert_eq!(out.status, 303);
    assert!(!admitted(&app, &kept).await);
    assert!(!admitted(&site.start(PIN), &kept).await);
    assert!(!saved(&site).contains("\"hash\""));
}

/// With a stored PIN (no environment PIN) a change ends all remembered
/// sessions in memory and on disk.
#[tokio::test]
async fn changing_a_stored_pin_revokes_remembered_sessions() {
    let site = Site::new();
    let config = DashboardConfig {
        dir: Some(site.data()),
        secure_cookies: false,
        setup_secret: Some("setup-code".into()),
        ..Default::default()
    };
    let build = || {
        mentischat::build_router_with(site.bus.clone(), config.clone())
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
    };
    let app = build();
    let setup = http::Request::builder()
        .method("POST")
        .uri("/dashboard/setup")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "secret=setup-code&pin=hunter22&confirm=hunter22&remember=1",
        ))
        .unwrap();
    let first = pair(&send(&app, setup).await);
    let second = sign_in_with(&app, "hunter22").await;
    assert!(admitted(&app, &first).await && admitted(&app, &second).await);
    let change = http::Request::post("/dashboard/api/pin")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1")
        .header("cookie", &first)
        .body(Body::from(
            json!({ "current": "hunter22", "new": "fresh-pin" }).to_string(),
        ))
        .unwrap();
    assert_eq!(send(&app, change).await.status, 200);
    assert!(!admitted(&app, &first).await);
    assert!(!admitted(&app, &second).await);
    let restarted = build();
    assert!(!admitted(&restarted, &first).await);
    assert!(!admitted(&restarted, &second).await);
}

async fn sign_in_with(app: &Router, pin: &str) -> String {
    let reply = send(app, login_req(&format!("pin={pin}&remember=1"))).await;
    assert_eq!(reply.status, 303);
    pair(&reply)
}

/// A different environment PIN at the next start ends remembered sessions.
#[tokio::test]
async fn a_new_environment_pin_ends_remembered_sessions() {
    let site = Site::new();
    let kept = sign_in(&site.start(PIN), true).await;
    assert!(admitted(&site.start(PIN), &kept).await);
    let other = site.start("another-pin");
    assert!(!admitted(&other, &kept).await);
}

/// The file is private and holds neither the cookie token nor the PIN.
#[tokio::test]
async fn the_sessions_file_is_private_and_holds_no_token() {
    let site = Site::new();
    let cookie = sign_in(&site.start(PIN), true).await;
    let token = cookie.split_once('=').unwrap().1;
    let path = site.data().join(SESSIONS_FILE);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let text = saved(&site);
    assert!(text.contains("\"hash\"") && text.contains("\"local\""));
    assert!(!text.contains(token) && !text.contains(PIN));
}

/// A plain login writes no file.
#[tokio::test]
async fn a_plain_login_writes_nothing() {
    let site = Site::new();
    sign_in(&site.start(PIN), false).await;
    assert!(!Path::new(&site.data().join(SESSIONS_FILE)).exists());
}

/// A damaged file starts the daemon with no remembered sessions and the next
/// remembered login works.
#[tokio::test]
async fn a_damaged_sessions_file_is_ignored() {
    let site = Site::new();
    std::fs::create_dir_all(site.data()).unwrap();
    mentischat::private::write_private_file(&site.data().join(SESSIONS_FILE), b"{ not json")
        .unwrap();
    let app = site.start(PIN);
    let kept = sign_in(&app, true).await;
    assert!(admitted(&site.start(PIN), &kept).await);
}

/// A remembered session is accepted by the listener that issued it only.
#[tokio::test]
async fn remembered_sessions_never_cross_listeners() {
    let site = Site::new();
    let (local, remote) = site.start_both();
    let kept = sign_in(&local, true).await;
    assert!(admitted(&local, &kept).await);
    assert!(!admitted(&remote, &kept).await);
    let far = sign_in(&remote, true).await;
    assert!(admitted(&remote, &far).await);
    assert!(!admitted(&local, &far).await);
    let (local, remote) = site.start_both();
    assert!(admitted(&local, &kept).await && admitted(&remote, &far).await);
    assert!(!admitted(&remote, &kept).await && !admitted(&local, &far).await);
}
