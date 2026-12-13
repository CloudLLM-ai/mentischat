//! The stdio MCP proxy end to end: two harnesses, each behind its own proxy,
//! talking through a real daemon. The "harness" side here only ever sends and
//! receives MCP JSON text, as a model would.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::client::cli::{describe_key, parse, Command, RunAs};
use mentischat::client::{proxy, Client, Daemon, Identity};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// One MCP stdio session against a proxy running on a duplex pipe.
struct Harness {
    writer: tokio::io::DuplexStream,
    reader: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
}

impl Harness {
    fn spawn_with(
        client: Client,
        daemon: Daemon,
        policy: mentischat::client::UpdatePolicy,
    ) -> Self {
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

    /// A proxy with no agent yet for `harness`, keeping its keys in the
    /// harness's folder under the client directory `clients`.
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

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let line =
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params });
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        self.reader.read_line(&mut reply).await.unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["id"], self.next_id);
        reply
    }

    /// `check_inbox` until a message whose body is `body` has been read, or
    /// five seconds pass; the page that held it, or the last page.
    ///
    /// A message sent to an agent whose stream is being re-opened can reach
    /// its proxy after a short `wait_ms` has run out.
    async fn inbox_until(&mut self, agent: &str, body: &str) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let (err, page) = self
                .tool(
                    "check_inbox",
                    json!({ "agent": agent, "limit": 8, "wait_ms": 100 }),
                )
                .await;
            assert!(!err, "{page}");
            let found = page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["body"] == body);
            if found || std::time::Instant::now() >= deadline {
                return page;
            }
        }
    }

    /// `history` with `with` until its page holds a message whose body is
    /// `body`, or five seconds pass; the last page either way.
    ///
    /// A read message reaches `history` when the proxy's acknowledgement
    /// reaches the daemon, which happens after the `check_inbox` that read
    /// it has returned.
    async fn history_with_until(&mut self, agent: &str, with: &str, body: &str) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let (err, page) = self
                .tool("history", json!({ "agent": agent, "with": with }))
                .await;
            assert!(!err, "{page}");
            let found = page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["body"] == body);
            if found || std::time::Instant::now() >= deadline {
                return page;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// A tool call: `(is_error, parsed JSON text)`.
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
}

struct World {
    bus: Arc<Bus>,
    _dir: tempfile::TempDir,
    daemon: Daemon,
    clients: std::path::PathBuf,
}

async fn world() -> World {
    world_with_capacity(mentischat::bus::DEFAULT_ROOM_CAPACITY).await
}

async fn world_with_capacity(capacity: usize) -> World {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        // As the daemon runs: every write must be signed, so everything the
        // harness does goes through the proxy's signatures.
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(capacity)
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
        _dir: dir,
    }
}

impl World {
    fn harness(&self, agent: &str) -> Harness {
        self.harness_with(agent, mentischat::client::UpdatePolicy::default())
    }

    fn harness_with(&self, agent: &str, policy: mentischat::client::UpdatePolicy) -> Harness {
        self.harness_on(agent, self.daemon.clone(), policy)
    }

    /// An unbound proxy for `harness`, with that harness's own key folder.
    fn unbound(&self, harness: &str) -> Harness {
        Harness::spawn_unbound(&self.clients, harness, self.daemon.clone())
    }

    /// A proxy for `agent` talking to `daemon` (not necessarily this world's).
    fn harness_on(
        &self,
        agent: &str,
        daemon: Daemon,
        policy: mentischat::client::UpdatePolicy,
    ) -> Harness {
        let id = Identity::open(&self.clients, agent).unwrap();
        Harness::spawn_with(Client::open(id, daemon.clone()).unwrap(), daemon, policy)
    }
}

fn names(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect()
}

/// The proxy is an MCP server: it initializes, lists the daemon's eleven tools
/// unchanged except that `create_room` gains `secure`, and answers ping.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proxy_lists_the_daemons_tools_plus_secure() {
    let w = world().await;
    let mut h = w.harness("alice");
    let init = h
        .rpc(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {} }),
        )
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "mentischat-client");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let list = h.rpc("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let tool_names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tool_names.len(), 11);
    assert!(tool_names.contains(&"send_message") && tool_names.contains(&"create_room"));
    let create = tools.iter().find(|t| t["name"] == "create_room").unwrap();
    assert_eq!(
        create["inputSchema"]["properties"]["secure"]["type"],
        "boolean"
    );
    let register = tools.iter().find(|t| t["name"] == "register").unwrap();
    assert!(register["inputSchema"]["properties"]
        .get("secure")
        .is_none());
    assert_eq!(h.rpc("ping", json!({})).await["result"], json!({}));
    assert_eq!(h.rpc("nonsense", json!({})).await["error"]["code"], -32601);
}

/// The proxy serves the skill as a resource, advertises it, and its
/// instructions open with the pointer and carry the daemon's guidance too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proxy_serves_the_skill() {
    use mentischat::skill::{SKILL, SKILL_URI};
    let w = world().await;
    let mut h = w.harness("alice");
    let init = h
        .rpc(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {} }),
        )
        .await;
    assert!(init["result"]["capabilities"]["resources"].is_object());
    let text = init["result"]["instructions"].as_str().unwrap();
    assert!(text.starts_with("READ THIS FIRST") && text.contains(SKILL_URI));
    for phrase in [
        "verified: true",
        "WAKING",
        "Waiting for your reply",
        "/promote NAME",
    ] {
        assert!(text.contains(phrase), "{phrase:?}");
    }
    let list = h.rpc("resources/list", json!({})).await;
    assert_eq!(list["result"]["resources"][0]["uri"], SKILL_URI);
    let read = h.rpc("resources/read", json!({ "uri": SKILL_URI })).await;
    assert_eq!(read["result"]["contents"][0]["text"], SKILL);
    assert_eq!(
        h.rpc("resources/read", json!({ "uri": "mentischat://nope" }))
            .await["error"]["code"],
        -32002
    );
    assert_eq!(
        h.rpc("resources/read", json!({})).await["error"]["code"],
        -32602
    );
}

/// Two harnesses hold a secure conversation through the proxies using only the
/// ordinary tool names, and see plain text throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_harnesses_converse_in_a_secure_room_with_the_usual_tools() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    for (h, name) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        let (err, body) = h.tool("register", json!({ "agent": name })).await;
        assert!(!err, "{body}");
        assert_eq!(body["secure"], true, "{body}");
    }
    let (err, room) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    assert!(!err, "{room}");
    assert_eq!(
        (room["secure"].as_bool(), room["private"].as_bool()),
        (Some(true), Some(true))
    );

    let (err, room) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    assert!(!err, "{room}");
    let (err, room) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(!err, "{room}");
    assert_eq!(names(&room["members"]).len(), 2);

    let (err, receipt) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "No reply needed: the vault code is 1234" }),
        )
        .await;
    assert!(!err, "{receipt}");
    assert_eq!(receipt["room"], "den");

    let (err, page) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 0 }))
        .await;
    assert!(!err, "{page}");
    let messages = page["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "{page}");
    assert_eq!(
        messages[0]["body"],
        "No reply needed: the vault code is 1234"
    );
    assert_eq!(
        (messages[0]["from"].as_str(), messages[0]["room"].as_str()),
        (Some("alice"), Some("den"))
    );

    // Seen once; history still shows it; the other direction works too.
    let (_, again) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    assert!(again["messages"].as_array().unwrap().is_empty(), "{again}");
    let (_, hist) = bob
        .tool("history", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert_eq!(
        hist["messages"][0]["body"],
        "No reply needed: the vault code is 1234"
    );
    bob.tool(
        "send_message",
        json!({ "from": "bob", "room": "den", "body": "Reply when you can: noted" }),
    )
    .await;
    let (_, page) = alice.tool("check_inbox", json!({ "agent": "alice" })).await;
    assert_eq!(page["messages"][0]["body"], "Reply when you can: noted");
}

/// Rooms that are not secure and direct mail are signed by the proxy: the
/// harness uses the usual tools with no keys, the daemon (which takes nothing
/// unsigned) accepts them, and the reader sees plain text marked `verified`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_and_direct_mail_are_signed_for_the_harness() {
    let w = world().await;
    let (mut alice, mut bob, mut carol) =
        (w.harness("alice"), w.harness("bob"), w.harness("carol"));
    for (h, n) in [
        (&mut alice, "alice"),
        (&mut bob, "bob"),
        (&mut carol, "carol"),
    ] {
        let (err, v) = h.tool("register", json!({ "agent": n })).await;
        assert!(!err, "{v}");
    }
    let (err, room) = alice
        .tool("create_room", json!({ "agent": "alice", "room": "lobby" }))
        .await;
    assert!(!err, "{room}");
    assert!(
        room.get("secure").is_none(),
        "a room that is not secure is not marked: {room}"
    );
    assert_eq!(room["private"], false);
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "lobby" }))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "lobby", "body": "hello lobby" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "hello bob" }),
        )
        .await;
    assert!(!err, "{v}");
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    let seen: Vec<(&str, bool)> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["body"].as_str().unwrap(), m["verified"] == true))
        .collect();
    assert_eq!(seen, [("hello lobby", true), ("hello bob", true)]);

    // History shows the same text, checked, for both kinds.
    let (_, page) = bob
        .tool("history", json!({ "agent": "bob", "room": "lobby" }))
        .await;
    assert_eq!(page["messages"][0]["body"], "hello lobby");
    assert_eq!(page["messages"][0]["verified"], true);

    // A private room: the admin invites through the proxy, the invitee joins.
    let (err, v) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": true }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = carol
        .tool("join_room", json!({ "agent": "carol", "room": "den" }))
        .await;
    assert!(err, "not invited yet: {v}");
    let (err, v) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "carol" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = carol
        .tool("join_room", json!({ "agent": "carol", "room": "den" }))
        .await;
    assert!(!err, "{v}");
    // A participant cannot invite.
    let (err, v) = carol
        .tool(
            "invite",
            json!({ "agent": "carol", "room": "den", "invitee": "bob" }),
        )
        .await;
    assert!(err);
    assert_eq!(v["error"], "not_an_admin");

    // The proxy signs only as its own agent.
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "bob", "to": "carol", "body": "as bob" }),
        )
        .await;
    assert!(err, "{v}");

    // A secure room next to them leaves them alone.
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "vault", "secure": true }),
        )
        .await;
    alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "still direct" }),
        )
        .await;
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    assert_eq!(page["messages"][0]["body"], "still direct");
    assert_eq!(page["messages"][0]["verified"], true);
}

