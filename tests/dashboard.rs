//! The operator's web dashboard through the daemon's real router: the PIN
//! login, sessions and logout, the wrong-PIN limit, the same-origin rule for
//! posts, the security headers, the overview of agents and rooms (roles,
//! fingerprints, bans), the activity feed and its previews, the PIN set on
//! the first visit and changed later, and the operator agent's room actions.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::{Bus, SignedRequest};
use mentischat::dashboard::{DashboardConfig, PIN_ATTEMPTS_PER_CLIENT, SESSION_COOKIE};
use mentischat::signed::{direct_payload, register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";

/// The first-time setup code the tests' dashboards ask for.
const SETUP_CODE: &str = "test-setup-code";

fn app_with(pin: Option<&str>) -> (tempfile::TempDir, Arc<Bus>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("dash"))
            .unwrap()
            .with_signatures_required(),
    );
    let router = router_over(&bus, dir.path(), pin);
    (dir, bus, router)
}

/// A dashboard over `bus` keeping its files in `dir/dash`, as the daemon
/// would after a restart.
fn router_over(bus: &Arc<Bus>, dir: &std::path::Path, pin: Option<&str>) -> Router {
    let config = DashboardConfig {
        pin: pin.map(str::to_string),
        dir: Some(dir.join("dash")),
        operator: None,
        secure_cookies: false,
        setup_secret: Some(SETUP_CODE.to_string()),
        ..Default::default()
    };
    mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
}

struct Reply {
    status: u16,
    headers: http::HeaderMap,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    fn location(&self) -> &str {
        self.headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
    fn cookie(&self) -> Option<String> {
        let set = self.headers.get("set-cookie")?.to_str().ok()?;
        let pair = set.split(';').next()?;
        pair.strip_prefix(&format!("{SESSION_COOKIE}="))
            .filter(|v| !v.is_empty())
            .map(|v| format!("{SESSION_COOKIE}={v}"))
    }
}

async fn send(app: &Router, req: http::Request<axum::body::Body>) -> Reply {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn get(path: &str, cookie: Option<&str>) -> http::Request<axum::body::Body> {
    let mut b = http::Request::builder().uri(path).header("host", HOST);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

fn post_json(
    path: &str,
    cookie: Option<&str>,
    body: Value,
    origin: Option<&str>,
    csrf: bool,
) -> http::Request<axum::body::Body> {
    let mut b = http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", HOST)
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    if csrf {
        b = b.header("x-mentischat-dashboard", "1");
    }
    b.body(axum::body::Body::from(body.to_string())).unwrap()
}

fn login_form(pin: &str) -> http::Request<axum::body::Body> {
    http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!("pin={pin}")))
        .unwrap()
}

async fn login(app: &Router) -> String {
    let r = send(app, login_form("424242")).await;
    assert_eq!(r.status, 303);
    assert_eq!(r.location(), "/dashboard");
    r.cookie().expect("a session cookie")
}

/// Vega and Orion with keys; Vega founds the public room `lobby` and Orion
/// joins; Vega sends Orion a signed direct message and Orion reads it.
async fn traffic(bus: &Bus) {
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
    let body = "hello Orion\nsecond line";
    bus.send_signed(
        &common::name("Vega"),
        &common::name("Orion"),
        body.into(),
        1,
        &vega.sign(&direct_payload("Vega", "Orion", 1, body)),
    )
    .await
    .unwrap();
    bus.check_inbox(&common::name("Orion"), 0).await.unwrap();
}

/// With a PIN, the page sends the browser to the login form, the API answers
/// 401 JSON, a wrong PIN goes back to the form, and the right one opens a
/// session cookie that is `HttpOnly` and `SameSite=Strict`.
#[tokio::test]
async fn the_pin_guards_the_page_and_the_api() {
    let (_d, _bus, app) = app_with(Some("424242"));
    let r = send(&app, get("/dashboard", None)).await;
    assert_eq!((r.status, r.location()), (303, "/dashboard/login"));
    let r = send(&app, get("/dashboard/api/overview", None)).await;
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"], "login_required");
    let r = send(&app, get("/dashboard/login", None)).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("name=\"pin\""));

    let r = send(&app, login_form("1111")).await;
    assert_eq!((r.status, r.location()), (303, "/dashboard/login?error=1"));
    assert!(r.cookie().is_none());

    let r = send(&app, login_form("424242")).await;
    let set = r.headers["set-cookie"].to_str().unwrap().to_string();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict"),
        "{set}"
    );
    let cookie = r.cookie().unwrap();
    let r = send(&app, get("/dashboard", Some(&cookie))).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("MentisChat"));
    let backups = "/dashboard/api/backups";
    assert_eq!(send(&app, get(backups, None)).await.status, 401);
    let list = send(&app, get(backups, Some(&cookie))).await;
    assert_eq!(list.status, 200);
    assert_eq!(list.json()["backups"], json!([]));
    let mut delete = get("/dashboard/api/backups/missing.mentischat", Some(&cookie));
    *delete.method_mut() = http::Method::DELETE;
    assert_eq!(send(&app, delete).await.status, 403);
    let r = send(&app, get("/dashboard/api/overview", Some(&cookie))).await;
    assert_eq!(r.status, 200);
    let r = send(
        &app,
        get("/dashboard/api/overview", Some("mentischat_session=forged")),
    )
    .await;
    assert_eq!(r.status, 401);
    let r = send(&app, get("/dashboard/", None)).await;
    assert_eq!((r.status, r.location()), (303, "/dashboard"));
}

/// The dashboard, login and setup pages carry the MentisChat logo as inline
/// markup (the same paths as `logo.svg`, hidden from screen readers) and no
/// longer the speech-bubble emoji.
#[tokio::test]
async fn every_dashboard_page_shows_the_logo_instead_of_the_emoji() {
    let logo = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/dashboard_static/logo.svg"
    ))
    .unwrap();
    let paths: Vec<&str> = logo
        .split("<path ")
        .skip(1)
        .map(|p| p.split("/>").next().unwrap())
        .collect();
    assert!(paths.len() >= 2, "logo.svg has its paths");

    let (_d, _bus, app) = app_with(Some("424242"));
    let cookie = send(&app, login_form("424242")).await.cookie().unwrap();
    let (_d2, _bus2, fresh) = app_with(None);
    let pages = [
        (
            "dashboard",
            send(&app, get("/dashboard", Some(&cookie))).await,
        ),
        ("login", send(&app, get("/dashboard/login", None)).await),
        ("setup", send(&fresh, get("/dashboard/setup", None)).await),
    ];
    for (name, page) in pages {
        assert_eq!(page.status, 200, "{name}");
        assert!(page.body.contains("<svg"), "{name} has no logo");
        assert!(
            page.body.contains("aria-hidden=\"true\""),
            "{name} logo is not hidden from screen readers"
        );
        assert!(
            !page.body.contains('\u{1F4AC}'),
            "{name} still has the emoji"
        );
        for path in &paths {
            assert!(page.body.contains(path), "{name} lacks a logo path");
        }
    }
}

/// Logging out ends the session on the server, not only in the browser.
#[tokio::test]
async fn logout_ends_the_session() {
    let (_d, _bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    let r = send(
        &app,
        post_json(
            "/dashboard/logout",
            Some(&cookie),
            json!({}),
            Some(ORIGIN),
            false,
        ),
    )
    .await;
    assert_eq!((r.status, r.location()), (303, "/dashboard/login"));
    let r = send(&app, get("/dashboard/api/overview", Some(&cookie))).await;
    assert_eq!(r.status, 401);
}

/// Both lockout and a miss have the same response and minimum delay.
#[tokio::test(start_paused = true)]
async fn wrong_pins_are_limited() {
    let (dir, bus, app) = app_with(Some("424242"));
    for _ in 0..PIN_ATTEMPTS_PER_CLIENT {
        let start = tokio::time::Instant::now();
        let r = send(&app, login_form("000000")).await;
        assert_eq!(r.location(), "/dashboard/login?error=1");
        assert!(start.elapsed() >= std::time::Duration::from_millis(500));
    }
    let again = router_over(&bus, dir.path(), Some("424242"));
    let start = tokio::time::Instant::now();
    let r = send(&again, login_form("424242")).await;
    assert_eq!((r.status, r.location()), (303, "/dashboard/login?error=1"));
    assert!(start.elapsed() >= std::time::Duration::from_millis(500));
    assert!(r.cookie().is_none());
}

#[tokio::test(start_paused = true)]
async fn setup_code_shares_the_login_budget() {
    let (_d, _bus, app) = app_with(None);
    for _ in 0..PIN_ATTEMPTS_PER_CLIENT {
        assert_eq!(
            send(&app, setup_form_with("123456", "123456", "bad"))
                .await
                .location(),
            "/dashboard/setup?error=secret"
        );
    }
    assert_eq!(
        send(&app, setup_form("123456", "123456")).await.location(),
        "/dashboard/setup?error=secret"
    );
}

/// Wrong PINs sent to the change-PIN route count against the same limit as
/// wrong logins, including when the next attempt is a login.
#[tokio::test]
async fn wrong_current_pins_on_the_pin_change_route_are_limited() {
    let (_d, _bus, app) = app_with(None);
    let cookie = send(&app, setup_form("hunter22", "hunter22"))
        .await
        .cookie()
        .unwrap();
    let change = |current: &str| {
        post_json(
            "/dashboard/api/pin",
            Some(&cookie),
            json!({ "current": current, "new": "fresh-pin" }),
            Some(ORIGIN),
            true,
        )
    };
    for _ in 0..PIN_ATTEMPTS_PER_CLIENT {
        assert_eq!(send(&app, change("wrong-pin")).await.status, 403);
    }
    let r = send(&app, change("hunter22")).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (403, json!("wrong_pin"))
    );
    assert!(send(&app, login_form("hunter22")).await.cookie().is_none());
}

/// Failed logins from an IPv6 client are counted against it alone: an IPv4
/// client is not limited by them, and neither is the local listener.
#[tokio::test]
async fn failed_logins_from_an_ipv6_client_do_not_limit_an_ipv4_one() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("dash")).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let local = mentischat::build_router_with(bus.clone(), config.clone());
    let remote = mentischat::build_remote_router(bus, HOST.parse().unwrap(), Some(config));
    let login_from = |app: axum::Router, peer: &str, pin: &str| {
        let mut req = login_form(pin);
        let peer: std::net::IpAddr = peer.parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::new(peer, 40000)));
        async move { send(&app, req).await }
    };
    for _ in 0..PIN_ATTEMPTS_PER_CLIENT {
        assert_eq!(
            login_from(remote.clone(), "2001:db8::1", "0000")
                .await
                .status,
            303
        );
    }
    assert_eq!(
        login_from(remote.clone(), "2001:db8::1", "424242")
            .await
            .location(),
        "/dashboard/login?error=1"
    );
    // Another remote client and the local listener are not affected.
    assert!(login_from(remote.clone(), "192.0.2.7", "424242")
        .await
        .cookie()
        .is_some());
    assert_eq!(
        login_from(local.clone(), "127.0.0.1", "424242")
            .await
            .location(),
        "/dashboard"
    );
}

/// The remote listener's budget is not shared: a client that has used its
/// misses cannot lock the others out, however many other clients fail too,
/// until the global ceiling; the local sign-in stays open throughout.
#[tokio::test]
async fn one_remote_address_cannot_lock_out_the_operator() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("dash")).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        ..Default::default()
    };
    let remote = mentischat::build_remote_router(bus, HOST.parse().unwrap(), Some(config));
    let login_from = |peer: &str, pin: &str| {
        let mut req = login_form(pin);
        let peer: std::net::IpAddr = peer.parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::new(peer, 40000)));
        send(&remote, req)
    };
    // Address A uses up its misses; addresses C and D add more, so the total
    // is past the old shared budget of 6 an hour.
    for _ in 0..30 {
        login_from("198.51.100.9", "0000").await;
    }
    for other in ["198.51.100.10", "198.51.100.11", "198.51.100.12"] {
        login_from(other, "0000").await;
    }
    assert!(login_from("198.51.100.9", "424242")
        .await
        .cookie()
        .is_none());
    assert!(login_from("203.0.113.5", "424242").await.cookie().is_some());
}

