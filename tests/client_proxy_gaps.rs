//! Failure paths and fallbacks of the MCP proxy (`client::proxy`): protocol
//! errors, a daemon whose `/ws` is unreachable (every send and read falls back
//! to plain HTTP), refused re-add requests, and secure-room edge cases.
#![cfg(feature = "e2e")]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use mentischat::bus::{AgentRole, Bus};
use mentischat::client::{proxy, Client, Daemon, Identity, UpdatePolicy};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Harness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Harness {
    fn spawn_with(client: Client, daemon: Daemon, policy: UpdatePolicy) -> Self {
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        tokio::spawn(proxy::serve(
            client,
            daemon,
            policy,
            BufReader::new(proxy_in),
            proxy_out,
        ));
        Self {
            writer: to_proxy,
            reader: BufReader::new(from_proxy),
            next_id: 1,
        }
    }

    fn spawn_unbound(clients: &std::path::Path, harness: &str, daemon: Daemon) -> Self {
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        let (clients, harness) = (clients.to_path_buf(), harness.to_string());
        tokio::spawn(async move {
            proxy::serve_unbound(
                &clients,
                &harness,
                daemon,
                Default::default(),
                BufReader::new(proxy_in),
                proxy_out,
            )
            .await
        });
        Self {
            writer: to_proxy,
            reader: BufReader::new(from_proxy),
            next_id: 1,
        }
    }

    async fn raw(&mut self, line: &str) {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn read(&mut self) -> Value {
        let mut reply = String::new();
        self.reader.read_line(&mut reply).await.unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let line =
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params });
        self.raw(&line.to_string()).await;
        let reply = self.read().await;
        assert_eq!(reply["id"], self.next_id);
        reply
    }

    async fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self
            .rpc("tools/call", json!({ "name": name, "arguments": args }))
            .await;
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        (
            result["isError"] == true,
            serde_json::from_str(text).unwrap_or(Value::Null),
        )
    }

    async fn ok(&mut self, name: &str, args: Value) -> Value {
        let (err, v) = self.tool(name, args).await;
        assert!(!err, "{name} failed: {v}");
        v
    }
}

struct World {
    bus: Arc<Bus>,
    _dir: tempfile::TempDir,
    daemon: Daemon,
    addr: SocketAddr,
    clients: std::path::PathBuf,
}

async fn world_with_capacity(capacity: usize) -> World {
    world_with(capacity, mentischat::bus::LeaseTiming::default()).await
}

/// A daemon with `capacity` rooms and the given lease timing, for a test that
/// would otherwise wait out the production takeover cooldown.
async fn world_with(capacity: usize, lease: mentischat::bus::LeaseTiming) -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(capacity)
            .with_lease_timing(lease)
            .with_signatures_required(),
    );
    let app = mentischat::build_router(bus.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    World {
        bus,
        clients: dir.path().join("clients"),
        daemon: Daemon::new(addr),
        addr,
        _dir: dir,
    }
}

async fn world() -> World {
    world_with_capacity(mentischat::bus::DEFAULT_ROOM_CAPACITY).await
}

impl World {
    fn harness_on(&self, agent: &str, daemon: Daemon, policy: UpdatePolicy) -> Harness {
        let id = Identity::open(&self.clients, agent).unwrap();
        Harness::spawn_with(Client::open(id, daemon.clone()).unwrap(), daemon, policy)
    }

    fn harness(&self, agent: &str) -> Harness {
        self.harness_on(agent, self.daemon.clone(), UpdatePolicy::default())
    }