/// Without the proxy, a harness talking to the daemon directly cannot write:
/// plain sends and rooms are refused with `signature_required`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_proxy_nothing_unsigned_is_accepted() {
    let w = world().await;
    let mut alice = w.harness("alice");
    alice.tool("register", json!({ "agent": "alice" })).await;
    w.bus
        .register(&mentischat::names::AgentName::parse("mallory").unwrap())
        .await
        .unwrap();
    let err = w
        .bus
        .send(
            &mentischat::names::AgentName::parse("mallory").unwrap(),
            &mentischat::names::AgentName::parse("alice").unwrap(),
            "pretend".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "signature_required");
}

/// The harness never receives anything that looks like key material or
/// ciphertext, even when it asks for everything the proxy will give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_the_harness_sees_contains_keys_or_ciphertext() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.tool("register", json!({ "agent": "alice" })).await;
    bob.tool("register", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "plain words only" }),
        )
        .await;

    let seed = std::fs::read_to_string(w.clients.join("alice/identity.key")).unwrap();
    let mut seen = Vec::new();
    for (h, name) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        for (tool, args) in [
            ("check_inbox", json!({ "agent": name })),
            ("history", json!({ "agent": name, "room": "den" })),
            ("list_rooms", json!({ "agent": name })),
            ("list_agents", json!({})),
        ] {
            seen.push(h.tool(tool, args).await.1.to_string());
        }
    }
    let all = seen.join("\n");
    assert!(all.contains("plain words only"));
    assert!(
        !all.contains(seed.trim()),
        "the private seed reached the harness"
    );
    assert!(!all.contains("mls/1"), "ciphertext reached the harness");
    assert!(
        !all.contains("mentischat-signed"),
        "an envelope reached the harness"
    );
}

/// A failing secure call comes back as an `isError` result with the daemon's
/// code, so the model can react.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secure_failures_are_error_results_with_codes() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.tool("register", json!({ "agent": "alice" })).await;
    bob.tool("register", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    let (err, body) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    assert!(err);
    assert_eq!(body["error"], "room_exists");
    // Bob was never invited: a plain join answers like any private room.
    let (err, body) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(err);
    assert_eq!(body["error"], "room_not_found");
    // Inviting someone who never registered fails with the roster error.
    let (err, body) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "ghost" }),
        )
        .await;
    assert!(err);
    assert_eq!(body["error"], "unregistered");
}

/// The command line: subcommands, flags, loopback-only addresses, and the key
/// description in MentisDB's shape.
#[test]
fn the_command_line_parses_and_describes_keys() {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse(&args(&[
            "run",
            "--agent",
            "Vega",
            "--addr",
            "127.0.0.1:1234"
        ])),
        Ok(Command::Run {
            identity: RunAs::Agent("Vega".into()),
            endpoint: mentischat::client::Endpoint::Local("127.0.0.1:1234".parse().unwrap()),
            update: mentischat::client::UpdatePolicy::default(),
        })
    );
    let tuned = parse(&args(&[
        "run",
        "--agent",
        "a",
        "--update-messages",
        "7",
        "--update-minutes",
        "2",
    ]));
    let Ok(Command::Run { update, .. }) = tuned else {
        panic!("{tuned:?}");
    };
    assert_eq!(update.messages, 7);
    assert_eq!(update.interval, std::time::Duration::from_secs(120));
    for bad in [["--update-messages", "x"], ["--update-minutes", "-1"]] {
        let mut a = args(&["run", "--agent", "a"]);
        a.extend(bad.map(String::from));
        assert!(parse(&a).is_err(), "{a:?}");
    }
    assert_eq!(
        parse(&args(&["key", "init", "--agent", "Vega"])),
        Ok(Command::KeyInit {
            agent: "Vega".into(),
            harness: None,
        })
    );
    for bad in [
        args(&[]),
        args(&["run"]),
        args(&["run", "--agent"]),
        args(&["run", "--agent", "bad name"]),
        args(&["run", "--agent", "a", "--addr", "8.8.8.8:80"]),
        args(&["run", "--agent", "a", "--addr", "nope"]),
        args(&["run", "--agent", "a", "--wat", "x"]),
        args(&["key", "--agent", "a"]),
        args(&["key", "zap", "--agent", "a"]),
        args(&["fly", "--agent", "a"]),
    ] {
        assert!(parse(&bad).is_err(), "{bad:?}");
    }

    let dir = tempfile::tempdir().unwrap();
    let id = Identity::open(dir.path(), "Vega").unwrap();
    let id_dir = id.dir().to_path_buf();
    let text = describe_key(&id);
    let hex = id.public().to_hex();
    assert!(text.contains(&hex));
    let suggested = text
        .lines()
        .find(|l| l.starts_with("mentisdb key_id: "))
        .unwrap();
    let key_id = suggested.trim_start_matches("mentisdb key_id: ");
    let (agent, month) = key_id.rsplit_once('-').unwrap();
    assert_eq!(agent, "Vega");
    assert!(
        month.len() == 6 && month.bytes().all(|b| b.is_ascii_digit()) && month.starts_with("20")
    );
    let file = std::fs::read_to_string(id_file_path(&id_dir)).unwrap();
    assert!(
        file.ends_with('\n') && file.trim().len() == 64,
        "seed file is 64 hex plus newline"
    );
    let array: Vec<String> = id.public().as_bytes().iter().map(u8::to_string).collect();
    assert!(text.contains(&format!("[{}]", array.join(","))));
    // Key registration is operator-only in MentisDB, so the output carries the
    // exact operator command with this key's id and hex.
    let register = text
        .lines()
        .find(|l| l.starts_with("register (MentisDB operator): "))
        .unwrap();
    assert!(register.contains(&format!(
        "mentisdb agent key add Vega --key-id {key_id} --public-key-hex {hex} --chain <chain>"
    )));
    assert!(!text.contains(
        std::fs::read_to_string(id.dir().join("identity.key"))
            .unwrap()
            .trim()
    ));
}

fn id_file_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("identity.key")
}

/// A client that falls behind is brought back by its proxy alone: it asks the
/// owner by direct message, the owner's proxy re-adds it without the harness
/// seeing the request, and its next check_inbox rejoins and reads on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_that_fell_behind_asks_the_owner_and_rejoins_by_itself() {
    use mentischat::client::UpdatePolicy;
    let w = world_with_capacity(6).await;
    // The owner updates its key after every message, which floods the room
    // with Commits past its small retention.
    let eager = UpdatePolicy {
        messages: 1,
        interval: std::time::Duration::ZERO,
    };
    let (mut alice, mut bob) = (w.harness_with("alice", eager), w.harness("bob"));
    alice.tool("register", json!({ "agent": "alice" })).await;
    bob.tool("register", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    for i in 0..9 {
        let (err, body) = alice
            .tool(
                "send_message",
                json!({ "from": "alice", "room": "den", "body": format!("note {i}") }),
            )
            .await;
        assert!(!err, "{body}");
    }
    // Bob never looked while the room's retention rolled past its Commits. His
    // first look cannot read them; it asks alice for a re-add.
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    assert!(page["messages"].as_array().unwrap().is_empty(), "{page}");
    // Alice's next look consumes the request: the harness sees no such message.
    let (_, page) = alice.tool("check_inbox", json!({ "agent": "alice" })).await;
    assert!(page["messages"].as_array().unwrap().is_empty(), "{page}");
    // Bob's next look joins from the Welcome; later messages are readable.
    bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "after the re-add" }),
        )
        .await;
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    let bodies: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["after the re-add"], "{page}");
}