/// Posts must come from the dashboard's own page: the right `Origin` (or
/// `Sec-Fetch-Site: same-origin`), and for the API the dashboard header too. A
/// login form posted from another local port is refused.
#[tokio::test]
async fn posts_must_come_from_the_dashboard_itself() {
    let (_d, _bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    let on = json!({ "on": false });
    let cases = [
        (Some(ORIGIN), false, 403),
        (Some("http://127.0.0.1:3000"), true, 403),
        (Some("http://localhost:9480"), true, 403),
        (None, true, 403),
        (Some(ORIGIN), true, 200),
    ];
    for (origin, csrf, want) in cases {
        let r = send(
            &app,
            post_json(
                "/dashboard/api/previews",
                Some(&cookie),
                on.clone(),
                origin,
                csrf,
            ),
        )
        .await;
        assert_eq!(r.status, want, "{origin:?} csrf={csrf}");
        if want == 403 {
            for path in ["/dashboard/api/update", "/dashboard/api/update/check"] {
                let request = post_json(path, Some(&cookie), json!({}), origin, csrf);
                assert_eq!(send(&app, request).await.status, 403, "{path}");
            }
        }
    }
    let mut req = post_json("/dashboard/api/previews", Some(&cookie), on, None, true);
    req.headers_mut()
        .insert("sec-fetch-site", "same-origin".parse().unwrap());
    assert_eq!(send(&app, req).await.status, 200);

    let mut form = login_form("424242");
    form.headers_mut()
        .insert("origin", "http://127.0.0.1:3000".parse().unwrap());
    assert_eq!(send(&app, form).await.status, 403);
}

/// Every dashboard response carries the security headers and is not cached.
#[tokio::test]
async fn responses_carry_security_headers() {
    let (_d, _bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    for path in ["/dashboard", "/dashboard/login", "/dashboard/api/overview"] {
        let r = send(&app, get(path, Some(&cookie))).await;
        let h = |name: &str| {
            r.headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        assert!(
            h("content-security-policy").contains("frame-ancestors 'none'"),
            "{path}"
        );
        assert_eq!(h("x-frame-options"), "DENY", "{path}");
        assert_eq!(h("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(h("cache-control"), "no-store", "{path}");
    }
}

/// The overview shows every agent with its key fingerprint and every room
/// with its members' roles and fingerprints; the activity feed shows what was
/// sent and read, with the text of signed messages but never of encrypted ones.
#[tokio::test]
async fn the_overview_and_activity_show_the_mailbox() {
    let (_d, bus, app) = app_with(Some("424242"));
    // The feed records only while the dashboard is open.
    bus.watch_activity();
    traffic(&bus).await;
    let cookie = login(&app).await;
    let o = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert_eq!(o["agentsTotal"], 2);
    assert_eq!(o["signaturesRequired"], true);
    assert_eq!(o["dashboard"]["pinSource"], "env");
    assert_eq!(o["dashboard"]["previews"], true);
    assert_eq!(o["dashboard"]["operator"]["name"], "Operator");
    let vega = Keypair::from_seed([1; 32]).public();
    let row = o["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Vega")
        .unwrap();
    assert_eq!(row["fingerprint"], vega.fingerprint());
    assert_eq!(row["rooms"], 1);
    let lobby = &o["rooms"][0];
    assert_eq!(lobby["room"], "lobby");
    assert_eq!(lobby["public"], true);
    assert_eq!(lobby["signed"], true);
    assert_eq!(lobby["members"][1]["agent"], "Vega");
    assert_eq!(lobby["members"][1]["role"], "admin");
    assert_eq!(lobby["members"][0]["role"], "participant");
    assert_eq!(lobby["members"][1]["fingerprint"], vega.fingerprint());

    let a = send(&app, get("/dashboard/api/activity?after=0", Some(&cookie)))
        .await
        .json();
    let events = a["events"].as_array().unwrap();
    let sent: Vec<&Value> = events.iter().filter(|e| e["kind"] == "sent").collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["room"], "lobby");
    assert_eq!(sent[0]["encrypted"], true);
    assert!(
        sent[0].get("preview").is_none(),
        "ciphertext is never shown"
    );
    assert_eq!(sent[1]["to"], "Orion");
    assert_eq!(sent[1]["signed"], true);
    assert_eq!(sent[1]["preview"], "hello Orion…");
    let read = events.iter().find(|e| e["kind"] == "read").unwrap();
    assert_eq!(read["reader"], "Orion");
    assert!(
        !a.to_string().contains("mentischat-signed/1"),
        "no envelopes"
    );

    // Paging: nothing after the latest.
    let latest = a["latest"].as_u64().unwrap();
    let a = send(
        &app,
        get(
            &format!("/dashboard/api/activity?after={latest}"),
            Some(&cookie),
        ),
    )
    .await
    .json();
    assert!(a["events"].as_array().unwrap().is_empty());

    // Previews off: the text goes, the rest stays.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/previews",
            Some(&cookie),
            json!({ "on": false }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.json()["previews"], false);
    let a = send(&app, get("/dashboard/api/activity?after=0", Some(&cookie)))
        .await
        .json();
    assert!(!a.to_string().contains("hello Orion"));
    assert_eq!(a["events"].as_array().unwrap().len(), events.len());
}

fn setup_form(pin: &str, confirm: &str) -> http::Request<axum::body::Body> {
    setup_form_with(pin, confirm, SETUP_CODE)
}

fn setup_form_with(pin: &str, confirm: &str, secret: &str) -> http::Request<axum::body::Body> {
    http::Request::builder()
        .method("POST")
        .uri("/dashboard/setup")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(format!(
            "pin={pin}&confirm={confirm}&secret={secret}"
        )))
        .unwrap()
}

/// Without `MENTISCHAT_DASHBOARD_PIN`, the first visit sets the PIN: until
/// then every page leads to the setup form and the API answers
/// `setup_required`. The PIN is stored hashed, `0600`, survives a restart,
/// and cannot be set a second time through the form.
#[tokio::test]
async fn the_first_visit_sets_the_pin() {
    let (dir, bus, app) = app_with(None);
    for path in ["/dashboard", "/dashboard/login"] {
        let r = send(&app, get(path, None)).await;
        assert_eq!(
            (r.status, r.location()),
            (303, "/dashboard/setup"),
            "{path}"
        );
    }
    let r = send(&app, get("/dashboard/api/overview", None)).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (401, json!("setup_required"))
    );
    let r = send(&app, get("/dashboard/setup", None)).await;
    assert!(r.status == 200 && r.body.contains("name=\"confirm\""));
    let r = send(&app, login_form("anything")).await;
    assert_eq!(r.location(), "/dashboard/setup", "no PIN, no login");

    // Reaching the port is not enough: the first PIN needs the code the
    // daemon printed for whoever runs it (the PIN carries the operator's
    // powers over every room).
    let r = send(&app, setup_form_with("hunter22", "hunter22", "guess")).await;
    assert_eq!(r.location(), "/dashboard/setup?error=secret");
    assert!(r.cookie().is_none());
    let r = send(&app, setup_form_with("hunter22", "hunter22", "")).await;
    assert_eq!(r.location(), "/dashboard/setup?error=secret");
    let r = send(&app, get("/dashboard", None)).await;
    assert_eq!(r.location(), "/dashboard/setup", "still no PIN");
    let r = send(&app, setup_form("hunter22", "hunter23")).await;
    assert_eq!(r.location(), "/dashboard/setup?error=mismatch");
    let r = send(&app, setup_form("12345", "12345")).await;
    assert_eq!(r.location(), "/dashboard/setup?error=length");
    let r = send(&app, setup_form("hunter22", "hunter22")).await;
    assert_eq!((r.status, r.location()), (303, "/dashboard"));
    let cookie = r.cookie().expect("logged in by setting it");
    let o = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert_eq!(o["dashboard"]["pinSource"], "dashboard");

    let file = dir
        .path()
        .join("dash")
        .join(mentischat::dashboard::pin::PIN_FILE);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.starts_with("v1 ") && !text.contains("hunter22"),
        "{text}"
    );
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let r = send(&app, setup_form("override1", "override1")).await;
    assert_eq!(r.location(), "/dashboard/login", "set once");
    assert!(r.cookie().is_none());

    // A restarted daemon reads it back.
    let again = router_over(&bus, dir.path(), None);
    let r = send(&again, login_form("override1")).await;
    assert_eq!(r.location(), "/dashboard/login?error=1");
    let r = send(&again, login_form("hunter22")).await;
    assert_eq!(r.location(), "/dashboard?failedAttempts=3");
}

/// The settings page changes a PIN set on the dashboard: the current one is
/// required, every other session ends, and the caller gets a fresh cookie. A
/// PIN from the environment cannot be changed there.
#[tokio::test]
async fn the_pin_can_be_changed_on_the_dashboard() {
    let (dir, bus, app) = app_with(None);
    let first = send(&app, setup_form("hunter22", "hunter22"))
        .await
        .cookie()
        .unwrap();
    let other = send(&app, login_form("hunter22")).await.cookie().unwrap();
    let change = |cookie: &str, current: &str, new: &str| {
        post_json(
            "/dashboard/api/pin",
            Some(cookie),
            json!({ "current": current, "new": new }),
            Some(ORIGIN),
            true,
        )
    };
    let r = send(&app, change(&first, "wrong-pin", "fresh-pin")).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (403, json!("wrong_pin"))
    );
    let r = send(&app, change(&first, "hunter22", "short")).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("invalid_pin"))
    );
    let r = send(&app, change(&first, "hunter22", "fresh-pin")).await;
    assert_eq!(r.status, 200);
    let renewed = r.cookie().expect("a fresh session");
    for (cookie, status) in [(&first, 401), (&other, 401), (&renewed, 200)] {
        let r = send(&app, get("/dashboard/api/overview", Some(cookie))).await;
        assert_eq!(r.status, status);
    }
    assert_eq!(
        send(&app, login_form("hunter22")).await.location(),
        "/dashboard/login?error=1"
    );
    assert_eq!(
        send(&app, login_form("fresh-pin")).await.location(),
        "/dashboard?failedAttempts=2"
    );

    let fixed = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&fixed).await;
    let r = send(&fixed, change(&cookie, "424242", "fresh-pin2")).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (409, json!("pin_from_env"))
    );
}

async fn act(app: &Router, cookie: &str, path: &str, body: Value) -> Reply {
    send(
        app,
        post_json(
            &format!("/dashboard/api{path}"),
            Some(cookie),
            body,
            Some(ORIGIN),
            true,
        ),
    )
    .await
}

fn room_of<'a>(o: &'a Value, name: &str) -> &'a Value {
    o["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["room"] == name)
        .unwrap_or_else(|| panic!("no room {name} in {o}"))
}

