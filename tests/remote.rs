//! The remote listener's guard through the real remote router: what is served,
//! who may call it as whom, and what it refuses. No sockets: the connection's
//! address is attached to each request by hand.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use mentischat::bus::Bus;
use mentischat::remote::{authorization, signed_query};
use mentischat::signed::{register_key_payload, Keypair};

const HOST: &str = "chat.example.com";

struct Server {
    _dir: tempfile::TempDir,
    app: Router,
}

fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("remote"))
            .unwrap()
            .with_signatures_required(),
    );
    let addr: SocketAddr = "0.0.0.0:9481".parse().unwrap();
    Server {
        _dir: dir,
        app: mentischat::build_remote_router(bus, addr),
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
    fn from(mut self, ip: &'a str) -> Self {
        self.ip = ip;
        self
    }
    fn header(mut self, name: &'a str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
    /// Sign as `agent` at `ts` with `nonce`.
    fn signed(self, agent: &str, keys: &Keypair, ts: u64, nonce: u8) -> Self {
        let body = self.body.as_ref().map(Value::to_string).unwrap_or_default();
        let value = authorization(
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

/// Register `name` and bind `keys`, both unsigned: the one thing a stranger
/// may do.
async fn enroll(s: &Server, name: &str, keys: &Keypair) {
    let (status, v) = send(s, call("POST", "/agents").body(json!({ "agent": name }))).await;
    assert_eq!(status, 200, "{v}");
    let key = keys.public();
    let sig = keys.sign(&register_key_payload(name, &key));
    let (status, v) = send(
        s,
        call("PUT", &format!("/agents/{name}/key"))
            .body(json!({ "public_key": key.to_hex(), "signature": sig.to_hex() })),
    )
    .await;
    assert_eq!(status, 200, "{v}");
}

#[tokio::test]
async fn only_agent_routes_are_served_and_browsers_are_refused() {
    let s = server();
    for (method, path) in [
        ("GET", "/dashboard"),
        ("GET", "/dashboard/api/overview"),
        ("POST", "/rooms"),
        ("POST", "/rooms/x/members"),
        ("GET", "/mcp"),
        ("DELETE", "/mcp"),
        ("GET", "/nope"),
    ] {
        let (status, _) = send(&s, call(method, path)).await;
        assert_eq!(status, 404, "{method} {path}");
    }
    let (status, v) = send(&s, call("GET", "/health")).await;
    assert_eq!((status, &v["ok"]), (200, &json!(true)));
    let (status, _) = send(&s, call("GET", "/skill")).await;
    assert_eq!(status, 200);
    let (status, v) = send(
        &s,
        call("GET", "/health").header("origin", "https://evil.example"),
    )
    .await;
    assert_eq!((status, v["error"].as_str()), (403, Some("forbidden")));
}

#[tokio::test]
async fn reads_need_the_signature_of_the_agent_they_read() {
    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();

    // Unsigned: refused.
    let (status, v) = send(&s, call("GET", "/inboxes/alice?wait_ms=0")).await;
    assert_eq!((status, v["error"].as_str()), (401, Some("unauthorized")));

    // Signed as alice, for alice.
    let (status, v) = send(
        &s,
        call("GET", "/inboxes/alice?wait_ms=0").signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // Signed as bob, reading alice's inbox: a valid signature, the wrong name.
    let (status, v) = send(
        &s,
        call("GET", "/inboxes/alice?wait_ms=0").signed("bob", &bob, ts, 2),
    )
    .await;
    assert_eq!((status, v["error"].as_str()), (403, Some("forbidden")));
    let (status, _) = send(&s, call("GET", "/history/alice").signed("bob", &bob, ts, 3)).await;
    assert_eq!(status, 403);

    // Alice's signature under bob's name, a stranger's key, a stranger's name.
    let mallory = Keypair::from_seed([9; 32]);
    for (name, keys, nonce) in [
        ("bob", &alice, 4),
        ("alice", &mallory, 5),
        ("ghost", &mallory, 6),
    ] {
        let (status, _) = send(
            &s,
            call("GET", "/inboxes/alice?wait_ms=0").signed(name, keys, ts, nonce),
        )
        .await;
        assert_eq!(status, 401, "{name} with the wrong key");
    }
}

#[tokio::test]
async fn a_signature_is_good_once_for_one_request_in_the_window() {
    let s = server();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&s, "alice", &alice).await;
    let ts = now_ms();
    let get = |t| call("GET", t).signed("alice", &alice, ts, 7);

    let (status, _) = send(&s, get("/inboxes/alice?wait_ms=0")).await;
    assert_eq!(status, 200);
    // The same nonce again is a replay.
    let (status, v) = send(&s, get("/inboxes/alice?wait_ms=0")).await;
    assert_eq!((status, v["error"].as_str()), (401, Some("unauthorized")));

    // Stale or from the future.
    for skew in [now_ms() - 120_000, now_ms() + 120_000] {
        let (status, _) = send(
            &s,
            call("GET", "/inboxes/alice?wait_ms=0").signed("alice", &alice, skew, 8),
        )
        .await;
        assert_eq!(status, 401);
    }

    // A signature for one target does not carry to another.
    let signed_for_inbox = call("GET", "/inboxes/alice?wait_ms=0").signed("alice", &alice, ts, 9);
    let auth = signed_for_inbox.headers[0].1.clone();
    let (status, _) = send(
        &s,
        call("GET", "/inboxes/alice?wait_ms=5").header("authorization", &auth),
    )
    .await;
    assert_eq!(status, 401, "the query is signed");

    // Nor to another body.
    let post = call("POST", "/messages")
        .body(json!({ "from": "alice", "to": "bob", "body": "x" }))
        .signed("alice", &alice, ts, 10);
    let auth = post.headers[0].1.clone();
    let (status, _) = send(
        &s,
        call("POST", "/messages")
            .body(json!({ "from": "alice", "to": "bob", "body": "tampered" }))
            .header("authorization", &auth),
    )
    .await;
    assert_eq!(status, 401, "the body is signed");
}

#[tokio::test]
async fn a_request_sends_only_as_its_signer() {
    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();

    let forged = call("POST", "/messages")
        .body(json!({ "from": "alice", "to": "bob", "body": "hi" }))
        .signed("bob", &bob, ts, 1);
    let (status, v) = send(&s, forged).await;
    assert_eq!((status, v["error"].as_str()), (403, Some("forbidden")));

    let batch = call("POST", "/messages/batch")
        .body(json!([
            { "from": "bob", "to": "alice", "body": "ok" },
            { "from": "alice", "to": "bob", "body": "forged" },
        ]))
        .signed("bob", &bob, ts, 2);
    assert_eq!(send(&s, batch).await.0, 403);

    // As the signer it gets as far as the daemon, which wants a signed send.
    let own = call("POST", "/messages")
        .body(json!({ "from": "bob", "to": "alice", "body": "hi" }))
        .signed("bob", &bob, ts, 3);
    let (status, v) = send(&s, own).await;
    assert_eq!(
        (status, v["error"].as_str()),
        (401, Some("signature_required"))
    );

    // A room listing and room info name the asker.
    let (status, _) = send(
        &s,
        call("GET", "/rooms?agent=alice").signed("bob", &bob, ts, 4),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = send(
        &s,
        call("GET", "/rooms?agent=bob").signed("bob", &bob, ts, 5),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = send(&s, call("GET", "/rooms").signed("bob", &bob, ts, 6)).await;
    assert_eq!(status, 403, "no agent, no answer");
}

fn rpc(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

#[tokio::test]
async fn mcp_is_open_to_register_and_signed_for_everything_else() {
    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    let ts = now_ms();

    let (status, v) = send(&s, call("POST", "/mcp").body(rpc("tools/list", json!({})))).await;
    assert_eq!(status, 200, "{v}");

    let register = rpc(
        "tools/call",
        json!({ "name": "register", "arguments": { "agent": "alice" } }),
    );
    let (status, v) = send(&s, call("POST", "/mcp").body(register)).await;
    assert_eq!(status, 200, "{v}");
    let (status, _) = send(&s, call("POST", "/agents").body(json!({ "agent": "bob" }))).await;
    assert_eq!(status, 200);
    for (name, keys) in [("alice", &alice), ("bob", &bob)] {
        let key = keys.public();
        let sig = keys.sign(&register_key_payload(name, &key));
        let (status, _) = send(
            &s,
            call("PUT", &format!("/agents/{name}/key"))
                .body(json!({ "public_key": key.to_hex(), "signature": sig.to_hex() })),
        )
        .await;
        assert_eq!(status, 200);
    }

    let inbox = |agent: &str| {
        rpc(
            "tools/call",
            json!({ "name": "check_inbox", "arguments": { "agent": agent, "wait_ms": 0 } }),
        )
    };
    // Unsigned: refused. Signed as bob for alice: refused. As alice: served.
    let (status, _) = send(&s, call("POST", "/mcp").body(inbox("alice"))).await;
    assert_eq!(status, 401);
    let (status, _) = send(
        &s,
        call("POST", "/mcp")
            .body(inbox("alice"))
            .signed("bob", &bob, ts, 1),
    )
    .await;
    assert_eq!(status, 403);
    let (status, v) = send(
        &s,
        call("POST", "/mcp")
            .body(inbox("alice"))
            .signed("alice", &alice, ts, 2),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // A batch that smuggles in another name is refused whole.
    let batch = json!([inbox("alice"), inbox("bob")]);
    let (status, _) = send(
        &s,
        call("POST", "/mcp")
            .body(batch)
            .signed("alice", &alice, ts, 3),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = send(&s, call("POST", "/mcp").body(json!("nonsense"))).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn websockets_sign_in_their_url() {
    let s = server();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&s, "alice", &alice).await;
    let ts = now_ms();

    let unsigned = call("GET", "/notify?agent=alice");
    assert_eq!(send(&s, unsigned).await.0, 401);

    let url = signed_query(&alice, HOST, "/notify?agent=alice", (ts, [1; 16]));
    // The guard lets it through; the handler then wants a WebSocket upgrade.
    let (status, _) = send(&s, call("GET", &url)).await;
    assert_ne!(status, 401, "{url}");
    assert_ne!(status, 403, "{url}");

    // The same URL again is a replay; the agent in it is signed; a path swap fails.
    assert_eq!(send(&s, call("GET", &url)).await.0, 401);
    let other = url.replace("agent=alice", "agent=bob");
    assert_eq!(send(&s, call("GET", &other)).await.0, 401);
    let swapped =
        signed_query(&alice, HOST, "/notify?agent=alice", (ts, [2; 16])).replace("/notify", "/ws");
    assert_eq!(send(&s, call("GET", &swapped)).await.0, 401);
}

#[tokio::test]
async fn strangers_are_rate_limited_per_address() {
    let s = server();
    let mut last = 0;
    for i in 0..40 {
        let (status, _) = send(
            &s,
            call("POST", "/agents")
                .body(json!({ "agent": format!("spam{i}") }))
                .from("198.51.100.9"),
        )
        .await;
        last = status;
        if status == 429 {
            assert!(i >= 30, "limited only after {i} registrations");
            break;
        }
    }
    assert_eq!(last, 429);
    // Another address is unaffected.
    let (status, _) = send(
        &s,
        call("POST", "/agents")
            .body(json!({ "agent": "polite" }))
            .from("198.51.100.10"),
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn bad_credentials_get_an_address_locked_out() {
    let s = server();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&s, "alice", &alice).await;
    let mut locked = false;
    for _ in 0..80 {
        let (status, _) = send(
            &s,
            call("GET", "/inboxes/alice")
                .header(
                    "authorization",
                    "MentisChat agent=alice ts=1 nonce=00 sig=00",
                )
                .from("192.0.2.66"),
        )
        .await;
        if status == 429 {
            locked = true;
            break;
        }
    }
    assert!(locked, "guessing credentials is rate limited");
}
