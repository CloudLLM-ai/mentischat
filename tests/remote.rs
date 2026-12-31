#![cfg(feature = "e2e")]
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
    assert!(
        v.get("gateway").is_none(),
        "the remote listener does not say what runs on loopback: {v}"
    );
    let (status, _) = send(&s, call("GET", "/skill")).await;
    assert_eq!(status, 200);
    let (status, v) = send(
        &s,
        call("GET", "/health").header("origin", "https://evil.example"),
    )
    .await;
    assert_eq!((status, v["error"].as_str()), (403, Some("forbidden")));
}

/// A leased pull and its acknowledgement are agent routes on the remote
/// listener: signed by the agent whose inbox they name, and refused for
/// anyone else.
#[tokio::test]
async fn a_leased_pull_and_its_ack_need_the_inbox_owners_signature() {
    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();

    let (status, v) = send(
        &s,
        call("GET", "/inboxes/alice?lease_ms=5000").signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let ack = || call("POST", "/inboxes/alice/ack").body(json!({ "up_to": 1 }));
    let (status, v) = send(&s, ack()).await;
    assert_eq!((status, v["error"].as_str()), (401, Some("unauthorized")));
    let (status, v) = send(&s, ack().signed("bob", &bob, ts, 2)).await;
    assert_eq!((status, v["error"].as_str()), (403, Some("forbidden")));
    let (status, v) = send(&s, ack().signed("alice", &alice, ts, 3)).await;
    assert_eq!((status, v["acked"].as_u64()), (200, Some(0)), "{v}");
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

// ---------------------------------------------------------------------------
// Settings, the command line and TLS files
// ---------------------------------------------------------------------------

use mentischat::client::cli::{parse_with, Command};
use mentischat::client::Endpoint;
use mentischat::remote::{remote_config, tls_acceptor, TlsFiles};

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
    }
}

#[test]
fn a_remote_dashboard_without_a_remote_address_is_refused_not_ignored() {
    let error = remote_config(env(&[("MENTISCHAT_REMOTE_DASHBOARD", "1")])).unwrap_err();
    assert!(
        error.to_string().contains("needs MENTISCHAT_REMOTE_ADDR"),
        "{error}"
    );
    // Off, or unset, there is nothing to refuse.
    assert_eq!(
        remote_config(env(&[("MENTISCHAT_REMOTE_DASHBOARD", "0")])).unwrap(),
        None
    );
}

