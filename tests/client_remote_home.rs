#![cfg(feature = "e2e")]
//! A client against the real remote router: it learns the daemon's home,
//! checks the daemon's proof of it, and signs its HTTP requests for that home
//! (so they work with v1 off); a client with no pin file (as 0.6.x signs) is
//! served while v1 is accepted and refused when it is not.

use std::net::SocketAddr;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::client::{Client, ClientError, ClientStream, Daemon, Identity};
use mentischat::home::Home;
use mentischat::signed::{register_key_payload_for, Binding, HomeId, Keypair};
use serde_json::json;

/// Serve the remote router of a bus with a real home key on loopback.
async fn serve(dir: &std::path::Path, accept_v1: bool) -> (SocketAddr, HomeId) {
    let home = Home::open(&dir.join("home")).expect("home");
    let id = home.id();
    let bus = Arc::new(
        Bus::new(&dir.join("data"))
            .expect("bus")
            .with_signatures_required()
            .with_home_key(&home)
            .with_accept_v1_remote(accept_v1),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = mentischat::build_remote_router(bus, addr, None);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, id)
}

/// What a 0.6.x client does: a request signed in the v1 form, no proof, no pin.
async fn v1_read(addr: SocketAddr, keys: &Keypair) -> u16 {
    let host = addr.to_string();
    let nonce = mentischat::invite::random_id().expect("nonce");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let auth = mentischat::remote::authorization(
        "vega",
        keys,
        (&host, "GET", "/inboxes/vega"),
        b"",
        (now, nonce),
    );
    reqwest::Client::new()
        .get(format!("http://{host}/inboxes/vega"))
        .header("authorization", auth)
        .send()
        .await
        .expect("send")
        .status()
        .as_u16()
}

fn url(addr: SocketAddr) -> String {
    format!("http://{addr}")
}

async fn enroll(addr: SocketAddr, keys: &Keypair, home: HomeId) {
    let open = Daemon::remote(&url(addr), None).expect("daemon");
    open.call("POST", "/agents", Some(&json!({ "agent": "vega" })))
        .await
        .expect("register");
    let proof = keys.sign(&register_key_payload_for(
        Binding::V2(home),
        "vega",
        &keys.public(),
    ));
    open.call(
        "PUT",
        "/agents/vega/key",
        Some(&json!({ "public_key": keys.public().to_hex(), "signature": proof.to_hex() })),
    )
    .await
    .expect("bind");
}

/// An upgraded client proves, pins and signs v2, and is served by a daemon
/// with v1 off; a client without a pin file signs v1 and is refused there.
#[tokio::test]
async fn test_upgraded_client_is_served_with_v1_off() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, home) = serve(dir.path(), false).await;
    let clients = dir.path().join("clients");
    let identity = Identity::open(&clients, "vega").expect("identity");
    let keys = identity.keypair().clone();
    enroll(addr, &keys, home).await;

    let daemon = Daemon::remote(&url(addr), None)
        .expect("daemon")
        .signing_as("vega", keys.clone());
    let client = Client::open(identity, daemon.clone()).expect("open");
    assert_eq!(client.binding().await.expect("binding"), Binding::V2(home));
    daemon
        .call("GET", "/inboxes/vega", None)
        .await
        .expect("signed read");

    assert_eq!(v1_read(addr, &keys).await, 401);
}

/// A signing daemon that has no pin file fails closed: it signs nothing v1
/// without learning and proving the home. With one, `stream` and the
/// `/notify` URL (what `client listen` and `notify-url` use) are signed v2
/// after the proof, which a daemon with v1 off accepts.
#[tokio::test]
async fn test_stream_and_notify_sign_v2_after_a_proof_and_fail_closed_without_pins() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, home) = serve(dir.path(), false).await;
    let clients = dir.path().join("clients");
    let identity = Identity::open(&clients, "vega").expect("identity");
    let keys = identity.keypair().clone();
    enroll(addr, &keys, home).await;

    let bare = Daemon::remote(&url(addr), None)
        .expect("daemon")
        .signing_as("vega", keys.clone());
    let err = bare
        .call("GET", "/inboxes/vega", None)
        .await
        .expect_err("no pins");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");
    let err = bare.socket_url("/notify", "vega").expect_err("no binding");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");
    let err = ClientStream::connect(&bare, "vega")
        .await
        .err()
        .expect("no pins");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");

    bare.attach_pins(mentischat::client::HomePins::new(&clients));
    ClientStream::connect(&bare, "vega")
        .await
        .expect("v2 stream");
    let notify = bare.socket_url("/notify", "vega").expect("url");
    assert!(notify.contains("/notify?agent=vega&mc_ts="), "{notify}");
    assert!(
        notify.contains("&mc_nonce=") && notify.contains("&mc_sig="),
        "{notify}"
    );
    let (ws, _) = tokio_tungstenite::connect_async(notify)
        .await
        .expect("notify");
    drop(ws);
}

/// While v1 is accepted (the default in this release) a client that does not
/// know v2 is still served.
#[tokio::test]
async fn test_old_client_is_served_while_v1_is_accepted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, home) = serve(dir.path(), true).await;
    let identity = Identity::open(&dir.path().join("clients"), "vega").expect("identity");
    let keys = identity.keypair().clone();
    enroll(addr, &keys, home).await;
    assert_eq!(v1_read(addr, &keys).await, 200);
}

/// An invite that names another home than the one the server proves is
/// refused, and pins nothing at all: the pin file is not even created.
#[tokio::test]
async fn test_an_invite_for_another_home_pins_nothing() {
    use mentischat::invite::{random_id, Invite};

    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, home) = serve(dir.path(), true).await;
    let clients = dir.path().join("clients");
    let identity = Identity::open(&clients, "vega").expect("identity");
    let keys = identity.keypair().clone();
    enroll(addr, &keys, home).await;
    let daemon = Daemon::remote(&url(addr), None)
        .expect("daemon")
        .signing_as("vega", keys.clone());
    let mut client = Client::open(identity, daemon).expect("open");

    let issuer = Keypair::from_seed([9; 32]);
    let elsewhere = HomeId::from_bytes([7; 32]);
    let token = Invite {
        room: "den".into(),
        issuer: "alice".into(),
        issuer_key: issuer.public(),
        id: random_id().expect("id"),
        audience: None,
        expires_ms: None,
        home: Some(elsewhere),
    }
    .sign(&issuer)
    .to_token();
    let err = client
        .redeem_invite(&token)
        .await
        .expect_err("other server");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");
    let pins = mentischat::client::HomePins::new(&clients);
    assert_eq!(pins.pinned(&url(addr)).expect("read"), None);
    assert!(!pins.path().exists());
    // A valid invite for the proved home then pins it as normal contact does.
    assert_eq!(client.binding().await.expect("bind").home(), Some(home));
    assert_eq!(pins.pinned(&url(addr)).expect("read"), Some(home));
}
