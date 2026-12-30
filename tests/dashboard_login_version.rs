//! The login and first-run setup pages show the running version under the
//! PIN box, so whoever opens the dashboard sees which release answers.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::dashboard::DashboardConfig;
use tower::ServiceExt;

async fn page(pin: Option<&str>, path: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("dash")).unwrap());
    let config = DashboardConfig {
        pin: pin.map(str::to_string),
        dir: Some(dir.path().join("dash")),
        secure_cookies: false,
        setup_secret: Some("test-setup-code".to_string()),
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus, config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let req = http::Request::get(path)
        .header("host", "127.0.0.1:9480")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200, "{path}");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn the_login_and_setup_pages_show_the_version_under_the_pin_box() {
    let shown = format!(
        r#"<p class="build-version">v{}</p>"#,
        env!("CARGO_PKG_VERSION")
    );
    for (pin, path) in [
        (Some("424242"), "/dashboard/login"),
        (None, "/dashboard/setup"),
    ] {
        let html = page(pin, path).await;
        assert!(html.contains(&shown), "{path} has no {shown}");
        assert!(
            !html.contains("{{VERSION}}"),
            "{path} still has the placeholder"
        );
        let window = html.find(r#"class="window""#).expect("the PIN box");
        assert!(
            html.find(&shown).unwrap() > window,
            "{path}: the version is under the box"
        );
    }
}
