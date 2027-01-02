//! Update contracts without registry access or a real installer.
mod common;
use axum::body::Body;
use mentischat::update::{enabled, fresh, newer, notice, Updates};
use mentischat::{bus::Bus, config::RuntimeConfig, home::Home};
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;

fn seed_cache(dir: &std::path::Path) {
    let cache = serde_json::json!({"latest":"999.0.0","checkedAt":jiff::Timestamp::now().to_string(),"attemptedAt":jiff::Timestamp::now().as_second()});
    mentischat::private::write_private_file(&dir.join("update.json"), cache.to_string().as_bytes())
        .unwrap();
}

#[test]
fn registry_selects_only_stable_releases() {
    use mentischat::update::registry_version;
    assert_eq!(
        registry_version(br#"{"crate":{"max_version":"2.0.0-beta","max_stable_version":"1.2.3"}}"#)
            .as_deref(),
        Some("1.2.3")
    );
    for body in [
        r#"{"crate":{"max_stable_version":"2.0.0-beta"}}"#,
        r#"{"crate":{"max_stable_version":null}}"#,
        "broken",
    ] {
        assert!(registry_version(body.as_bytes()).is_none());
    }
}

#[test]
fn stable_cache_and_terminal_contract() {
    assert!(newer("0.9.11", "0.10.12"));
    for v in [
        "0.8.9",
        "0.9.11",
        "0.9.11+build",
        "1.0.0-beta",
        "^2",
        "garbage",
    ] {
        assert!(!newer("0.9.11", v));
    }
    assert!(fresh(86399));
    assert!(!fresh(86400));
    assert!(!fresh(-1));
    assert!(!enabled(Some("off")));
    assert!(enabled(None));
    assert!(notice(true, &["help"], "999.0.0")
        .unwrap()
        .contains("mentischat update"));
    assert!(notice(false, &["help"], "999.0.0").is_none());
    for mode in ["stream", "run", "mcp", "stdio"] {
        assert!(notice(true, &["client", mode], "999.0.0").is_none());
    }
}

#[tokio::test]
async fn operator_update_is_serial_and_failure_keeps_serving() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(
        Bus::new(&dir)
            .unwrap()
            .with_journaled_store(&dir.join(mentischat::bus::STORE_FILE), Default::default())
            .unwrap(),
    );
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, false));
    cfg.attach_daemon(Default::default(), mentischat::BIND_ADDR);
    seed_cache(&dir);
    let updates = Updates::with_installer(&dir, bus.clone(), cfg.clone(), |_| {
        std::process::Command::new("false")
    });

    common::register(&bus, &["Owner", "Chief"]).await;
    let owner = common::bind_key(&bus, "Owner", 1).await;
    bus.set_operator(&common::name("Owner"), owner.public())
        .unwrap();
    let chief = common::bind_key(&bus, "Chief", 2).await;
    bus.operator_set_role(
        &common::name("Chief"),
        mentischat::bus::AgentRole::ChiefOfStaff,
    )
    .await
    .unwrap();
    let app = mentischat::rest::router(bus).layer(axum::Extension(updates.clone()));
    let req = http::Request::post("/backups/update/apply")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 403);
    let signed = |who: &str, keys: &mentischat::signed::Keypair, method: &str, path: &str| {
        let host = mentischat::BIND_ADDR.to_string();
        let auth = mentischat::remote::authorization_for(
            mentischat::signed::Binding::V1,
            who,
            keys,
            (&host, method, path),
            &[],
            (
                jiff::Timestamp::now().as_millisecond() as u64,
                *uuid::Uuid::new_v4().as_bytes(),
            ),
        );
        http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("authorization", auth)
            .body(Body::empty())
            .unwrap()
    };
    for (method, path) in [
        ("GET", "/backups/update/status"),
        ("POST", "/backups/update/apply"),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(signed("Chief", &chief, method, path))
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let get = || {
        app.clone()
            .oneshot(signed("Owner", &owner, "GET", "/backups/update/status"))
    };
    let res = get().await.unwrap();
    assert_eq!(res.status(), 200);
    let status: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(status["latest"], "999.0.0");
    assert_eq!(status["state"], "idle");
    assert_eq!(status["available"], true);
    assert_eq!(status["canUpdate"], true);
    assert!(status["checkedAt"].is_string());
    assert_eq!(status["current"], env!("CARGO_PKG_VERSION"));
    assert!(status["error"].is_null());
    use mentischat::tui::{Dashboard, Info};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let mut dash = Dashboard::new(Info {
        version: "1.0.0".into(),
        url: String::new(),
    })
    .with_updates(updates.clone());
    let screen = |dash: &mut Dashboard| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        term.draw(|f| dash.render(f)).unwrap();
        let buf = term.backend().buffer();
        buf.content.iter().map(|c| c.symbol()).collect::<String>()
    };
    assert!(screen(&mut dash).contains("update 999.0.0 available"));
    let key = |dash: &mut Dashboard, c| assert!(!dash.on_key(KeyCode::Char(c), KeyModifiers::NONE));
    key(&mut dash, 'U');
    assert!(screen(&mut dash).contains("Update and restart?"));
    key(&mut dash, 'n');
    assert_eq!(updates.status()["state"], "idle");
    key(&mut dash, 'U');
    key(&mut dash, 'y');
    assert_eq!(updates.status()["state"], "installing");
    assert!(!updates.apply());
    tokio::time::timeout(Duration::from_secs(5), async {
        while updates.status()["state"] == "installing" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(updates.status()["state"], "failed");
    assert!(updates.status()["error"]
        .as_str()
        .unwrap()
        .contains("cargo install"));
    assert!(!cfg.restart_requested());
    assert_eq!(get().await.unwrap().status(), 200);
    assert!(dir.join("backups").read_dir().unwrap().next().is_some());
}

#[test]
fn local_command_installs_after_backup_and_executes_verified_binary() {
    use common::process::{command, http, Running, BIN};
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    seed_cache(&dir);
    let bin = root.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let script = |name: &str, body: &str| {
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    script(
        "cargo",
        r#"#!/bin/sh
[ "$*" = "install mentischat --locked --version 999.0.0" ] || exit 1
set -- "$MENTISCHAT_DIR"/backups/*.mentischat
[ -s "$1" ] || exit 2
echo installed > "$MENTISCHAT_DIR/installed"
"#,
    );
    script(
        "mentischat",
        r#"#!/bin/sh
[ -f "$MENTISCHAT_DIR/installed" ] || exit 3
if [ "$1" = "--version" ]; then echo "mentischat 999.0.0"; exit 0; fi
echo restarted > "$MENTISCHAT_DIR/restarted"
exec "$TEST_DAEMON"
"#,
    );
    let (mut daemon, port) = Running::start_on_free_port(&dir, |cmd| {
        cmd.env("PATH", &bin)
            .env("CARGO_INSTALL_ROOT", root.path())
            .env("TEST_DAEMON", BIN)
            .env("MENTISCHAT_UPDATE_CHECK", "on");
    });
    for (method, path) in [
        ("GET", "/dashboard/api/update"),
        ("POST", "/dashboard/api/update"),
        ("POST", "/dashboard/api/update/check"),
    ] {
        assert!(matches!(http(daemon.addr, method, path, None).0, 401 | 403));
    }
    daemon.drain_log();
    let output = command(&dir)
        .env("MENTISCHAT_LISTEN_PORT", port.to_string())
        .arg("update")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    daemon.wait_for_log("serving MCP");
    assert!(dir.join("restarted").exists());
    assert_eq!(http(daemon.addr, "GET", "/health", None).0, 200);
    assert!(daemon.terminate().success());
}

#[tokio::test]
async fn an_update_that_cannot_run_is_refused_with_the_reason() {
    use mentischat::tui::{Dashboard, Info};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(Bus::new(&dir).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, false));
    cfg.attach_daemon(Default::default(), mentischat::BIND_ADDR);
    seed_cache(&dir);
    let updates = Updates::with_installer(&dir, bus, cfg, |_| {
        std::process::Command::new("mentischat-test-no-such-cargo")
    });

    let status = updates.status();
    assert_eq!(status["available"], true);
    assert_eq!(status["canUpdate"], false);
    let why = status["unavailable"].as_str().unwrap();
    assert!(why.contains("PATH"), "{why}");
    assert!(!updates.apply());

    let mut dash = Dashboard::new(Info {
        version: "1.0.0".into(),
        url: String::new(),
    })
    .with_updates(updates.clone());
    let screen = |dash: &mut Dashboard| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        term.draw(|f| dash.render(f)).unwrap();
        let buf = term.backend().buffer();
        buf.content.iter().map(|c| c.symbol()).collect::<String>()
    };
    let shown = screen(&mut dash);
    assert!(shown.contains("update 999.0.0 available"), "{shown}");
    assert!(shown.contains(why), "{shown}");
    assert!(!shown.contains("U Update and restart"), "{shown}");
    assert!(!dash.on_key(KeyCode::Char('U'), KeyModifiers::NONE));
    assert!(!screen(&mut dash).contains("Update and restart?"));
}

/// A service whose sandbox leaves Cargo's folders read-only, as the shipped
/// systemd unit does: the command says why, and nothing is attempted.
#[test]
fn the_update_command_says_when_the_install_folder_cannot_be_written() {
    use common::process::{command, Running};
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    seed_cache(&dir);
    let closed = root.path().join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).unwrap();
    let (daemon, port) = Running::start_on_free_port(&dir, |cmd| {
        cmd.env("CARGO_INSTALL_ROOT", &closed)
            .env("MENTISCHAT_UPDATE_CHECK", "on");
    });
    let output = command(&dir)
        .env("MENTISCHAT_LISTEN_PORT", port.to_string())
        .arg("update")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("cannot write to"), "{said}");
    assert!(said.contains(closed.to_str().unwrap()), "{said}");
    assert!(daemon.terminate().success());
    assert!(!dir.join("backups").exists(), "no install was started");
}

/// A refused check is refused because one is running; why this server cannot
/// install a release is the answer to an install, not to that.
#[test]
fn only_a_refused_install_gives_the_reason_updates_cannot_run() {
    use common::process::{http_with, Running};
    use std::net::TcpListener;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    seed_cache(&dir);
    // A proxy that never answers holds the first check open, off the network.
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let (daemon, _) = Running::start_on_free_port(&dir, |cmd| {
        cmd.env("PATH", root.path())
            .env("HTTPS_PROXY", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env("MENTISCHAT_DASHBOARD_PIN", "424242")
            .env("MENTISCHAT_UPDATE_CHECK", "on");
    });
    let origin = format!("http://{}", daemon.addr);
    let post = |path: &str, cookie: &str| {
        let headers = [
            ("Origin", origin.as_str()),
            ("Cookie", cookie),
            ("X-MentisChat-Dashboard", "1"),
        ];
        let (status, body) = http_with(daemon.addr, "POST", path, &headers, None);
        let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        (status, body["message"].as_str().map(str::to_owned))
    };
    let cookie = common::process::dashboard_login(daemon.addr, "424242");
    let check = "/dashboard/api/update/check";
    assert_eq!(post(check, &cookie), (200, None));
    assert_eq!(post(check, &cookie), (409, None), "a check is running");
    let (status, why) = post("/dashboard/api/update", &cookie);
    assert_eq!(status, 409);
    assert!(why.unwrap().contains("PATH"));
    assert!(daemon.terminate().success());
}
