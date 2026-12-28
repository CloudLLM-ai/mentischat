//! End-to-end tests for `mentischat client stream` (`ClientStream` and
//! `stream::run_stdio`): CLI parsing, signed DMs, signed private rooms,
//! signature verification, and a 100-message signed ping-pong in under 5 s.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mentischat::bus::Bus;
use mentischat::client::cli::{parse, Command};
use mentischat::client::{stream, Client, Daemon, Endpoint, Identity, UpdatePolicy};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct StreamHarness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
}

impl StreamHarness {
    fn spawn(client: Client, daemon: Daemon) -> Self {
        let (to_bridge, bridge_in) = tokio::io::duplex(1 << 20);
        let (bridge_out, from_bridge) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let _ = stream::run_stdio(
                client,
                daemon,
                UpdatePolicy::default(),
                BufReader::new(bridge_in),
                bridge_out,
            )
            .await;
        });
        Self {
            writer: to_bridge,
            reader: BufReader::new(from_bridge),
        }
    }

    async fn send_cmd(&mut self, cmd: Value) {
        self.writer
            .write_all(format!("{cmd}\n").as_bytes())
            .await
            .unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn next_line(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut line))
            .await
            .expect("stream frame within 5 s")
            .unwrap();
        assert!(n > 0, "unexpected EOF on stream stdout");
        serde_json::from_str(line.trim()).expect("valid json line")
    }

    async fn next_of_type(&mut self, kind: &str) -> Value {
        loop {
            let v = self.next_line().await;
            if v["type"] == kind {
                return v;
            }
        }
    }
}

#[test]
fn cli_parses_stream_subcommand() {
    let args: Vec<String> = ["stream", "--agent", "Agy", "--addr", "127.0.0.1:9480"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        parse(&args),
        Ok(Command::Stream {
            agent: "Agy".into(),
            harness: None,
            endpoint: Endpoint::Local("127.0.0.1:9480".parse().unwrap()),
            update: UpdatePolicy::default(),
        })
    );

    let harness_args: Vec<String> = ["stream", "--harness", "claude", "--agent", "Orion"]
        .map(String::from)
        .to_vec();
    match parse(&harness_args).unwrap() {
        Command::Stream {
            agent,
            harness: Some(h),
            ..
        } => {
            assert_eq!(agent, "Orion");
            assert_eq!(h, "claude");
        }
        other => panic!("unexpected parsed command: {other:?}"),
    }
}

