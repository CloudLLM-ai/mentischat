//! The dashboard's look through the daemon's real router: the embedded theme,
//! display script and fonts are served without the PIN (the sign-in and setup
//! pages need them) but behind the same `Host`, `Origin`, `Sec-Fetch-Site` and
//! loopback checks and with the same security headers as every dashboard
//! response; any other path under the theme's folder is `404`. Then the rules
//! the pages keep: nothing from another host, one theme for all three pages,
//! display switches set before the first paint, every font with its licence.
//! How it looks needs a browser and is checked by hand (and by screenshots).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::dashboard::ui::{UI_ASSETS, UI_CACHE_CONTROL, UI_PATH};
use mentischat::dashboard::DashboardConfig;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const INDEX: &str = include_str!("../src/dashboard_static/index.html");
const LOGIN: &str = include_str!("../src/dashboard_static/login.html");
const SETUP: &str = include_str!("../src/dashboard_static/setup.html");
const THEME: &str = include_str!("../src/dashboard_static/ui/theme.css");
const RETRO: &str = include_str!("../src/dashboard_static/ui/retro.js");

/// A dashboard with a PIN set, reached from a loopback peer (or `peer`).
fn app_from(peer: [u8; 4]) -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        setup_secret: Some("test-setup-code".into()),
        ..Default::default()
    };
    let router = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from((peer, 40000))));
    (dir, router)
}