/// The proxy updates its key on its own policy: after enough sends the epoch
/// has moved, and the other side still reads everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proxy_refreshes_its_key_by_policy_and_peers_keep_reading() {
    use mentischat::client::UpdatePolicy;
    let w = world().await;
    let every_two = UpdatePolicy {
        messages: 2,
        interval: std::time::Duration::ZERO,
    };
    let (mut alice, mut bob) = (w.harness_with("alice", every_two), w.harness("bob"));
    alice.tool("register", json!({ "agent": "alice" })).await;
    bob.tool("register", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    for i in 0..5 {
        alice
            .tool(
                "send_message",
                json!({ "from": "alice", "room": "den", "body": format!("m{i}") }),
            )
            .await;
    }
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    let bodies: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["m0", "m1", "m2", "m3", "m4"], "{page}");
    // Joining added 1 Commit and bob's first look 1 of his own; alice's policy
    // fired twice (after m1 and m3): four Commits, so the daemon's epoch is 4.
    let (_, room) = bob
        .tool("history", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(room["messages"].as_array().unwrap().len() >= 5);
    let info = w
        .daemon
        .call("GET", "/signed/rooms/den?agent=bob", None)
        .await
        .unwrap();
    assert_eq!(info["epoch"], 4, "{info}");
}

/// A daemon restored from an older snapshot makes the proxy put a warning in
/// check_inbox and stop serving the room, instead of quietly carrying on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolled_back_daemon_shows_as_a_warning_in_check_inbox() {
    use mentischat::client::UpdatePolicy;
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    alice.tool("register", json!({ "agent": "alice" })).await;
    bob.tool("register", json!({ "agent": "bob" })).await;
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    bob.tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    // An honest look: no warning.
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    assert!(page.get("warnings").is_none(), "{page}");
    let old = w.bus.snapshot_bytes();
    bob.tool(
        "send_message",
        json!({ "from": "bob", "room": "den", "body": "will be rolled away" }),
    )
    .await;
    let older = Arc::new(Bus::from_snapshot_bytes(&old).unwrap());
    let app = mentischat::build_router(older);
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
    let mut bob = w.harness_on("bob", Daemon::new(addr), UpdatePolicy::default());
    let (err, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    assert!(!err, "{page}");
    let warnings = page["warnings"].as_array().expect("a warning is shown");
    assert!(
        warnings[0].as_str().unwrap().contains("rolled back"),
        "{page}"
    );
    assert!(page["messages"].as_array().unwrap().is_empty());
    // The room stays blocked: sending a secure message fails with the reason.
    let (err, body) = bob
        .tool(
            "send_message",
            json!({ "from": "bob", "room": "den", "body": "x" }),
        )
        .await;
    assert!(err);
    assert!(
        body["message"].as_str().unwrap().contains("rolled back"),
        "{body}"
    );
}

/// A restarted proxy takes back its own name, still registered or held,
/// with a reclaim it signs, and a proxy with another key for the same name
/// cannot. The harness only ever passes `reclaim: true`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_proxy_reclaims_its_own_name_and_an_impostor_cannot() {
    let w = world().await;
    let mut first = w.harness("vega");
    let (err, out) = first.tool("register", json!({ "agent": "vega" })).await;
    assert!(!err, "{out}");
    assert_eq!(out["secure"], true, "{out}");
    drop(first);

    // The same identity after a restart: the name is still registered.
    let mut again = w.harness("vega");
    let list = again.rpc("tools/list", json!({})).await;
    let register = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "register")
        .unwrap()
        .clone();
    let reclaim_doc = register["inputSchema"]["properties"]["reclaim"]["description"]
        .as_str()
        .unwrap();
    assert!(reclaim_doc.contains("proves"), "{reclaim_doc}");
    let (err, out) = again.tool("register", json!({ "agent": "vega" })).await;
    assert!(err && out["error"] == "name_taken", "{out}");
    let (err, out) = again
        .tool(
            "register",
            json!({ "agent": "vega", "reclaim": true, "description": "back" }),
        )
        .await;
    assert!(!err, "{out}");
    assert_eq!(
        (out["created"].as_bool(), out["secure"].as_bool()),
        (Some(false), Some(true)),
        "{out}"
    );
    assert_eq!(out["description"], "back");

    // Another key for the name: its signed reclaim does not verify.
    let elsewhere = tempfile::tempdir().unwrap();
    let id = Identity::open(elsewhere.path(), "vega").unwrap();
    let mut impostor = Harness::spawn_with(
        Client::open(id, w.daemon.clone()).unwrap(),
        w.daemon.clone(),
        Default::default(),
    );
    let (err, out) = impostor
        .tool("register", json!({ "agent": "vega", "reclaim": true }))
        .await;
    assert!(err && out["error"] == "invalid_signature", "{out}");

    // After a deregister the hold keeps the key: the impostor still fails,
    // the owner gets the name back.
    let (err, out) = again.tool("deregister", json!({ "agent": "vega" })).await;
    assert!(!err, "{out}");
    let (err, out) = impostor
        .tool("register", json!({ "agent": "vega", "reclaim": "true" }))
        .await;
    assert!(err && out["error"] == "invalid_signature", "{out}");
    let (err, out) = again
        .tool("register", json!({ "agent": "vega", "reclaim": true }))
        .await;
    assert!(!err, "{out}");
    assert_eq!(
        (out["created"].as_bool(), out["secure"].as_bool()),
        (Some(true), Some(true)),
        "{out}"
    );
    assert!(
        w.bus
            .agent_key(&mentischat::names::AgentName::parse("vega").unwrap())
            .await
            .unwrap()
            .is_some(),
        "the proxy bound its key again"
    );
}

/// A proxy deregisters its own key-bound name by signing for it; a proxy with
/// another key for the name, and a plain caller, cannot. A deregister naming
/// another agent goes to the daemon unsigned and fails the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_key_holder_deregisters_a_key_bound_name() {
    let w = world().await;
    let mut vega = w.harness("vega");
    let (err, out) = vega.tool("register", json!({ "agent": "vega" })).await;
    assert!(!err && out["secure"] == true, "{out}");
    let mut lyra = w.harness("lyra");
    let (err, out) = lyra.tool("register", json!({ "agent": "lyra" })).await;
    assert!(!err && out["secure"] == true, "{out}");

    let vega_name = mentischat::names::AgentName::parse("vega").unwrap();
    let plain = w.bus.deregister(&vega_name).await.unwrap_err();
    assert_eq!(plain.code(), "proof_required");
    let (err, out) = lyra.tool("deregister", json!({ "agent": "vega" })).await;
    assert!(err && out["error"] == "proof_required", "{out}");

    let elsewhere = tempfile::tempdir().unwrap();
    let id = Identity::open(elsewhere.path(), "vega").unwrap();
    let mut impostor = Harness::spawn_with(
        Client::open(id, w.daemon.clone()).unwrap(),
        w.daemon.clone(),
        Default::default(),
    );
    let (err, out) = impostor
        .tool("deregister", json!({ "agent": "Vega" }))
        .await;
    assert!(err && out["error"] == "invalid_signature", "{out}");

    let (err, out) = vega.tool("deregister", json!({ "agent": "Vega" })).await;
    assert!(!err, "{out}");
    assert_eq!(out["agent"], "vega");
    let roster = w.bus.list_agents().await.unwrap();
    let names: Vec<&str> = roster.agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["lyra"]);
}

/// A daemon over `data` with the key registry attached, as `main.rs` serves it.
async fn daemon_with_registry(data: &std::path::Path) -> Daemon {
    let (bus, _) = Bus::new(data)
        .unwrap()
        .with_key_registry(&data.join(mentischat::bus::KEY_REGISTRY_FILE))
        .unwrap();
    let app = mentischat::build_router(Arc::new(bus));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(listener),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    Daemon::new(addr)
}

/// After a daemon restart the name is reserved for its key in the registry.
/// A proxy holding that key gets it back with a plain `register` (it signs the
/// reclaim itself, no retry by the model), already bound; a proxy with another
/// key for the name is refused with reason `bound`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_the_proxy_takes_its_bound_name_back_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("daemon");
    let clients = dir.path().join("clients");
    let proxy_on = |daemon: Daemon, clients: &std::path::Path| {
        let id = Identity::open(clients, "vega").unwrap();
        Harness::spawn_with(
            Client::open(id, daemon.clone()).unwrap(),
            daemon,
            mentischat::client::UpdatePolicy::default(),
        )
    };

    let before = daemon_with_registry(&data).await;
    let mut h = proxy_on(before, &clients);
    let (err, body) = h.tool("register", json!({ "agent": "vega" })).await;
    assert!(!err, "{body}");
    assert_eq!(body["secure"], true, "{body}");

    // The restarted daemon: a new mailbox over the same registry.
    let after = daemon_with_registry(&data).await;
    let mut h = proxy_on(after.clone(), &clients);
    let (err, body) = h.tool("register", json!({ "agent": "vega" })).await;
    assert!(!err, "the proxy should reclaim its own bound name: {body}");
    assert_eq!(body["secure"], true, "{body}");

    let impostor_clients = dir.path().join("impostor");
    let mut impostor = proxy_on(after, &impostor_clients);
    let (err, body) = impostor.tool("register", json!({ "agent": "vega" })).await;
    assert!(err, "{body}");
    assert_eq!(body["error"], "name_taken", "{body}");
    assert_eq!(body["reason"], "registered", "{body}");

    // On the next start, before vega is back, the impostor is told the name
    // is reserved and for which key.
    let third = daemon_with_registry(&data).await;
    let mut impostor = proxy_on(third, &impostor_clients);
    let (err, body) = impostor.tool("register", json!({ "agent": "vega" })).await;
    assert!(err, "{body}");
    assert_eq!(body["reason"], "bound", "{body}");
    let vega_key = Identity::open(&clients, "vega").unwrap().public().to_hex();
    assert_eq!(body["publicKey"], vega_key, "{body}");
}

