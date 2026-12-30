//! A client pins the home id a server presents on first contact, signs v2
//! for it, and refuses a server that later presents another id (or none).
#![cfg(feature = "e2e")]

use std::sync::{Arc, Mutex};

use mentischat::client::{Client, ClientError, Daemon, HomePins, Identity};
use mentischat::home::home_proof_payload;
use mentischat::signed::{Binding, HomeId, Keypair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// What a stand-in server shows: the home id its `/health` advertises (with
/// the `signed_v2` feature), and the key that signs its `/home/proof`
/// answers (`None`: no proof endpoint).
#[derive(Clone, Default)]
struct Fake {
    posts: usize,
    home: Option<HomeId>,
    proof_key: Option<Keypair>,
    /// Advertise the home id without the `signed_v2` feature.
    hide_feature: bool,
    /// Answer `/health` with this error status instead of the health body.
    health_status: Option<u16>,
    /// Answer every other path (not `/health`, not `/home/proof`) with this
    /// status and error code.
    other_error: Option<(u16, &'static str)>,
}

impl Fake {
    /// An honest server: its home id is its proof key's public half.
    fn honest(keys: &Keypair) -> Self {
        Self {
            home: Some(HomeId::from(keys.public())),
            proof_key: Some(keys.clone()),
            hide_feature: false,
            ..Self::default()
        }
    }

    /// A server that advertises `home` but holds `keys`, not that home's key.
    fn claiming(home: HomeId, keys: &Keypair) -> Self {
        Self {
            home: Some(home),
            proof_key: Some(keys.clone()),
            hide_feature: false,
            ..Self::default()
        }
    }

    fn health(&self) -> String {
        match (self.home, self.hide_feature) {
            (Some(h), false) => {
                format!(r#"{{"ok":true,"features":["idempotency","signed_v2"],"home":"{h}"}}"#)
            }
            (Some(h), true) => format!(r#"{{"ok":true,"features":["idempotency"],"home":"{h}"}}"#),
            (None, _) => r#"{"ok":true,"features":["idempotency"]}"#.to_string(),
        }
    }

    fn proof(&self, request: &str) -> Option<String> {
        let (home, keys) = (self.home?, self.proof_key.as_ref()?);
        let target = request.split(' ').nth(1)?;
        let nonce = target.split("nonce=").nth(1)?;
        let nonce: [u8; 16] = mentischat::signed::hex_decode(nonce).ok()?;
        let host = request.lines().find_map(|l| {
            l.strip_prefix("Host: ")
                .or_else(|| l.strip_prefix("host: "))
        })?;
        let sig = keys.sign(&home_proof_payload(&home, &nonce, host.trim()));
        Some(format!(r#"{{"home":"{home}","sig":"{}"}}"#, sig.to_hex()))
    }
}

/// A server on `127.0.0.1:0` standing in for a daemon: `/health` and
/// `/home/proof` as `fake` says now.
async fn serve(fake: Arc<Mutex<Fake>>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = conn.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            if request.starts_with("POST ") {
                fake.lock().expect("lock").posts += 1;
            }
            let fake = fake.lock().expect("lock").clone();
            let (status, body) = if request.contains("/home/proof") {
                match fake.proof(&request) {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", r#"{"error":"not_found"}"#.to_string()),
                }
            } else if request.contains("/health") {
                match fake.health_status {
                    Some(503) => (
                        "503 Service Unavailable",
                        r#"{"error":"unavailable"}"#.to_string(),
                    ),
                    _ => ("200 OK", fake.health()),
                }
            } else {
                match fake.other_error {
                    Some((401, code)) => ("401 Unauthorized", format!(r#"{{"error":"{code}"}}"#)),
                    _ => ("200 OK", "{}".to_string()),
                }
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.write_all(reply.as_bytes()).await;
            let _ = conn.shutdown().await;
        }
    });
    addr
}

fn client(dir: &std::path::Path, addr: std::net::SocketAddr) -> Client {
    Client::open(
        Identity::open(dir, "vega").expect("identity"),
        Daemon::new(addr),
    )
    .expect("open")
}

fn keys(n: u8) -> Keypair {
    Keypair::from_seed([n; 32])
}

/// First contact pins and signs v2; the pin is in the client folder, shared by
/// every agent of it; another id, or none after pinning, is refused with the
/// fingerprints in the message; deleting the line re-pins deliberately.
#[tokio::test]
async fn test_client_pins_first_home_and_refuses_a_changed_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ka, kb) = (keys(1), keys(2));
    let (a, b) = (HomeId::from(ka.public()), HomeId::from(kb.public()));
    let shown = Arc::new(Mutex::new(Fake::honest(&ka)));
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

    *shown.lock().expect("lock") = Fake::honest(&kb);
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("changed home");
    assert!(matches!(err, ClientError::HomeChanged { .. }), "{err}");
    assert!(err.to_string().contains(&a.fingerprint()), "{err}");
    assert!(err.to_string().contains(&b.fingerprint()), "{err}");

    *shown.lock().expect("lock") = Fake::default();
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
    *shown.lock().expect("lock") = Fake::honest(&kb);
    assert_eq!(
        client(dir.path(), addr).binding().await.expect("re-pin"),
        Binding::V2(b)
    );
}

/// A server that never advertised a home is signed for in v1 and pins nothing.
#[tokio::test]
async fn test_client_signs_v1_for_a_server_without_a_home() {
    let dir = tempfile::tempdir().expect("tempdir");
    let addr = serve(Arc::new(Mutex::new(Fake::default()))).await;
    assert_eq!(
        client(dir.path(), addr).binding().await.expect("v1"),
        Binding::V1
    );
    assert!(!HomePins::new(dir.path()).path().exists());
}

/// A server that advertises another daemon's home id but cannot prove it
/// holds that home's key is refused, and nothing is pinned for it.
#[tokio::test]
async fn test_client_refuses_a_home_the_server_cannot_prove() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (real, other) = (keys(1), keys(2));
    let borrowed = HomeId::from(real.public());
    let addr = serve(Arc::new(Mutex::new(Fake::claiming(borrowed, &other)))).await;
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("unproven");
    assert!(matches!(err, ClientError::HomeUnproven { .. }), "{err}");
    assert!(!HomePins::new(dir.path()).path().exists());

    // No proof endpoint at all is refused the same way.
    let mut bare = Fake::honest(&real);
    bare.proof_key = None;
    let addr = serve(Arc::new(Mutex::new(bare))).await;
    let err = client(dir.path(), addr).binding().await.expect_err("bare");
    assert!(matches!(err, ClientError::HomeUnproven { .. }), "{err}");
}

/// A pinned home is proved again on each session: a server that still shows
/// the pinned id but no longer holds its key is refused.
#[tokio::test]
async fn test_a_pinned_home_is_proved_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (real, other) = (keys(1), keys(2));
    let shown = Arc::new(Mutex::new(Fake::honest(&real)));
    let addr = serve(shown.clone()).await;
    client(dir.path(), addr).binding().await.expect("pin");
    *shown.lock().expect("lock") = Fake::claiming(HomeId::from(real.public()), &other);
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("re-proof");
    assert!(matches!(err, ClientError::HomeUnproven { .. }), "{err}");
}

/// A pinned client refuses a server that stops advertising signed_v2 while
/// still showing a home id, as well as one that shows no home.
#[tokio::test]
async fn test_a_pinned_client_refuses_a_server_that_drops_signed_v2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let real = keys(1);
    let shown = Arc::new(Mutex::new(Fake::honest(&real)));
    let addr = serve(shown.clone()).await;
    client(dir.path(), addr).binding().await.expect("pin");
    shown.lock().expect("lock").hide_feature = true;
    let err = client(dir.path(), addr)
        .binding()
        .await
        .expect_err("dropped");
    assert!(matches!(err, ClientError::HomeChanged { .. }), "{err}");
}

/// With v2 required, a server that advertises no home is refused even with
/// nothing pinned; without it the client signs v1 as before.
#[tokio::test]
async fn test_require_v2_refuses_a_server_without_a_home() {
    let dir = tempfile::tempdir().expect("tempdir");
    let addr = serve(Arc::new(Mutex::new(Fake::default()))).await;
    let strict = Client::open(
        Identity::open(dir.path(), "vega").expect("identity"),
        Daemon::new(addr).with_require_v2(true),
    )
    .expect("open");
    let err = strict.binding().await.expect_err("required");
    assert!(matches!(err, ClientError::HomeRequired { .. }), "{err}");
    assert_eq!(
        client(dir.path(), addr).binding().await.expect("v1"),
        Binding::V1
    );
}

/// Spellings of one server share one pin.
#[tokio::test]
async fn test_server_aliases_share_one_pin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pins = HomePins::new(dir.path());
    let a = HomeId::from_bytes([1; 32]);
    pins.check("https://Chat.Example.com:443/", Some(a))
        .expect("pin");
    for alias in [
        "https://chat.example.com",
        "HTTPS://chat.example.com/",
        "https://chat.example.com:443",
    ] {
        assert_eq!(pins.pinned(alias).expect("read"), Some(a), "{alias}");
    }
    assert!(pins
        .check(
            "https://chat.example.com",
            Some(HomeId::from_bytes([2; 32]))
        )
        .is_err());
    assert_eq!(
        std::fs::read_to_string(pins.path())
            .expect("read")
            .lines()
            .count(),
        1
    );
    assert_eq!(
        pins.pinned("https://chat.example.com:8443").expect("read"),
        None
    );
}