    /// An address that proxies everything to the daemon except WebSocket
    /// upgrades, which it drops: the daemon as seen from behind a middlebox
    /// that cannot carry `/ws`.
    async fn without_websockets(&self) -> Daemon {
        let target = self.addr;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut first = vec![0u8; 8192];
                    let Ok(n) = inbound.read(&mut first).await else {
                        return;
                    };
                    if n == 0 || first[..n].starts_with(b"GET /ws") {
                        return; // dropped: the upgrade never completes
                    }
                    let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    if outbound.write_all(&first[..n]).await.is_err() {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
        Daemon::new(front)
    }
}

fn bodies(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|m| m["body"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn protocol_errors_get_json_rpc_errors_and_blank_lines_are_ignored() {
    let w = world().await;
    let mut h = w.harness("alice");
    h.raw("").await;
    h.raw("   ").await;
    h.raw("{ this is not json").await;
    let reply = h.read().await;
    assert_eq!(reply["error"]["code"], -32700);
    assert!(reply["id"].is_null());

    let reply = h.rpc("no/such/method", json!({})).await;
    assert_eq!(reply["error"]["code"], -32601);
    // The session is still alive after both.
    assert!(h.rpc("ping", json!({})).await["result"].is_object());
}

#[tokio::test]
async fn an_unreachable_daemon_is_an_internal_error_for_tools_list_and_a_tool_error_for_calls() {
    let dir = tempfile::tempdir().unwrap();
    let dead: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let mut h = Harness::spawn_unbound(dir.path(), "claude", Daemon::new(dead));
    let reply = h.rpc("tools/list", json!({})).await;
    assert_eq!(reply["error"]["code"], -32603, "{reply}");

    // A listing is forwarded to the unreachable daemon: a tool error, not a hang.
    let (err, v) = h.tool("list_agents", json!({})).await;
    assert!(err, "{v}");
    assert_eq!(v["error"], "client_error");
    // Everything else needs a name first.
    let (err, v) = h.tool("send_message", json!({})).await;
    assert!(err && v["error"] == "register_first", "{v}");
}

#[tokio::test]
async fn a_name_whose_state_file_is_damaged_is_refused_and_leaves_no_folder() {
    let w = world().await;
    let folder = mentischat::client::harness_dir(&w.clients, "claude").join("zed");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("state.json"), b"{ broken").unwrap();
    // No identity.key yet, so the folder counts as freshly made by this call.
    let mut h = Harness::spawn_unbound(&w.clients, "claude", w.daemon.clone());
    let (err, v) = h.tool("register", json!({ "agent": "zed" })).await;
    assert!(err, "{v}");
    assert_eq!(v["error"], "client_error");
    assert!(v["message"].as_str().unwrap().contains("state.json"), "{v}");
    assert!(!folder.exists(), "a refused name leaves no key behind");
}

#[tokio::test]
async fn secure_rooms_can_be_left_but_not_given_invite_tokens() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;

    let (err, v) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "token": true }),
        )
        .await;
    assert!(err, "{v}");
    assert!(
        v["message"].as_str().unwrap().contains("not end-to-end"),
        "{v}"
    );

    let left = bob
        .ok("leave_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert_eq!(left["room"], "den");
    assert_eq!(left["deleted"], false);
    // Having left, Bob can no longer send into the room.
    let (err, v) = bob
        .tool(
            "send_message",
            json!({ "from": "bob", "room": "den", "body": "hello?" }),
        )
        .await;
    assert!(err, "{v}");
}

#[tokio::test]
async fn without_websockets_every_send_and_read_falls_back_to_http() {
    let w = world().await;
    let capped = w.without_websockets().await;
    let mut alice = w.harness("alice");
    let mut bob = w.harness_on("bob", capped, UpdatePolicy::default());
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;

    // Direct message from the proxy with no stream, read by Alice's.
    bob.ok(
        "send_message",
        json!({ "from": "bob", "to": "alice", "body": "direct over http" }),
    )
    .await;
    let page = alice
        .ok("check_inbox", json!({ "agent": "alice", "wait_ms": 3000 }))
        .await;
    assert_eq!(bodies(&page), ["direct over http"], "{page}");
    assert_eq!(page["messages"][0]["verified"], true);

    // A plain signed room: Bob sends over HTTP, Alice reads it.
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "lobby", "private": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "lobby", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "lobby" }))
        .await;
    bob.ok(
        "send_message",
        json!({ "from": "bob", "room": "lobby", "body": "room over http" }),
    )
    .await;
    let page = alice
        .ok("check_inbox", json!({ "agent": "alice", "wait_ms": 3000 }))
        .await;
    assert!(
        bodies(&page).contains(&"room over http".to_string()),
        "{page}"
    );

    // Bob reads over HTTP too: a direct message and a secure room together.
    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "reply to bob" }),
        )
        .await;
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "secret words" }),
        )
        .await;
    let page = bob.ok("check_inbox", json!({ "agent": "bob" })).await;
    let got = bodies(&page);
    assert!(got.contains(&"reply to bob".to_string()), "{page}");
    assert!(got.contains(&"secret words".to_string()), "{page}");
    // Read once: the next look is empty.
    let page = bob.ok("check_inbox", json!({ "agent": "bob" })).await;
    assert!(bodies(&page).is_empty(), "{page}");

    // History of a room that does not exist is the daemon's error, passed on.
    let (err, v) = bob
        .tool("history", json!({ "agent": "bob", "room": "nowhere" }))
        .await;
    assert!(err, "{v}");
}