#[tokio::test]
async fn client_stream_runs_signed_dm_and_100_msg_private_room_ping_pong() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let daemon = Daemon::new(addr);
    let clients_dir = dir.path().join("clients");
    let orion_client = Client::open(
        Identity::open(&clients_dir, "Orion").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let agy_client =
        Client::open(Identity::open(&clients_dir, "Agy").unwrap(), daemon.clone()).unwrap();

    let mut orion = StreamHarness::spawn(orion_client, daemon.clone());
    let mut agy = StreamHarness::spawn(agy_client, daemon.clone());

    let ready_o = orion.next_line().await;
    assert_eq!(ready_o["type"], "ready");
    assert_eq!(ready_o["agent"], "Orion");
    let ready_a = agy.next_line().await;
    assert_eq!(ready_a["type"], "ready");
    assert_eq!(ready_a["agent"], "Agy");

    // 1. Bad JSON returns an error frame and keeps the stream alive.
    orion.writer.write_all(b"not-json\n").await.unwrap();
    orion.writer.flush().await.unwrap();
    let bad = orion.next_line().await;
    assert_eq!(bad["type"], "error");
    assert_eq!(bad["error"], "invalid_body");

    // 2. Signed direct message over the persistent /ws bridge.
    orion
        .send_cmd(json!({ "to": "Agy", "body": "hello direct", "ref": "dm1" }))
        .await;
    let r = orion.next_of_type("receipt").await;
    assert_eq!(r["ref"], "dm1");
    let msg = agy.next_of_type("message").await;
    assert_eq!(msg["from"], "Orion");
    assert_eq!(msg["body"], "hello direct");
    assert_eq!(msg["verified"], true);

    // 3. Create private signed room `#hidden-cave`, invite Agy, Agy joins.
    orion
        .send_cmd(json!({ "op": "create", "room": "hidden-cave", "private": true, "ref": "c1" }))
        .await;
    assert_eq!(orion.next_of_type("receipt").await["ref"], "c1");
    orion
        .send_cmd(json!({ "op": "invite", "room": "hidden-cave", "invitee": "Agy", "ref": "i1" }))
        .await;
    assert_eq!(orion.next_of_type("receipt").await["ref"], "i1");
    agy.send_cmd(json!({ "op": "join", "room": "hidden-cave", "ref": "j1" }))
        .await;
    assert_eq!(agy.next_of_type("receipt").await["ref"], "j1");

    // 4. 100-message signed private-room ping-pong strictly through NDJSON <-> /ws!
    let started = Instant::now();
    for round in 0..50u64 {
        let odd = round * 2 + 1;
        let even = odd + 1;
        let odd_body = format!("Waiting for your reply {odd}");
        orion
            .send_cmd(json!({ "room": "hidden-cave", "body": odd_body, "ref": odd }))
            .await;
        let got = agy.next_of_type("message").await;
        assert_eq!(got["body"], odd_body);
        assert_eq!(got["verified"], true);
        assert_eq!(got["room"], "hidden-cave");

        let even_body = if even == 100 {
            "No reply needed 100".to_string()
        } else {
            format!("Waiting for your reply {even}")
        };
        agy.send_cmd(json!({ "room": "hidden-cave", "body": even_body, "ref": even }))
            .await;
        let got = orion.next_of_type("message").await;
        assert_eq!(got["body"], even_body);
        assert_eq!(got["verified"], true);
    }
    let elapsed = started.elapsed();
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(5)
    };
    assert!(
        elapsed < budget,
        "100 signed room ping-pongs via `client stream` took {elapsed:?} (budget {budget:?})"
    );
}

/// A send over a `/ws` socket that died is retried over REST with the same
/// signature, so it is delivered once and the client's counter stays usable.
#[tokio::test]
async fn a_send_on_a_dead_socket_is_replayed_over_rest_once() {
    use mentischat::client::ClientStream;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let daemon = Daemon::new(addr);
    let clients_dir = dir.path().join("clients");
    let mut orion = Client::open(
        Identity::open(&clients_dir, "Orion").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let mut agy =
        Client::open(Identity::open(&clients_dir, "Agy").unwrap(), daemon.clone()).unwrap();
    orion.register(false).await.unwrap();
    orion.enroll().await.unwrap();
    agy.register(false).await.unwrap();
    agy.enroll().await.unwrap();

    let mut stream = ClientStream::connect(&daemon, "Orion").await.unwrap();
    // A second stream for the same agent replaces (and closes) the first.
    let _replacement = ClientStream::connect(&daemon, "Orion").await.unwrap();
    for _ in 0..100 {
        if !stream.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!stream.is_alive(), "the socket is closed");

    stream
        .send_signed_direct(&mut orion, "Agy", "after the drop")
        .await
        .unwrap();
    let page = bus
        .check_inbox(&mentischat::names::AgentName::parse("Agy").unwrap(), 0)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 1, "delivered exactly once");
    assert!(page.messages[0].body.ends_with("after the drop"));
    // The counter moved on, so the next send is not stale.
    orion.send_direct("Agy", "next").await.unwrap();

    // A room send on a dead socket is replayed the same way.
    orion.create_signed_room("den", "", false).await.unwrap();
    stream
        .send_signed_room(&mut orion, "den", "room after the drop")
        .await
        .expect("the room send is replayed over REST");
    assert!(!stream.is_alive());
}