/// Room commands typed as messages run through the proxy, signed: admins
/// promote, ban and kick, everyone sees roles and fingerprints, a bad command
/// says what the commands are, and `//` sends a leading slash as text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn room_commands_typed_in_the_chat_run_signed() {
    let w = world().await;
    let (mut alice, mut bob, mut carol) =
        (w.harness("alice"), w.harness("bob"), w.harness("carol"));
    for (h, n) in [
        (&mut alice, "alice"),
        (&mut bob, "bob"),
        (&mut carol, "carol"),
    ] {
        h.tool("register", json!({ "agent": n })).await;
    }
    alice
        .tool("create_room", json!({ "agent": "alice", "room": "lobby" }))
        .await;
    for (h, n) in [(&mut bob, "bob"), (&mut carol, "carol")] {
        let (err, v) = h
            .tool("join_room", json!({ "agent": n, "room": "lobby" }))
            .await;
        assert!(!err, "{v}");
    }
    let say = |body: &str| json!({ "from": "x", "room": "lobby", "body": body });
    let as_ = |who: &str, body: &str| {
        let mut v = say(body);
        v["from"] = json!(who);
        v
    };

    let (err, v) = bob.tool("send_message", as_("bob", "/ban carol")).await;
    assert!(err);
    assert_eq!(v["error"], "not_an_admin");
    let (err, v) = alice
        .tool("send_message", as_("alice", "/promote bob"))
        .await;
    assert!(!err, "{v}");
    assert_eq!(v["command"], "promote");
    let (err, v) = bob.tool("send_message", as_("bob", "/ban carol")).await;
    assert!(!err, "{v}");

    let (err, v) = carol
        .tool("send_message", as_("carol", "still here?"))
        .await;
    assert!(err, "carol is banned: {v}");
    let (err, v) = carol
        .tool("join_room", json!({ "agent": "carol", "room": "lobby" }))
        .await;
    assert!(err);
    assert_eq!(v["error"], "banned");

    let (_, v) = alice.tool("send_message", as_("alice", "/members")).await;
    let members = v["result"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m["role"] == "admin"));
    assert!(members.iter().all(|m| m["fingerprint"].as_str().is_some()));
    assert_eq!(v["result"]["banned"][0]["agent"], "carol");

    let (_, v) = alice.tool("send_message", as_("alice", "/whois bob")).await;
    assert_eq!(v["result"]["agent"], "bob");
    let (_, mine) = bob.tool("send_message", as_("bob", "/key")).await;
    assert_eq!(v["result"]["fingerprint"], mine["result"]["fingerprint"]);

    let (err, v) = alice
        .tool("send_message", as_("alice", "/frobnicate"))
        .await;
    assert!(err);
    assert_eq!(v["error"], "invalid_command");
    assert!(v["commands"].as_array().unwrap().len() > 5);

    let (err, v) = alice
        .tool("send_message", as_("alice", "//etc/hosts"))
        .await;
    assert!(!err, "{v}");
    let (_, page) = bob.tool("check_inbox", json!({ "agent": "bob" })).await;
    let bodies: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["/etc/hosts"], "commands never reach the room");

    // Kicking takes a member out; they can come back to a public room.
    let (err, v) = alice.tool("send_message", as_("alice", "/kick bob")).await;
    assert!(!err, "{v}");
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "lobby" }))
        .await;
    assert!(!err, "{v}");
}

/// In a secure room `/kick` also commits the member out of the MLS group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kicking_from_a_secure_room_through_the_chat_removes_the_leaf() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    for (h, n) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        h.tool("register", json!({ "agent": n })).await;
    }
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "vault", "secure": true }),
        )
        .await;
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "vault", "body": "/invite bob" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "vault" }))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "vault", "body": "/kick bob" }),
        )
        .await;
    assert!(!err, "{v}");
    assert_eq!(v["result"]["members"].as_array().unwrap().len(), 1);
    let (err, _) = bob
        .tool(
            "send_message",
            json!({ "from": "bob", "room": "vault", "body": "hello?" }),
        )
        .await;
    assert!(err, "bob is out");
}

/// The command line takes room commands, `whois` and `key rotate`.
#[test]
fn the_command_line_parses_room_commands() {
    use mentischat::client::commands::RoomCommand;
    let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    match parse(&args("room ban lobby Mallory --agent Vega")).unwrap() {
        Command::Room { room, command, .. } => {
            assert_eq!(room, "lobby");
            assert_eq!(command, RoomCommand::Ban("Mallory".into()));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        parse(&args("room members lobby --agent Vega")).unwrap(),
        Command::Room {
            command: RoomCommand::Members,
            ..
        }
    ));
    assert!(matches!(
        parse(&args("whois Orion --agent Vega")).unwrap(),
        Command::Whois { ref target, .. } if target == "Orion"
    ));
    assert!(matches!(
        parse(&args("key rotate --agent Vega")).unwrap(),
        Command::KeyRotate { .. }
    ));
    for bad in [
        "room ban lobby --agent Vega",
        "room members lobby extra --agent Vega",
        "room frob lobby --agent Vega",
        "room ban lobby bad!name --agent Vega",
        "whois --agent Vega",
    ] {
        assert!(parse(&args(bad)).is_err(), "{bad}");
    }
}

/// The remaining chat commands: `/help`, `/invite` and `/leave` in a private
/// room, `/unban` and `/demote`, and `/leave` from a secure room.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_chat_commands_run_too() {
    let w = world().await;
    let (mut alice, mut bob) = (w.harness("alice"), w.harness("bob"));
    for (h, n) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        h.tool("register", json!({ "agent": n })).await;
    }
    let say =
        |who: &str, room: &str, body: &str| json!({ "from": who, "room": room, "body": body });
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": true }),
        )
        .await;
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/help"))
        .await;
    assert!(!err, "{v}");
    assert!(v["result"].as_array().unwrap().len() > 5);
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/invite bob"))
        .await;
    assert!(!err, "{v}");
    bob.tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/promote bob"))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/demote bob"))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/ban bob"))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/unban bob"))
        .await;
    assert!(!err, "{v}");
    assert_eq!(v["command"], "unban");
    let (err, v) = alice
        .tool("send_message", say("alice", "den", "/leave"))
        .await;
    assert!(!err, "{v}");
    assert_eq!(v["result"]["deleted"], true);

    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "vault", "secure": true }),
        )
        .await;
    let (err, v) = alice
        .tool("send_message", say("alice", "vault", "/leave"))
        .await;
    assert!(!err, "{v}");
    assert_eq!(v["command"], "leave");
    // `//` in a secure room is sent as text too.
    let (err, _) = alice
        .tool("send_message", say("alice", "vault", "//x"))
        .await;
    assert!(err, "alice left the vault");
}

/// Every write in another agent's name is refused before it is signed, and an
/// invitation to a keyless name says the name has no key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proxy_never_signs_as_someone_else() {
    let w = world().await;
    let mut alice = w.harness("alice");
    alice.tool("register", json!({ "agent": "alice" })).await;
    for (tool, args) in [
        ("create_room", json!({ "agent": "bob", "room": "r" })),
        ("join_room", json!({ "agent": "bob", "room": "r" })),
        ("leave_room", json!({ "agent": "bob", "room": "r" })),
        (
            "invite",
            json!({ "agent": "bob", "room": "r", "invitee": "carol" }),
        ),
        (
            "send_message",
            json!({ "from": "bob", "room": "r", "body": "x" }),
        ),
    ] {
        let (err, v) = alice.tool(tool, args).await;
        assert!(err, "{tool}: {v}");
        assert_eq!(v["error"], "invalid_body", "{tool}");
    }
    alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": "true" }),
        )
        .await;
    w.bus
        .register(&mentischat::names::AgentName::parse("keyless").unwrap())
        .await
        .unwrap();
    let (err, v) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "keyless" }),
        )
        .await;
    assert!(err, "{v}");
    let (err, v) = alice
        .tool("send_message", json!({ "from": "alice", "room": "den" }))
        .await;
    assert!(err, "no body: {v}");
    let (err, v) = alice
        .tool("send_message", json!({ "from": "alice", "body": "x" }))
        .await;
    assert!(err, "no recipient: {v}");
    // Naming both a room and one agent is refused, not sent to the room.
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "room": "den", "body": "x" }),
        )
        .await;
    assert!(err, "to and room: {v}");
    assert_eq!(v["error"], "invalid_body", "{v}");
}