#[tokio::test]
async fn out_of_range_inbox_parameters_are_answered_by_the_daemon_over_http() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "one" }),
        )
        .await;
    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "two" }),
        )
        .await;
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "sealed" }),
        )
        .await;

    // A limit the proxy's stream does not take goes to the daemon's own
    // check; what comes back still has envelopes off and secure rooms read.
    let (err, page) = bob
        .tool("check_inbox", json!({ "agent": "bob", "limit": 500 }))
        .await;
    if err {
        // The daemon refuses the limit: its error is passed on unchanged.
        assert!(page["error"].is_string(), "{page}");
    } else {
        // (The direct mail went to Bob's live stream when it was sent.)
        assert_eq!(bodies(&page), ["sealed"], "{page}");
    }
}

#[tokio::test]
async fn a_member_removed_at_the_daemon_still_gets_the_rest_of_its_mail() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    // Remove Bob at the daemon only (the plain signed removal, no MLS commit).
    let mut admin = {
        let id = Identity::open(&w.clients, "alice").unwrap();
        Client::open(id, w.daemon.clone()).unwrap()
    };
    admin.remove_signed("den", "bob").await.unwrap();

    alice
        .ok(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "still reaches you" }),
        )
        .await;
    let page = bob
        .ok("check_inbox", json!({ "agent": "bob", "wait_ms": 3000 }))
        .await;
    assert_eq!(bodies(&page), ["still reaches you"], "{page}");
}

