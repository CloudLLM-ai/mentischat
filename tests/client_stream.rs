//! End-to-end tests for `mentischat client stream` (`ClientStream` and
//! `stream::run_stdio`): CLI parsing, signed DMs, signed private rooms,
//! signature verification, and a 100-message signed ping-pong in under 1 s.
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
async fn client_stream_runs_signed_dm_and_100_msg_private_room_ping_pong_sub_second() {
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
        Duration::from_secs(1)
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
}