#[test]
fn the_remote_listener_is_configured_from_the_environment() {
    assert_eq!(remote_config(env(&[])).unwrap(), None);
    assert_eq!(
        remote_config(env(&[("MENTISCHAT_REMOTE_ADDR", "")])).unwrap(),
        None
    );
    let tls = remote_config(env(&[
        ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:443"),
        ("MENTISCHAT_TLS_CERT", "/c.pem"),
        ("MENTISCHAT_TLS_KEY", "/k.pem"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(tls.addr, "0.0.0.0:443".parse().unwrap());
    assert_eq!(
        tls.tls,
        Some(TlsFiles {
            cert: "/c.pem".into(),
            key: "/k.pem".into()
        })
    );
    let plain = remote_config(env(&[
        ("MENTISCHAT_REMOTE_ADDR", "[::]:9481"),
        ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
    ]))
    .unwrap()
    .unwrap();
    assert!(plain.tls.is_none());

    for (why, pairs) in [
        ("a bad address", vec![("MENTISCHAT_REMOTE_ADDR", "nowhere")]),
        (
            "no TLS and no opt-out",
            vec![("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:1")],
        ),
        (
            "a certificate without its key",
            vec![
                ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:1"),
                ("MENTISCHAT_TLS_CERT", "/c.pem"),
            ],
        ),
        (
            "TLS and plaintext together",
            vec![
                ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:1"),
                ("MENTISCHAT_TLS_CERT", "/c.pem"),
                ("MENTISCHAT_TLS_KEY", "/k.pem"),
                ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
            ],
        ),
        (
            "a bad plaintext flag",
            vec![
                ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:1"),
                ("MENTISCHAT_REMOTE_PLAINTEXT", "yes"),
            ],
        ),
    ] {
        assert!(remote_config(env(&pairs)).is_err(), "{why}");
    }
}

#[test]
fn tls_files_that_are_missing_or_wrong_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let files = |cert: &str, key: &str| TlsFiles {
        cert: dir.path().join(cert),
        key: dir.path().join(key),
    };
    let err = tls_acceptor(&files("nope.pem", "nope.key")).err().unwrap();
    assert!(err.contains("nope.pem"), "{err}");

    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(dir.path().join("c.pem"), made.cert.pem()).unwrap();
    let err = tls_acceptor(&files("c.pem", "nope.key")).err().unwrap();
    assert!(err.contains("nope.key"), "{err}");

    std::fs::write(dir.path().join("empty.pem"), "").unwrap();
    let err = tls_acceptor(&files("empty.pem", "nope.key")).err().unwrap();
    assert!(err.contains("no certificate"), "{err}");

    // A key from another certificate does not match.
    let other = rcgen::generate_simple_self_signed(vec!["other".to_string()]).unwrap();
    std::fs::write(dir.path().join("k.pem"), other.signing_key.serialize_pem()).unwrap();
    let err = tls_acceptor(&files("c.pem", "k.pem")).err().unwrap();
    assert!(err.contains("do not match"), "{err}");

    std::fs::write(
        dir.path().join("good.pem"),
        made.signing_key.serialize_pem(),
    )
    .unwrap();
    assert!(tls_acceptor(&files("c.pem", "good.pem")).is_ok());
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_client_command_line_names_a_remote_server() {
    let run = |a: &[&str], pairs: &[(&str, &str)]| parse_with(&args(a), env(pairs));
    let endpoint = |c| match c {
        Ok(Command::Run { endpoint, .. }) => endpoint,
        other => panic!("{other:?}"),
    };

    assert_eq!(
        endpoint(run(&["run", "--agent", "a"], &[])),
        Endpoint::Local(mentischat::BIND_ADDR)
    );
    assert_eq!(
        endpoint(run(
            &[
                "run",
                "--agent",
                "a",
                "--server",
                "https://chat.example.com",
                "--ca-file",
                "/ca.pem"
            ],
            &[]
        )),
        Endpoint::Remote {
            url: "https://chat.example.com".into(),
            ca_file: Some("/ca.pem".into())
        }
    );
    // The environment is the default; a flag overrides it.
    let from_env = [("MENTISCHAT_SERVER", "https://env.example.com")];
    assert_eq!(
        endpoint(run(&["run", "--agent", "a"], &from_env)),
        Endpoint::Remote {
            url: "https://env.example.com".into(),
            ca_file: None
        }
    );
    assert_eq!(
        endpoint(run(
            &["run", "--agent", "a", "--addr", "127.0.0.1:9999"],
            &from_env
        )),
        Endpoint::Local("127.0.0.1:9999".parse().unwrap()),
        "an explicit loopback address beats the environment"
    );
    // Both on the command line is a mistake; a non-loopback --addr points at --server.
    assert!(run(
        &[
            "run",
            "--agent",
            "a",
            "--addr",
            "127.0.0.1:1",
            "--server",
            "https://x.example"
        ],
        &[]
    )
    .is_err());
    let err = run(&["run", "--agent", "a", "--addr", "10.0.0.5:9480"], &[]).unwrap_err();
    assert!(err.0.contains("--server"), "{err}");

    assert_eq!(
        run(
            &[
                "notify-url",
                "--agent",
                "a",
                "--server",
                "https://x.example"
            ],
            &[]
        ),
        Ok(Command::NotifyUrl {
            agent: "a".into(),
            harness: None,
            endpoint: Endpoint::Remote {
                url: "https://x.example".into(),
                ca_file: None
            }
        })
    );
}

#[test]
fn a_socket_url_signs_in_its_query_for_a_remote_server() {
    use mentischat::client::Daemon;
    let keys = Keypair::from_seed([1; 32]);
    let local = Daemon::new("127.0.0.1:9480".parse().unwrap());
    assert_eq!(
        local.socket_url("/notify", "alice").unwrap(),
        "ws://127.0.0.1:9480/notify?agent=alice"
    );
    let remote = Daemon::remote("https://chat.example.com:9481", None).unwrap();
    assert!(
        remote.socket_url("/notify", "alice").is_err(),
        "not signing"
    );
    // Signing, but its home is not learned yet: no URL is made (the format is
    // checked against a daemon that has proved its home in client_remote_home).
    let err = remote
        .signing_as("alice", keys)
        .socket_url("/notify", "alice")
        .expect_err("home not learned");
    assert!(err.to_string().contains("ensure_bound"), "{err}");
}

// ---------------------------------------------------------------------------
// The opt-in dashboard
// ---------------------------------------------------------------------------

fn dashboard_server(pin: &str) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("remote-dash"))
            .unwrap()
            .with_signatures_required(),
    );
    let config = mentischat::dashboard::DashboardConfig {
        pin: Some(pin.to_string()),
        ..Default::default()
    };
    let addr: SocketAddr = "0.0.0.0:9481".parse().unwrap();
    Server {
        _dir: dir,
        app: mentischat::build_remote_router(bus, addr, Some(config)),
    }
}

async fn raw(
    s: &Server,
    request: http::Request<axum::body::Body>,
) -> http::Response<axum::body::Body> {
    let mut request = request;
    let peer: SocketAddr = "203.0.113.9:50000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    s.app.clone().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn the_dashboard_is_served_remotely_only_when_asked_for_and_behind_its_pin() {
    // Not asked for: not there.
    let off = server();
    let r = raw(
        &off,
        http::Request::builder()
            .uri("/dashboard/login")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), 404);

    let on = dashboard_server("654321");
    // The page needs no agent signature, and a browser's Origin is fine here.
    let r = raw(
        &on,
        http::Request::builder()
            .uri("/dashboard/login")
            .header("host", HOST)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), 200);
    assert!(r.headers().contains_key("content-security-policy"));
    // The page is behind the PIN.
    let r = raw(
        &on,
        http::Request::builder()
            .uri("/dashboard")
            .header("host", HOST)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), 303);

    let login = |pin: &str, origin: &str| {
        http::Request::builder()
            .method("POST")
            .uri("/dashboard/login")
            .header("host", HOST)
            .header("origin", origin)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(format!("pin={pin}")))
            .unwrap()
    };
    // A post from another site is refused; a wrong PIN too.
    let r = raw(&on, login("654321", "https://evil.example")).await;
    assert_eq!(r.status(), 403);
    let r = raw(&on, login("wrong-pin-wrong", &format!("https://{HOST}"))).await;
    assert!(
        !r.headers().contains_key("set-cookie"),
        "a wrong PIN logs nobody in"
    );
    // The right PIN from its own page logs in, with a cookie only TLS carries.
    let r = raw(&on, login("654321", &format!("https://{HOST}"))).await;
    assert_eq!(r.status(), 303);
    let cookie = r.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("Secure")
            && cookie.contains("SameSite=Strict"),
        "{cookie}"
    );

    // Everything else still wants a signature.
    let (status, _) = send(&on, call("GET", "/inboxes/alice")).await;
    assert_eq!(status, 401);
}