/// Bob falls behind, asks the room's admin for a re-add, and the admin cannot
/// be reached: Bob's inbox still works and the failure is logged.
#[tokio::test]
async fn a_re_add_with_no_admin_left_to_ask_is_logged_and_does_not_break_the_inbox() {
    let (logs, _guard) = common::capture_logs();
    let w = world_with_capacity(6).await;
    let eager = UpdatePolicy {
        messages: 1,
        interval: std::time::Duration::ZERO,
    };
    let mut alice = w.harness_on("alice", w.daemon.clone(), eager);
    let mut bob = w.harness("bob");
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    alice
        .ok(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .ok(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    for i in 0..9 {
        alice
            .ok(
                "send_message",
                json!({ "from": "alice", "room": "den", "body": format!("note {i}") }),
            )
            .await;
    }
    // The admin's name leaves the roster before Bob asks.
    alice.ok("deregister", json!({ "agent": "alice" })).await;

    let page = bob.ok("check_inbox", json!({ "agent": "bob" })).await;
    assert!(bodies(&page).is_empty(), "{page}");
    let seen = logs.lines().join("\n");
    assert!(seen.contains("no other admin to ask"), "{seen}");
}

/// Two sessions on one name used to cut each other's `/ws` stream forever:
/// each read found its stream replaced, reconnected and so replaced the
/// other's. A proxy whose stream was taken over now leaves the newer stream
/// alone for a while, tells its agent why (`name_shared` in `warnings`), and
/// its HTTP fallback is refused (`inbox_leased`) instead of draining the
/// mail meant for the session that took over.
#[tokio::test]
async fn a_proxy_whose_stream_was_taken_over_says_so_and_does_not_take_it_back() {
    use mentischat::client::stream::ClientStream;
    // A shorter takeover cooldown than the production five seconds, long
    // enough that the refusal below lands well inside it.
    const COOLDOWN_MS: u64 = 1_500;
    let w = world_with(
        mentischat::bus::DEFAULT_ROOM_CAPACITY,
        mentischat::bus::LeaseTiming {
            takeover_cooldown_ms: COOLDOWN_MS,
            ..Default::default()
        },
    )
    .await;
    let mut first = w.harness("alice");
    let mut bob = w.harness("bob");
    first.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    // The proxy holds its stream once it has read.
    let quiet = first
        .ok("check_inbox", json!({ "agent": "alice", "wait_ms": 0 }))
        .await;
    assert!(quiet.get("warnings").is_none(), "{quiet}");

    // A takeover inside the cooldown is refused: the proxy is not cut off.
    let refused = ClientStream::connect_as(&w.daemon, "alice", Some("session-other")).await;
    assert!(
        matches!(&refused, Err(mentischat::client::ClientError::Daemon { code, .. }) if code == "inbox_leased"),
        "refused within the cooldown"
    );
    let still = first
        .ok("check_inbox", json!({ "agent": "alice", "wait_ms": 0 }))
        .await;
    assert!(still.get("warnings").is_none(), "{still}");

    // Once the cooldown has passed the other session takes the stream.
    tokio::time::sleep(std::time::Duration::from_millis(COOLDOWN_MS + 300)).await;
    let other = ClientStream::connect_as(&w.daemon, "alice", Some("session-other"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(other.is_alive());

    bob.ok(
        "send_message",
        json!({ "from": "bob", "to": "alice", "body": "hello" }),
    )
    .await;
    for _ in 0..2 {
        let (is_error, page) = first
            .tool("check_inbox", json!({ "agent": "alice", "wait_ms": 0 }))
            .await;
        // Refused, not served: the displaced session reads nothing and is told.
        assert!(is_error, "{page}");
        assert_eq!(page["error"], "inbox_leased", "{page}");
        assert!(page["messages"].is_null(), "{page}");
        let warnings = page["warnings"].to_string();
        assert!(warnings.contains("name_shared"), "{page}");
        assert!(warnings.contains("another session"), "{page}");
        assert!(warnings.contains("own name"), "{page}");
        assert!(other.is_alive(), "the newer stream was left alone");
    }
}

#[tokio::test]
async fn retry_a_proxy_send_over_stream_and_http() {
    let w = world().await;
    let mut alice = w.harness("alice");
    let mut bob = w.harness_on("bob", w.without_websockets().await, UpdatePolicy::default());
    alice.ok("register", json!({"agent":"alice"})).await;
    bob.ok("register", json!({"agent":"bob"})).await;
    alice
        .ok("create_room", json!({"agent":"alice","room":"lobby"}))
        .await;
    bob.ok("join_room", json!({"agent":"bob","room":"lobby"}))
        .await;
    for (sender, from, to) in [(&mut alice, "alice", "bob"), (&mut bob, "bob", "alice")] {
        for args in [
            json!({"from":from,"to":to,"body":"hi","idempotency_key":"direct"}),
            json!({"from":from,"room":"lobby","body":"news","idempotency_key":"room"}),
        ] {
            let first = sender.ok("send_message", args.clone()).await;
            let retry = sender.ok("send_message", args).await;
            assert_eq!(first["id"], retry["id"]);
            assert_eq!(retry["repeat"], true);
        }
    }
}

/// `set_role` through the client is signed with the agent's key: a proxy's
/// agent makes itself a lead and then a plain member again, the tool's
/// description says so, and an agent cannot set another name's role through
/// it (it only ever signs for its own).
#[tokio::test]
async fn set_role_through_the_proxy_is_signed_and_only_for_its_own_name() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    let listed = alice.rpc("tools/list", json!({})).await;
    let tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "set_role")
        .expect("the set_role tool");
    assert!(tool["description"].as_str().unwrap().contains("signed"));
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;

    // Alice cannot make herself a Leader; once the operator has, she keeps it.
    let (err, refused) = alice
        .tool("set_role", json!({ "agent": "alice", "role": "lead" }))
        .await;
    assert!(err && refused["error"] == "chief_required", "{refused}");
    w.bus
        .operator_set_role(&common::name("alice"), AgentRole::Lead)
        .await
        .unwrap();
    let up = alice
        .ok("set_role", json!({ "agent": "alice", "role": "lead" }))
        .await;
    assert_eq!(up["role"], "lead", "{up}");
    let roster = bob.ok("list_agents", json!({})).await;
    let role_of = |n: &str| {
        roster["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"].as_str().unwrap().eq_ignore_ascii_case(n))
            .map(|a| a["role"].clone())
    };
    assert_eq!(role_of("alice"), Some(json!("lead")));
    assert_eq!(role_of("bob"), Some(Value::Null));

    // Bob's proxy signs only for bob: it refuses a call naming alice.
    let (err, refused) = bob
        .tool("set_role", json!({ "agent": "alice", "role": "member" }))
        .await;
    assert!(err, "{refused}");
    assert_eq!(refused["error"], "invalid_body", "{refused}");
    let (err, bad) = alice
        .tool("set_role", json!({ "agent": "alice", "role": "boss" }))
        .await;
    assert!(err && bad["error"] == "invalid_role", "{bad}");

    let down = alice
        .ok("set_role", json!({ "agent": "alice", "role": "member" }))
        .await;
    assert_eq!(down["role"], Value::Null, "{down}");
    let assign = json!({"agent":"alice","target":"bob","role":"lead"});
    let (err, denied) = alice.tool("set_role", assign.clone()).await;
    assert!(err && denied["error"] == "chief_required", "{denied}");
    w.bus
        .operator_set_role(&common::name("Alice"), "chief_of_staff".parse().unwrap())
        .await
        .unwrap();
    let result = alice.ok("set_role", assign).await;
    assert_eq!(result["agent"], "Bob");
    assert_eq!(result["role"], "lead");
}

/// A bound proxy refuses `set_role` and `deregister` naming another agent,
/// even when that other agent has no key on a local daemon.
#[tokio::test]
async fn proxy_refuses_set_role_and_deregister_for_another_agent() {
    let w = world().await;
    let mut bob = w.harness("bob");
    bob.ok("register", json!({ "agent": "bob" })).await;
    w.bus.register(&common::name("carol")).await.unwrap();

    let (err, refused) = bob
        .tool("set_role", json!({ "agent": "carol", "role": "lead" }))
        .await;
    assert!(err, "expected refusal, got {refused}");
    assert_eq!(refused["error"], "invalid_body", "{refused}");

    let (err, refused) = bob.tool("deregister", json!({ "agent": "carol" })).await;
    assert!(err, "expected refusal, got {refused}");
    assert_eq!(refused["error"], "invalid_body", "{refused}");

    let roster = bob.ok("list_agents", json!({})).await;
    let carol = roster["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"].as_str().unwrap().eq_ignore_ascii_case("carol"))
        .expect("carol must remain registered");
    assert_eq!(carol["role"], Value::Null, "{carol}");
}