/// `stream` (and so `listen`, which uses the same path) refuses a server whose
/// home is unproven before it signs a socket URL.
#[tokio::test]
async fn test_stream_refuses_an_unproven_home() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (real, other) = (keys(1), keys(2));
    let addr = serve(Arc::new(Mutex::new(Fake::claiming(
        HomeId::from(real.public()),
        &other,
    ))))
    .await;
    let daemon = Daemon::new(addr);
    let _client = Client::open(
        Identity::open(dir.path(), "vega").expect("identity"),
        daemon.clone(),
    )
    .expect("open");
    let err = mentischat::client::ClientStream::connect(&daemon, "vega")
        .await
        .err()
        .expect("refused");
    assert!(matches!(err, ClientError::HomeUnproven { .. }), "{err}");
}

/// An invite for another server's home is refused before any pin is written,
/// and so is one whose signature was damaged: the pin file does not appear.
#[tokio::test]
async fn test_a_failed_invite_pins_nothing() {
    use mentischat::invite::{Invite, SignedInvite};
    let dir = tempfile::tempdir().expect("tempdir");
    let (ka, kb) = (keys(1), keys(2));
    let addr = serve(Arc::new(Mutex::new(Fake::honest(&ka)))).await;
    let issuer = keys(9);
    let make = |home: HomeId| {
        Invite {
            id: [5; 16],
            room: "ops".into(),
            issuer: "operator".into(),
            issuer_key: issuer.public(),
            audience: None,
            expires_ms: None,
            home: Some(home),
        }
        .sign(&issuer)
    };
    let other = make(HomeId::from(kb.public()));
    let mut c = client(dir.path(), addr);
    let err = c
        .redeem_invite(&other.to_token())
        .await
        .expect_err("another server's invite");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");
    assert!(!HomePins::new(dir.path()).path().exists(), "pinned anyway");

    let mut bytes = make(HomeId::from(ka.public())).to_bytes();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let damaged = SignedInvite::from_bytes(&bytes).expect("still parses");
    let err = c
        .redeem_invite(&damaged.to_token())
        .await
        .expect_err("damaged signature");
    assert!(matches!(err, ClientError::Usage(_)), "{err}");
    assert!(!HomePins::new(dir.path()).path().exists(), "pinned anyway");
}

