#![cfg(feature = "e2e")]
//! Through the real remote router: a signed request made for one daemon is
//! refused by another that binds the same name to the same key, and v1 payloads
//! follow `MENTISCHAT_ACCEPT_V1_REMOTE`. v2 signed payloads bind every signature
//! to the destination home (server) identity.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use mentischat::bus::Bus;
use mentischat::remote::authorization_for;
use mentischat::signed::{direct_payload_for, register_key_payload_for, Binding, HomeId, Keypair};

const HOST: &str = "chat.example.com";

struct Server {
    _dir: tempfile::TempDir,
    app: Router,
}

fn server(home: [u8; 32], accept_v1: bool) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("remote"))
            .unwrap()
            .with_signatures_required()
            .with_home(HomeId::from_bytes(home))
            .with_accept_v1_remote(accept_v1),
    );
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
}

fn call<'a>(method: &'a str, target: &'a str) -> Call<'a> {
    Call {
        method,
        target,
        body: None,
        ip: "203.0.113.7",
        headers: Vec::new(),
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
    /// Sign as `agent` at `ts` with `nonce`.
    fn signed(self, agent: &str, keys: &Keypair, home: HomeId, (ts, nonce): (u64, u8)) -> Self {
        let body = self.body.as_ref().map(Value::to_string).unwrap_or_default();
        let value = authorization_for(
            Binding::V2(home),
            agent,
            keys,
            (HOST, self.method, self.target),
            body.as_bytes(),
            (ts, [nonce; 16]),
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
        .header("host", HOST);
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

/// Registers vega and orion on `s` and binds vega's key with a proof for
/// `binding`.
async fn enroll(s: &Server, vega: &Keypair, binding: Binding) {
    for who in ["vega", "orion"] {
        let (status, _) = send(s, call("POST", "/agents").body(json!({ "agent": who }))).await;
        assert_eq!(status, 200, "register {who}");
    }
    let proof = vega.sign(&register_key_payload_for(binding, "vega", &vega.public()));
    let (status, v) = send(
        s,
        call("PUT", "/agents/vega/key")
            .body(json!({ "public_key": vega.public().to_hex(), "signature": proof.to_hex() })),
    )
    .await;
    assert!(status < 300, "bind key: {status} {v}");
}

/// A direct message from vega to orion, signed for `binding`, authorized as
/// vega; returns the request so its exact bytes can be sent elsewhere.
fn direct<'a>(vega: &Keypair, binding: Binding, to: HomeId, nonce: u8) -> Call<'a> {
    let sig = vega.sign(&direct_payload_for(binding, "vega", "orion", 1, "hello"));
    call("POST", "/messages")
        .body(json!({
            "from": "vega", "to": "orion", "body": "hello",
            "counter": 1, "signature": sig.to_hex(),
        }))
        .signed("vega", vega, to, (now_ms(), nonce))
}

async fn home_of(s: &Server) -> HomeId {
    let (status, v) = send(s, call("GET", "/home")).await;
    assert_eq!(status, 200);
    v["home"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_request_made_for_one_server_is_refused_by_another() {
    let vega = Keypair::from_seed([1; 32]);
    let (a, b) = (server([0xa1; 32], false), server([0xb2; 32], false));
    let (home_a, home_b) = (home_of(&a).await, home_of(&b).await);
    assert_ne!(home_a, home_b);
    let (status, health) = send(&a, call("GET", "/health")).await;
    assert_eq!(status, 200);
    assert!(health["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "signed_v2"));
    assert_eq!(health["home"], home_a.to_hex());
    enroll(&a, &vega, Binding::V2(home_a)).await;
    enroll(&b, &vega, Binding::V2(home_b)).await;

    let for_a = direct(&vega, Binding::V2(home_a), home_a, 1);
    let (status, v) = send(&a, for_a).await;
    assert!(status < 300, "A accepts what is made for A: {status} {v}");
    // The same message body and message signature, carried by a request
    // that is itself signed for B: the message layer refuses it.
    let (status, v) = send(&b, direct(&vega, Binding::V2(home_a), home_b, 2)).await;
    assert_eq!(
        (status, v["error"].as_str()),
        (401, Some("invalid_signature"))
    );
}

#[tokio::test]
async fn v1_over_the_remote_listener_follows_the_setting() {
    let vega = Keypair::from_seed([1; 32]);
    let (on, off) = (server([0xa1; 32], true), server([0xb2; 32], false));
    for s in [&on, &off] {
        let home = home_of(s).await;
        enroll(s, &vega, Binding::V2(home)).await;
    }
    let (status, v) = send(&on, direct(&vega, Binding::V1, home_of(&on).await, 2)).await;
    assert!(
        status < 300,
        "v1 is accepted while the setting is on: {status} {v}"
    );
    let (status, v) = send(&off, direct(&vega, Binding::V1, home_of(&off).await, 3)).await;
    assert_eq!(
        (status, v["error"].as_str()),
        (401, Some("signature_outdated"))
    );
}
