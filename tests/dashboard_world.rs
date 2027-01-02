//! The 3D World view's files through the daemon's real router: served only
//! with a dashboard session (like the page that loads them), with the
//! dashboard's security headers, revalidated by `ETag`, three.js sent
//! gzip-compressed with its licence beside it, and nothing else under the
//! folder. Then the rules the files keep: every file in the folder is listed,
//! nothing is fetched from another host, the vendored build is the one the
//! README names, and the client speaks only through the dashboard's existing
//! endpoints. How it looks needs a browser and is checked by screenshots.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::dashboard::world::{asset, WORLD_ASSETS, WORLD_CACHE_CONTROL, WORLD_PATH};
use mentischat::dashboard::{DashboardConfig, SESSION_COOKIE};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:9480";
const ORIGIN: &str = "http://127.0.0.1:9480";
const VENDOR_README: &str = include_str!("../src/dashboard_static/world/vendor/README.md");

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        setup_secret: Some("test-setup-code".into()),
        ..Default::default()
    };
    let router = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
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

async fn send(app: &Router, request: http::Request<axum::body::Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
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

async fn get(app: &Router, path: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = http::Request::builder().uri(path).header("host", HOST);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    send(app, request.body(axum::body::Body::empty()).unwrap()).await
}

async fn login(app: &Router) -> String {
    let form = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    let r = send(app, form).await;
    assert_eq!(r.status, 303);
    let set = r.header("set-cookie");
    let pair = set.split(';').next().unwrap();
    assert!(pair.starts_with(&format!("{SESSION_COOKIE}=")));
    pair.to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn every_world_file_is_served_with_a_session_and_its_type() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    for file in WORLD_ASSETS.iter() {
        let r = get(
            &app,
            &format!("{WORLD_PATH}{}", file.path),
            &[("cookie", &cookie)],
        )
        .await;
        assert_eq!(r.status, 200, "{}", file.path);
        assert_eq!(r.header("content-type"), file.content_type, "{}", file.path);
        assert_eq!(
            r.header("cache-control"),
            WORLD_CACHE_CONTROL,
            "{}",
            file.path
        );
        assert_eq!(r.body, file.body, "{}", file.path);
        assert!(
            r.header("content-security-policy")
                .contains("default-src 'self'"),
            "{}",
            file.path
        );
        assert_eq!(r.header("x-content-type-options"), "nosniff");
        assert_eq!(
            r.header("content-encoding"),
            if file.gzip { "gzip" } else { "" },
            "{}",
            file.path
        );
    }
}

#[tokio::test]
async fn without_a_session_the_world_files_are_not_served() {
    let (_dir, app) = app();
    for path in ["world.js", "vendor/three.module.min.js", "nope.js"] {
        let r = get(&app, &format!("{WORLD_PATH}{path}"), &[]).await;
        assert_ne!(r.status, 200, "{path}");
        assert!(r.body.is_empty() || !r.body.starts_with(b"//"), "{path}");
        let forged = get(
            &app,
            &format!("{WORLD_PATH}{path}"),
            &[("cookie", &format!("{SESSION_COOKIE}=forged"))],
        )
        .await;
        assert_ne!(forged.status, 200, "{path}");
    }
}

#[tokio::test]
async fn an_unchanged_file_answers_304_and_unknown_paths_404() {
    let (_dir, app) = app();
    let cookie = login(&app).await;
    let first = get(
        &app,
        &format!("{WORLD_PATH}scene.js"),
        &[("cookie", &cookie)],
    )
    .await;
    let tag = first.header("etag").to_string();
    assert!(
        tag.starts_with('"') && tag.ends_with('"') && tag.len() == 34,
        "{tag}"
    );
    let again = get(
        &app,
        &format!("{WORLD_PATH}scene.js"),
        &[("cookie", &cookie), ("if-none-match", &tag)],
    )
    .await;
    assert_eq!(again.status, 304);
    assert!(again.body.is_empty());
    for path in [
        "missing.js",
        "../index.html",
        "%2e%2e/index.html",
        "vendor/three.module.min.js.gz",
        "package.json",
        "vendor/README.md",
    ] {
        let r = get(&app, &format!("{WORLD_PATH}{path}"), &[("cookie", &cookie)]).await;
        assert_eq!(r.status, 404, "{path}");
        assert!(r.body.is_empty(), "{path}");
    }
    // The folder itself is no file either (the router's own 404 answers it).
    let folder = get(&app, WORLD_PATH, &[("cookie", &cookie)]).await;
    assert_eq!(folder.status, 404);
    assert!(asset("../index.html").is_none());
}

#[test]
fn every_file_of_the_world_folder_is_listed_and_nothing_else() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dashboard_static/world");
    let mut on_disk = Vec::new();
    for entry in walk(&dir) {
        let rel = entry
            .strip_prefix(&dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // Kept out on purpose: node's module marker for the tests, and the vendor notes.
        if rel == "package.json" || rel == "vendor/README.md" {
            continue;
        }
        on_disk.push(rel.trim_end_matches(".gz").to_string());
    }
    on_disk.sort();
    let mut listed: Vec<String> = WORLD_ASSETS.iter().map(|a| a.path.to_string()).collect();
    listed.sort();
    assert_eq!(on_disk, listed);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn the_vendored_three_js_is_the_release_the_readme_names() {
    for name in ["three.module.min.js", "three.core.min.js"] {
        let file = asset(&format!("vendor/{name}")).unwrap();
        assert!(file.gzip);
        assert_eq!(&file.body[..2], &[0x1f, 0x8b], "{name} is gzip");
        let row = VENDOR_README
            .lines()
            .find(|line| line.starts_with(&format!("| `{name}`")))
            .unwrap_or_else(|| panic!("{name} is in the README table"));
        assert!(row.contains(&sha256_hex(file.body)), "{name}: {row}");
    }
    let licence = asset("vendor/LICENSE").unwrap();
    let text = std::str::from_utf8(licence.body).unwrap();
    assert!(text.contains("MIT License") && text.contains("three.js authors"));
}

#[test]
fn the_world_fetches_nothing_from_another_host_and_writes_only_through_existing_routes() {
    for file in WORLD_ASSETS
        .iter()
        .filter(|a| !a.gzip && a.path.ends_with(".js"))
    {
        let text = std::str::from_utf8(file.body).unwrap();
        for host in ["http://", "https://", "//cdn", "fonts.googleapis"] {
            assert!(!text.contains(host), "{} mentions {host}", file.path);
        }
        // Writes go through the room page's own endpoints (send and the room
        // actions); the World adds no route of its own.
        assert!(!text.contains("/dashboard/api/world"), "{}", file.path);
        assert!(!text.contains("innerHTML"), "{} sets innerHTML", file.path);
    }
    let commands = std::str::from_utf8(asset("commands.js").unwrap().body).unwrap();
    assert!(commands.contains("/rooms/${enc(room)}/send"));
    let feed = std::str::from_utf8(asset("feed.js").unwrap().body).unwrap();
    assert!(feed.contains("'/dashboard/api/events'"));
}

/// The World's polling fallback takes its rooms from the overview, so the
/// topics on each hall's screen are there too.
#[tokio::test]
async fn the_overview_carries_each_rooms_topics() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("bus")).unwrap());
    let vega = mentischat::names::AgentName::parse("Vega").unwrap();
    let lab = mentischat::names::RoomName::parse("lab").unwrap();
    bus.register(&vega).await.unwrap();
    bus.create_room(&vega, &lab, false, None).await.unwrap();
    let edit = mentischat::topics::TopicEdit {
        title: Some("Port the parser".into()),
        progress: Some(40),
        ..Default::default()
    };
    bus.set_topic(&vega, &lab, edit, None).await.unwrap();
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        setup_secret: Some("test-setup-code".into()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let cookie = login(&app).await;
    let reply = get(&app, "/dashboard/api/overview", &[("cookie", &cookie)]).await;
    assert_eq!(reply.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    let room = body["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["room"] == "lab")
        .unwrap();
    assert_eq!(room["topics"][0]["title"], "Port the parser", "{room}");
    assert_eq!(room["topics"][0]["progress"], 40);
}