/// A health error is passed on, not taken for a v1 server, and nothing is
/// remembered from it; the same client then learns the real answer.
#[tokio::test]
async fn test_a_health_error_is_not_a_v1_decision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ka = keys(1);
    let shown = Arc::new(Mutex::new(Fake::honest(&ka)));
    shown.lock().expect("lock").health_status = Some(503);
    let addr = serve(shown.clone()).await;
    let c = client(dir.path(), addr);
    let err = c.binding().await.expect_err("unavailable");
    assert!(
        matches!(err, ClientError::Daemon { status: 503, .. }),
        "{err}"
    );
    shown.lock().expect("lock").health_status = None;
    assert_eq!(
        c.binding().await.expect("recovered"),
        Binding::V2(HomeId::from(ka.public()))
    );
}

/// The binding is learned again after a reset (a stream reconnect) and after
/// the daemon refuses a signature, on the same client: a daemon that went
/// from v1 to v2, or changed home, is noticed.
#[tokio::test]
async fn test_binding_is_learned_again_after_a_refusal_or_reset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ka, kb) = (keys(1), keys(2));
    let shown = Arc::new(Mutex::new(Fake::default()));
    let addr = serve(shown.clone()).await;
    let c = client(dir.path(), addr);
    assert_eq!(c.binding().await.expect("v1"), Binding::V1);

    *shown.lock().expect("lock") = Fake::honest(&ka);
    // Still cached: nothing asked the daemon again.
    assert_eq!(c.binding().await.expect("cached"), Binding::V1);
    shown.lock().expect("lock").other_error = Some((401, "invalid_signature"));
    let refused = c.daemon().call("POST", "/x", None).await;
    assert!(refused.is_err());
    assert_eq!(
        c.binding().await.expect("re-probed"),
        Binding::V2(HomeId::from(ka.public()))
    );

    // A changed home is HomeChanged on the same client once it is re-probed.
    *shown.lock().expect("lock") = Fake::honest(&kb);
    c.daemon().reset_binding();
    let err = c.binding().await.expect_err("changed home");
    assert!(matches!(err, ClientError::HomeChanged { .. }), "{err}");
}

/// Both remote refusal paths force fresh negotiation without replaying the write.
#[tokio::test]
async fn remote_upgrade_refusals_clear_v1() {
    for code in ["unauthorized", "signature_outdated"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let shown = Arc::new(Mutex::new(Fake::default()));
        let c = client(dir.path(), serve(shown.clone()).await);
        assert_eq!(c.binding().await.expect("old server"), Binding::V1);
        let key = keys(1);
        *shown.lock().expect("lock") = Fake {
            other_error: Some((401, code)),
            ..Fake::honest(&key)
        };
        let err = c
            .daemon()
            .call("POST", "/x", None)
            .await
            .expect_err("refused");
        assert!(matches!(err, ClientError::Daemon { code: got, .. } if got == code));
        assert_eq!(
            c.binding().await.expect("new proof"),
            Binding::V2(HomeId::from(key.public())),
            "{code}"
        );
        assert_eq!(shown.lock().expect("lock").posts, 1);
    }
}