#[test]
fn a_remote_dashboard_needs_a_valid_pin() {
    let base = [
        ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:443"),
        ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
        ("MENTISCHAT_REMOTE_DASHBOARD", "1"),
    ];
    assert!(
        remote_config(env(&base)).is_err(),
        "no PIN: a stranger could set it"
    );
    let mut short = base.to_vec();
    short.push(("MENTISCHAT_DASHBOARD_PIN", "12345"));
    assert!(remote_config(env(&short)).is_err(), "a short PIN");
    let mut ok = base.to_vec();
    ok.push(("MENTISCHAT_DASHBOARD_PIN", "123456"));
    assert!(remote_config(env(&ok)).unwrap().unwrap().dashboard);
    let long = "x".repeat(129);
    ok[3] = ("MENTISCHAT_DASHBOARD_PIN", &long);
    assert!(remote_config(env(&ok)).is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap();
    ok[3] = ("MENTISCHAT_DIR", path);
    let file = dir.path().join("dashboard.pin");
    mentischat::private::write_private_file(&file, b"corrupt").unwrap();
    assert!(remote_config(env(&ok)).is_err());
    let valid_pin = format!("v1 {} {}", "ab".repeat(16), "cd".repeat(32));
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&file, &valid_pin).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(remote_config(env(&ok)).is_err(), "loose dashboard.pin");
    mentischat::private::write_private_file(&file, valid_pin.as_bytes()).unwrap();
    assert!(remote_config(env(&ok)).unwrap().unwrap().dashboard);
    let mut bad = base.to_vec();
    bad[2] = ("MENTISCHAT_REMOTE_DASHBOARD", "maybe");
    assert!(remote_config(env(&bad)).is_err());
    // Off by default.
    let off = [
        ("MENTISCHAT_REMOTE_ADDR", "0.0.0.0:443"),
        ("MENTISCHAT_REMOTE_PLAINTEXT", "1"),
    ];
    assert!(!remote_config(env(&off)).unwrap().unwrap().dashboard);
}