/// Topics through the client are signed with the agent's key (its name is
/// bound, so the daemon would refuse them unsigned): an agent opens a topic in
/// a room, updates its progress, lists and closes it; another member cannot
/// close it; and a call naming another agent is refused.
#[tokio::test]
async fn topics_through_the_proxy_are_signed() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    let listed = alice.rpc("tools/list", json!({})).await;
    let tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "set_topic")
        .expect("the set_topic tool");
    assert!(tool["description"].as_str().unwrap().contains("signed"));
    alice.ok("register", json!({ "agent": "alice" })).await;
    bob.ok("register", json!({ "agent": "bob" })).await;
    alice
        .ok("create_room", json!({ "agent": "alice", "room": "works" }))
        .await;
    bob.ok("join_room", json!({ "agent": "bob", "room": "works" }))
        .await;

    let opened = bob
        .ok(
            "set_topic",
            json!({ "agent": "bob", "room": "works", "title": "Fuzz the parser", "progress": 10 }),
        )
        .await;
    let id = opened["topic"]["id"].as_u64().expect("a topic id");
    assert_eq!(opened["topic"]["owner"], "Bob", "{opened}");
    let moved = bob
        .ok(
            "set_topic",
            json!({ "agent": "bob", "room": "works", "topic_id": id, "progress": 60 }),
        )
        .await;
    assert_eq!(moved["topic"]["progress"], 60, "{moved}");
    assert_eq!(moved["topic"]["title"], "Fuzz the parser");
    let listing = alice
        .ok("list_topics", json!({ "agent": "alice", "room": "works" }))
        .await;
    assert_eq!(listing["topics"][0]["progress"], 60, "{listing}");

    let (err, refused) = alice
        .tool(
            "set_topic",
            json!({ "agent": "bob", "room": "works", "title": "As bob" }),
        )
        .await;
    assert!(err && refused["error"] == "invalid_body", "{refused}");
    let (err, bad) = bob
        .tool(
            "set_topic",
            json!({ "agent": "bob", "room": "works", "title": "x", "progress": 300 }),
        )
        .await;
    assert!(err && bad["error"] == "invalid_topic", "{bad}");
    // Alice founded the room, so she is its admin and may close bob's topic.
    let closed = alice
        .ok(
            "close_topic",
            json!({ "agent": "alice", "room": "works", "topic_id": id }),
        )
        .await;
    assert_eq!(closed["closed"]["id"], id, "{closed}");
    assert_eq!(closed["topics"], json!([]));
}

#[tokio::test]
async fn signed_backup_tools_follow_live_appointments() {
    let w = world().await;
    let mut agent = w.harness("Rowan");
    let listed = agent.rpc("tools/list", json!({})).await;
    for tool in [
        "update_status",
        "update_apply",
        "backup_create",
        "backup_list",
        "backup_download",
        "backup_restore",
    ] {
        assert!(listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == tool));
    }
    agent.ok("register", json!({"agent":"Rowan"})).await;
    assert_eq!(
        agent.tool("backup_list", json!({})).await.1["error"],
        "backup_forbidden"
    );
    w.bus
        .operator_set_role(&common::name("Rowan"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    for tool in ["update_status", "update_apply"] {
        assert_eq!(
            agent.tool(tool, json!({})).await.1["error"],
            "operator_only"
        );
    }
    assert_eq!(
        agent.ok("backup_list", json!({})).await["backups"],
        json!([])
    );
    assert_eq!(
        agent
            .tool("backup_restore", json!({"name":"missing.mentischat"}))
            .await
            .1["error"],
        "backup_forbidden"
    );
}
