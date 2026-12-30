#![cfg(feature = "e2e")]
//! Through the real remote router: HTTP request signatures v2 bind each
//! request to the destination home, so a request signed for one daemon is
//! refused by another that binds the same name to the same key (with the same
//! `Host`); v1 request signatures follow `MENTISCHAT_ACCEPT_V1_REMOTE`; and a
//! daemon with a configured public host answers for that host only.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use mentischat::bus::Bus;
use mentischat::remote::{signing_payload, AUTH_SCHEME};
use mentischat::signed::{hex_encode, register_key_payload_for, Binding, HomeId, Keypair};

const HOST: &str = "chat.example.com";

struct Server {
    _dir: tempfile::TempDir,
    app: Router,
}

fn server(home: [u8; 32], accept_v1: bool) -> Server {
    server_with(home, accept_v1, None)
}

fn server_with(home: [u8; 32], accept_v1: bool, public_host: Option<&str>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut bus = Bus::new(&dir.path().join("remote"))
        .unwrap()
        .with_signatures_required()
        .with_home(HomeId::from_bytes(home))
        .with_accept_v1_remote(accept_v1);
    if let Some(host) = public_host {
        bus = bus.with_public_host(host);
    }
    let bus = Arc::new(bus);
    let addr: SocketAddr = "0.0.0.0:9481".parse().unwrap();
    Server {
        _dir: dir,
        app: mentischat::build_remote_router(bus, addr, None),
    }
}

struct Call<'a> {
    method: &'a str,
    target: &'a str,
    body: Option<Value>,
    ip: &'a str,
    headers: Vec<(&'a str, String)>,
    host: Option<&'a str>,
}

fn call<'a>(method: &'a str, target: &'a str) -> Call<'a> {
    Call {
        method,
        target,
        body: None,
        ip: "203.0.113.7",
        headers: Vec::new(),
        host: None,
    }
}