// ---------------------------------------------------------------------------
// Edges
// ---------------------------------------------------------------------------

#[tokio::test]
async fn malformed_credentials_and_bodies_are_turned_away() {
    let s = server();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&s, "alice", &alice).await;
    let ts = now_ms();

    // Headers that are not a well-formed MentisChat credential.
    for junk in [
        "Bearer abc",
        "MentisChat agent=alice",
        "MentisChat agent=alice ts=x nonce=00 sig=00",
        "MentisChat agent=alice ts=1 nonce=00 sig=00 extra=1",
        "MentisChat agentalice",
    ] {
        let (status, _) = send(
            &s,
            call("GET", "/inboxes/alice")
                .header("authorization", junk)
                .from("192.0.2.1"),
        )
        .await;
        assert_eq!(status, 401, "{junk}");
    }
    // A name that cannot be a name.
    let bad = authorization(
        "no spaces!",
        &alice,
        (HOST, "GET", "/inboxes/alice"),
        b"",
        (ts, [1; 16]),
    );
    let (status, _) = send(
        &s,
        call("GET", "/inboxes/alice").header("authorization", &bad),
    )
    .await;
    assert_eq!(status, 401);

    // A message body that is not JSON, and one that is too large.
    let signed = |body: &str| {
        let value = authorization(
            "alice",
            &alice,
            (HOST, "POST", "/messages"),
            body.as_bytes(),
            (ts, [2; 16]),
        );
        (body.to_string(), value)
    };
    let (body, value) = signed("not json");
    let mut request = http::Request::builder()
        .method("POST")
        .uri("/messages")
        .header("host", HOST)
        .header("authorization", value)
        .body(axum::body::Body::from(body))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("203.0.113.7:1".parse::<SocketAddr>().unwrap()));
    let response = s.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 400);

    let big = "x".repeat(1024 * 1024 + 1);
    let mut request = http::Request::builder()
        .method("POST")
        .uri("/messages")
        .header("host", HOST)
        .body(axum::body::Body::from(big))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("203.0.113.7:1".parse::<SocketAddr>().unwrap()));
    let response = s.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 413);

    // A path that names no agent.
    let (status, _) = send(&s, call("GET", "/inboxes/").signed("alice", &alice, ts, 3)).await;
    assert_eq!(status, 404);
    // Query names are percent-decoded before they are compared.
    let (status, _) = send(
        &s,
        call("GET", "/rooms?agent=al%69ce").signed("alice", &alice, ts, 4),
    )
    .await;
    assert_eq!(status, 200);
    // A send with no `from` acts as nobody.
    let (status, _) = send(
        &s,
        call("POST", "/messages")
            .body(json!({ "to": "bob", "body": "x" }))
            .signed("alice", &alice, ts, 5),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn mcp_calls_that_need_no_signature_and_those_that_do() {
    let s = server();
    let ts = now_ms();
    for method in ["initialize", "ping", "resources/list", "prompts/list"] {
        let (status, _) = send(&s, call("POST", "/mcp").body(rpc(method, json!({})))).await;
        assert_ne!(status, 401, "{method}");
        assert_ne!(status, 403, "{method}");
    }
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let (status, _) = send(&s, call("POST", "/mcp").body(note)).await;
    assert_ne!(status, 401);
    // An unknown method is not waved through.
    let (status, _) = send(
        &s,
        call("POST", "/mcp").body(rpc("admin/everything", json!({}))),
    )
    .await;
    assert_eq!(status, 401);
    // A call with no method is not JSON-RPC.
    let (status, _) = send(&s, call("POST", "/mcp").body(json!({ "id": 1 }))).await;
    assert_eq!(status, 400);
    // A websocket URL with no signature at all.
    let (status, _) = send(&s, call("GET", "/ws?agent=alice")).await;
    assert_eq!(status, 401);
    let _ = ts;
}

#[test]
fn a_server_url_is_checked_before_anything_is_sent() {
    use mentischat::client::Daemon;
    for bad in [
        "not a url",
        "https://",
        "ftp://chat.example.com",
        "https://chat.example.com/path",
        "https://chat.example.com/?q=1",
    ] {
        assert!(Daemon::remote(bad, None).is_err(), "{bad}");
    }
    let remote = Daemon::remote("https://chat.example.com:8443", None).unwrap();
    assert!(remote.is_remote());
    assert_eq!(remote.base_url(), "https://chat.example.com:8443");
    assert_eq!(remote.addr(), None);
    let plain = Daemon::remote("http://localhost:9481", None).unwrap();
    assert_eq!(plain.base_url(), "http://localhost:9481");
    let local = Daemon::local();
    assert!(!local.is_remote());
    assert_eq!(format!("{local:?}"), "Daemon(http://127.0.0.1:9480)");
    // Signing changes nothing on loopback.
    let still_local = local.signing_as("a", Keypair::from_seed([1; 32]));
    assert!(still_local
        .socket_url("/notify", "a")
        .unwrap()
        .starts_with("ws://"));
    assert!(mentischat::client::Endpoint::Local(mentischat::BIND_ADDR)
        .daemon()
        .is_ok());
    assert!(mentischat::client::Endpoint::Remote {
        url: "https://x.example".into(),
        ca_file: None
    }
    .daemon()
    .is_ok());
    let missing = Daemon::remote("https://x.example", Some(std::path::Path::new("/no/ca")));
    assert!(missing.is_err());
}

/// Any signed agent reads the roster and takes a key package, a read of rooms
/// must name its agent, and a registration over MCP counts against the same
/// per-address limit as one over REST.
#[tokio::test]
async fn any_signed_agent_reads_the_roster_and_mcp_registrations_are_limited() {
    let s = server();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&s, "alice", &alice).await;
    let ts = now_ms();

    let (status, v) = send(&s, call("GET", "/agents")).await;
    assert_eq!(status, 401, "{v}");
    let (status, v) = send(&s, call("GET", "/agents").signed("alice", &alice, ts, 1)).await;
    assert_eq!(status, 200, "{v}");
    assert!(v["agents"].is_array(), "{v}");
    let (status, v) = send(
        &s,
        call("POST", "/agents/alice/keypackages/take").signed("alice", &alice, ts, 2),
    )
    .await;
    assert_ne!(status, 401, "{v}");

    let (status, v) = send(&s, call("GET", "/rooms").signed("alice", &alice, ts, 3)).await;
    assert_eq!(
        (status, v["reason"].as_str()),
        (403, Some("agent is required")),
        "{v}"
    );

    let mut limited = None;
    for i in 0..40 {
        let register = rpc(
            "tools/call",
            json!({ "name": "register", "arguments": { "agent": format!("mcp{i}") } }),
        );
        let (status, _) = send(
            &s,
            call("POST", "/mcp").body(register).from("198.51.100.30"),
        )
        .await;
        if status == 429 {
            limited = Some(i);
            break;
        }
    }
    assert!(limited.is_some_and(|i| i >= 30), "{limited:?}");
}

