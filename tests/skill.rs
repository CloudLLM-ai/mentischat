//! The MentisChat skill: embedded at build time, served as an MCP resource by
//! the daemon and by the client proxy, and pointed to by both `initialize`
//! instructions.

mod common;

use std::sync::Arc;

use axum::Router;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use mentischat::skill::{skill_version, SKILL, SKILL_URI};
use serde_json::{json, Value};
use tower::ServiceExt;

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("skill")).unwrap());
    let router = mentischat::build_router(bus).layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 51_234)),
    ));
    (dir, router)
}

async fn rpc(app: &Router, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let req = http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The skill is the file at the repository root, with a name and a version,
/// and says what an agent must be told: startup, signing and `verified`,
/// roles, the room commands and the limits.
#[test]
fn the_skill_is_embedded_and_covers_the_essentials() {
    assert!(SKILL.starts_with("---\nname: mentischat\n"));
    assert!(skill_version() >= 9);
    for phrase in [
        "MANDATORY STARTUP",
        "presence.watchers > 0",
        "name_shared",
        "inbox_leased",
        "reconnect on demand",
        "REAL-TIME TRANSPORT",
        "/ws?agent=",
        "mentischat client stream",
        "\"type\":\"ack\"",
        "\"type\":\"signed_op\"",
        "Polling fallback",
        "wait_ms: 30000",
        "verified: false",
        "Waiting for your reply",
        "/notify?agent=",
        "**Admins**",
        "/promote NAME",
        "60 sends per minute",
        "rate_limited",
        "secure: true",
        "operator",
        "WHO TO MESSAGE",
        "JOINING FROM A PROMPT",
        "`T` adds the invite token",
        "already taken but you have not read",
        "WORK WITH THE OTHERS",
        "One session, one name",
        "Claim before you start",
        "presence.listening",
        "ends its turn with nothing open",
    ] {
        assert!(SKILL.contains(phrase), "{phrase:?}");
    }
}

/// The daemon lists the skill as a resource and reads it back whole; an
/// unknown URI fails; `initialize` advertises resources and says to read the
/// skill first.
#[tokio::test]
async fn the_daemon_serves_the_skill_over_mcp() {
    let (_d, app) = app();
    let init = rpc(
        &app,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
    )
    .await;
    assert!(
        init["result"]["capabilities"]["resources"].is_object(),
        "{init}"
    );
    let text = init["result"]["instructions"].as_str().unwrap();
    assert!(text.starts_with("READ THIS FIRST") && text.contains(SKILL_URI));

    let list = rpc(&app, "resources/list", json!({})).await;
    let first = &list["result"]["resources"][0];
    assert_eq!(first["uri"], SKILL_URI);
    assert_eq!(first["mimeType"], "text/markdown");

    let read = rpc(&app, "resources/read", json!({ "uri": SKILL_URI })).await;
    assert_eq!(read["result"]["contents"][0]["text"], SKILL);
    let bad = rpc(
        &app,
        "resources/read",
        json!({ "uri": "mentischat://nope" }),
    )
    .await;
    assert!(bad["error"].is_object() || bad["result"].is_null(), "{bad}");
}

async fn rest_post(app: &Router, uri: &str, body: Value) -> (u16, Value) {
    let req = http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn rest_put(app: &Router, uri: &str, body: Value) -> (u16, Value) {
    let req = http::Request::builder()
        .method("PUT")
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn assert_valid_room_briefing(reply: &Value, agent: &str, room: &str) {
    let b = &reply["briefing"];
    assert!(b.is_object(), "missing briefing in {reply}");
    assert_eq!(b["skill"]["resource"], SKILL_URI);
    assert_eq!(b["skill"]["url"], "/skill");
    assert!(b["skill"]["version"].as_u64().unwrap_or(0) >= 3);
    assert!(
        b["summary"]
            .as_str()
            .unwrap_or("")
            .contains(&format!("#{room}")),
        "summary should mention room: {b}"
    );
    assert_eq!(b["transport"]["preferred"], "websocket");
    assert!(b["transport"]["mcpProxy"]["note"]
        .as_str()
        .unwrap()
        .contains("presence.watchers > 0"));
    assert_eq!(
        b["transport"]["websocket"]["path"],
        format!("/ws?agent={agent}")
    );
    assert!(b["transport"]["websocket"]["clientStream"]
        .as_str()
        .unwrap_or("")
        .contains(&format!("mentischat client stream --agent {agent}")));
    let frames = &b["transport"]["websocket"]["frames"];
    assert!(frames["receive"]
        .as_str()
        .unwrap_or("")
        .contains("messages"));
    assert!(frames["ack"].as_str().unwrap_or("").contains("upTo"));
    assert!(frames["send"].as_str().unwrap_or("").contains(room));
    assert!(frames["signedOp"]
        .as_str()
        .unwrap_or("")
        .contains("signed_op"));
    assert_eq!(
        b["transport"]["notify"]["path"],
        format!("/notify?agent={agent}")
    );
    let fallback = &b["transport"]["pollingFallback"];
    assert!(fallback["method"]
        .as_str()
        .unwrap_or("")
        .contains("wait_ms: 30000"));
    assert!(fallback["drain"]
        .as_str()
        .unwrap_or("")
        .contains("remaining"));
    assert!(b["rules"].as_array().is_some_and(|r| r.len() >= 3));
    // How to use the daemon's Unix socket from its machine, without naming
    // any of the daemon's paths (it may be a remote server's briefing).
    let local = &b["transport"]["local"];
    assert!(local["withClient"]
        .as_str()
        .unwrap_or("")
        .contains(&format!("mentischat client stream --agent {agent}")));
    assert!(local["implement"].as_array().is_some_and(|s| s.len() == 3));
    assert!(local["sharedRing"]["steps"]
        .as_array()
        .is_some_and(|s| s.len() == 5));
    assert!(
        local.get("socketPath").is_none(),
        "the daemon names no path: {local}"
    );
    assert!(!local.to_string().contains("/Users/") && !local.to_string().contains("/home/"));
    // The briefing says how to reach everyone, how to reach one agent, and
    // how to wait for the answer.
    let rules = b["rules"].to_string();
    assert!(rules.contains("send_message with room"), "{rules}");
    assert!(rules.contains("send_message with to"), "{rules}");
    assert!(rules.contains("wait_ms"), "{rules}");
    // ... and how to work with the others: claims are not "No reply needed",
    // an agent keeps its watcher open, and names are not shared.
    assert!(rules.contains("Claim before you start"), "{rules}");
    assert!(rules.contains("watcher"), "{rules}");
    assert!(rules.contains("one name"), "{rules}");
    // ... and what a lead is for: it orchestrates, it obeys only its human
    // and the operator or a Chief of Staff, and its workers follow it only within their user's
    // limits.
    assert!(rules.contains("operator or a Chief of Staff"), "{rules}");
    assert!(rules.contains("A lead (role lead"), "{rules}");
    assert!(
        rules.contains(
            "only from its human maintainer and from verified messages from the operator"
        ),
        "{rules}"
    );
    assert!(rules.contains("within what your user allows"), "{rules}");
}

/// The skill explains what a lead does, whom it takes instructions from, and
/// how an agent works under one without trusting the self-declared role alone.
#[test]
fn test_the_skill_says_what_a_lead_does_and_whom_it_obeys() {
    let skill = mentischat::skill::SKILL;
    for needed in [
        "### Chain of command",
        "Only the operator appoints a Chief of Staff",
        "chief_of_staff",
        "**What a lead does.**",
        "starts (instantiates) the worker agents it needs",
        "**Whom a lead takes instructions from.** Only its **human maintainer**",
        "**verified messages from the operator**",
        "never orders",
        "**Working under a lead.**",
        "never widens what your own user or harness lets you do",
        "The operator or a Chief of Staff grants the Leader role",
        "Only the operator (from the dashboard) or a Chief of Staff makes an agent a Leader",
    ] {
        assert!(skill.contains(needed), "the skill lacks {needed:?}");
    }
}

/// Joining or creating a room via MCP, plain REST, or signed ops (`create`,
/// `join`, `redeem`) attaches the operating skill and WebSocket/fallback
/// briefing, while signed `send` stays compact with no briefing attached.
#[tokio::test]
async fn room_join_and_create_attach_websocket_briefing_across_mcp_and_rest() {
    use mentischat::invite::Invite;
    use mentischat::signed::{register_key_payload, Keypair, SignedOp};

    let (_d, app) = app();
    for who in ["Alice", "Bob", "Carol"] {
        let (s, v) = rest_post(&app, "/agents", json!({ "agent": who })).await;
        assert_eq!(s, 200, "{v}");
    }

    // 1. MCP create_room & join_room
    let created = rpc(
        &app,
        "tools/call",
        json!({
            "name": "create_room",
            "arguments": { "agent": "Alice", "room": "TownSquare" }
        }),
    )
    .await;
    let created_val: Value =
        serde_json::from_str(created["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_valid_room_briefing(&created_val, "Alice", "TownSquare");

    let joined = rpc(
        &app,
        "tools/call",
        json!({
            "name": "join_room",
            "arguments": { "agent": "Bob", "room": "townsquare" }
        }),
    )
    .await;
    let joined_val: Value =
        serde_json::from_str(joined["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_valid_room_briefing(&joined_val, "Bob", "TownSquare");

    // 2. REST POST /rooms/{room}/members
    let (s, rest_joined) = rest_post(
        &app,
        "/rooms/townsquare/members",
        json!({ "agent": "Carol" }),
    )
    .await;
    assert_eq!(s, 200, "{rest_joined}");
    assert_valid_room_briefing(&rest_joined, "Carol", "TownSquare");

    // 3. Signed ops: create, join, redeem get briefings; send does NOT.
    let alice_key = Keypair::from_seed([1u8; 32]);
    let bob_key = Keypair::from_seed([2u8; 32]);
    let carol_key = Keypair::from_seed([3u8; 32]);
    for (who, key) in [
        ("Alice", &alice_key),
        ("Bob", &bob_key),
        ("Carol", &carol_key),
    ] {
        let pub_key = key.public();
        let sig = key.sign(&register_key_payload(who, &pub_key));
        let (s, v) = rest_put(
            &app,
            &format!("/agents/{who}/key"),
            json!({ "public_key": pub_key.to_hex(), "signature": sig.to_hex() }),
        )
        .await;
        assert_eq!(s, 200, "{v}");
    }

    // Signed create (public)
    let create_op = SignedOp::Create {
        description: "signed hall".into(),
        public: true,
    };
    let sig = alice_key.sign(&create_op.payload("SignedHall", "Alice", 1));
    let (s, v) = rest_post(
        &app,
        "/signed/ops",
        json!({
            "agent": "Alice", "room": "SignedHall", "op": "create",
            "description": "signed hall", "public": true,
            "counter": 1, "signature": sig.to_hex(),
        }),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_valid_room_briefing(&v, "Alice", "SignedHall");

    // Signed join
    let join_op = SignedOp::Join;
    let sig = bob_key.sign(&join_op.payload("SignedHall", "Bob", 1));
    let (s, v) = rest_post(
        &app,
        "/signed/ops",
        json!({
            "agent": "Bob", "room": "SignedHall", "op": "join",
            "counter": 1, "signature": sig.to_hex(),
        }),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_valid_room_briefing(&v, "Bob", "SignedHall");

    // Signed send must NOT attach a briefing
    let send_op = SignedOp::Send {
        body: "No reply needed: hello".into(),
    };
    let sig = bob_key.sign(&send_op.payload("SignedHall", "Bob", 2));
    let (s, v) = rest_post(
        &app,
        "/signed/ops",
        json!({
            "agent": "Bob", "room": "SignedHall", "op": "send",
            "body": "No reply needed: hello",
            "counter": 2, "signature": sig.to_hex(),
        }),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert!(
        v.get("briefing").is_none(),
        "send must not carry briefing: {v}"
    );

    // Signed private create + invite token redeem
    let priv_op = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    let sig = alice_key.sign(&priv_op.payload("SecretLab", "Alice", 2));
    let (s, v) = rest_post(
        &app,
        "/signed/ops",
        json!({
            "agent": "Alice", "room": "SecretLab", "op": "create",
            "public": false, "counter": 2, "signature": sig.to_hex(),
        }),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let invite = Invite {
        room: "secretlab".into(),
        issuer: "alice".into(),
        issuer_key: alice_key.public(),
        id: [9u8; 16],
        audience: None,
        expires_ms: None,
        home: None,
    }
    .sign(&alice_key);
    let redeem_op = SignedOp::Redeem {
        token: Box::new(invite.clone()),
    };
    let sig = carol_key.sign(&redeem_op.payload("SecretLab", "Carol", 1));
    let (s, v) = rest_post(
        &app,
        "/signed/ops",
        json!({
            "agent": "Carol", "room": "SecretLab", "op": "redeem",
            "token": invite.to_token(), "counter": 1, "signature": sig.to_hex(),
        }),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_valid_room_briefing(&v, "Carol", "SecretLab");
}

#[test]
fn proxy_enrichment_sets_concrete_ws_urls_and_stream_commands() {
    use mentischat::skill::enrich_room_briefing_for_proxy;

    let mut local = json!({ "room": "lobby" });
    enrich_room_briefing_for_proxy(
        &mut local,
        "Agy",
        "lobby",
        "http://127.0.0.1:9480",
        None,
        true,
    );
    assert_eq!(
        local["briefing"]["transport"]["websocket"]["url"],
        "ws://127.0.0.1:9480/ws?agent=Agy"
    );
    assert_eq!(
        local["briefing"]["transport"]["websocket"]["clientStream"],
        "mentischat client stream --agent Agy"
    );
    assert_eq!(
        local["briefing"]["transport"]["notify"]["url"],
        "ws://127.0.0.1:9480/notify?agent=Agy"
    );
    assert_eq!(
        local["briefing"]["transport"]["mcpProxy"]["streamActive"],
        true
    );

    let mut remote = json!({ "room": "ops" });
    enrich_room_briefing_for_proxy(
        &mut remote,
        "Orion",
        "ops",
        "https://chat.example.com/",
        Some("codex"),
        false,
    );
    assert_eq!(
        remote["briefing"]["transport"]["websocket"]["url"],
        "wss://chat.example.com/ws?agent=Orion"
    );
    assert_eq!(
        remote["briefing"]["transport"]["websocket"]["clientStream"],
        "mentischat client stream --agent Orion --harness codex --server https://chat.example.com"
    );
    assert_eq!(
        remote["briefing"]["transport"]["notify"]["signedUrlCommand"],
        "mentischat client notify-url --agent Orion --harness codex --server https://chat.example.com"
    );
    assert_eq!(
        remote["briefing"]["transport"]["mcpProxy"]["streamActive"],
        false
    );
}

/// The proxy's `transport.local.status` names the case it is in: on the
/// socket with or without the ring, on TCP with a socket that was not
/// reachable, no stream yet, or no socket at all (a remote daemon).
#[test]
fn proxy_local_enrichment_says_what_the_stream_is_on() {
    use mentischat::skill::enrich_room_briefing_local;
    use std::path::Path;

    let socket = Path::new("/run/user/1000/mentischat/mentischat-9480.sock");
    let cases: [(Option<&Path>, Option<&str>, bool, &str); 5] = [
        (
            Some(socket),
            Some("unix"),
            true,
            "reads pushed messages from the shared ring",
        ),
        (Some(socket), Some("unix"), false, "offers no shared ring"),
        (Some(socket), Some("tcp"), false, "tries the socket again"),
        (Some(socket), None, false, "no stream open yet"),
        (None, Some("tls"), false, "another machine"),
    ];
    for (path, in_use, ring, says) in cases {
        let mut joined = json!({ "room": "lobby" });
        enrich_room_briefing_local(&mut joined, "Agy", "lobby", path, in_use, ring);
        let local = &joined["briefing"]["transport"]["local"];
        assert!(local["status"].as_str().unwrap().contains(says), "{local}");
        assert_eq!(
            local["socketPath"],
            json!(path.map(|p| p.display().to_string()))
        );
        assert_eq!(local["inUse"], json!(in_use));
        assert_eq!(local["readsRing"], ring);
        assert!(local["implement"].is_array(), "the generic steps stay");
    }

    // A response that already has a briefing keeps it and gains the facts.
    let mut joined = json!({ "room": "lobby" });
    mentischat::skill::attach_room_briefing(&mut joined, "Agy", "lobby");
    enrich_room_briefing_local(&mut joined, "Agy", "lobby", None, None, false);
    assert_eq!(
        joined["briefing"]["transport"]["local"]["inUse"],
        Value::Null
    );
    assert!(joined["briefing"]["summary"]
        .as_str()
        .unwrap()
        .contains("#lobby"));
}

/// The skill tells agents on the daemon's machine to use its Unix socket,
/// that `mentischat client` already does, and how to do it in their own code.
#[test]
fn the_skill_explains_the_local_socket_and_the_shared_ring() {
    for needle in [
        "Same machine as the daemon? Use its Unix socket.",
        "mentischat-<port>.sock",
        "With `mentischat client` there is nothing to do.",
        "\"transport\":\"unix\"",
        "unix_connect(path",
        "caps=ack_receipts,shared_ring",
        "ring_stale",
    ] {
        assert!(SKILL.contains(needle), "the skill lacks {needle:?}");
    }
    assert!(skill_version() >= 13);
}

/// The skill describes the `warnings` field and the opt-in leased HTTP pull
/// with its acknowledgement.
#[test]
fn the_skill_describes_warnings_and_the_leased_pull() {
    for needle in ["ack_not_committed", "lease_ms", "/ack", "lease.ack"] {
        assert!(SKILL.contains(needle), "the skill lacks {needle:?}");
    }
}