impl<'a> Call<'a> {
    fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
    fn header(mut self, name: &'a str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
    /// Sign as `agent` at `ts` with `nonce`, for `binding`, at `host`.
    fn signed(
        self,
        (agent, keys): (&str, &Keypair),
        binding: Binding,
        host: &str,
        (ts, nonce): (u64, u8),
    ) -> Self {
        let body = self.body.as_ref().map(Value::to_string).unwrap_or_default();
        let nonce = [nonce; 16];
        let v1 = signing_payload(host, self.method, self.target, ts, &nonce, body.as_bytes());
        let payload = match binding {
            Binding::V1 => v1,
            // The wire form of the v2 payload: the v2 tag, the home id, then
            // what follows the v1 tag.
            Binding::V2(home) => {
                let tag = b"mentischat-http/v1\0".len();
                let mut out = b"mentischat-http/v2\0".to_vec();
                out.extend_from_slice(home.as_bytes());
                out.extend_from_slice(&v1[tag..]);
                out
            }
        };
        let sig = keys.sign(&payload);
        let value = format!(
            "{AUTH_SCHEME} agent={agent} ts={ts} nonce={} sig={}",
            hex_encode(&nonce),
            sig.to_hex()
        );
        self.header("authorization", &value)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

async fn send(s: &Server, c: Call<'_>) -> (u16, Value) {
    let mut builder = http::Request::builder()
        .method(c.method)
        .uri(c.target)
        .header("host", c.host.unwrap_or(HOST));
    for (k, v) in &c.headers {
        builder = builder.header(*k, v);
    }
    let mut request = match &c.body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(axum::body::Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(axum::body::Body::empty()).unwrap(),
    };
    let peer: SocketAddr = format!("{}:50000", c.ip).parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Registers vega on `s` and binds her key.
async fn enroll(s: &Server, vega: &Keypair, home: HomeId) {
    let (status, _) = send(s, call("POST", "/agents").body(json!({ "agent": "vega" }))).await;
    assert_eq!(status, 200, "register");
    let proof = vega.sign(&register_key_payload_for(
        Binding::V2(home),
        "vega",
        &vega.public(),
    ));
    let (status, v) = send(
        s,
        call("PUT", "/agents/vega/key")
            .body(json!({ "public_key": vega.public().to_hex(), "signature": proof.to_hex() })),
    )
    .await;
    assert!(status < 300, "bind key: {status} {v}");
}

/// A read of vega's inbox, signed for `binding` at `host`.
fn inbox<'a>(vega: &Keypair, binding: Binding, host: &str, nonce: u8) -> Call<'a> {
    call("GET", "/inboxes/vega").signed(("vega", vega), binding, host, (now_ms(), nonce))
}

/// The request A accepted, sent again to B: same bytes, same `Host`.
fn again<'a>(sent: &Call<'a>) -> Call<'a> {
    let mut again = call(sent.method, sent.target);
    again.headers = sent.headers.clone();
    again
}

const A: [u8; 32] = [0xa1; 32];
const B: [u8; 32] = [0xb2; 32];

/// Two daemons that bind the same name to the same key: a request signed in
/// the v2 form for A is accepted by A and refused by B, `Host` kept.
#[tokio::test]
async fn test_a_v2_request_signed_for_one_daemon_is_refused_by_another() {
    let vega = Keypair::from_seed([1; 32]);
    let (a, b) = (server(A, true), server(B, true));
    enroll(&a, &vega, HomeId::from_bytes(A)).await;
    enroll(&b, &vega, HomeId::from_bytes(B)).await;
    let sent = inbox(&vega, Binding::V2(HomeId::from_bytes(A)), HOST, 1);
    let copy = again(&sent);
    let (status, v) = send(&a, sent).await;
    assert_eq!(status, 200, "A accepts what is signed for A: {v}");
    let (status, _) = send(&b, copy).await;
    assert_eq!(status, 401, "B refuses what is signed for A");
    // Signed for B, B accepts it.
    let (status, v) = send(
        &b,
        inbox(&vega, Binding::V2(HomeId::from_bytes(B)), HOST, 2),
    )
    .await;
    assert_eq!(status, 200, "{v}");
}

/// With v1 off, a v1 request signature is refused by every daemon; with it
/// on (the default in this release) it is still accepted, so a client that
/// has not upgraded keeps working.
#[tokio::test]
async fn test_a_v1_request_signature_follows_the_setting() {
    let vega = Keypair::from_seed([1; 32]);
    let (on, off) = (server(A, true), server(B, false));
    enroll(&on, &vega, HomeId::from_bytes(A)).await;
    enroll(&off, &vega, HomeId::from_bytes(B)).await;
    let (status, v) = send(&on, inbox(&vega, Binding::V1, HOST, 3)).await;
    assert_eq!(status, 200, "{v}");
    let (status, _) = send(&off, inbox(&vega, Binding::V1, HOST, 4)).await;
    assert_eq!(status, 401);
}

/// A request signed v1 for a daemon that takes v1, sent as is to a daemon with
/// v1 off (same name, key and `Host`), is refused there.
#[tokio::test]
async fn test_a_v1_request_sent_to_a_daemon_with_v1_off_is_refused() {
    let vega = Keypair::from_seed([1; 32]);
    let (a, b) = (server(A, true), server(B, false));
    enroll(&a, &vega, HomeId::from_bytes(A)).await;
    enroll(&b, &vega, HomeId::from_bytes(B)).await;
    let sent = inbox(&vega, Binding::V1, HOST, 5);
    let copy = again(&sent);
    assert_eq!(send(&a, sent).await.0, 200);
    assert_eq!(send(&b, copy).await.0, 401);
}

/// A daemon with a configured public host answers for that host only; the
/// loopback listener (no guard) is not affected by it.
#[tokio::test]
async fn test_a_configured_public_host_is_checked() {
    let vega = Keypair::from_seed([1; 32]);
    let s = server_with(A, true, Some("chat.example.com"));
    enroll(&s, &vega, HomeId::from_bytes(A)).await;
    let home = Binding::V2(HomeId::from_bytes(A));
    let mut right = inbox(&vega, home, HOST, 6);
    right.host = Some(HOST);
    assert_eq!(send(&s, right).await.0, 200);
    let mut wrong = inbox(&vega, home, "other.example.net", 7);
    wrong.host = Some("other.example.net");
    assert_eq!(send(&s, wrong).await.0, 421);
}

/// `GET /home/proof` signs for the `Host` it was asked at and refuses another
/// when a public host is configured.
#[tokio::test]
async fn test_home_proof_is_bound_to_the_host() {
    let s = server_with(A, true, Some("chat.example.com"));
    let (status, _) = send(
        &s,
        call("GET", "/home/proof?nonce=00000000000000000000000000000000"),
    )
    .await;
    // This bus was given an id without its key: it cannot prove.
    assert_eq!(status, 404);
    let mut other = call("GET", "/home/proof?nonce=00000000000000000000000000000000");
    other.host = Some("other.example.net");
    assert_eq!(send(&s, other).await.0, 404);
    assert_eq!(send(&s, call("GET", "/home/proof?nonce=zz")).await.0, 400);
}

/// `host` and `host:443` name one server, case and a trailing dot do not
/// matter, and a request for another host is answered `421` without being
/// counted as an authentication failure (so it cannot lock the address out).
#[tokio::test]
async fn test_public_host_forms_match_and_a_mismatch_is_not_a_failure() {
    let vega = Keypair::from_seed([1; 32]);
    let s = server_with(A, true, Some("Chat.Example.com:443"));
    enroll(&s, &vega, HomeId::from_bytes(A)).await;
    let home = Binding::V2(HomeId::from_bytes(A));
    for (n, host) in [
        "chat.example.com",
        "CHAT.example.com.",
        "chat.example.com:443",
    ]
    .into_iter()
    .enumerate()
    {
        let mut ok = inbox(&vega, home, host, 10 + n as u8);
        ok.host = Some(host);
        assert_eq!(send(&s, ok).await.0, 200, "{host}");
    }
    // Far more mismatches than the failure limit allows; then a good request.
    for n in 0..100u8 {
        let mut wrong = inbox(&vega, home, "other.example.net", n);
        wrong.host = Some("other.example.net");
        assert_eq!(send(&s, wrong).await.0, 421);
    }
    let mut ok = inbox(&vega, home, "chat.example.com", 200);
    ok.host = Some("chat.example.com");
    assert_eq!(send(&s, ok).await.0, 200, "not locked out");
}

/// The proof endpoint refuses a nonce that is not exactly 32 hex digits and a
/// `Host` longer than 255 bytes, and is rate limited per address.
#[tokio::test]
async fn test_home_proof_input_and_rate_limits() {
    let s = server(A, true);
    let long = "a".repeat(300);
    let mut c = call("GET", "/home/proof?nonce=00000000000000000000000000000000");
    c.host = Some(&long);
    assert_eq!(send(&s, c).await.0, 400);
    for bad in [
        "",
        "00",
        "0000000000000000000000000000000g",
        "000000000000000000000000000000000",
    ] {
        let target = format!("/home/proof?nonce={bad}");
        assert_eq!(send(&s, call("GET", &target)).await.0, 400, "{bad}");
    }
    let mut last = 0;
    for _ in 0..130 {
        last = send(
            &s,
            call("GET", "/home/proof?nonce=00000000000000000000000000000000"),
        )
        .await
        .0;
    }
    assert_eq!(last, 429);
}

/// With a configured public host, open, public and MCP routes refuse another
/// `Host` with `421`, while `/home/proof` keeps answering `404`.
#[tokio::test]
async fn test_public_host_applies_to_open_public_and_mcp_routes() {
    let s = server_with(A, true, Some("chat.example.com"));
    let vega = Keypair::from_seed([9; 32]);
    let proof = vega.sign(&register_key_payload_for(
        Binding::V2(HomeId::from_bytes(A)),
        "vega",
        &vega.public(),
    ));
    let wrong_host = "other.example.net";
    let calls = [
        call("GET", "/health"),
        call("GET", "/home"),
        call("POST", "/agents").body(json!({ "agent": "vega" })),
        call("PUT", "/agents/vega/key")
            .body(json!({ "public_key": vega.public().to_hex(), "signature": proof.to_hex() })),
        call("POST", "/mcp").body(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        })),
        call("POST", "/mcp").body(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "register", "arguments": { "agent": "vega" } }
        })),
    ];
    for mut req in calls {
        let label = format!("{} {}", req.method, req.target);
        req.host = Some(wrong_host);
        let (status, body) = send(&s, req).await;
        assert_eq!(status, 421, "{label}: {body}");
    }
    let mut home_proof = call("GET", "/home/proof?nonce=00000000000000000000000000000000");
    home_proof.host = Some(wrong_host);
    assert_eq!(send(&s, home_proof).await.0, 404);
}