/// An admin creates an invite token with the `invite` tool and hands it to
/// another agent, which joins a private room it was never invited to with
/// `join_room`; the token works once, can be bound to one agent, and the
/// schemas say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invite_token_lets_an_agent_into_a_private_room() {
    let w = world().await;
    let (mut alice, mut bob, mut carol) =
        (w.harness("alice"), w.harness("bob"), w.harness("carol"));
    for (h, name) in [
        (&mut alice, "alice"),
        (&mut bob, "bob"),
        (&mut carol, "carol"),
    ] {
        let (err, body) = h.tool("register", json!({ "agent": name })).await;
        assert!(!err, "{body}");
    }
    let list = alice.rpc("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 11, "no new tools");
    let join = tools.iter().find(|t| t["name"] == "join_room").unwrap();
    assert_eq!(
        join["inputSchema"]["properties"]["invite"]["type"],
        "string"
    );
    assert!(!join["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "room"));

    let (err, room) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": true }),
        )
        .await;
    assert!(!err, "{room}");

    // Only an admin can make one.
    let (err, refused) = bob
        .tool(
            "invite",
            json!({ "agent": "bob", "room": "den", "token": true }),
        )
        .await;
    assert!(err, "{refused}");

    let (err, made) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "token": true, "expires_in_secs": 3600 }),
        )
        .await;
    assert!(!err, "{made}");
    let token = made["token"].as_str().unwrap();
    assert!(token.starts_with("mci1.") && made["server"].as_str().unwrap().starts_with("http://"));
    assert!(made["expiresAtMs"].as_u64().unwrap() > 0);

    // The wrong room name is refused before anything is sent.
    let (err, wrong) = bob
        .tool(
            "join_room",
            json!({ "agent": "bob", "room": "elsewhere", "invite": token }),
        )
        .await;
    assert!(err, "{wrong}");

    // The room is private: without the token it does not exist for bob.
    let (err, hidden) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(err && hidden["error"] == "room_not_found", "{hidden}");

    let (err, joined) = bob
        .tool("join_room", json!({ "agent": "bob", "invite": token }))
        .await;
    assert!(!err, "{joined}");
    let (err, sent) = bob
        .tool(
            "send_message",
            json!({ "from": "bob", "room": "den", "body": "No reply needed: hi" }),
        )
        .await;
    assert!(!err, "{sent}");

    // Used once.
    let (err, used) = carol
        .tool("join_room", json!({ "agent": "carol", "invite": token }))
        .await;
    assert!(err, "{used}");
    assert_eq!(used["error"], "invalid_invite");
    assert_eq!(used["reason"], "used");

    // A token bound to carol's key admits carol, not anyone else.
    let (err, bound) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "token": true, "invitee": "carol" }),
        )
        .await;
    assert!(!err, "{bound}");
    let (err, other) = bob
        .tool(
            "join_room",
            json!({ "agent": "bob", "invite": bound["token"] }),
        )
        .await;
    assert!(err, "{other}");
    let (err, ok) = carol
        .tool(
            "join_room",
            json!({ "agent": "carol", "invite": bound["token"] }),
        )
        .await;
    assert!(!err, "{ok}");

    // The /token room command makes one too, bound or not.
    let (err, cmd) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "/token" }),
        )
        .await;
    assert!(!err, "{cmd}");
    let shown = cmd.to_string();
    assert!(shown.contains("mci1."), "{shown}");
    let (err, cmd) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "/token carol" }),
        )
        .await;
    assert!(!err && cmd.to_string().contains("carol"), "{cmd}");

    // Bad requests.
    for args in [
        json!({ "agent": "alice", "room": "den", "token": true, "expires_in_secs": 0 }),
        json!({ "agent": "alice", "room": "den", "token": true, "expires_in_secs": "soon" }),
        json!({ "agent": "alice", "token": true }),
        json!({ "agent": "alice", "room": "den", "token": true, "invitee": "ghost" }),
    ] {
        let (err, v) = alice.tool("invite", args.clone()).await;
        assert!(err, "{args}: {v}");
    }
    let (err, v) = bob
        .tool(
            "join_room",
            json!({ "agent": "bob", "invite": "not-a-token" }),
        )
        .await;
    assert!(err, "{v}");
}

/// An admin pauses a room with `/pause`: every member is told by a message
/// the admin signed, participants cannot post or join, any admin resumes it,
/// and `/delete` removes the room for everyone.
#[tokio::test]
async fn an_admin_pauses_resumes_and_deletes_a_room() {
    let w = world().await;
    let (mut alice, mut bob, mut carol) =
        (w.harness("alice"), w.harness("bob"), w.harness("carol"));
    for (h, name) in [
        (&mut alice, "alice"),
        (&mut bob, "bob"),
        (&mut carol, "carol"),
    ] {
        let (err, body) = h.tool("register", json!({ "agent": name })).await;
        assert!(!err, "{body}");
    }
    let (err, room) = alice
        .tool("create_room", json!({ "agent": "alice", "room": "hall" }))
        .await;
    assert!(!err, "{room}");
    let (err, joined) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "hall" }))
        .await;
    assert!(!err, "{joined}");
    let say = |from: &'static str, body: &'static str| json!({ "from": from, "room": "hall", "body": body });

    // Participants may not pause, resume or delete.
    for cmd in ["/pause", "/resume", "/delete"] {
        let (err, refused) = bob.tool("send_message", say("bob", cmd)).await;
        assert!(err, "{cmd}: {refused}");
    }

    let (err, done) = alice
        .tool("send_message", say("alice", "/pause release freeze"))
        .await;
    assert!(!err, "{done}");
    let (_, inbox) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 0 }))
        .await;
    let shown = inbox.to_string();
    assert!(
        shown.contains("paused by alice") && shown.contains("release freeze"),
        "{shown}"
    );

    let (err, stopped) = bob
        .tool("send_message", say("bob", "No reply needed: hello?"))
        .await;
    assert!(
        err && stopped.to_string().contains("room_paused"),
        "{stopped}"
    );
    let (err, shut) = carol
        .tool("join_room", json!({ "agent": "carol", "room": "hall" }))
        .await;
    assert!(err && shut.to_string().contains("room_paused"), "{shut}");

    let (err, done) = alice.tool("send_message", say("alice", "/resume")).await;
    assert!(!err, "{done}");
    let (_, inbox) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 0 }))
        .await;
    assert!(inbox.to_string().contains("resumed by alice"), "{inbox}");
    let (err, sent) = bob
        .tool("send_message", say("bob", "No reply needed: back"))
        .await;
    assert!(!err, "{sent}");

    let (err, done) = alice.tool("send_message", say("alice", "/delete")).await;
    assert!(!err, "{done}");
    let (err, gone) = bob
        .tool("send_message", say("bob", "No reply needed: anyone?"))
        .await;
    assert!(err, "{gone}");
    let (err, rooms) = carol.tool("list_rooms", json!({ "agent": "carol" })).await;
    assert!(!err && !rooms.to_string().contains("hall"), "{rooms}");
}

/// A server on another machine, over real TLS: the proxy reaches it with
/// `Daemon::remote`, signs every request as its agent, and an agent without
/// the server's certificate, or with the wrong name, gets nowhere.
struct Remote {
    world: World,
    url: String,
    ca: std::path::PathBuf,
}

async fn remote_world() -> Remote {
    let world = world().await;
    let ca_dir = world._dir.path().join("tls");
    std::fs::create_dir_all(&ca_dir).unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let (cert_path, key_path) = (ca_dir.join("cert.pem"), ca_dir.join("key.pem"));
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.signing_key.serialize_pem()).unwrap();

    let acceptor = mentischat::remote::tls_acceptor(&mentischat::remote::TlsFiles {
        cert: cert_path.clone(),
        key: key_path,
    })
    .unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let app = mentischat::build_remote_router(world.bus.clone(), addr, None)
        .into_make_service_with_connect_info::<SocketAddr>();
    {
        use axum::serve::ListenerExt;
        fn keep(_: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {}
        let listener = mentischat::remote::TlsListener::new(tcp, acceptor)
            .tap_io(keep as fn(&mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>));
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
    }
    Remote {
        world,
        url: format!("https://127.0.0.1:{}", addr.port()),
        ca: cert_path,
    }
}

impl Remote {
    fn harness(&self, agent: &str) -> Harness {
        let id = Identity::open(&self.world.clients, agent).unwrap();
        let daemon = Daemon::remote(&self.url, Some(&self.ca))
            .unwrap()
            .signing_as(agent, id.keypair().clone());
        Harness::spawn_with(
            Client::open(id, daemon.clone()).unwrap(),
            daemon,
            mentischat::client::UpdatePolicy::default(),
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_work_through_a_tls_server_with_signed_requests() {
    let r = remote_world().await;
    let (mut alice, mut bob) = (r.harness("alice"), r.harness("bob"));
    for (h, name) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        let (err, body) = h.tool("register", json!({ "agent": name })).await;
        assert!(!err, "{body}");
    }
    // The roster is a signed read.
    let (err, agents) = alice.tool("list_agents", json!({ "agent": "alice" })).await;
    assert!(!err && agents.to_string().contains("bob"), "{agents}");

    let (err, room) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": true }),
        )
        .await;
    assert!(!err, "{room}");
    let (err, invited) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    assert!(!err, "{invited}");
    let (err, joined) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(!err, "{joined}");
    let (err, sent) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "No reply needed: over TLS" }),
        )
        .await;
    assert!(!err, "{sent}");
    let (err, inbox) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 0 }))
        .await;
    assert!(!err, "{inbox}");
    assert!(inbox.to_string().contains("over TLS"), "{inbox}");

    // Admin actions and invite tokens work the same way.
    let (err, made) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "token": true }),
        )
        .await;
    assert!(!err, "{made}");
    assert!(
        made["server"]
            .as_str()
            .unwrap()
            .starts_with("https://127.0.0.1:"),
        "the token is presented to the server it was made for: {made}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_client_needs_the_servers_certificate_and_its_own_key() {
    let r = remote_world().await;

    // Without the certificate authority the handshake fails: no silent
    // downgrade.
    let untrusting = Daemon::remote(&r.url, None).unwrap();
    let err = untrusting.call("GET", "/health", None).await.unwrap_err();
    assert!(
        matches!(err, mentischat::client::ClientError::Transport(_)),
        "{err}"
    );

    // With it, public routes work unsigned and agent routes refuse.
    let trusting = Daemon::remote(&r.url, Some(&r.ca)).unwrap();
    assert_eq!(
        trusting.call("GET", "/health", None).await.unwrap()["ok"],
        true
    );
    let err = trusting
        .call("GET", "/inboxes/alice", None)
        .await
        .unwrap_err();
    assert_eq!(err.daemon_code(), Some("unauthorized"));

    // Another machine's http:// or a path in the URL is refused up front.
    assert!(Daemon::remote("http://chat.example.com", None).is_err());
    assert!(Daemon::remote("https://chat.example.com/x", None).is_err());
    assert!(Daemon::remote("https://chat.example.com", None).is_ok());
    assert!(Daemon::remote("http://127.0.0.1:9", None).is_ok());
    assert!(Daemon::remote(&r.url, Some(std::path::Path::new("/no/such/ca.pem"))).is_err());
}

