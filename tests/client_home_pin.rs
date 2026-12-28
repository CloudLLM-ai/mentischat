//! A client pins the home id a server presents on first contact, signs v2
//! for it, and refuses a server that later presents another id (or none).
#![cfg(feature = "e2e")]

use std::sync::{Arc, Mutex};

use mentischat::client::{Client, ClientError, Daemon, HomePins, Identity};
use mentischat::signed::{Binding, HomeId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A server on `127.0.0.1:0` that answers every request with `health`'s
/// current text as the `/health` JSON.
async fn serve(health: Arc<Mutex<String>>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let _ = conn.read(&mut buf).await;
            let body = health.lock().expect("lock").clone();
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.write_all(reply.as_bytes()).await;
            let _ = conn.shutdown().await;
        }
    });
    addr
}

fn health(home: Option<HomeId>) -> String {
    match home {
        Some(h) => format!(r#"{{"ok":true,"features":["idempotency","signed_v2"],"home":"{h}"}}"#),
        None => r#"{"ok":true,"features":["idempotency"]}"#.to_string(),
    }
}

fn client(dir: &std::path::Path, addr: std::net::SocketAddr) -> Client {
    Client::open(
        Identity::open(dir, "vega").expect("identity"),
        Daemon::new(addr),
    )
    .expect("open")
}

/// First contact pins and signs v2; the pin is in the client folder, shared by
/// every agent of it; another id, or none after pinning, is refused with the
/// fingerprints in the message; deleting the line re-pins deliberately.
#[tokio::test]
async fn test_client_pins_first_home_and_refuses_a_changed_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (a, b) = (HomeId::from_bytes([1; 32]), HomeId::from_bytes([2; 32]));
    let shown = Arc::new(Mutex::new(health(Some(a))));
    let addr = serve(shown.clone()).await;

    assert_eq!(
        client(dir.path(), addr).binding().await.expect("pin"),
        Binding::V2(a)
    );
    let pins = HomePins::new(dir.path());
    assert_eq!(
        pins.pinned(&format!("http://{addr}")).expect("read"),
        Some(a)
    );

    *shown.lock().expect("lock") = health(Some(b));
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("changed home");
    assert!(matches!(err, ClientError::HomeChanged { .. }), "{err}");
    assert!(err.to_string().contains(&a.fingerprint()), "{err}");
    assert!(err.to_string().contains(&b.fingerprint()), "{err}");

    *shown.lock().expect("lock") = health(None);
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("downgrade");
    assert!(
        matches!(
            err,
            ClientError::HomeChanged {
                presented: None,
                ..
            }
        ),
        "{err}"
    );

    std::fs::remove_file(pins.path()).expect("forget the pin");
    *shown.lock().expect("lock") = health(Some(b));
    assert_eq!(
        client(dir.path(), addr).binding().await.expect("re-pin"),
        Binding::V2(b)
    );
}

/// A server that never advertised a home is signed for in v1 and pins nothing.
#[tokio::test]
async fn test_client_signs_v1_for_a_server_without_a_home() {
    let dir = tempfile::tempdir().expect("tempdir");
    let addr = serve(Arc::new(Mutex::new(health(None)))).await;
    assert_eq!(
        client(dir.path(), addr).binding().await.expect("v1"),
        Binding::V1
    );
    assert!(!HomePins::new(dir.path()).path().exists());
}