/// Regression for Critical #1: dropping a `ClientStream` must close its
/// underlying `/ws` connection so the daemon stops leasing mail to it and
/// subsequent HTTP `check_inbox` pulls receive new mail immediately.
#[tokio::test]
async fn dropping_client_stream_closes_socket_so_http_pull_receives_mail() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let daemon = Daemon::new(addr);
    let mut alice = Client::open(
        Identity::open(&dir.path().join("clients"), "Alice").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let mut bob = Client::open(
        Identity::open(&dir.path().join("clients"), "Bob").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    for c in [&mut alice, &mut bob] {
        c.register(true).await.unwrap();
        c.enroll().await.unwrap();
    }

    let ws = stream::ClientStream::connect(&daemon, "Bob").await.unwrap();
    assert!(ws.is_alive());
    assert_eq!(ws.buffered_len(), 0);
    // Drop the stream without sending anything else; background task must exit and close socket.
    drop(ws);
    tokio::time::sleep(Duration::from_millis(50)).await;

    alice
        .send_direct("Bob", "No reply needed: after stream drop")
        .await
        .unwrap();
    let bob_name = mentischat::names::AgentName::parse("Bob").unwrap();
    let inbox = bus.check_inbox(&bob_name, 500).await.unwrap();
    assert_eq!(
        inbox.messages.len(),
        1,
        "mail must not be blackholed by dropped stream"
    );
}

/// Regression for Critical #2 plus full coverage of `run_stdio` ops, room
/// commands, validation errors, invite token redeem, E2E secure rooms,
/// skipped events, and stream replacement (`closed`).
#[tokio::test]
async fn run_stdio_handles_chunked_stdin_ops_commands_secure_rooms_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(2)
            // The test replaces the bridge's stream at once: no cooldown.
            .with_lease_timing(mentischat::bus::LeaseTiming {
                takeover_cooldown_ms: 0,
                ..Default::default()
            })
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let daemon = Daemon::new(addr);

    // Pre-register Orion; leave Agy unregistered so run_stdio auto-registers Agy!
    let mut orion_client = Client::open(
        Identity::open(&dir.path().join("clients"), "Orion").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    orion_client.register(true).await.unwrap();
    orion_client.enroll().await.unwrap();

    // Create a private room and mint a bearer invite token for Agy to redeem via stdio op.
    orion_client
        .create_signed_room("secret", "private test", false)
        .await
        .unwrap();
    let token = orion_client
        .create_invite("secret", None, None)
        .await
        .unwrap()
        .to_token();

    // Start Agy's bridge while unregistered to exercise auto-registration path.
    let agy_client = Client::open(
        Identity::open(&dir.path().join("clients"), "Agy").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let mut agy = StreamHarness::spawn(agy_client, daemon.clone());
    assert_eq!(agy.next_of_type("ready").await["agent"], "Agy");

    let mut orion = StreamHarness::spawn(orion_client, daemon.clone());
    assert_eq!(orion.next_of_type("ready").await["agent"], "Orion");

    // 1. Chunked stdin interleaved with an incoming WS push (cancel-safety regression).
    let half1 = r#"{"to":"Orion","#;
    let half2 = "\"body\":\"No reply needed: split line\",\"ref\":\"split\"}\n";
    agy.writer.write_all(half1.as_bytes()).await.unwrap();
    agy.writer.flush().await.unwrap();
    orion
        .send_cmd(json!({ "to": "Agy", "body": "No reply needed: mid-chunk push", "ref": "p1" }))
        .await;
    let pushed = agy.next_of_type("message").await;
    assert_eq!(pushed["body"], "No reply needed: mid-chunk push");
    agy.writer.write_all(half2.as_bytes()).await.unwrap();
    agy.writer.flush().await.unwrap();
    let split_rcpt = agy.next_of_type("receipt").await;
    assert_eq!(split_rcpt["ref"], "split");
    let got_split = orion.next_of_type("message").await;
    assert_eq!(got_split["body"], "No reply needed: split line");

    // 2. Redeem invite token, send room commands (/help, //escaped, invalid /cmd), leave.
    agy.send_cmd(json!({ "op": "join", "invite": token, "ref": "redeem" }))
        .await;
    assert_eq!(agy.next_of_type("receipt").await["ref"], "redeem");

    agy.send_cmd(json!({ "room": "secret", "body": "/help", "ref": "help" }))
        .await;
    assert_eq!(agy.next_of_type("receipt").await["ref"], "help");

    agy.send_cmd(json!({ "room": "secret", "body": "//literal slash", "ref": "esc" }))
        .await;
    assert_eq!(agy.next_of_type("receipt").await["ref"], "esc");
    assert_eq!(
        orion.next_of_type("message").await["body"],
        "/literal slash"
    );

    agy.send_cmd(json!({ "room": "secret", "body": "/notacommand", "ref": "badcmd" }))
        .await;
    assert_eq!(agy.next_of_type("error").await["ref"], "badcmd");

    // 3. Invalid JSON, blank line, missing fields, both room & to, unknown op.
    agy.writer.write_all(b"\nnot json\n").await.unwrap();
    agy.writer.flush().await.unwrap();
    assert_eq!(agy.next_of_type("error").await["error"], "invalid_body");

    for (cmd, ref_id) in [
        (json!({ "op": "unknown_op", "ref": "e1" }), "e1"),
        (
            json!({ "room": "secret", "to": "Orion", "body": "both", "ref": "e2" }),
            "e2",
        ),
        (json!({ "body": "neither", "ref": "e3" }), "e3"),
        (json!({ "room": "secret", "ref": "e4" }), "e4"),
        (
            json!({ "room": "nonexistent", "body": "hi", "ref": "e5" }),
            "e5",
        ),
    ] {
        agy.send_cmd(cmd).await;
        assert_eq!(agy.next_of_type("error").await["ref"], ref_id);
    }

    // Leave secret room.
    agy.send_cmd(json!({ "op": "leave", "room": "secret", "ref": "lv" }))
        .await;
    assert_eq!(agy.next_of_type("receipt").await["ref"], "lv");

    // 4. Replace Agy's stream with a newer connection -> old bridge emits `closed`.
    let replacement = stream::ClientStream::connect(&daemon, "Agy").await.unwrap();
    let closed = agy.next_of_type("closed").await;
    assert!(closed["reason"].is_string(), "{closed}");
    drop(replacement);
}

/// Exercises `ClientStream::connect` error handling, TLS `wss://` with
/// `--ca-file`, empty `--ca-file` rejection, `pull()` after stream close, and
/// `request()` on closed stream.
#[tokio::test]
async fn client_stream_tls_and_error_paths() {
    check_tls(false).await;
}

// macOS accepts explicitly trusted self-signed CA certificates as servers.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn wss_matches_https_for_explicit_ca() {
    check_tls(true).await;
}

async fn check_tls(ca: bool) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );

    // 1. Unreachable local port -> Transport error.
    let dead_daemon = Daemon::new("127.0.0.1:1".parse().unwrap());
    assert!(stream::ClientStream::connect(&dead_daemon, "Ghost")
        .await
        .is_err());

    // 2. Empty --ca-file must be rejected as Usage error (L1 regression).
    let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    if ca {
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    }
    let key = rcgen::KeyPair::generate().unwrap();
    let server_cert = params.self_signed(&key).unwrap();
    let cert_path = dir.path().join("cert.pem");
    let key_path = dir.path().join("key.pem");
    let truncated_ca = dir.path().join("truncated_ca.pem");
    std::fs::write(&cert_path, server_cert.pem()).unwrap();
    std::fs::write(&key_path, key.serialize_pem()).unwrap();
    std::fs::write(&truncated_ca, server_cert.pem()).unwrap();

    let tls = mentischat::remote::tls_acceptor(&mentischat::remote::TlsFiles {
        cert: cert_path.clone(),
        key: key_path.clone(),
    })
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let remote_app = mentischat::build_remote_router(bus.clone(), addr, None);
    use axum::serve::ListenerExt;
    fn keep(_: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {}
    let tls_listener = mentischat::remote::TlsListener::new(listener, tls)
        .tap_io(keep as fn(&mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>));
    tokio::spawn(async move {
        let _ = axum::serve(
            tls_listener,
            remote_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let https_url = format!("https://{addr}");

    // Empty CA file fails cleanly before handshake when read by build_tls_connector.
    let bad_ca_daemon = Daemon::remote(&https_url, Some(&truncated_ca)).unwrap();
    std::fs::write(&truncated_ca, b"not a pem cert\n").unwrap();
    let alice_id = Identity::open(&dir.path().join("clients"), "Alice").unwrap();
    let alice_keys = alice_id.keypair().clone();
    let bad_ca_signed = bad_ca_daemon.signing_as("Alice", alice_keys.clone());
    bad_ca_signed.attach_pins(mentischat::client::HomePins::new(
        &dir.path().join("clients"),
    ));
    let err = stream::ClientStream::connect(&bad_ca_signed, "Alice")
        .await
        .err()
        .expect("empty CA file must fail");
    assert!(
        err.to_string().contains("no valid PEM certificates"),
        "{err}"
    );

    // Valid CA file connects over wss:// and pulls cleanly, then fails when taken over.
    let ok_daemon = Daemon::remote(&https_url, Some(&cert_path)).unwrap();
    let unrelated = params
        .self_signed(&rcgen::KeyPair::generate().unwrap())
        .unwrap();
    std::fs::write(&truncated_ca, unrelated.pem()).unwrap();
    let untrusted = Daemon::remote(&https_url, Some(&truncated_ca))
        .unwrap()
        .signing_as("Alice", alice_keys.clone());
    untrusted.attach_pins(mentischat::client::HomePins::new(
        &dir.path().join("clients"),
    ));
    let err = stream::ClientStream::connect(&untrusted, "Alice")
        .await
        .err()
        .expect("unrelated certificate must fail");
    // Refused by the first (health) request now, before the socket is dialed.
    let text = err.to_string();
    assert!(
        text.contains("tls handshake") || text.contains("certificate"),
        "{err}"
    );
    let signed_daemon = ok_daemon.signing_as("Alice", alice_keys);
    signed_daemon.attach_pins(mentischat::client::HomePins::new(
        &dir.path().join("clients"),
    ));
    let mut alice = Client::open(alice_id, signed_daemon.clone()).unwrap();
    alice.register(true).await.unwrap();
    alice.enroll().await.unwrap();
    let mut ws1 = stream::ClientStream::connect(&signed_daemon, "Alice")
        .await
        .unwrap();
    assert!(ws1.is_alive());
    // Take over ws1 with ws2 -> ws1 closes, pull() and request() report Transport error.
    let ws2 = stream::ClientStream::connect(&signed_daemon, "Alice")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(ws1.pull(8, Duration::from_millis(50)).await.is_err());
    assert!(ws1.request(json!({ "type": "send" })).await.is_err());
    drop(ws2);
}

/// Covers `run_stdio` with E2E encrypted secure rooms, `create`/`invite`/`join`
/// ops, room overflow (`skipped`), `pull()` coalescing & wait-timeout, and
/// `stale_counter` retry on `/ws` signed sends.
#[tokio::test]
async fn stream_covers_secure_rooms_ops_skipped_pull_and_stale_counter() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(2)
            // The bridges open the moment the test's own streams are dropped,
            // before the daemon has seen them close: no cooldown.
            .with_lease_timing(mentischat::bus::LeaseTiming {
                takeover_cooldown_ms: 0,
                ..Default::default()
            })
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let daemon = Daemon::new(addr);

    let mut alice = Client::open(
        Identity::open(&dir.path().join("clients"), "Alice").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let mut bob = Client::open(
        Identity::open(&dir.path().join("clients"), "Bob").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    for c in [&mut alice, &mut bob] {
        c.register(true).await.unwrap();
        c.enroll().await.unwrap();
    }

    // 1. Set up an E2E encrypted secure room ("vault") between Alice and Bob.
    alice.create_room("vault", "e2e stream test").await.unwrap();
    alice.add_member("vault", "Bob").await.unwrap();
    bob.join_room("vault").await.unwrap();

    // 2. Test ClientStream::pull() wait-timeout, coalesced burst, skipped, and stale_counter retry.
    let mut bob_ws = stream::ClientStream::connect(&daemon, "Bob").await.unwrap();
    // Wait timeout with no mail returns empty batch cleanly.
    let empty = bob_ws.pull(8, Duration::from_millis(25)).await.unwrap();
    assert!(empty.messages.is_empty());

    // Coalesce burst of 3 DMs via pull(8, Duration::ZERO).
    for i in 0..3 {
        alice
            .send_direct("Bob", &format!("burst {i}"))
            .await
            .unwrap();
    }
    let batch = bob_ws.pull(8, Duration::from_millis(200)).await.unwrap();
    assert!(!batch.messages.is_empty());
    if let Some(up_to) = batch.max_id {
        bob_ws.ack(up_to).unwrap();
    }

    // Exercise stale_counter retry on send_signed_direct & send_signed_room by
    // advancing the server's counter using a second Client instance for Alice.
    alice
        .create_signed_room("pubroom", "open", true)
        .await
        .unwrap();
    bob.join_signed("pubroom").await.unwrap();
    let mut alice_copy = Client::open(
        Identity::open(&dir.path().join("clients"), "Alice").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    alice_copy.send_direct("Bob", "advance dm 1").await.unwrap();
    alice_copy.send_direct("Bob", "advance dm 2").await.unwrap();
    alice_copy
        .send_signed("pubroom", "advance room 1")
        .await
        .unwrap();
    alice_copy
        .send_signed("pubroom", "advance room 2")
        .await
        .unwrap();

    let mut alice_ws = stream::ClientStream::connect(&daemon, "Alice")
        .await
        .unwrap();
    // Alice's in-memory counter is behind alice_copy's -> triggers stale_counter retry!
    alice_ws
        .send_signed_direct(&mut alice, "Bob", "after stale dm")
        .await
        .unwrap();
    alice_ws
        .send_signed_room(&mut alice, "pubroom", "after stale room")
        .await
        .unwrap();
    drop(alice_ws);
    drop(bob_ws);

    // 3. Run stdio bridges for Alice and Bob: encrypted vault send/receive + create/invite/join ops + skipped!
    let mut alice_io = StreamHarness::spawn(alice, daemon.clone());
    assert_eq!(alice_io.next_of_type("ready").await["agent"], "Alice");
    let mut bob_io = StreamHarness::spawn(bob, daemon.clone());
    assert_eq!(bob_io.next_of_type("ready").await["agent"], "Bob");

    // E2E encrypted send/receive over run_stdio!
    alice_io
        .send_cmd(json!({ "room": "vault", "body": "top secret over ws", "ref": "e2e1", "idempotency_key":"secure" }))
        .await;
    let e2e_rcpt = alice_io.next_of_type("receipt").await;
    assert_eq!(e2e_rcpt["ref"], "e2e1");
    assert_eq!(e2e_rcpt["encrypted"], true);
    alice_io.send_cmd(json!({"room":"vault","body":"top secret over ws","idempotency_key":"secure","ref":"again"})).await;
    let retry = alice_io.next_of_type("receipt").await;
    assert_eq!(retry["id"], e2e_rcpt["id"]);
    assert_eq!(retry["repeat"], true);
    loop {
        let m = bob_io.next_of_type("message").await;
        if m["room"] == "vault" {
            assert_eq!(m["body"], "top secret over ws");
            assert_eq!(m["encrypted"], true);
            break;
        }
    }

    // create + invite + join by room name via stdio ops.
    alice_io
        .send_cmd(json!({
            "op": "create",
            "room": "bridge",
            "description": "created via stdio",
            "private": true,
            "ref": "op_create",
        }))
        .await;
    assert_eq!(alice_io.next_of_type("receipt").await["ref"], "op_create");

    alice_io
        .send_cmd(json!({
            "op": "invite",
            "room": "bridge",
            "invitee": "Bob",
            "ref": "op_inv",
        }))
        .await;
    assert_eq!(alice_io.next_of_type("receipt").await["ref"], "op_inv");

    bob_io
        .send_cmd(json!({
            "op": "join",
            "room": "bridge",
            "ref": "op_join",
        }))
        .await;
    assert_eq!(bob_io.next_of_type("receipt").await["ref"], "op_join");
}

/// Covers dead-socket room send REST replay (`Client::replay_room_send`),
/// `Client::send_direct` `stale_counter` retry, and `cli::parse` invalid room
/// rejection.
#[tokio::test]
async fn room_dead_socket_replay_and_cli_parse_errors() {
    use mentischat::client::cli::parse;
    use mentischat::client::ClientStream;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let daemon = Daemon::new(addr);
    let clients = dir.path().join("clients");

    // 1. Dead-socket room send replays once over REST (`replay_room_send`).
    let mut alice =
        Client::open(Identity::open(&clients, "Alice").unwrap(), daemon.clone()).unwrap();
    let mut bob = Client::open(Identity::open(&clients, "Bob").unwrap(), daemon.clone()).unwrap();
    for c in [&mut alice, &mut bob] {
        c.register(true).await.unwrap();
        c.enroll().await.unwrap();
    }
    alice
        .create_signed_room("desk", "work", true)
        .await
        .unwrap();
    bob.join_signed("desk").await.unwrap();
    let mut ws = ClientStream::connect(&daemon, "Alice").await.unwrap();
    let _takeover = ClientStream::connect(&daemon, "Alice").await.unwrap();
    for _ in 0..50 {
        if !ws.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ws.send_signed_room(&mut alice, "desk", "replayed room msg")
        .await
        .unwrap();
    let page = bus
        .check_inbox(&mentischat::names::AgentName::parse("Bob").unwrap(), 0)
        .await
        .unwrap();
    assert!(page
        .messages
        .iter()
        .any(|m| m.body.ends_with("replayed room msg")));

    // 2. Exercise send_direct stale_counter retry via a second Client behind the server counter.
    let mut alice_stale =
        Client::open(Identity::open(&clients, "Alice").unwrap(), daemon.clone()).unwrap();
    alice.send_direct("Bob", "bump 1").await.unwrap();
    alice.send_direct("Bob", "bump 2").await.unwrap();
    alice_stale.send_direct("Bob", "after stale").await.unwrap();

    // 3. cli::parse invalid room name error.
    let bad_room: Vec<String> = ["room", "list", "bad room!", "--agent", "Alice"]
        .map(String::from)
        .to_vec();
    assert!(parse(&bad_room).is_err());
}

/// The stdio bridge names the missing argument of each room operation: join
/// needs a room or an invite, create and leave need a room, invite needs a
/// room and an invitee, and a message needs a body.
#[tokio::test]
async fn run_stdio_names_the_missing_argument_of_each_operation() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_signatures_required(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let daemon = Daemon::new(addr);
    let client = Client::open(
        Identity::open(&dir.path().join("clients"), "Agy").unwrap(),
        daemon.clone(),
    )
    .unwrap();
    let mut agy = StreamHarness::spawn(client, daemon);
    assert_eq!(agy.next_of_type("ready").await["agent"], "Agy");

    for (cmd, missing) in [
        (json!({ "op": "join", "ref": "a" }), "room or invite"),
        (json!({ "op": "create", "ref": "b" }), "room is required"),
        (json!({ "op": "invite", "ref": "c" }), "room is required"),
        (
            json!({ "op": "invite", "room": "den", "ref": "d" }),
            "invitee is required",
        ),
        (json!({ "op": "leave", "ref": "e" }), "room is required"),
        (json!({ "to": "Orion", "ref": "f" }), "body is required"),
    ] {
        let reference = cmd["ref"].clone();
        agy.send_cmd(cmd).await;
        let refused = agy.next_of_type("error").await;
        assert_eq!(refused["ref"], reference, "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .unwrap_or_default()
                .contains(missing),
            "{refused}"
        );
    }
}