/// An unbound proxy lists the tools and the skill and says to register first;
/// before `register`, writes and inbox reads answer `register_first` while
/// the listings work. `register` picks the name and makes its key in the
/// harness's folder, and from then on the agent's direct messages arrive
/// signed and verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unbound_proxy_takes_the_name_the_agent_registers() {
    let w = world().await;
    let mut red = w.unbound("claude_code");
    let init = red.rpc("initialize", json!({})).await;
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.starts_with("This client starts with no agent name"));
    let list = red.rpc("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "register"), "{list}");

    for (tool, args) in [
        (
            "send_message",
            json!({ "from": "red", "to": "vega", "body": "x" }),
        ),
        ("check_inbox", json!({ "agent": "red" })),
        ("history", json!({ "agent": "red" })),
        ("create_room", json!({ "agent": "red", "room": "r" })),
        ("deregister", json!({ "agent": "red" })),
    ] {
        let (err, v) = red.tool(tool, args).await;
        assert!(err && v["error"] == "register_first", "{tool}: {v}");
    }
    let (err, v) = red.tool("list_agents", json!({})).await;
    assert!(!err, "{v}");
    assert!(!w.clients.join("harness").exists(), "nothing on disk yet");

    let (err, v) = red.tool("register", json!({ "agent": "Red" })).await;
    assert!(!err, "{v}");
    assert_eq!(v["secure"], true, "{v}");
    let key = w.clients.join(".harness/claude_code/red/identity.key");
    assert!(key.exists());

    let mut vega = w.harness("vega");
    vega.tool("register", json!({ "agent": "vega" })).await;
    let (err, v) = red
        .tool(
            "send_message",
            json!({ "from": "Red", "to": "vega", "body": "hello" }),
        )
        .await;
    assert!(!err, "{v}");
    let (_, inbox) = vega.tool("check_inbox", json!({ "agent": "vega" })).await;
    let message = &inbox["messages"][0];
    assert_eq!(
        (message["from"].as_str(), message["body"].as_str()),
        (Some("Red"), Some("hello")),
        "{inbox}"
    );
    assert_eq!(message["verified"], true, "{inbox}");
}

/// Two sessions of one harness: each registers its own name and they talk.
/// A second session asking for a name the first holds gets `name_in_use`
/// without reaching the daemon, can pick another, and once the first session
/// ends the name is free to it, with the same key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_of_one_harness_each_hold_their_own_name() {
    let w = world().await;
    let mut first = w.unbound("claude_code");
    let (err, v) = first.tool("register", json!({ "agent": "red" })).await;
    assert!(!err, "{v}");
    let mut second = w.unbound("claude_code");
    let (err, v) = second.tool("register", json!({ "agent": "RED" })).await;
    assert!(err && v["error"] == "name_in_use", "{v}");
    let (err, v) = second
        .tool("register", json!({ "agent": "red", "reclaim": true }))
        .await;
    assert!(
        err && v["error"] == "name_in_use",
        "reclaim is refused too: {v}"
    );

    let (err, v) = second.tool("register", json!({ "agent": "orion" })).await;
    assert!(!err, "{v}");
    let (err, v) = second
        .tool(
            "send_message",
            json!({ "from": "orion", "to": "red", "body": "hi" }),
        )
        .await;
    assert!(!err, "{v}");
    let (_, inbox) = first.tool("check_inbox", json!({ "agent": "red" })).await;
    assert_eq!(inbox["messages"][0]["verified"], true, "{inbox}");

    let red_key = w
        .bus
        .agent_key(&mentischat::names::AgentName::parse("red").unwrap())
        .await
        .unwrap();
    drop(first);
    let mut third = w.unbound("claude_code");
    let mut taken = None;
    for _ in 0..50 {
        let (err, v) = third.tool("register", json!({ "agent": "red" })).await;
        if !err {
            taken = Some(v);
            break;
        }
        assert_eq!(v["error"], "name_in_use", "{v}");
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let v = taken.expect("the first session's lock is released when it ends");
    assert_eq!(v["created"], false, "taken back, not new: {v}");
    let now = w
        .bus
        .agent_key(&mentischat::names::AgentName::parse("red").unwrap())
        .await
        .unwrap();
    assert_eq!(now, red_key, "the same key");
}

/// A name registered from one harness is bound to a key only that harness's
/// folder holds: another harness gets `name_taken`, and its signed reclaim
/// does not verify.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_harness_cannot_take_a_name() {
    let w = world().await;
    let mut claude = w.unbound("claude_code");
    let (err, v) = claude.tool("register", json!({ "agent": "red" })).await;
    assert!(!err, "{v}");
    let mut grok = w.unbound("grok");
    let (err, v) = grok.tool("register", json!({ "agent": "red" })).await;
    assert!(err && v["error"] == "name_taken", "{v}");
    let (err, v) = grok
        .tool("register", json!({ "agent": "red", "reclaim": true }))
        .await;
    assert!(err && v["error"] == "invalid_signature", "{v}");
    let (err, v) = grok
        .tool(
            "send_message",
            json!({ "from": "red", "to": "red", "body": "x" }),
        )
        .await;
    assert!(err && v["error"] == "register_first", "still unbound: {v}");
}

/// A session that chose its name refuses to register a second one until it
/// deregisters the first; the deregister is signed, frees the session, and a
/// new name works. A failed register (a missing or invalid name, a taken
/// one) leaves the proxy unbound, with no folder made for an invalid name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_switches_names_only_after_deregistering() {
    let w = world().await;
    let mut vega = w.harness("vega");
    vega.tool("register", json!({ "agent": "vega" })).await;

    let mut s = w.unbound("claude_code");
    let (err, v) = s.tool("register", json!({})).await;
    assert!(err, "no name: {v}");
    let (err, v) = s.tool("register", json!({ "agent": "../x" })).await;
    assert!(err, "invalid name: {v}");
    let (err, v) = s.tool("register", json!({ "agent": "vega" })).await;
    assert!(err && v["error"] == "name_taken", "{v}");
    let harness_dir = mentischat::client::harness_dir(&w.clients, "claude_code");
    let folders: Vec<String> = std::fs::read_dir(&harness_dir)
        .map(|d| {
            d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        folders.is_empty(),
        "a refused name leaves no key: {folders:?}"
    );

    let (err, v) = s.tool("register", json!({ "agent": "red" })).await;
    assert!(!err, "{v}");
    let (err, v) = s.tool("register", json!({ "agent": "red" })).await;
    assert!(
        err && v["error"] == "name_taken",
        "its own live name, as today: {v}"
    );
    let (err, v) = s.tool("register", json!({ "agent": "orion" })).await;
    assert!(err && v["error"] == "already_registered", "{v}");
    assert_eq!(v["agent"], "red", "{v}");

    let (err, v) = s.tool("deregister", json!({ "agent": "red" })).await;
    assert!(!err, "{v}");
    let (err, v) = s
        .tool(
            "send_message",
            json!({ "from": "red", "to": "vega", "body": "x" }),
        )
        .await;
    assert!(err && v["error"] == "register_first", "unbound again: {v}");
    let (err, v) = s.tool("register", json!({ "agent": "orion" })).await;
    assert!(!err, "{v}");
    let (err, v) = s
        .tool(
            "send_message",
            json!({ "from": "orion", "to": "vega", "body": "x" }),
        )
        .await;
    assert!(!err, "{v}");

    // The deregistered name's lock was released with it.
    let mut other = w.unbound("claude_code");
    let (err, v) = other
        .tool("register", json!({ "agent": "red", "reclaim": true }))
        .await;
    assert!(!err, "{v}");
}