/// Covers the remaining remote allowlist routes, percent-decoding past index 2,
/// bodies larger than 2 KiB, and refusing query-string credentials on REST routes.
#[tokio::test]
async fn remote_allowlist_routes_medium_bodies_percent_decode_and_query_creds_rules() {
    use mentischat::signed::{key_packages_payload, SignedOp};

    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();

    // Body > 2048 bytes (1024 + 1024) and <= 1 MiB is accepted by the guard (reaches handler -> 401 signature_required, not 413).
    let medium_body = json!({ "from": "alice", "to": "bob", "body": "a".repeat(4096) });
    let (status, v) = send(
        &s,
        call("POST", "/messages")
            .body(medium_body)
            .signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (401, Some("signature_required")),
        "{v}"
    );

    // GET /agents/{a}/key and /whois are served to any signed agent.
    let (status, v) = send(
        &s,
        call("GET", "/agents/alice/key").signed("bob", &bob, ts, 2),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let (status, v) = send(
        &s,
        call("GET", "/agents/alice/whois").signed("bob", &bob, ts, 3),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // PUT /agents/{a}/keypackages (PathAgent) and POST /agents/{a}/keypackages/take (Anyone).
    let pkgs = vec![vec![1u8, 2, 3, 4]];
    let pkg_sig = alice.sign(&key_packages_payload("alice", 1, &pkgs, None));
    let pkg_body = json!({
        "counter": 1,
        "key_packages": ["01020304"],
        "signature": pkg_sig.to_hex(),
    });
    let (status, _) = send(
        &s,
        call("PUT", "/agents/alice/keypackages")
            .body(pkg_body.clone())
            .signed("bob", &bob, ts, 4),
    )
    .await;
    assert_eq!(status, 403, "PathAgent refuses bob");
    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/keypackages")
            .body(pkg_body)
            .signed("alice", &alice, ts, 5),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let (status, v) = send(
        &s,
        call("POST", "/agents/alice/keypackages/take")
            .body(json!({ "requester": "bob" }))
            .signed("bob", &bob, ts, 6),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // POST /signed/ops (Anyone) reaches the signed ops handler.
    let create = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    let op_sig = alice.sign(&create.payload("ops", "alice", 1));
    let (status, v) = send(
        &s,
        call("POST", "/signed/ops")
            .body(json!({
                "agent": "alice",
                "room": "ops",
                "counter": 1,
                "op": "create",
                "description": "",
                "signature": op_sig.to_hex(),
            }))
            .signed("alice", &alice, ts, 7),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // Percent-decoding at index 3 (`3 * 3 = 9 > len 7`, whereas `3 + 3 = 6 <= 7`).
    let (status, v) = send(
        &s,
        call("GET", "/rooms?agent=ali%63e").signed("alice", &alice, ts, 8),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // Query-string credentials (`mc_ts`, `mc_nonce`, `mc_sig`) are only accepted on /ws and /notify.
    let qs_rest = signed_query(&alice, HOST, "/rooms?agent=alice", (ts, [9; 16]));
    let (status, v) = send(&s, call("GET", &qs_rest)).await;
    assert_eq!((status, v["error"].as_str()), (401, Some("unauthorized")));
}

/// An agent changes its own role through the remote router: the route is the
/// agent's own (HTTP signature of the named agent), and the role itself is
/// signed by the name's key. It cannot make itself a Leader (only the operator
/// or a Chief of Staff makes one). Another agent's HTTP signature is refused,
/// and a role signed by another key fails.
#[tokio::test]
async fn an_agent_sets_its_own_role_through_the_remote_listener() {
    use mentischat::signed::set_role_payload;
    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();
    let body = |keys: &Keypair, counter: u64, role: &str| {
        json!({
            "role": role, "counter": counter,
            "signature": keys.sign(&set_role_payload("alice", counter, role)).to_hex(),
        })
    };

    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/role")
            .body(body(&alice, 4, "lead"))
            .signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (403, Some("chief_required")),
        "{v}"
    );
    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/role")
            .body(body(&alice, 5, "member"))
            .signed("alice", &alice, ts, 9),
    )
    .await;
    assert_eq!((status, &v["role"]), (200, &Value::Null), "{v}");

    // Bob's HTTP signature does not speak for alice's path.
    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/role")
            .body(body(&bob, 6, "member"))
            .signed("bob", &bob, ts, 2),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (403, Some("forbidden")),
        "{v}"
    );
    // No signature at all.
    let (status, _) = send(
        &s,
        call("PUT", "/agents/alice/role").body(body(&alice, 6, "member")),
    )
    .await;
    assert_eq!(status, 401);
    // Alice's request, but the role signed by bob's key.
    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/role")
            .body(body(&bob, 7, "member"))
            .signed("alice", &alice, ts, 3),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (401, Some("invalid_signature")),
        "{v}"
    );
}

/// `POST /agents/{agent}/keypackages/take` must carry a `requester` that
/// matches the HTTP request's signer; another agent's name is refused `403`.
#[tokio::test]
async fn keypackage_take_requires_requester_to_be_the_signer() {
    let s = server();
    let alice = Keypair::from_seed([11; 32]);
    let bob = Keypair::from_seed([12; 32]);
    let mallory = Keypair::from_seed([13; 32]);
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    enroll(&s, "mallory", &mallory).await;
    let ts = now_ms();

    let pkgs = vec![vec![1u8, 2, 3, 4], vec![5u8, 6, 7, 8]];
    let pkg_sig = alice.sign(&mentischat::signed::key_packages_payload(
        "alice", 1, &pkgs, None,
    ));
    let (status, v) = send(
        &s,
        call("PUT", "/agents/alice/keypackages")
            .body(json!({
                "counter": 1,
                "key_packages": ["01020304", "05060708"],
                "signature": pkg_sig.to_hex(),
            }))
            .signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    // Mallory cannot name bob as requester.
    let (status, v) = send(
        &s,
        call("POST", "/agents/alice/keypackages/take")
            .body(json!({ "requester": "bob" }))
            .signed("mallory", &mallory, ts, 2),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (403, Some("forbidden")),
        "{v}"
    );

    // Missing requester is invalid_body.
    let (status, v) = send(
        &s,
        call("POST", "/agents/alice/keypackages/take")
            .body(json!({}))
            .signed("bob", &bob, ts, 3),
    )
    .await;
    assert_eq!(
        (status, v["error"].as_str()),
        (400, Some("invalid_body")),
        "{v}"
    );

    // Bob signing for himself (any case) succeeds.
    let (status, v) = send(
        &s,
        call("POST", "/agents/alice/keypackages/take")
            .body(json!({ "requester": "BOB" }))
            .signed("bob", &bob, ts, 4),
    )
    .await;
    assert_eq!(status, 200, "{v}");
}

/// Room topics over the remote listener: opening and closing one must be
/// signed (HTTP) by the agent the body names, listing by the agent the query
/// names, and the topic itself carries that agent's key proof.
#[tokio::test]
async fn topics_are_served_remotely_only_to_the_agent_that_signs() {
    use mentischat::signed::{close_topic_payload, set_topic_payload, SignedOp};
    use mentischat::topics::TopicEdit;

    let s = server();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&s, "alice", &alice).await;
    enroll(&s, "bob", &bob).await;
    let ts = now_ms();
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let (status, v) = send(
        &s,
        call("POST", "/signed/ops")
            .body(json!({
                "agent": "alice", "room": "ops", "counter": 1, "op": "create", "description": "",
                "public": true, "signature": alice.sign(&create.payload("ops", "alice", 1)).to_hex(),
            }))
            .signed("alice", &alice, ts, 1),
    )
    .await;
    assert_eq!(status, 200, "{v}");

    let edit = TopicEdit {
        topic_id: None,
        title: Some("Benchmarks".into()),
        progress: Some(40),
        note: None,
    };
    let body = json!({
        "agent": "alice", "title": "Benchmarks", "progress": 40, "counter": 10,
        "signature": alice.sign(&set_topic_payload("ops", "alice", 10, &edit)).to_hex(),
    });
    // Bob's HTTP signature cannot open a topic in Alice's name.
    let (status, v) = send(
        &s,
        call("POST", "/rooms/ops/topics")
            .body(body.clone())
            .signed("bob", &bob, ts, 2),
    )
    .await;
    assert_eq!(status, 403, "{v}");
    // A body that names no agent is refused before any handler.
    let (status, v) = send(
        &s,
        call("POST", "/rooms/ops/topics")
            .body(json!({ "title": "x" }))
            .signed("alice", &alice, ts, 3),
    )
    .await;
    assert_eq!(
        (status, v["reason"].as_str()),
        (400, Some("agent is required")),
        "{v}"
    );
    let (status, v) = send(
        &s,
        call("POST", "/rooms/ops/topics")
            .body(body)
            .signed("alice", &alice, ts, 4),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    let id = v["topic"]["id"].as_u64().expect("a topic id");

    // Listing is signed by the agent the query names.
    let (status, v) = send(
        &s,
        call("GET", "/rooms/ops/topics?agent=alice").signed("bob", &bob, ts, 5),
    )
    .await;
    assert_eq!(status, 403, "{v}");
    let (status, v) = send(
        &s,
        call("GET", "/rooms/ops/topics?agent=alice").signed("alice", &alice, ts, 6),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["topics"][0]["title"], "Benchmarks");
    assert_eq!(v["topics"][0]["progress"], 40);

    // Closing: Bob's signature is refused, Alice's closes it.
    let close = json!({
        "agent": "alice", "counter": 11,
        "signature": alice.sign(&close_topic_payload("ops", "alice", 11, id)).to_hex(),
    });
    let path = format!("/rooms/ops/topics/{id}/close");
    let (status, _) = send(
        &s,
        call("POST", &path)
            .body(close.clone())
            .signed("bob", &bob, ts, 7),
    )
    .await;
    assert_eq!(status, 403);
    let (status, v) = send(
        &s,
        call("POST", &path)
            .body(close)
            .signed("alice", &alice, ts, 8),
    )
    .await;
    assert_eq!(status, 200, "{v}");
}