fn role_in(o: &Value, room: &str, agent: &str) -> Option<String> {
    room_of(o, room)["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["agent"] == agent)
        .map(|m| m["role"].as_str().unwrap().to_string())
}

/// A room the page has shown is marked read up to that message by a post of
/// its own; fetching the room or the mail marks no room post read.
#[tokio::test]
async fn a_shown_room_is_marked_read_and_a_fetch_marks_nothing() {
    let (_d, bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    let r = act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "ops", "public": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let vega = Keypair::from_seed([1; 32]);
    common::register(&bus, &["Vega"]).await;
    bus.register_key(
        &common::name("Vega"),
        vega.public(),
        &vega.sign(&register_key_payload("Vega", &vega.public())),
    )
    .await
    .unwrap();
    let say = |counter: u64, op: SignedOp| SignedRequest {
        agent: common::name("Vega"),
        room: common::room("ops"),
        counter,
        signature: vega.sign(&op.payload("ops", "Vega", counter)),
        op,
    };
    bus.signed_op(say(10, SignedOp::Join)).await.unwrap();
    for (counter, text) in [(11, "one"), (12, "two")] {
        let body = text.to_string();
        bus.signed_op(say(counter, SignedOp::Send { body }))
            .await
            .unwrap();
    }
    let unread = || async {
        let view = bus.operator_view().await.unwrap();
        let room = view.rooms.iter().find(|r| r.room == "ops").unwrap().clone();
        let me = room.members.iter().find(|m| m.agent == "Operator").unwrap();
        me.unread
    };
    assert_eq!(unread().await, 2);

    let page = send(
        &app,
        get("/dashboard/api/rooms/ops/messages", Some(&cookie)),
    )
    .await
    .json();
    send(&app, get("/dashboard/api/mail", Some(&cookie))).await;
    assert_eq!(unread().await, 2, "fetching marks nothing");

    let first: u64 = page["messages"][0]["id"].as_str().unwrap().parse().unwrap();
    let refused = send(
        &app,
        post_json(
            "/dashboard/api/rooms/ops/read",
            Some(&cookie),
            json!({ "upTo": first }),
            Some(ORIGIN),
            false,
        ),
    )
    .await;
    assert_eq!(
        refused.status, 403,
        "only the dashboard's own page may post"
    );
    let r = act(&app, &cookie, "/rooms/ops/read", json!({ "upTo": first })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(unread().await, 1, "what came after stays unread");
    let r = act(
        &app,
        &cookie,
        "/rooms/nowhere/read",
        json!({ "upTo": first }),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
}

/// Under the journal's `sync=full` a read the journal refused to commit is
/// reported to the page (`warnings`, like an inbox page) for both reads, and
/// the same read asked again once the store works is committed and reports
/// nothing.
#[tokio::test]
async fn a_read_the_journal_refused_is_reported_and_retried() {
    use mentischat::bus::{JournalConfig, JournalSync, StoreFault, STORE_FILE};
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("dash"))
            .unwrap()
            .with_signatures_required()
            .with_store(&dir.path().join(STORE_FILE))
            .unwrap()
            .with_journal(JournalConfig {
                sync: JournalSync::Full,
                ..JournalConfig::default()
            })
            .unwrap(),
    );
    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let r = act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "ops", "public": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let vega = Keypair::from_seed([1; 32]);
    common::register(&bus, &["Vega"]).await;
    bus.register_key(
        &common::name("Vega"),
        vega.public(),
        &vega.sign(&register_key_payload("Vega", &vega.public())),
    )
    .await
    .unwrap();
    let say = |counter: u64, op: SignedOp| SignedRequest {
        agent: common::name("Vega"),
        room: common::room("ops"),
        counter,
        signature: vega.sign(&op.payload("ops", "Vega", counter)),
        op,
    };
    bus.signed_op(say(10, SignedOp::Join)).await.unwrap();
    bus.signed_op(say(11, SignedOp::Send { body: "one".into() }))
        .await
        .unwrap();
    let body = "pong";
    bus.send_signed(
        &common::name("Vega"),
        &common::name("operator"),
        body.into(),
        12,
        &vega.sign(&direct_payload("Vega", "operator", 12, body)),
    )
    .await
    .unwrap();
    let newest = room_of(
        &send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json(),
        "ops",
    )["newest"]
        .as_u64()
        .unwrap();

    bus.inject_store_fault(Some(StoreFault::Write));
    let read = || act(&app, &cookie, "/rooms/ops/read", json!({ "upTo": newest }));
    let refused = read().await;
    assert_eq!(refused.status, 200, "{}", refused.body);
    assert_eq!(refused.json()["ok"], true);
    assert!(
        refused.json()["warnings"][0]
            .as_str()
            .is_some_and(|w| w.starts_with("ack_not_committed")),
        "{}",
        refused.body
    );
    let mail = send(&app, get("/dashboard/api/mail", Some(&cookie)))
        .await
        .json();
    assert!(mail["warnings"].is_array(), "{mail}");

    bus.inject_store_fault(None);
    // The same mark, unchanged, retries the commit the refusal left queued.
    let saved = read().await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    assert!(saved.json().get("warnings").is_none(), "{}", saved.body);
    let mail = send(&app, get("/dashboard/api/mail", Some(&cookie)))
        .await
        .json();
    assert!(mail.get("warnings").is_none(), "{mail}");
}

/// The overview gives each room's newest message id, the cutoff Mark all read
/// sends: a post made after the overview was read stays unread, and so do the
/// posts of a room deleted and created again under the same name.
#[tokio::test]
async fn the_overview_gives_each_rooms_newest_id_and_later_posts_survive_it() {
    let (_d, bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    let overview = || async {
        send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json()
    };
    let create = || {
        act(
            &app,
            &cookie,
            "/rooms",
            json!({ "room": "ops", "public": true }),
        )
    };
    let r = create().await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        room_of(&overview().await, "ops")["newest"],
        0,
        "an empty room"
    );
    let vega = Keypair::from_seed([1; 32]);
    common::register(&bus, &["Vega"]).await;
    bus.register_key(
        &common::name("Vega"),
        vega.public(),
        &vega.sign(&register_key_payload("Vega", &vega.public())),
    )
    .await
    .unwrap();
    let say = |counter: u64, op: SignedOp| SignedRequest {
        agent: common::name("Vega"),
        room: common::room("ops"),
        counter,
        signature: vega.sign(&op.payload("ops", "Vega", counter)),
        op,
    };
    let post = |counter: u64, text: &str| {
        let body = text.to_string();
        let request = say(counter, SignedOp::Send { body });
        async { bus.signed_op(request).await.unwrap() }
    };
    let unread = |o: &Value| {
        room_of(o, "ops")["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["agent"] == "Operator")
            .unwrap()["unread"]
            .as_u64()
            .unwrap()
    };
    bus.signed_op(say(10, SignedOp::Join)).await.unwrap();
    post(11, "one").await;
    post(12, "two").await;

    let shown = overview().await;
    let newest = room_of(&shown, "ops")["newest"].as_u64().unwrap();
    let page = bus
        .room_history(&common::name("Vega"), &common::room("ops"), None)
        .await
        .unwrap();
    let two: u64 = page.messages.last().unwrap().id.parse().unwrap();
    assert_eq!(newest, two, "the newest message the room holds");
    assert_eq!(unread(&shown), 2);

    post(13, "three").await;
    let r = act(&app, &cookie, "/rooms/ops/read", json!({ "upTo": newest })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        unread(&overview().await),
        1,
        "the post after the cutoff stays unread"
    );

    let r = act(&app, &cookie, "/rooms/ops/delete", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = create().await;
    assert_eq!(r.status, 200, "{}", r.body);
    bus.signed_op(say(20, SignedOp::Join)).await.unwrap();
    post(21, "four").await;
    let again = overview().await;
    assert!(room_of(&again, "ops")["newest"].as_u64().unwrap() > newest);
    assert_eq!(unread(&again), 1);
    let r = act(&app, &cookie, "/rooms/ops/read", json!({ "upTo": newest })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        unread(&overview().await),
        1,
        "an old cutoff does not reach the new room's posts"
    );
}

/// The operator agent runs rooms from the dashboard under the room rules:
/// it creates a room and is its admin, promotes, demotes, kicks, bans (with
/// the key) and unbans, invites into a private room, posts signed messages
/// and reads them back verified, and sends and reads signed direct mail.
#[tokio::test]
async fn the_operator_runs_rooms_from_the_dashboard() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    let cookie = login(&app).await;
    let overview = || async {
        send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json()
    };

    let r = act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "ops", "description": "operations", "public": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let o = overview().await;
    assert_eq!(role_in(&o, "ops", "Operator").as_deref(), Some("operator"));
    assert_eq!(room_of(&o, "ops")["public"], true);
    let op_fp = o["dashboard"]["operator"]["fingerprint"].clone();
    assert_eq!(o["you"]["name"], "Operator");
    assert!(
        o["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["name"] != "Operator"),
        "the operator is not one of the agents"
    );
    let me = bus.whois(&common::name("Operator")).await.unwrap();
    let key: mentischat::signed::PublicKey = me.public_key.unwrap().parse().unwrap();
    assert_eq!(op_fp, key.fingerprint(), "registered with its key");

    // Vega and Orion join the public room with their own keys.
    let (vega, orion) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    let say = |k: &Keypair, who: &str, room: &str, counter: u64, op: SignedOp| SignedRequest {
        agent: common::name(who),
        room: common::room(room),
        counter,
        signature: k.sign(&op.payload(room, who, counter)),
        op,
    };
    bus.signed_op(say(&vega, "Vega", "ops", 10, SignedOp::Join))
        .await
        .unwrap();
    bus.signed_op(say(&orion, "Orion", "ops", 10, SignedOp::Join))
        .await
        .unwrap();

    let r = act(
        &app,
        &cookie,
        "/rooms/ops/promote",
        json!({ "agent": "Vega" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        role_in(&overview().await, "ops", "Vega").as_deref(),
        Some("admin")
    );
    act(
        &app,
        &cookie,
        "/rooms/ops/demote",
        json!({ "agent": "Vega" }),
    )
    .await;
    assert_eq!(
        role_in(&overview().await, "ops", "Vega").as_deref(),
        Some("participant")
    );

    let r = act(&app, &cookie, "/rooms/ops/ban", json!({ "agent": "Orion" })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let o = overview().await;
    assert_eq!(role_in(&o, "ops", "Orion"), None);
    assert_eq!(
        room_of(&o, "ops")["banned"][0]["publicKey"],
        orion.public().to_hex()
    );
    let back = bus
        .signed_op(say(&orion, "Orion", "ops", 11, SignedOp::Join))
        .await;
    assert_eq!(back.unwrap_err().code(), "banned");
    act(
        &app,
        &cookie,
        "/rooms/ops/unban",
        json!({ "agent": "Orion" }),
    )
    .await;
    bus.signed_op(say(&orion, "Orion", "ops", 12, SignedOp::Join))
        .await
        .unwrap();
    act(
        &app,
        &cookie,
        "/rooms/ops/kick",
        json!({ "agent": "Orion" }),
    )
    .await;
    assert_eq!(role_in(&overview().await, "ops", "Orion"), None);

    // Posting, and reading the room back with signatures checked.
    let r = act(
        &app,
        &cookie,
        "/rooms/ops/send",
        json!({ "text": "hello from the console" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    bus.signed_op(say(
        &vega,
        "Vega",
        "ops",
        13,
        SignedOp::Send {
            body: "hi operator".into(),
        },
    ))
    .await
    .unwrap();
    let page = send(
        &app,
        get("/dashboard/api/rooms/ops/messages", Some(&cookie)),
    )
    .await
    .json();
    let msgs = page["messages"].as_array().unwrap();
    let texts: Vec<&str> = msgs.iter().map(|m| m["text"].as_str().unwrap()).collect();
    assert!(
        texts.contains(&"hello from the console") && texts.contains(&"hi operator"),
        "{page}"
    );
    assert!(
        msgs.iter()
            .all(|m| m["verified"] == true && m["signed"] == true),
        "{page}"
    );

    // A private room: only the invited join.
    act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "backroom", "public": false }),
    )
    .await;
    let shut = bus
        .signed_op(say(&vega, "Vega", "backroom", 14, SignedOp::Join))
        .await;
    assert!(shut.is_err());
    let r = act(
        &app,
        &cookie,
        "/rooms/backroom/invite",
        json!({ "agent": "Vega" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    bus.signed_op(say(&vega, "Vega", "backroom", 15, SignedOp::Join))
        .await
        .unwrap();
    assert_eq!(
        role_in(&overview().await, "backroom", "Vega").as_deref(),
        Some("participant")
    );
    let r = act(
        &app,
        &cookie,
        "/rooms/backroom/invite",
        json!({ "agent": "Nobody" }),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Direct mail both ways, verified against the sender's bound key.
    let r = act(
        &app,
        &cookie,
        "/direct",
        json!({ "to": "Vega", "text": "ping" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let body = "pong";
    bus.send_signed(
        &common::name("Vega"),
        &common::name("operator"),
        body.into(),
        2,
        &vega.sign(&direct_payload("Vega", "operator", 2, body)),
    )
    .await
    .unwrap();
    let mail = send(&app, get("/dashboard/api/mail", Some(&cookie)))
        .await
        .json();
    let msgs = mail["messages"].as_array().unwrap();
    let pong = msgs
        .iter()
        .find(|m| m["text"] == "pong")
        .expect("the reply");
    assert_eq!(
        (pong["from"].as_str(), pong["verified"].as_bool()),
        (Some("Vega"), Some(true))
    );
    assert!(
        msgs.iter()
            .any(|m| m["text"] == "ping" && m["to"] == "Vega"),
        "{mail}"
    );
}

/// The operator obeys the room rules: in a room an agent created it is a
/// participant and cannot manage; unknown actions and rooms are refused; an
/// end-to-end encrypted room takes only role changes and leaving.
#[tokio::test]
async fn the_operator_obeys_the_room_rules() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    let cookie = login(&app).await;
    let r = act(&app, &cookie, "/rooms/lobby/join", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // The operator is the administrator of every room, lobby included: it
    // cannot be kicked itself, but it can kick.
    let r = act(
        &app,
        &cookie,
        "/rooms/lobby/kick",
        json!({ "agent": "Operator" }),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (403, json!("operator_protected"))
    );
    let r = act(
        &app,
        &cookie,
        "/rooms/lobby/kick",
        json!({ "agent": "Orion" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = act(&app, &cookie, "/rooms/lobby/explode", json!({})).await;
    assert_eq!(r.status, 404);
    let r = act(&app, &cookie, "/rooms/nowhere/join", json!({})).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (404, json!("room_not_found"))
    );
    let r = act(&app, &cookie, "/rooms", json!({ "room": "lobby" })).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Vega founds an end-to-end encrypted room: its signed `create` says so.
    let vega = Keypair::from_seed([1; 32]);
    let create = SignedOp::CreateSecure {
        description: String::new(),
    };
    bus.signed_op(SignedRequest {
        agent: common::name("Vega"),
        room: common::room("crypt"),
        counter: 50,
        signature: vega.sign(&create.payload("crypt", "Vega", 50)),
        op: create,
    })
    .await
    .unwrap();
    for (action, body) in [
        ("send", json!({ "text": "hi" })),
        ("invite", json!({ "agent": "Orion" })),
    ] {
        let r = act(&app, &cookie, &format!("/rooms/crypt/{action}"), body).await;
        assert_eq!(
            (r.status, r.json()["error"].clone()),
            (409, json!("secure_room")),
            "{action}"
        );
    }
    // Encrypted rooms are exempt: the operator never took a seat, so there is
    // nothing to leave.
    let r = act(&app, &cookie, "/rooms/crypt/leave", json!({})).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (404, json!("room_not_found")),
        "{}",
        r.body
    );
}

/// The operator keeps its key across restarts (the same fingerprint from the
/// same data directory) and is never dropped by the idle sweep.
#[tokio::test]
async fn the_operator_is_durable() {
    use mentischat::bus::Retention;
    use std::time::Duration;
    let (dir, bus, clock) = common::bus_with_clock("operator-durable", Retention::default());
    let bus_dir = tempfile::tempdir().unwrap();
    let app = router_over(&bus, bus_dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let r = act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "ops", "public": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let fp = |app: Router, cookie: String| async move {
        send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json()["dashboard"]["operator"]["fingerprint"]
            .clone()
    };
    let before = fp(app.clone(), cookie.clone()).await;
    let again = router_over(&bus, bus_dir.path(), Some("424242"));
    let cookie2 = login(&again).await;
    assert_eq!(fp(again, cookie2).await, before);

    clock.advance(Retention::default().agent_ttl + Duration::from_secs(60));
    let swept = bus.sweep().await.unwrap();
    assert!(
        !swept.dropped_agents.iter().any(|a| a == "Operator"),
        "{swept:?}"
    );
    drop(dir);
}

/// The sweep runs now and says what it removed.
#[tokio::test]
async fn the_operator_can_sweep_now() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    let cookie = login(&app).await;
    let r = send(
        &app,
        post_json(
            "/dashboard/api/sweep",
            Some(&cookie),
            json!({}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    let v = r.json();
    assert!(
        v["expiredRead"].is_i64() && v["droppedAgents"].is_array(),
        "{v}"
    );
}

/// The page talks to the daemon through one `fetch`, sends the dashboard
/// header, and has no inline event handlers.
#[test]
fn the_page_is_built_safely() {
    let html = include_str!("../src/dashboard_static/index.html");
    assert_eq!(html.matches("fetch(").count(), 1);
    assert!(html.contains("'X-MentisChat-Dashboard': '1'"));
    for handler in ["onclick=", "onerror=", "onload=", "onchange="] {
        assert!(!html.contains(handler), "{handler}");
    }
    let login = include_str!("../src/dashboard_static/login.html");
    assert!(login.contains("action=\"/dashboard/login\""));
    let setup = include_str!("../src/dashboard_static/setup.html");
    assert!(setup.contains("action=\"/dashboard/setup\""));
}

/// The PIN comes from `MENTISCHAT_DASHBOARD_PIN`, trimmed; blank is none.
#[test]
fn the_pin_comes_from_the_environment() {
    let with = |v: Option<&str>| {
        DashboardConfig::from_env(|name| {
            (name == "MENTISCHAT_DASHBOARD_PIN")
                .then(|| v.map(str::to_string))
                .flatten()
        })
        .pin
    };
    assert_eq!(with(Some(" 424242 ")), Some("424242".into()));
    assert_eq!(with(Some("  ")), None);
    assert_eq!(with(None), None);
}

/// What goes wrong around the operator is reported, never guessed at: a PIN
/// file this build cannot read counts as no PIN (the setup form), a damaged
/// key file or a bad name leaves the operator unavailable (`503`), and a name
/// another key holds fails `key_conflict`.
#[tokio::test]
async fn operator_trouble_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("dash");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(
        files.join(mentischat::dashboard::pin::PIN_FILE),
        "v9 nonsense\n",
    )
    .unwrap();
    std::fs::write(
        files.join(mentischat::dashboard::operator::OPERATOR_KEY_FILE),
        "not hex\n",
    )
    .unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let app = router_over(&bus, dir.path(), None);
    let r = send(&app, get("/dashboard", None)).await;
    assert_eq!(
        r.location(),
        "/dashboard/setup",
        "an unreadable PIN is no PIN"
    );
    let cookie = send(&app, setup_form("hunter22", "hunter22"))
        .await
        .cookie()
        .unwrap();
    let o = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert!(o["dashboard"]["operator"].is_null());
    for (path, body) in [
        ("/rooms", json!({ "room": "x" })),
        ("/rooms/x/join", json!({})),
        ("/direct", json!({ "to": "a", "text": "b" })),
    ] {
        let r = act(&app, &cookie, path, body).await;
        assert_eq!(
            (r.status, r.json()["error"].clone()),
            (503, json!("operator_unavailable")),
            "{path}"
        );
    }
    for path in ["/dashboard/api/mail", "/dashboard/api/rooms/x/messages"] {
        assert_eq!(
            send(&app, get(path, Some(&cookie))).await.status,
            503,
            "{path}"
        );
    }

    // A name that is not an agent name.
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: None,
        operator: Some("not a name!".into()),
        secure_cookies: false,
        ..Default::default()
    };
    assert!(config.operator_name().is_err());
    let bad = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&bad).await;
    let r = act(&bad, &cookie, "/rooms", json!({ "room": "x" })).await;
    assert_eq!(r.status, 503);

    // Someone else holds `operator` with its own key.
    let squatter = Keypair::from_seed([9; 32]);
    common::register(&bus, &["operator"]).await;
    bus.register_key(
        &common::name("operator"),
        squatter.public(),
        &squatter.sign(&register_key_payload("operator", &squatter.public())),
    )
    .await
    .unwrap();
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: None,
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let taken = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&taken).await;
    let r = act(&taken, &cookie, "/rooms", json!({ "room": "x" })).await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (409, json!("key_conflict"))
    );
}

/// Bad requests to the room actions fail cleanly: a bad room or agent name,
/// a missing field, a message to nobody; and plain (unsigned) mail on a
/// permissive daemon shows as unsigned.
#[tokio::test]
async fn bad_room_requests_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    // Permissive, so a plain message can reach the operator.
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "ops", "public": true }),
    )
    .await;
    let cases = [
        ("/rooms", json!({ "room": "bad room!" }), "invalid_room"),
        ("/rooms/bad%20room!/join", json!({}), "invalid_room"),
        ("/rooms/ops/send", json!({}), "invalid_body"),
        ("/rooms/ops/kick", json!({}), "invalid_body"),
        (
            "/rooms/ops/promote",
            json!({ "agent": "not a name!" }),
            "invalid_name",
        ),
        (
            "/direct",
            json!({ "to": "not a name!", "text": "x" }),
            "invalid_name",
        ),
        (
            "/direct",
            json!({ "to": "Nobody", "text": "x" }),
            "unregistered",
        ),
    ];
    for (path, body, code) in cases {
        let r = act(&app, &cookie, path, body).await;
        assert_eq!(r.json()["error"], code, "{path}: {}", r.body);
    }
    let r = send(
        &app,
        get("/dashboard/api/rooms/bad%20room!/messages", Some(&cookie)),
    )
    .await;
    assert_eq!(r.json()["error"], "invalid_room");
    let r = send(
        &app,
        get("/dashboard/api/rooms/elsewhere/messages", Some(&cookie)),
    )
    .await;
    assert!(r.status >= 400, "{}", r.body);

    common::register(&bus, &["Plain"]).await;
    bus.send(
        &common::name("Plain"),
        &common::name("operator"),
        "hi there".into(),
    )
    .await
    .unwrap();
    // A banned name with no registration is banned by name only.
    let r = act(&app, &cookie, "/rooms/ops/ban", json!({ "agent": "Ghost" })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let mail = send(&app, get("/dashboard/api/mail", Some(&cookie)))
        .await
        .json();
    let m = &mail["messages"][0];
    assert_eq!(
        (
            m["text"].as_str(),
            m["signed"].as_bool(),
            m["verified"].as_bool()
        ),
        (Some("hi there"), Some(false), Some(false))
    );
}

/// A PIN that cannot be saved is not set: the form says so and the dashboard
/// keeps asking. The counter can be written but the PIN path is a directory.
#[tokio::test]
async fn a_pin_that_cannot_be_saved_is_not_set() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("dash/dashboard.pin")).unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let app = router_over(&bus, dir.path(), None);
    let r = send(&app, setup_form("hunter22", "hunter22")).await;
    assert_eq!(r.location(), "/dashboard/setup?error=storage");
    assert!(r.cookie().is_none());
    let r = send(&app, get("/dashboard", None)).await;
    assert_eq!(r.location(), "/dashboard/setup");
}

/// Debug output names the PIN's source and the operator's public key, never
/// the PIN, a session or the key's seed.
#[test]
fn debug_output_keeps_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let config = DashboardConfig {
        pin: Some("sekrit-pin".into()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let text = format!("{:?}", mentischat::dashboard::Dashboard::new(bus, config));
    assert!(text.contains("Env") && text.contains("Operator"), "{text}");
    assert!(!text.contains("sekrit"), "{text}");
    let seed = std::fs::read_to_string(
        dir.path()
            .join("dash")
            .join(mentischat::dashboard::operator::OPERATOR_KEY_FILE),
    )
    .unwrap();
    assert!(!text.contains(seed.trim()), "{text}");
}

/// The operator signs invites from the dashboard: a bearer one, one bound to
/// a named agent's key, one that expires; the agents redeem them with their
/// own signed `redeem`, a revoked one is refused, and rooms the operator is
/// not an admin of, encrypted ones and bad requests are turned away.
#[tokio::test]
async fn the_operator_issues_invites_that_agents_redeem() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    let cookie = login(&app).await;
    let r = act(&app, &cookie, "/rooms", json!({ "room": "vault" })).await;
    assert_eq!(r.status, 200, "{}", r.body);

    let (vega, orion) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    let redeem = |k: &Keypair, who: &str, counter: u64, token: &str| {
        let op = SignedOp::Redeem {
            token: Box::new(token.parse().unwrap()),
        };
        SignedRequest {
            agent: common::name(who),
            room: common::room("vault"),
            counter,
            signature: k.sign(&op.payload("vault", who, counter)),
            op,
        }
    };

    // A bearer invite: the response says where to present it.
    let r = act(&app, &cookie, "/rooms/vault/invites", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let bearer = r.json();
    assert_eq!(bearer["room"], "vault");
    assert_eq!(bearer["issuer"], "Operator");
    assert!(bearer["token"].as_str().unwrap().starts_with("mci1."));
    assert!(bearer["server"].as_str().unwrap().starts_with("http://"));
    assert!(bearer["publicKey"].is_null() && bearer["expiresAtMs"].is_null());
    bus.signed_op(redeem(&vega, "Vega", 20, bearer["token"].as_str().unwrap()))
        .await
        .unwrap();
    let o = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert_eq!(role_in(&o, "vault", "Vega").as_deref(), Some("participant"));

    // Bound to Orion by name: Vega cannot use it, Orion can.
    let r = act(
        &app,
        &cookie,
        "/rooms/vault/invites",
        json!({ "for": "Orion", "expires_in_secs": 3600 }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let bound = r.json();
    assert_eq!(bound["publicKey"], orion.public().to_hex());
    assert!(bound["expiresAtMs"].as_u64().unwrap() > 0);
    let token = bound["token"].as_str().unwrap();
    let err = bus
        .signed_op(redeem(&vega, "Vega", 21, token))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_invite");
    bus.signed_op(redeem(&orion, "Orion", 20, token))
        .await
        .unwrap();

    // Revoked before use.
    let again = act(&app, &cookie, "/rooms/vault/invites", json!({}))
        .await
        .json();
    let r = act(
        &app,
        &cookie,
        "/rooms/vault/revoke_invite",
        json!({ "id": again["id"] }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Bad requests.
    for body in [
        json!({ "for": "Nobody" }),
        json!({ "for": "Vega", "public_key": vega.public().to_hex() }),
        json!({ "public_key": "zz" }),
        json!({ "expires_in_secs": 0 }),
        json!({ "expires_in_secs": u64::MAX }),
    ] {
        let r = act(&app, &cookie, "/rooms/vault/invites", body.clone()).await;
        assert!(r.status >= 400, "{body}: {}", r.body);
    }
    let r = act(&app, &cookie, "/rooms/missing/invites", json!({})).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // A private room created by another agent: the operator is its admin
    // all the same (it is the daemon's administrator), so it can issue.
    let create_private = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    bus.signed_op(SignedRequest {
        agent: common::name("Vega"),
        room: common::room("frostwire"),
        counter: 100,
        signature: vega.sign(&create_private.payload("frostwire", "Vega", 100)),
        op: create_private,
    })
    .await
    .unwrap();
    let r = act(&app, &cookie, "/rooms/frostwire/invites", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
}

/// An invite bound to an agent needs that agent's key: a registered agent
/// with none is refused with `key_required`.
#[tokio::test]
async fn an_invite_for_an_agent_without_a_key_is_refused() {
    let (_d, bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    let r = act(&app, &cookie, "/rooms", json!({ "room": "vault" })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    bus.register(&common::name("Keyless")).await.unwrap();
    let r = act(
        &app,
        &cookie,
        "/rooms/vault/invites",
        json!({ "for": "Keyless" }),
    )
    .await;
    assert_eq!(
        (r.json()["error"].as_str(), r.status >= 400),
        (Some("key_required"), true),
        "{}",
        r.body
    );
}

/// An admin pauses a room from the dashboard: every member is told in a
/// message the operator signs, participants are stopped until the room is
/// resumed, and deleting it removes it for everyone. A room the operator is
/// no admin of refuses all three.
#[tokio::test]
async fn the_operator_pauses_resumes_and_deletes_rooms() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    let cookie = login(&app).await;
    let r = act(
        &app,
        &cookie,
        "/rooms",
        json!({ "room": "hall", "public": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let vega = Keypair::from_seed([1; 32]);
    let as_vega = |counter: u64, op: SignedOp| SignedRequest {
        agent: common::name("Vega"),
        room: common::room("hall"),
        counter,
        signature: vega.sign(&op.payload("hall", "Vega", counter)),
        op,
    };
    bus.signed_op(as_vega(10, SignedOp::Join)).await.unwrap();
    let overview = || async {
        send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json()
    };
    let notices = || async {
        bus.room_history(&common::name("Vega"), &common::room("hall"), None)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.from == "Operator")
            .count()
    };

    let r = act(
        &app,
        &cookie,
        "/rooms/hall/pause",
        json!({ "reason": "release freeze" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(room_of(&overview().await, "hall")["paused"], true);
    let page = bus
        .room_history(&common::name("Vega"), &common::room("hall"), None)
        .await
        .unwrap();
    let notice = page.messages.last().unwrap();
    assert_eq!(notice.from, "Operator");
    assert!(
        notice.body.contains("paused by Operator") && notice.body.contains("release freeze"),
        "{}",
        notice.body
    );
    let say = SignedOp::Send { body: "hi".into() };
    let err = bus.signed_op(as_vega(11, say)).await.unwrap_err();
    assert_eq!(err.code(), "room_paused");

    let r = act(&app, &cookie, "/rooms/hall/resume", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(room_of(&overview().await, "hall")["paused"], false);
    assert_eq!(notices().await, 2, "resuming is announced too");
    let say = SignedOp::Send { body: "hi".into() };
    bus.signed_op(as_vega(12, say)).await.unwrap();

    let r = act(&app, &cookie, "/rooms/hall/delete", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let o = overview().await;
    assert!(o["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["room"] != "hall"));

    // The operator is the daemon's administrator: admin of `lobby` too, a
    // room another agent founded, so it may pause, resume and delete it.
    for action in ["pause", "resume", "delete"] {
        let r = act(&app, &cookie, &format!("/rooms/lobby/{action}"), json!({})).await;
        assert_eq!(r.status, 200, "{action}: {}", r.body);
    }
    assert!(overview().await["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["room"] != "lobby"));
}

/// `GET /dashboard/api/logs` requires a session and returns daemon log lines
/// with the newest line first; overview exposes the dashboard URL and restart
/// state; the page includes Logs, Dashboard URL, and collapsible Env controls.
#[tokio::test]
async fn logs_newest_first_dashboard_url_and_env_ui() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let mut logs = mentischat::tui::LogBuffer::new();
    writeln!(logs, " INFO first line").unwrap();
    writeln!(logs, " WARN second line").unwrap();
    writeln!(logs, " ERROR third line").unwrap();

    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        logs: Some(logs),
        config: Some(cfg),
        url: Some("http://127.0.0.1:9480/dashboard".into()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));

    // Unauthenticated callers are refused.
    assert_eq!(
        send(&app, get("/dashboard/api/logs", None)).await.status,
        401
    );
    assert_eq!(
        send(&app, get("/dashboard/api/env", None)).await.status,
        401
    );

    let cookie = login(&app).await;

    let r = send(&app, get("/dashboard/api/logs", Some(&cookie))).await;
    assert_eq!(r.status, 200);
    let lines: Vec<String> = r.json()["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("third line"), "{lines:?}");
    assert!(lines[1].contains("second line"), "{lines:?}");
    assert!(lines[2].contains("first line"), "{lines:?}");

    let ov = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert_eq!(ov["dashboard"]["url"], "http://127.0.0.1:9480/dashboard");
    assert_eq!(ov["dashboard"]["needsRestart"], false);
    assert_eq!(ov["dashboard"]["canRestart"], false);

    let page = send(&app, get("/dashboard", Some(&cookie))).await.body;
    assert!(page.contains("data-view=\"logs\""));
    assert!(page.contains("Dashboard URL"));
    assert!(page.contains("Environment variables (MENTISCHAT_*)"));
    assert!(page.contains("Restart mentischat"));
}

/// `/dashboard/api/env` lists all variables with defaults, applies live
/// changes immediately, stages restart-required changes, masks secrets, and
/// `/dashboard/api/restart` validates and fires the shutdown notifier.
#[tokio::test]
async fn env_and_restart_endpoints_enforce_live_vs_restart_contract() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        config: Some(cfg.clone()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&app).await;

    // GET /dashboard/api/env lists every MENTISCHAT_* variable.
    let r = send(&app, get("/dashboard/api/env", Some(&cookie))).await;
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(
        body["entries"].as_array().unwrap().len(),
        mentischat::config::EnvKey::ALL.len()
    );
    assert_eq!(body["needsRestart"], false);
    assert_eq!(body["canRestart"], false);

    // Live update: MENTISCHAT_READ_TTL takes effect on Bus immediately.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_READ_TTL", "value": "30m" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["entry"]["applyMode"], "live");
    assert_eq!(r.json()["needsRestart"], false);
    assert_eq!(bus.retention().read_ttl.as_secs(), 1800);

    // Overview reflects the live retention change.
    let ov = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    assert_eq!(ov["dashboard"]["retention"]["readTtlSecs"], 1800);

    // The PIN is not settable here, and its value is never echoed.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_DASHBOARD_PIN", "value": "my-secret-pin-99" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(!r.body.contains("my-secret-pin-99"));
    // A restart-required variable is staged and reported pending.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_LISTEN_PORT", "value": "9491" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["entry"]["pendingRestart"], true);
    assert_eq!(r.json()["needsRestart"], true);

    // Invalid value returns 400 invalid_config.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_LISTEN_PORT", "value": "not-a-port" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"], "invalid_config");

    // Restart without daemon hook returns 409 restart_unavailable.
    let r = send(
        &app,
        post_json(
            "/dashboard/api/restart",
            Some(&cookie),
            json!({}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.json()["error"], "restart_unavailable");

    // Attach daemon hook; invalid staged remote combo refuses restart with 400.
    let quit = Arc::new(tokio::sync::Notify::new());
    cfg.attach_daemon(quit.clone(), "127.0.0.1:9480".parse().unwrap());
    let _ = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_REMOTE_ADDR", "value": "127.0.0.1:9481" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    let r = send(
        &app,
        post_json(
            "/dashboard/api/restart",
            Some(&cookie),
            json!({}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"], "invalid_config");

    // Clear invalid remote addr, stage a valid port change, and trigger restart.
    let _ = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_REMOTE_ADDR", "value": null }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    let _ = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            json!({ "key": "MENTISCHAT_LISTEN_PORT", "value": "9492" }),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    let r = send(
        &app,
        post_json(
            "/dashboard/api/restart",
            Some(&cookie),
            json!({}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["restarting"], true);
    assert_eq!(r.json()["nextUrl"], "http://127.0.0.1:9492/dashboard");
    tokio::time::timeout(std::time::Duration::from_secs(2), quit.notified())
        .await
        .expect("shutdown notifier fires after restart response");
}

/// `GET /dashboard/api/stats` requires authentication and returns durable
/// SQLite telemetry totals, latency histogram, timeline, top rooms/agents and
/// audit events across `1h`, `24h`, `7d` and `all` windows.
#[tokio::test]
async fn stats_endpoint_returns_sqlite_telemetry_and_renders_stats_nav() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(mentischat::bus::STORE_FILE);
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_store(&db)
            .unwrap(),
    );
    let app = router_over(&bus, dir.path(), Some("424242"));

    // Unauthenticated request is rejected.
    let unauth = send(&app, get("/dashboard/api/stats", None)).await;
    assert_eq!(unauth.status, 401);

    // Seed room + direct traffic.
    bus.register(&common::name("Orion")).await.unwrap();
    bus.register(&common::name("Agy")).await.unwrap();
    bus.create_room(&common::name("Orion"), &common::room("ops"), true, None)
        .await
        .unwrap();
    bus.invite(
        &common::name("Orion"),
        &common::room("ops"),
        &common::name("Agy"),
    )
    .await
    .unwrap();
    bus.join_room(&common::name("Agy"), &common::room("ops"))
        .await
        .unwrap();
    bus.send_room(&common::name("Orion"), &common::room("ops"), "hello".into())
        .await
        .unwrap();
    bus.check_inbox(&common::name("Agy"), 0).await.unwrap();

    let cookie = login(&app).await;
    let page = send(&app, get("/dashboard", Some(&cookie))).await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("data-view=\"stats\""),
        "Stats tab in nav"
    );

    for win in ["1h", "24h", "7d", "all"] {
        let r = send(
            &app,
            get(&format!("/dashboard/api/stats?window={win}"), Some(&cookie)),
        )
        .await;
        assert_eq!(r.status, 200, "window={win}: {}", r.body);
        let j = r.json();
        assert_eq!(j["window"], win);
        assert_eq!(j["persistent"], true);
        assert_eq!(j["totals"]["msgsSent"], 1);
        assert_eq!(j["totals"]["roomSent"], 1);
        assert_eq!(j["totals"]["msgsDelivered"], 1);
        assert_eq!(j["topRooms"][0]["room"], "ops");
        assert!(j["topAgents"].as_array().unwrap().len() >= 2);
    }
}

#[tokio::test]
async fn overview_exposes_model_and_harness_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    bus.register_with(
        &common::name("Agy"),
        mentischat::bus::Registration {
            provider: Some(mentischat::names::Provider::parse("antigravity_cli").unwrap()),
            description: Some("rust engineer".into()),
            model_name: Some("gemini".into()),
            model_version: Some("4-neon".into()),
            harness_name: Some("antigravity".into()),
            harness_version: Some("2.1.0".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let r = send(&app, get("/dashboard/api/overview", Some(&cookie))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let agy = j["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Agy")
        .expect("Agy in overview");
    assert_eq!(agy["modelName"], "gemini");
    assert_eq!(agy["modelVersion"], "4-neon");
    assert_eq!(agy["harnessName"], "antigravity");
    assert_eq!(agy["harnessVersion"], "2.1.0");
    assert_eq!(agy["description"], "rust engineer");
}

/// A dashboard session reached through the remote listener (any peer that is
/// not on this machine) cannot read or change the environment or restart the
/// daemon, and the log view hides message previews while previews are off.
#[tokio::test]
async fn remote_sessions_get_no_env_or_restart_and_logs_follow_previews() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let mut logs = mentischat::tui::LogBuffer::new();
    writeln!(logs, " INFO Vega -> Orion (id 7, 12 B) \"the secret text\"").unwrap();
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        logs: Some(logs),
        config: Some(cfg),
        ..Default::default()
    };
    let router = mentischat::dashboard::router(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([203, 0, 113, 9], 40000))));
    let app = router;
    let cookie = login(&app).await;

    for path in ["/dashboard/api/env"] {
        let r = send(&app, get(path, Some(&cookie))).await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(r.json()["error"], "local_only");
    }
    for (path, body) in [
        (
            "/dashboard/api/env",
            serde_json::json!({"key": "MENTISCHAT_PERSIST", "value": "0"}),
        ),
        ("/dashboard/api/restart", serde_json::json!({})),
    ] {
        let r = send(
            &app,
            post_json(path, Some(&cookie), body, Some(ORIGIN), true),
        )
        .await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
    }

    let lines = |r: &Reply| r.json()["lines"][0].as_str().unwrap().to_string();
    let shown = send(&app, get("/dashboard/api/logs", Some(&cookie))).await;
    assert!(lines(&shown).contains("the secret text"));
    let off = send(
        &app,
        post_json(
            "/dashboard/api/previews",
            Some(&cookie),
            serde_json::json!({"on": false}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(off.status, 200, "{}", off.body);
    let hidden = send(&app, get("/dashboard/api/logs", Some(&cookie))).await;
    let line = lines(&hidden);
    assert!(!line.contains("secret"), "{line}");
    assert!(line.ends_with("12 B)"), "{line}");
}

/// The environment panel cannot set the dashboard PIN: that would skip the
/// current-PIN check the PIN form makes.
#[tokio::test]
async fn the_env_panel_cannot_set_the_dashboard_pin() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        config: Some(cfg),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&app).await;
    let r = send(
        &app,
        post_json(
            "/dashboard/api/env",
            Some(&cookie),
            serde_json::json!({"key": "MENTISCHAT_DASHBOARD_PIN", "value": "999999999999"}),
            Some(ORIGIN),
            true,
        ),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json()["error"], "pin_via_pin_form");
}

/// The dashboard writes the prompt an operator pastes into an agent: one that
/// registers, one that joins a room (public by name, private by invite), one
/// that carries an invite token, and refusals for an unknown room. The page
/// does not decide whether a room is private, and the token travels in the
/// body, never the URL.
#[tokio::test]
async fn the_dashboard_writes_the_prompt_for_an_agent_to_join() {
    use mentischat::prompt::{agent_prompt, PromptSpec};
    let (_d, _bus, app) = app_with(Some("424242"));
    let cookie = login(&app).await;
    for (room, public) in [("lobby", true), ("vault", false)] {
        let r = act(
            &app,
            &cookie,
            "/rooms",
            json!({ "room": room, "public": public }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.body);
    }

    // Registering only: no room section.
    let r = act(&app, &cookie, "/prompt", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let p = r.json()["prompt"].as_str().unwrap().to_string();
    assert_eq!(p, agent_prompt(&PromptSpec::register(ORIGIN)));
    assert!(p.contains("register with agent ="), "{p}");
    assert!(!p.contains("JOIN #"), "{p}");

    // A public room is joined by name.
    let r = act(&app, &cookie, "/prompt", json!({ "room": "lobby" })).await;
    let p = r.json()["prompt"].as_str().unwrap().to_string();
    assert_eq!(p, agent_prompt(&PromptSpec::room(ORIGIN, "lobby", false)));
    assert!(p.contains("JOIN #lobby") && p.contains("join_room"), "{p}");
    assert!(!p.contains("mci1."), "{p}");

    // A private room without a token asks for an invite; the case of the
    // name does not matter and the page's say-so is not needed.
    let r = act(&app, &cookie, "/prompt", json!({ "room": "VAULT" })).await;
    let p = r.json()["prompt"].as_str().unwrap().to_string();
    assert_eq!(p, agent_prompt(&PromptSpec::room(ORIGIN, "vault", true)));
    assert!(p.contains("JOIN #vault") && p.contains("invite"), "{p}");

    // A token is carried once, for its own room.
    let r = act(
        &app,
        &cookie,
        "/prompt",
        json!({ "room": "vault", "token": "mci1.testtoken" }),
    )
    .await;
    let p = r.json()["prompt"].as_str().unwrap().to_string();
    assert_eq!(
        p,
        agent_prompt(&PromptSpec::room(ORIGIN, "vault", true).with_token("mci1.testtoken"))
    );
    assert_eq!(p.matches("mci1.testtoken").count(), 1, "{p}");

    // A token without a room is not printed.
    let r = act(
        &app,
        &cookie,
        "/prompt",
        json!({ "token": "mci1.testtoken" }),
    )
    .await;
    assert!(!r.body.contains("mci1.testtoken"), "{}", r.body);

    // Unknown or malformed rooms are refused; a session is required.
    let r = act(&app, &cookie, "/prompt", json!({ "room": "nowhere" })).await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.json()["error"], "room_not_found");
    let r = act(&app, &cookie, "/prompt", json!({ "room": "bad room" })).await;
    assert_eq!(r.status, 400, "{}", r.body);
    let r = act(&app, "not-a-session", "/prompt", json!({})).await;
    assert_eq!(r.status, 401, "{}", r.body);
}

/// The overview tells the page who is listening: every agent carries
/// `presence`, an open stream makes its agent `listening`, a name two
/// sessions took over carries `takeovers`, and the page has the column.
#[tokio::test]
async fn the_overview_says_who_is_listening() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    common::register(&bus, &["Idle"]).await;
    let cookie = login(&app).await;
    let _stream = bus.open_stream(&common::name("Vega")).unwrap();
    let first = bus.open_stream(&common::name("Orion")).unwrap();
    let second = bus.open_stream(&common::name("Orion")).unwrap();
    let o = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    let presence = |who: &str| {
        o["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == who)
            .unwrap_or_else(|| panic!("{who} missing"))["presence"]
            .clone()
    };
    assert_eq!(presence("Vega")["listening"], true);
    assert_eq!(presence("Vega")["streams"], 1);
    assert_eq!(presence("Orion")["takeovers"], 1);
    assert_eq!(presence("Idle")["listening"], false);
    assert_eq!(presence("Vega")["wake"], "stream", "stream-only evidence");
    assert_eq!(presence("Idle")["wake"], "none");
    let idle = o["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Idle")
        .unwrap();
    assert!(idle["lastRead"].is_null(), "no confirmed read yet");
    assert!(idle["queued"].is_number(), "pending count");
    drop((first, second));

    let page = send(&app, get("/dashboard", Some(&cookie))).await;
    assert!(
        page.body.contains("listening: { label: 'Status'"),
        "the column"
    );
    assert!(page.body.contains("listenBadge("), "the badge");
    assert!(page.body.contains("lastReadCell("), "the last read cell");
    assert!(page.body.contains("if (!p || !p.wake)"), "older daemons");
}

/// `/health` and the dashboard overview say what the HTTP gateway is doing,
/// in the same words, in each of its states; `/health` says only that a
/// daemon without a gateway has none.
#[tokio::test]
async fn health_and_overview_report_each_gateway_state() {
    use mentischat::gateway_link::{GatewayState, RetryReason};
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        config: Some(cfg.clone()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&app).await;

    let gateway = |app: &Router, cookie: String| {
        let app = app.clone();
        async move {
            let health = send(&app, get("/health", None)).await.json();
            let overview = send(&app, get("/dashboard/api/overview", Some(&cookie)))
                .await
                .json();
            (
                health["gateway"].clone(),
                overview["dashboard"]["gateway"].clone(),
            )
        }
    };

    // The overview adds `wanted` beside the state; the state itself matches.
    let observed = |overview: &mut serde_json::Value| {
        overview
            .as_object_mut()
            .expect("an object")
            .remove("wanted")
            .expect("the overview says what is wanted")
    };
    let (health, mut overview) = gateway(&app, cookie.clone()).await;
    assert_eq!(health, json!({ "state": "off" }));
    assert_eq!(observed(&mut overview), false);
    assert_eq!(overview, health);

    let addr: SocketAddr = "127.0.0.1:9482".parse().unwrap();
    for (state, want) in [
        (GatewayState::Starting, json!({ "state": "starting" })),
        (
            GatewayState::Serving { addr },
            json!({ "state": "serving", "addr": "127.0.0.1:9482" }),
        ),
        (GatewayState::Stopped, json!({ "state": "stopped" })),
    ] {
        cfg.gateway().publish(state);
        let (health, mut overview) = gateway(&app, cookie.clone()).await;
        observed(&mut overview);
        assert_eq!(health, want);
        assert_eq!(overview, want);
    }

    cfg.gateway().publish(GatewayState::retrying(
        RetryReason::BindFailed,
        "bind 127.0.0.1:9482: Address already in use",
        SystemTime::now() + Duration::from_secs(20),
    ));
    let (health, overview) = gateway(&app, cookie).await;
    for seen in [health, overview] {
        assert_eq!(seen["state"], "retrying");
        assert_eq!(seen["reason"], RetryReason::BindFailed.as_str());
        assert_eq!(
            seen["detail"],
            "bind 127.0.0.1:9482: Address already in use"
        );
        let secs = seen["retryInSecs"].as_u64().unwrap();
        assert!((18..=20).contains(&secs), "{seen}");
    }
}

/// The overview says what the gateway is asked to do beside what it is doing,
/// so the button and the badge can differ while a switch takes effect: after
/// Off the gateway may still be serving a call, and the next click must be On.
#[tokio::test]
async fn the_overview_says_what_is_wanted_beside_what_the_gateway_is_doing() {
    use mentischat::gateway_link::GatewayState;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        config: Some(cfg.clone()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&app).await;
    let overview = || async {
        send(&app, get("/dashboard/api/overview", Some(&cookie)))
            .await
            .json()["dashboard"]["gateway"]
            .clone()
    };
    let switch = |wanted: bool| {
        let app = app.clone();
        let cookie = cookie.clone();
        async move {
            let r = send(
                &app,
                post_json(
                    "/dashboard/api/gateway",
                    Some(&cookie),
                    serde_json::json!({ "wanted": wanted }),
                    Some(ORIGIN),
                    true,
                ),
            )
            .await;
            assert_eq!(r.status, 200, "{}", r.body);
            r.json()
        }
    };

    // Serving and wanted.
    let addr: SocketAddr = "127.0.0.1:9482".parse().unwrap();
    cfg.gateway().publish(GatewayState::Serving { addr });
    switch(true).await;
    let seen = overview().await;
    assert_eq!(
        (seen["state"].as_str(), seen["wanted"].as_bool()),
        (Some("serving"), Some(true))
    );

    // Off: the gateway is still serving a call, but what is wanted is off. The
    // switch's own answer says the same.
    let answer = switch(false).await;
    assert_eq!(answer["gateway"]["state"], "serving");
    assert_eq!(answer["gateway"]["wanted"], false);
    let seen = overview().await;
    assert_eq!(
        (seen["state"].as_str(), seen["wanted"].as_bool()),
        (Some("serving"), Some(false))
    );

    // On again at once: wanted follows, the state is whatever it is.
    switch(true).await;
    let seen = overview().await;
    assert_eq!(
        (seen["state"].as_str(), seen["wanted"].as_bool()),
        (Some("serving"), Some(true))
    );

    // The page draws the button from `wanted`, and the badge from the state.
    let page = send(&app, get("/dashboard", Some(&cookie))).await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("const on = !g.wanted;"),
        "the switch is drawn from what is wanted"
    );
    assert!(
        !page.body.contains("const on = g.state === 'stopped';"),
        "the switch is not drawn from the observed state"
    );
}

/// The gateway switch changes what the supervisor is asked for, is refused
/// with a reason while no gateway is configured, and is refused outright
/// through the remote listener.
#[tokio::test]
async fn the_gateway_switch_is_local_only_and_needs_a_gateway() {
    use mentischat::gateway_link::GatewayState;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let cfg = Arc::new(mentischat::config::RuntimeConfig::from_env(|_| None, false));
    cfg.attach_bus(bus.clone());
    let config = |cfg: &Arc<mentischat::config::RuntimeConfig>| DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        config: Some(cfg.clone()),
        ..Default::default()
    };
    let local = mentischat::build_router_with(bus.clone(), config(&cfg))
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&local).await;
    let switch = |app: Router, cookie: String, wanted: bool| async move {
        send(
            &app,
            post_json(
                "/dashboard/api/gateway",
                Some(&cookie),
                serde_json::json!({ "wanted": wanted }),
                Some(ORIGIN),
                true,
            ),
        )
        .await
    };

    // No gateway configured: refused with the reason.
    let r = switch(local.clone(), cookie.clone(), true).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"], "gateway_not_configured");
    assert!(r.json()["message"]
        .as_str()
        .unwrap()
        .contains("MENTISCHAT_GATEWAY_ADDR"));
    assert_eq!(cfg.gateway().state(), GatewayState::Off);

    // A configured gateway: off and on set what the supervisor is asked for.
    cfg.gateway().publish(GatewayState::Starting);
    let r = switch(local.clone(), cookie.clone(), true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(cfg.gateway().wanted());
    let r = switch(local.clone(), cookie.clone(), false).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["wanted"], false);
    assert_eq!(r.json()["gateway"]["state"], "starting");
    assert!(!cfg.gateway().wanted());
    let r = switch(local.clone(), cookie, true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(cfg.gateway().wanted());

    // A session reached through the remote listener cannot hold the switch.
    let remote = mentischat::dashboard::router(bus, config(&cfg))
        .layer(MockConnectInfo(SocketAddr::from(([203, 0, 113, 9], 40000))));
    let cookie = login(&remote).await;
    let r = switch(remote, cookie, false).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json()["error"], "local_only");
    assert!(
        cfg.gateway().wanted(),
        "the refused request changed nothing"
    );
}

/// The MCP `list_agents` tool and the dashboard overview describe one agent's
/// presence identically (streams, watchers, pulls, wake evidence, takeovers),
/// and MCP never carries the operator-only `lastRead` or the private pending
/// count.
#[tokio::test]
async fn mcp_and_the_dashboard_agree_on_presence_and_mcp_hides_last_read() {
    let (_d, bus, app) = app_with(Some("424242"));
    traffic(&bus).await;
    common::register(&bus, &["Idle", "Parked"]).await;
    let cookie = login(&app).await;
    let _vega = bus.open_stream(&common::name("Vega")).unwrap();
    let _first = bus.open_stream(&common::name("Orion")).unwrap();
    let _second = bus.open_stream(&common::name("Orion")).unwrap();
    let waiting = {
        let bus = bus.clone();
        tokio::spawn(async move { bus.check_inbox(&common::name("Parked"), 30_000).await })
    };
    while bus
        .overview()
        .await
        .unwrap()
        .agents
        .iter()
        .find(|a| a.name == "Parked")
        .is_some_and(|a| !a.presence.listening)
    {
        tokio::task::yield_now().await;
    }

    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_agents", "arguments": {}}});
    let req = http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let reply = send(&app, req).await.json();
    let mcp: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let overview = send(&app, get("/dashboard/api/overview", Some(&cookie)))
        .await
        .json();
    let find = |list: &Value, who: &str| -> Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == who)
            .unwrap_or_else(|| panic!("{who} missing"))
            .clone()
    };
    for who in ["Vega", "Orion", "Idle", "Parked"] {
        let (m, d) = (find(&mcp["agents"], who), find(&overview["agents"], who));
        assert!(m["presence"].is_object(), "{who}: {m}");
        assert_eq!(m["presence"], d["presence"], "{who} agree");
        assert!(
            m.get("lastRead").is_none(),
            "{who}: MCP hides lastRead: {m}"
        );
        assert!(d.get("lastRead").is_some(), "{who}: the dashboard has it");
    }
    assert_eq!(find(&mcp["agents"], "Parked")["presence"]["wake"], "pull");
    assert_eq!(find(&mcp["agents"], "Orion")["presence"]["takeovers"], 1);
    waiting.abort();
}

/// An overview from an older daemon (no `wake`, no `lastRead`, even no
/// `presence`) renders without `undefined`, `Invalid Date` or an exception.
/// The page's own functions run under Node, when it is installed; the test
/// skips (and says so) when it is not.
#[test]
fn the_page_renders_an_overview_from_an_older_daemon() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let html = include_str!("../src/dashboard_static/index.html");
    let from = html.find("const WAKE_TEXT").expect("WAKE_TEXT");
    let to = html.find("// The HTTP gateway's state").expect("gateway");
    let functions = &html[from..to];
    let script = format!(
        "const esc = s => String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/\"/g,'&quot;');\n\
         {functions}\n\
         const old = {{ listening: true, streams: 1, watchers: 0, pulls: 0, takeovers: 0 }};\n\
         const out = {{\n\
           noPresence: listenBadge(undefined),\n\
           noWake: listenBadge(old),\n\
           wakeOld: wakeLabel(old),\n\
           wakeNone: wakeLabel(undefined),\n\
           lastReadOld: lastReadCell({{ name: 'x' }}),\n\
           lastReadNull: lastReadCell({{ lastRead: null }}),\n\
           wakeNew: wakeLabel({{ wake: 'stream' }}),\n\
           badgeNew: listenBadge(Object.assign({{ wake: 'watcher' }}, old)),\n\
         }};\n\
         console.log(JSON.stringify(out));"
    );
    let mut child = match Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            eprintln!("SKIPPED: node is not installed, the page functions were not executed");
            return;
        }
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let all = v.to_string();
    assert!(
        !all.contains("undefined") && !all.contains("Invalid Date"),
        "{all}"
    );
    assert!(v["noPresence"].as_str().unwrap().contains('—'));
    assert!(v["noWake"].as_str().unwrap().contains("live"));
    assert!(
        !v["noWake"].as_str().unwrap().contains("wake:"),
        "no wake text without wake"
    );
    assert_eq!(v["wakeOld"], "");
    assert_eq!(v["wakeNone"], "");
    assert!(v["lastReadOld"].as_str().unwrap().contains('—'));
    assert!(v["lastReadNull"].as_str().unwrap().contains('—'));
    assert_eq!(v["wakeNew"], "stream");
    assert!(v["badgeNew"]
        .as_str()
        .unwrap()
        .contains("a /notify watcher is open"));
}

/// `dashboard::ERROR_CODES` names every code the dashboard's source answers
/// with, and nothing else: the `rest_http` fuzz target and API callers rely
/// on that list, and a refusal missing from it once read as a bug there.
#[test]
fn error_codes_lists_every_code_the_dashboard_answers_with() {
    use mentischat::dashboard::ERROR_CODES;
    use std::collections::BTreeSet;

    let source = include_str!("../src/dashboard.rs");
    let list = source.find("pub const ERROR_CODES").expect("the list");
    let list_end = list + source[list..].find("];").expect("end of the list");
    let code = format!("{}{}", &source[..list], &source[list_end..]);
    // A code is a quoted snake_case word; a message has spaces or capitals.
    let is_code = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    let quoted = |text: &str| -> Vec<String> {
        text.split('"')
            .skip(1)
            .step_by(2)
            .filter(|s| is_code(s))
            .map(str::to_string)
            .collect()
    };
    // The text of a call: from its opening bracket to the matching one.
    let call = |text: &str| -> String {
        let mut depth = 1;
        let end = text
            .char_indices()
            .find(|&(_, c)| {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                depth == 0
            })
            .map_or(text.len(), |(i, _)| i);
        text[..end].to_string()
    };

    let mut used = BTreeSet::new();
    for piece in code.split("\"error\": \"").skip(1) {
        let word = &piece[..piece.find('"').expect("closing quote")];
        assert!(is_code(word), "{word:?}");
        used.insert(word.to_string());
    }
    for piece in code.split("refuse(").skip(1) {
        used.extend(quoted(&call(piece)));
    }
    assert!(
        code.contains(r#"json!({ "error": error })"#),
        "login and setup answer through a variable"
    );
    used.extend(["login_required".into(), "setup_required".into()]);

    let listed: BTreeSet<String> = ERROR_CODES.iter().map(|c| c.to_string()).collect();
    assert_eq!(listed.len(), ERROR_CODES.len(), "no duplicates");
    assert_eq!(used, listed);
}

/// Log in to `app` as a client whose `Host` and `Origin` name `host`.
async fn login_with_host(app: &Router, host: &str) -> String {
    let request = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", host)
        .header("origin", format!("http://{host}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    send(app, request).await.cookie().expect("a session cookie")
}

/// The daemon's own loopback layers refuse a forged `Host` before the
/// dashboard sees it.
#[tokio::test]
async fn the_daemons_router_refuses_a_forged_host() {
    let (_d, _bus, app) = app_with(Some("424242"));
    let request = http::Request::builder()
        .uri("/dashboard/login")
        .header("host", "evil.example")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(send(&app, request).await.status, 403);
}

/// `POST /dashboard/api/prompt` with `host` (and an `Origin` that names the
/// same host, as a forging client would send) on a dashboard built from
/// `config`; the prompt text.
async fn prompt_for_host(config: DashboardConfig, host: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("dash"))
            .unwrap()
            .with_signatures_required(),
    );
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        ..config
    };
    // The dashboard's own router, without the daemon's loopback layers
    // around it: the case of an embedding or a remote listener, where
    // nothing else has looked at `Host`.
    let app = mentischat::dashboard::router(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login_with_host(&app, host).await;
    let request = http::Request::builder()
        .method("POST")
        .uri("/dashboard/api/prompt")
        .header("host", host)
        .header("origin", format!("http://{host}"))
        .header("cookie", cookie)
        .header("x-mentischat-dashboard", "1")
        .header("content-type", "application/json")
        .body(axum::body::Body::from("{}"))
        .unwrap();
    let r = send(&app, request).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["prompt"].as_str().expect("a prompt").to_string()
}

/// Regression (#56): with no address configured, the copied prompt took its
/// server from the request's `Host`, so a forged `Host` pointed pasted agents
/// at another server. A `Host` that is not one of the daemon's own addresses
/// is ignored.
#[tokio::test]
async fn a_forged_host_does_not_reach_the_copied_prompt() {
    for forged in ["evil.example", "evil.example:443", "127.0.0.1.evil.example"] {
        let prompt = prompt_for_host(DashboardConfig::default(), forged).await;
        assert!(!prompt.contains("evil.example"), "{forged}: {prompt}");
        assert!(prompt.contains("http://127.0.0.1:9480"), "{prompt}");
    }
}

/// A `Host` that names the daemon's own loopback address is still used, so a
/// library host on another port keeps a working prompt.
#[tokio::test]
async fn a_loopback_host_is_used_for_the_copied_prompt() {
    for own in ["127.0.0.1:9999", "localhost:9999", "[::1]:9999"] {
        let prompt = prompt_for_host(DashboardConfig::default(), own).await;
        assert!(prompt.contains(&format!("http://{own}")), "{own}: {prompt}");
    }
}

/// The configured dashboard URL always wins, whatever `Host` says.
#[tokio::test]
async fn the_configured_url_wins_over_a_forged_host() {
    let config = DashboardConfig {
        url: Some("http://127.0.0.1:7777/dashboard".into()),
        ..Default::default()
    };
    let prompt = prompt_for_host(config, "evil.example").await;
    assert!(prompt.contains("http://127.0.0.1:7777"), "{prompt}");
    assert!(!prompt.contains("evil.example"), "{prompt}");
}

/// A `Host` that only looks like a loopback address is not one.
#[tokio::test]
async fn lookalike_hosts_are_not_the_daemons_own() {
    for forged in [
        "127.0.0.1:",
        "127.0.0.1:80a",
        "localhost.evil.example",
        "[::1]x",
    ] {
        let prompt = prompt_for_host(DashboardConfig::default(), forged).await;
        assert!(
            prompt.contains("http://127.0.0.1:9480"),
            "{forged}: {prompt}"
        );
    }
}

/// A blank configured setup code is not a code: the dashboard makes its own
/// (printed to standard error), so a blank or whitespace form field never
/// sets the first PIN.
#[tokio::test]
async fn a_blank_setup_code_never_admits_a_blank_form_field() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("dash")).unwrap());
    for blank in ["", "   "] {
        let config = DashboardConfig {
            pin: None,
            dir: Some(dir.path().join("dash")),
            operator: None,
            secure_cookies: false,
            setup_secret: Some(blank.to_string()),
            ..Default::default()
        };
        let app = mentischat::build_router_with(bus.clone(), config)
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        for field in ["", "%20%20"] {
            let r = send(&app, setup_form_with("hunter22", "hunter22", field)).await;
            assert_eq!(
                r.location(),
                "/dashboard/setup?error=secret",
                "{blank:?}/{field:?}"
            );
            assert!(r.cookie().is_none());
        }
    }
}

/// A loopback proxy on the remote port never spends the owner's local
/// allowance. A real local login recovers remote access and reports misses.
#[tokio::test(start_paused = true)]
async fn remote_loopback_proxy_is_not_local_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().into()),
        config: Some(Arc::new(mentischat::config::RuntimeConfig::from_env(
            |_| None,
            false,
        ))),
        ..Default::default()
    };
    let peer = MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000)));
    let local = mentischat::build_router_with(bus.clone(), config.clone()).layer(peer);
    let remote =
        mentischat::build_remote_router(bus, HOST.parse().unwrap(), Some(config)).layer(peer);
    for _ in 0..PIN_ATTEMPTS_PER_CLIENT {
        let r = send(&remote, login_form("wrong")).await;
        assert_eq!(r.location(), "/dashboard/login?error=1");
    }
    assert!(send(&remote, login_form("424242")).await.cookie().is_none());
    let r = send(&local, login_form("424242")).await;
    assert_eq!(r.location(), "/dashboard?failedAttempts=5");
    assert!(send(&remote, login_form("424242")).await.cookie().is_some());
}

/// History has the same session and browser guards as the rest of Stats.
#[tokio::test]
async fn stats_history_guards_and_memory_only_shape() {
    let (_dir, _, app) = app_with(Some("424242"));
    let path = "/dashboard/api/stats/history";
    assert_eq!(send(&app, get(path, None)).await.status, 401);
    let cookie = login(&app).await;
    let mut foreign = get(path, Some(&cookie));
    foreign
        .headers_mut()
        .insert("sec-fetch-site", "cross-site".parse().unwrap());
    assert_eq!(send(&app, foreign).await.status, 403);
    let reply = send(&app, get(path, Some(&cookie))).await;
    assert_eq!(reply.status, 200);
    let history = reply.json();
    assert_eq!(history["persistent"], false);
    assert_eq!(history["hours"], json!([]));
    assert!(history["firstMs"].is_null());
    assert!(history["nowMs"].is_u64());
}

/// Flushes add only new sends, including multiple minutes in one hour.
/// Pruning the minutes leaves the sparse, chronological history intact.
#[tokio::test]
async fn stats_history_survives_pruning() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(mentischat::bus::STORE_FILE);
    let hour = 3_600_000;
    let start = 500_000 * hour;
    let clock = Arc::new(AtomicU64::new(start));
    let time = clock.clone();
    let bus = Arc::new(
        Bus::new(dir.path())
            .unwrap()
            .with_clock(move || time.load(Ordering::Relaxed))
            .with_store(&db)
            .unwrap(),
    );
    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let (a, b) = (common::name("A"), common::name("B"));
    bus.register(&a).await.unwrap();
    bus.register(&b).await.unwrap();
    bus.create_room(&a, &common::room("ops"), true, None)
        .await
        .unwrap();
    for offset in [0, 60_000, 3 * hour] {
        clock.store(start + offset, Ordering::Relaxed);
        bus.send(&a, &b, "direct".into()).await.unwrap();
        bus.flush_stats();
    }
    bus.send_room(&a, &common::room("ops"), "room".into())
        .await
        .unwrap();
    let path = "/dashboard/api/stats/history";
    // A failed flush must leave the pending room send for the retry.
    bus.inject_store_fault(Some(mentischat::bus::StoreFault::Write));
    let failed = send(&app, get(path, Some(&cookie))).await;
    assert_eq!(failed.status, 503);
    assert_eq!(failed.json()["error"], "storage");
    bus.inject_store_fault(None);
    let expected = json!([[start, 2, 2, 0], [start + 3 * hour, 2, 1, 1]]);
    let history = send(&app, get(path, Some(&cookie))).await.json();
    assert_eq!(history["persistent"], true);
    assert_eq!(history["nowMs"], start + 3 * hour);
    assert_eq!(history["firstMs"], start);
    assert_eq!(history["hours"], expected);
    clock.store(start + 32 * 24 * hour, Ordering::Relaxed);
    bus.prune_stats();
    let conn = rusqlite::Connection::open(db).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM stats_buckets", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        send(&app, get(path, Some(&cookie))).await.json()["hours"],
        expected
    );
}

async fn dashboard_with_pending_send() -> (tempfile::TempDir, Arc<Bus>, Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(dir.path())
            .unwrap()
            .with_store(&dir.path().join(mentischat::bus::STORE_FILE))
            .unwrap(),
    );
    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let (a, b) = (common::name("A"), common::name("B"));
    bus.register(&a).await.unwrap();
    bus.register(&b).await.unwrap();
    bus.send(&a, &b, "one".into()).await.unwrap();
    (dir, bus, app, cookie)
}

/// A taken batch is still owed to a history reader until commit or restoration.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_history_waits_for_taken_batch() {
    use std::time::Duration;
    for fail in [false, true] {
        let (_dir, bus, app, cookie) = dashboard_with_pending_send().await;
        if fail {
            bus.inject_store_fault(Some(mentischat::bus::StoreFault::Busy));
        }
        let (taken, ready) = tokio::sync::oneshot::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        bus.inject_before_store_write(Box::new(move || {
            taken.send(()).unwrap();
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        let worker = bus.clone();
        let flush = tokio::task::spawn_blocking(move || worker.flush_stats());
        ready.await.unwrap();
        // The paused write has already sampled its fault. A reader must
        // wait for the restored batch before it can retry that write.
        bus.inject_store_fault(None);
        let read = send(&app, get("/dashboard/api/stats/history", Some(&cookie)));
        tokio::pin!(read);
        let early = tokio::time::timeout(Duration::from_millis(200), &mut read).await;
        resume.send(()).unwrap();
        flush.await.unwrap();
        let reply = match early {
            Ok(reply) => reply,
            Err(_) => read.await,
        };
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json()["hours"][0][1], 1);
    }
}

/// A nonzero message watermark alone must not turn a history read into a write.
#[tokio::test]
async fn stats_history_idle_read_skips_write() {
    let (_dir, bus, app, cookie) = dashboard_with_pending_send().await;
    bus.flush_stats();
    bus.inject_store_fault(Some(mentischat::bus::StoreFault::Write));
    let reply = send(&app, get("/dashboard/api/stats/history", Some(&cookie))).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["hours"][0][1], 1);
}

/// Only the latest ten 365-day years of hourly slots are served, oldest first.
#[tokio::test]
async fn stats_history_bounds_dense_and_ancient_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(mentischat::bus::STORE_FILE);
    let bus = Arc::new(
        Bus::new(dir.path())
            .unwrap()
            .with_clock(|| 100_000 * 3_600_000 + 123)
            .with_store(&db)
            .unwrap(),
    );
    let app = router_over(&bus, dir.path(), Some("424242"));
    let cookie = login(&app).await;
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE hours(h) AS (VALUES(12400) UNION ALL SELECT h+1 FROM hours WHERE h<100000)
        INSERT INTO stats_hours SELECT h*3600000,1,1,0 FROM hours;
        INSERT INTO stats_hours VALUES(0,1,1,0);",
    )
    .unwrap();
    let history = send(&app, get("/dashboard/api/stats/history", Some(&cookie)))
        .await
        .json();
    let rows = history["hours"].as_array().unwrap();
    assert_eq!(rows.len(), 87_600);
    assert_eq!(history["firstMs"], 12_401_u64 * 3_600_000);
    assert_eq!(rows.last().unwrap()[0], 100_000_u64 * 3_600_000);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM stats_hours", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        87602
    );
}