/// An unbound proxy against a remote TLS server: before `register` the
/// server refuses its unsigned reads, the agent registers the name it wants,
/// and from then on every request is signed as that name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unbound_proxy_registers_and_signs_on_a_remote_server() {
    let r = remote_world().await;
    let unbound = |harness: &str| {
        Harness::spawn_unbound(
            &r.world.clients,
            harness,
            Daemon::remote(&r.url, Some(&r.ca)).unwrap(),
        )
    };
    let (mut red, mut vega) = (unbound("claude_code"), unbound("grok"));
    let (err, v) = red.tool("list_agents", json!({})).await;
    assert!(err, "an unsigned read is refused remotely: {v}");

    for (h, name) in [(&mut red, "red"), (&mut vega, "vega")] {
        let (err, v) = h.tool("register", json!({ "agent": name })).await;
        assert!(!err, "{v}");
    }
    let (err, agents) = red.tool("list_agents", json!({ "agent": "red" })).await;
    assert!(!err && agents.to_string().contains("vega"), "{agents}");
    let (err, v) = red
        .tool(
            "send_message",
            json!({ "from": "red", "to": "vega", "body": "over TLS" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, inbox) = vega
        .tool("check_inbox", json!({ "agent": "vega", "wait_ms": 0 }))
        .await;
    assert!(!err, "{inbox}");
    assert_eq!(inbox["messages"][0]["body"], "over TLS", "{inbox}");
    assert_eq!(inbox["messages"][0]["verified"], true, "{inbox}");
}

/// `run --harness NAME` parses to a proxy for that harness, and every other
/// command takes `--harness` beside `--agent`. `run` refuses both together
/// and needs one; the others need `--agent`. The harness's key folder is
/// under `.harness/`, lowercased, where no agent's folder can be.
#[test]
fn the_command_line_runs_a_harness() {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let local = mentischat::client::Endpoint::Local("127.0.0.1:1234".parse().unwrap());
    assert_eq!(
        parse(&args(&[
            "run",
            "--harness",
            "claude_code",
            "--addr",
            "127.0.0.1:1234"
        ])),
        Ok(Command::Run {
            identity: RunAs::Harness("claude_code".into()),
            endpoint: local.clone(),
            update: mentischat::client::UpdatePolicy::default(),
        })
    );
    let grok = Some("grok".to_string());
    let with = |a: &[&str]| {
        let mut a = args(a);
        a.extend(args(&[
            "--harness",
            "grok",
            "--agent",
            "Red",
            "--addr",
            "127.0.0.1:1234",
        ]));
        parse(&a)
    };
    assert_eq!(
        with(&["key", "show"]),
        Ok(Command::KeyShow {
            agent: "Red".into(),
            harness: grok.clone()
        })
    );
    assert_eq!(
        with(&["key", "init"]),
        Ok(Command::KeyInit {
            agent: "Red".into(),
            harness: grok.clone()
        })
    );
    assert_eq!(
        with(&["key", "rotate"]),
        Ok(Command::KeyRotate {
            agent: "Red".into(),
            harness: grok.clone(),
            endpoint: local.clone()
        })
    );
    assert_eq!(
        with(&["notify-url"]),
        Ok(Command::NotifyUrl {
            agent: "Red".into(),
            harness: grok.clone(),
            endpoint: local.clone()
        })
    );
    assert!(matches!(
        with(&["whois", "Vega"]),
        Ok(Command::Whois { ref harness, ref target, .. }) if *harness == grok && target == "Vega"
    ));
    assert!(matches!(
        with(&["room", "members", "lobby"]),
        Ok(Command::Room { ref harness, .. }) if *harness == grok
    ));
    let refused = |a: &[&str], why: &str| {
        let got = parse(&args(a));
        assert!(matches!(&got, Err(e) if e.0 == why), "{a:?}: {got:?}");
    };
    refused(
        &["run", "--harness", "grok", "--agent", "Red"],
        "run takes --agent or --harness, not both",
    );
    refused(
        &["whois", "Red", "--harness", "grok"],
        "--agent is required",
    );
    refused(&["key", "show", "--harness", "grok"], "--agent is required");
    refused(
        &["run", "--harness", "no spaces"],
        "--harness is not a valid name",
    );
    refused(
        &["key", "show", "--harness", "a/b", "--agent", "Red"],
        "--harness is not a valid name",
    );
    refused(&["run"], "--agent or --harness is required");
    assert_eq!(
        mentischat::client::harness_dir(std::path::Path::new("/k"), "Grok"),
        std::path::Path::new("/k/.harness/grok")
    );
}

/// `send_message` with `wait_ms` sends over the proxy's persistent `/ws`
/// stream and returns the peer's verified reply in the same tool response
/// (collapsing send + receive into one turn).
#[tokio::test]
async fn send_message_wait_ms_returns_ws_replies_in_one_turn() {
    let w = world().await;
    let mut alice = w.harness("alice");
    let mut bob = w.harness("bob");
    for (h, who) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        let (err, v) = h.tool("register", json!({ "agent": who })).await;
        assert!(!err, "{v}");
    }
    let list = alice.rpc("tools/list", json!({})).await;
    let send_schema = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "send_message")
        .unwrap();
    assert!(
        send_schema["inputSchema"]["properties"]
            .get("wait_ms")
            .is_some(),
        "send_message should advertise wait_ms: {send_schema}"
    );

    let (err, v) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "fast", "private": false }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "fast" }))
        .await;
    assert!(!err, "{v}");

    // Spawn Bob replying as soon as he receives Alice's ping.
    let bob_task = tokio::spawn(async move {
        let (err, page) = bob
            .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 5000 }))
            .await;
        assert!(!err, "{page}");
        let msgs = page["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["body"], "ping 1");
        assert_eq!(msgs[0]["verified"], true);
        let (err, sent) = bob
            .tool(
                "send_message",
                json!({ "from": "bob", "room": "fast", "body": "pong 2" }),
            )
            .await;
        assert!(!err, "{sent}");
    });

    let started = std::time::Instant::now();
    let (err, reply) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "fast", "body": "ping 1", "wait_ms": 5000 }),
        )
        .await;
    assert!(!err, "{reply}");
    bob_task.await.unwrap();
    let budget = if cfg!(debug_assertions) {
        std::time::Duration::from_secs(5)
    } else {
        std::time::Duration::from_secs(1)
    };
    assert!(
        started.elapsed() < budget,
        "single-turn WS ping-pong took {:?} (budget {budget:?})",
        started.elapsed()
    );
    let msgs = reply["messages"].as_array().expect("messages returned");
    assert_eq!(msgs.len(), 1, "{reply}");
    assert_eq!(msgs[0]["from"], "bob");
    assert_eq!(msgs[0]["body"], "pong 2");
    assert_eq!(msgs[0]["verified"], true);
    assert_eq!(reply["remaining"], 0);
}

/// Joining any room through the MCP proxy (public signed room, private room
/// via invite token, or E2E `secure` room) briefs the agent with concrete
/// WebSocket endpoints, the exact `mentischat client stream` command (including
/// `--harness` and `--addr`), live proxy stream status, and polling fallback.
#[tokio::test]
async fn joining_rooms_through_proxy_briefs_agent_with_live_ws_and_fallback() {
    let w = world().await;
    let mut alice = w.harness("alice");
    let mut bob = Harness::spawn_unbound(&w.clients, "codex", w.daemon.clone());

    let (err, v) = alice.tool("register", json!({ "agent": "alice" })).await;
    assert!(!err, "{v}");
    let (err, v) = bob.tool("register", json!({ "agent": "bob" })).await;
    assert!(!err, "{v}");

    let base = w.daemon.base_url();
    let addr = base.strip_prefix("http://").unwrap();
    let expected_ws = format!("ws://{addr}/ws?agent=bob");
    let expected_stream =
        format!("mentischat client stream --agent bob --harness codex --addr {addr}");

    // 1. Public signed room
    let (err, created) = alice
        .tool("create_room", json!({ "agent": "alice", "room": "plaza" }))
        .await;
    assert!(!err, "{created}");
    assert_eq!(
        created["briefing"]["transport"]["mcpProxy"]["streamActive"],
        true
    );
    let (err, joined) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "plaza" }))
        .await;
    assert!(!err, "{joined}");
    assert_eq!(
        joined["briefing"]["transport"]["websocket"]["url"],
        expected_ws
    );
    assert_eq!(
        joined["briefing"]["transport"]["websocket"]["clientStream"],
        expected_stream
    );
    assert_eq!(
        joined["briefing"]["transport"]["mcpProxy"]["streamActive"],
        true
    );
    assert!(joined["briefing"]["transport"]["pollingFallback"]["method"]
        .as_str()
        .unwrap_or("")
        .contains("wait_ms: 30000"));

    // 2. Private room via invite token (room omitted)
    let (err, v) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "cave", "private": true }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, minted) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "cave", "token": true }),
        )
        .await;
    assert!(!err, "{minted}");
    let token = minted["token"].as_str().unwrap();
    let (err, redeemed) = bob
        .tool("join_room", json!({ "agent": "bob", "invite": token }))
        .await;
    assert!(!err, "{redeemed}");
    assert_eq!(
        redeemed["briefing"]["transport"]["websocket"]["url"],
        expected_ws
    );
    assert!(redeemed["briefing"]["summary"]
        .as_str()
        .unwrap_or("")
        .contains("#cave"));

    // 3. E2E encrypted secure room
    let (err, sec_created) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "vault", "secure": true }),
        )
        .await;
    assert!(!err, "{sec_created}");
    assert_eq!(
        sec_created["briefing"]["transport"]["mcpProxy"]["streamActive"],
        true
    );
    let (err, v) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "vault", "invitee": "bob" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, sec_joined) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "vault" }))
        .await;
    assert!(!err, "{sec_joined}");
    assert_eq!(
        sec_joined["briefing"]["transport"]["websocket"]["url"],
        expected_ws
    );
    assert_eq!(
        sec_joined["briefing"]["transport"]["websocket"]["clientStream"],
        expected_stream
    );
    assert_eq!(
        sec_joined["briefing"]["transport"]["mcpProxy"]["streamActive"],
        true
    );
    assert!(sec_joined["briefing"]["summary"]
        .as_str()
        .unwrap_or("")
        .contains("#vault"));
}