struct Reply {
    status: u16,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

async fn get(app: &Router, path: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = http::Request::builder().uri(path).header("host", HOST);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

#[tokio::test]
async fn theme_files_reach_the_sign_in_page_without_a_pin() {
    let (_dir, app) = app_from([127, 0, 0, 1]);
    for embedded in &UI_ASSETS {
        let r = get(&app, &format!("{UI_PATH}{}", embedded.path), &[]).await;
        assert_eq!(r.status, 200, "{}", embedded.path);
        let expected = match embedded.path.rsplit('.').next().unwrap() {
            "css" => "text/css; charset=utf-8",
            "js" => "text/javascript; charset=utf-8",
            "woff2" => "font/woff2",
            _ => "text/plain; charset=utf-8",
        };
        assert_eq!(r.header("content-type"), expected, "{}", embedded.path);
        assert_eq!(r.header("x-content-type-options"), "nosniff");
        assert_eq!(r.header("x-frame-options"), "DENY");
        assert!(r
            .header("content-security-policy")
            .starts_with("default-src 'self';"));
        assert!(r
            .header("content-security-policy")
            .contains("frame-ancestors 'none'"));
        assert_eq!(r.header("cache-control"), UI_CACHE_CONTROL);
        assert!(!r.header("etag").is_empty());
        assert!(r.headers.get("set-cookie").is_none(), "no session is made");
        assert_eq!(r.body, embedded.body, "{}", embedded.path);
    }
}

#[tokio::test]
async fn an_unchanged_file_is_not_sent_again() {
    let (_dir, app) = app_from([127, 0, 0, 1]);
    let css = format!("{UI_PATH}theme.css");
    let first = get(&app, &css, &[]).await;
    let tag = first.header("etag").to_string();
    let again = get(&app, &css, &[("if-none-match", &tag)]).await;
    assert_eq!(again.status, 304);
    assert!(again.body.is_empty());
    assert_eq!(again.header("cache-control"), UI_CACHE_CONTROL);
    let listed = get(&app, &css, &[("if-none-match", &format!("\"x\", {tag}"))]).await;
    assert_eq!(listed.status, 304);
    let other = get(&app, &css, &[("if-none-match", "\"something-else\"")]).await;
    assert_eq!(other.status, 200);
}

/// Being outside the PIN opens nothing else: other paths are `404` with no
/// body, the page and the API still want the PIN, and pages keep `no-store`.
#[tokio::test]
async fn the_theme_route_serves_only_its_own_files() {
    let (_dir, app) = app_from([127, 0, 0, 1]);
    for path in [
        "nope.css",
        "../index.html",
        "%2e%2e/login.html",
        "..%2flogin.html",
        "fonts/README.md",
        "fonts/",
        "",
        "theme.css/",
        "THEME.CSS",
        "theme%2Ecss",
        "/theme.css",
    ] {
        let r = get(&app, &format!("{UI_PATH}{path}"), &[]).await;
        assert_eq!(r.status, 404, "{path:?}");
        // The folder itself is no file of the theme: the daemon's own 404.
        if !path.is_empty() {
            assert!(r.body.is_empty(), "{path:?}");
        }
    }
    let page = get(&app, "/dashboard", &[]).await;
    assert_eq!(page.status, 303);
    assert_eq!(page.header("location"), "/dashboard/login");
    let api = get(&app, "/dashboard/api/overview", &[]).await;
    assert_eq!(api.status, 401);
    let login = get(&app, "/dashboard/login", &[]).await;
    assert_eq!(login.header("cache-control"), "no-store");
}

/// The daemon's browser guards still apply: a foreign `Host` (DNS rebinding),
/// a cross-site fetch and a peer that is not loopback are refused.
#[tokio::test]
async fn the_theme_route_keeps_the_host_allowlist() {
    let (_dir, app) = app_from([127, 0, 0, 1]);
    let css = format!("{UI_PATH}theme.css");
    for (name, value) in [
        ("host", "evil.example"),
        ("host", "evil.example:9480"),
        ("origin", "https://evil.example"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let mut request = http::Request::builder().uri(&css);
        if name != "host" {
            request = request.header("host", HOST);
        }
        let response = app
            .clone()
            .oneshot(
                request
                    .header(name, value)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{name}: {value}");
    }
    let (_dir2, remote) = app_from([203, 0, 113, 9]);
    assert_eq!(get(&remote, &css, &[]).await.status, 403);
    // A same-origin load, as the page makes it, is served.
    let ok = get(&app, &css, &[("sec-fetch-site", "same-origin")]).await;
    assert_eq!(ok.status, 200);
}

/// The `url(...)` targets of a style sheet, without quotes.
fn urls(css: &str) -> Vec<&str> {
    css.split("url(")
        .skip(1)
        .map(|rest| match rest.chars().next().unwrap() {
            quote @ ('"' | '\'') => rest[1..].split(quote).next().unwrap(),
            _ => rest.split(')').next().unwrap(),
        })
        .collect()
}

#[test]
fn styles_load_only_embedded_files_and_every_font_has_its_licence() {
    for url in urls(THEME) {
        if url.starts_with("data:image/") {
            continue;
        }
        assert!(UI_ASSETS.iter().any(|a| a.path == url), "{url}");
    }
    assert!(!THEME.contains("@import"));
    for font in UI_ASSETS.iter().filter(|a| a.path.ends_with(".woff2")) {
        assert!(font.body.starts_with(b"wOF2"), "{}", font.path);
        assert!(THEME.contains(font.path), "{} is never used", font.path);
        let family = font.path["fonts/".len()..].split('-').next().unwrap();
        let licence = format!("fonts/OFL-{}.txt", family.to_lowercase());
        let text = UI_ASSETS
            .iter()
            .find(|a| a.path == licence)
            .unwrap_or_else(|| panic!("{licence}"));
        let text = std::str::from_utf8(text.body).unwrap();
        assert!(text.contains("SIL OPEN FONT LICENSE"), "{licence}");
    }
}

/// No page, style or script asks another host for anything (no CDN): the only
/// absolute URLs are XML namespaces inside inline pictures.
#[test]
fn nothing_is_fetched_from_another_host() {
    for (name, text) in [
        ("index", INDEX),
        ("login", LOGIN),
        ("setup", SETUP),
        ("theme", THEME),
        ("retro", RETRO),
    ] {
        for scheme in ["http://", "https://", "//fonts.", "//cdn"] {
            for (at, _) in text.match_indices(scheme) {
                let before = &text[at.saturating_sub(6)..at];
                let after = &text[at..(at + 30).min(text.len())];
                assert!(
                    after.starts_with("http://www.w3.org/2000/svg")
                        || before.ends_with("xmlns=\"")
                        || before.ends_with("xmlns='"),
                    "{name} reaches out: {after}"
                );
            }
        }
    }
}

/// A variable that nothing defines silently drops the whole declaration.
#[test]
fn every_css_variable_in_use_is_defined() {
    let defined = |name: &str| THEME.contains(&format!("{name}:"));
    for (file, text) in [
        ("index", INDEX),
        ("login", LOGIN),
        ("setup", SETUP),
        ("theme", THEME),
    ] {
        for rest in text.split("var(").skip(1) {
            let name = rest.split([')', ',']).next().unwrap().trim();
            let local = text.contains(&format!("{name}:"));
            assert!(local || defined(name), "{file} uses {name}");
        }
    }
}
#[test]
fn every_page_shares_the_theme_and_the_display_switches() {
    for (name, html) in [("index", INDEX), ("login", LOGIN), ("setup", SETUP)] {
        let head_end = html.find("</head>").expect(name);
        let css = html.find("/dashboard/assets/ui/theme.css").expect(name);
        let js = html
            .find("<script src=\"/dashboard/assets/ui/retro.js\"></script>")
            .expect(name);
        assert!(
            css < head_end && js < head_end,
            "{name} would flash unstyled"
        );
        assert!(!html.contains("<style"), "{name} has its own styles");
        for switch in ["data-display=\"crt\"", "data-display=\"motion\""] {
            assert!(html.contains(switch), "{name} lacks {switch}");
        }
    }
    for key in ["mentis-crt", "mentis-motion", "prefers-reduced-motion"] {
        assert!(RETRO.contains(key), "retro.js lacks {key}");
    }
    assert!(THEME.contains("prefers-reduced-motion: reduce"));
    assert!(THEME.contains("html[data-crt=\"off\"] body::after { display: none; }"));
    assert!(
        THEME.contains("pointer-events: none"),
        "the CRT never eats clicks"
    );
    assert!(LOGIN.contains(r#"name="pin""#) && LOGIN.contains(r#"action="/dashboard/login""#));
    assert!(SETUP.contains(r#"name="secret""#) && SETUP.contains(r#"action="/dashboard/setup""#));
}

/// One arrow, drawn once, marks the chosen menu item in full and what is under
/// the pointer or the focus fainter. It stays clear of the text beside it.
#[test]
fn one_arrow_marks_the_chosen_item_and_fainter_what_would_be() {
    assert_eq!(THEME.matches("--arrow:").count(), 1);
    assert_eq!(THEME.matches("clip-path: var(--arrow)").count(), 1);
    assert!(!THEME.contains("--hand"));
    let marker = THEME
        .lines()
        .find(|line| line.contains("clip-path: var(--arrow)"))
        .unwrap();
    assert!(marker.contains("left: 8px;") && marker.contains("width: 12px;"));
    assert!(THEME.contains(
        ".nav-links a:not(.active)::before, tr.clickable > td:first-child::before { opacity: 0.45; }"
    ));
}