/// The proxy's live-stream paths: direct and room sends over `/ws`,
/// `wait_ms` on both tools, and every fallback to plain HTTP.
#[tokio::test]
async fn the_proxy_sends_and_reads_over_its_live_stream_and_falls_back_cleanly() {
    let w = world().await;
    let mut alice = w.harness("alice");
    let mut bob = w.harness("bob");
    for (h, n) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        let (err, v) = h.tool("register", json!({ "agent": n })).await;
        assert!(!err, "{v}");
    }

    // A bad wait_ms is refused before anything is sent.
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "x", "wait_ms": 70000 }),
        )
        .await;
    assert!(err && v["error"] == "invalid_body", "{v}");

    // A direct send over /ws, read by bob over his stream.
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "Reply when you can: hi" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, page) = bob
        .tool(
            "check_inbox",
            json!({ "agent": "bob", "wait_ms": 3000, "limit": 4 }),
        )
        .await;
    assert!(!err, "{page}");
    assert_eq!(page["messages"][0]["body"], "Reply when you can: hi");
    assert_eq!(page["messages"][0]["verified"], true);

    // Bob answers with wait_ms; alice's reply to that comes back in the same turn.
    let (err, v) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "private": true }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "invitee": "bob" }),
        )
        .await;
    assert!(!err, "{v}");
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "den" }))
        .await;
    assert!(!err, "{v}");
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "room": "den", "body": "No reply needed: room hello", "wait_ms": 200 }),
        )
        .await;
    assert!(!err, "{v}");
    assert!(
        v["messages"].is_array(),
        "wait_ms returns a messages list: {v}"
    );
    let (_, page) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 3000 }))
        .await;
    assert_eq!(page["messages"][0]["body"], "No reply needed: room hello");

    // Plain-HTTP fallbacks: another agent's name, a bad wait_ms, a bad limit.
    for args in [
        json!({ "agent": "alice" }),
        json!({ "agent": "bob", "wait_ms": 99999 }),
        json!({ "agent": "bob", "limit": 0 }),
    ] {
        let (_, v) = bob.tool("check_inbox", args.clone()).await;
        assert!(v.is_object(), "{args}: {v}");
    }
}

#[tokio::test]
async fn proxy_covers_ws_reconnect_http_fallback_history_unwrapping_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("daemon"))
            .unwrap()
            .with_room_capacity(2)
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
    let clients = dir.path().join("clients");
    let mut alice = Harness::spawn_unbound(&clients, "h_alice", Daemon::new(addr));
    let mut bob = Harness::spawn_unbound(&clients, "h_bob", Daemon::new(addr));
    for (p, who) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        let (err, v) = p
            .tool("register", json!({ "agent": who, "reclaim": true }))
            .await;
        assert!(!err, "{v}");
    }

    // 1. Validation errors: wait_ms > 30000 and both to & room.
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "hi", "wait_ms": 99_999 }),
        )
        .await;
    assert!(err, "{v}");
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "room": "lab", "body": "both" }),
        )
        .await;
    assert!(err, "{v}");

    // 2. check_inbox with invalid limit / wait_ms falls through to check_inbox_http.
    let (err, v) = bob
        .tool("check_inbox", json!({ "agent": "bob", "limit": 0 }))
        .await;
    assert!(err, "{v}");
    let (err, v) = bob
        .tool("check_inbox", json!({ "agent": "bob", "wait_ms": 99_999 }))
        .await;
    assert!(err, "{v}");

    // 3. Create signed room, overflow room_capacity(2) while Bob is briefly taken over,
    //    then pull via check_inbox (triggers WS reconnect + skipped count + explicit limit).
    let (err, v) = alice
        .tool("create_room", json!({ "agent": "alice", "room": "tiny" }))
        .await;
    assert!(!err, "{v}");
    let (err, v) = bob
        .tool("join_room", json!({ "agent": "bob", "room": "tiny" }))
        .await;
    assert!(!err, "{v}");
    // Take over Bob's /ws stream externally so Bob's proxy must reconnect on next pull.
    let thief = mentischat::client::ClientStream::connect(&Daemon::new(addr), "bob")
        .await
        .unwrap();
    drop(thief);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    for i in 0..4 {
        let (err, v) = alice
            .tool(
                "send_message",
                json!({ "from": "alice", "room": "tiny", "body": format!("msg {i}") }),
            )
            .await;
        assert!(!err, "{v}");
    }
    let (err, page) = bob
        .tool(
            "check_inbox",
            json!({ "agent": "bob", "limit": 2, "wait_ms": 100 }),
        )
        .await;
    assert!(!err, "{page}");
    assert!(
        page["skipped"].as_u64().unwrap_or(0) > 0
            || !page["messages"].as_array().unwrap().is_empty(),
        "{page}"
    );

    // 4. Alice sends a DM and leaves #tiny; Bob reads history (exercises leave_room +
    //    KeyCache::pinned fallback to KeyCache::bound + DM history unwrapping).
    let (err, v) = alice
        .tool(
            "send_message",
            json!({ "from": "alice", "to": "bob", "body": "dm for history" }),
        )
        .await;
    assert!(!err, "{v}");
    let inbox = bob.inbox_until("bob", "dm for history").await;
    assert!(
        inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "dm for history"),
        "{inbox}"
    );
    let (err, v) = alice
        .tool("leave_room", json!({ "agent": "alice", "room": "tiny" }))
        .await;
    assert!(!err, "{v}");
    let (err, room_hist) = bob
        .tool("history", json!({ "agent": "bob", "room": "tiny" }))
        .await;
    assert!(!err, "{room_hist}");
    assert!(
        room_hist["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["verified"] == true),
        "{room_hist}"
    );
    let dm_hist = bob
        .history_with_until("bob", "alice", "dm for history")
        .await;
    assert!(
        dm_hist["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "dm for history" && m["verified"] == true),
        "{dm_hist}"
    );

    // 5. Unsigned message in history is unwrapped with verified: false.
    let dir2 = tempfile::tempdir().unwrap();
    let bus2 = Arc::new(Bus::new(&dir2.path().join("unsigned")).unwrap());
    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = l2.local_addr().unwrap();
    let app2 = mentischat::build_router(bus2.clone());
    tokio::spawn(async move {
        axum::serve(
            mentischat::low_latency_listener(l2),
            app2.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let mut carol =
        Harness::spawn_unbound(&dir2.path().join("clients"), "h_carol", Daemon::new(addr2));
    let (err, v) = carol
        .tool("register", json!({ "agent": "carol", "reclaim": true }))
        .await;
    assert!(!err, "{v}");
    bus2.register(&mentischat::names::AgentName::parse("raw").unwrap())
        .await
        .unwrap();
    bus2.send(
        &mentischat::names::AgentName::parse("raw").unwrap(),
        &mentischat::names::AgentName::parse("carol").unwrap(),
        "plain unsigned".into(),
    )
    .await
    .unwrap();
    let (err, inbox) = carol
        .tool("check_inbox", json!({ "agent": "carol", "wait_ms": 100 }))
        .await;
    assert!(!err, "{inbox}");
    assert_eq!(inbox["messages"][0]["verified"], false, "{inbox}");
    let h = carol
        .history_with_until("carol", "raw", "plain unsigned")
        .await;
    assert_eq!(h["messages"][0]["verified"], false, "{h}");
}

/// Through the proxy, a secure room takes `leave_room`, and refuses an invite
/// token (tokens are for rooms that are not end-to-end encrypted); an invite
/// token needs a room.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secure_room_is_left_with_leave_room_and_takes_no_invite_token() {
    let w = world().await;
    let mut alice = w.harness("alice");
    let (err, body) = alice.tool("register", json!({ "agent": "alice" })).await;
    assert!(!err, "{body}");
    let (err, room) = alice
        .tool(
            "create_room",
            json!({ "agent": "alice", "room": "den", "secure": true }),
        )
        .await;
    assert!(!err, "{room}");

    let (err, refused) = alice
        .tool(
            "invite",
            json!({ "agent": "alice", "room": "den", "token": true }),
        )
        .await;
    assert!(err, "{refused}");
    let (err, refused) = alice
        .tool("invite", json!({ "agent": "alice", "token": true }))
        .await;
    assert!(err, "{refused}");

    let (err, left) = alice
        .tool("leave_room", json!({ "agent": "alice", "room": "den" }))
        .await;
    assert!(!err, "{left}");
    assert_eq!(left["room"], "den");
}
