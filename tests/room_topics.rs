//! A room's topics: any member opens one and owns it, the owner (or an admin,
//! or the operator) updates and closes it, a room holds at most eight, a
//! key-bound agent proves each change, and the list survives a restart and
//! dies with the room. Reached through the bus, REST, MCP and the dashboard.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use common::{name, register, room};
use http_body_util::BodyExt;
use mentischat::bus::{Bus, KeyProof, SignedRequest};
use mentischat::dashboard::DashboardConfig;
use mentischat::errors::MailboxError;
use mentischat::signed::{
    close_topic_payload, close_topic_payload_for, register_key_payload, set_topic_payload,
    set_topic_payload_for, Binding, HomeId, Keypair, SignedOp,
};
use mentischat::topics::{TopicEdit, TopicFault, MAX_TOPICS};
use serde_json::{json, Value};
use tower::ServiceExt;

fn open(title: &str) -> TopicEdit {
    TopicEdit {
        title: Some(title.into()),
        ..TopicEdit::default()
    }
}

fn update(id: u64) -> TopicEdit {
    TopicEdit {
        topic_id: Some(id),
        ..TopicEdit::default()
    }
}

/// `lab`, an ordinary room: vega made it, rigel joined, deneb is outside.
async fn lab(bus: &Bus) {
    register(bus, &["vega", "rigel", "deneb"]).await;
    bus.create_room(&name("vega"), &room("lab"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("rigel"), &room("lab")).await.unwrap();
}

/// Open, update, list and close: the owner's own topic, every field, the
/// trimmed text and an empty note clearing the note.
#[tokio::test]
async fn test_a_member_opens_updates_and_closes_its_topic() {
    let (_d, bus) = common::fresh_bus("topics");
    lab(&bus).await;
    let opened = bus
        .set_topic(
            &name("vega"),
            &room("lab"),
            TopicEdit {
                title: Some("  Port the parser ".into()),
                progress: Some(10),
                note: Some("lexer first".into()),
                ..TopicEdit::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened.room, "lab");
    let topic = opened.topic;
    assert_eq!(topic.id, 1);
    assert_eq!(topic.title, "Port the parser");
    assert_eq!(topic.progress, Some(10));
    assert_eq!(topic.note.as_deref(), Some("lexer first"));
    assert_eq!(topic.owner, "Vega");
    assert_eq!(opened.topics, vec![topic.clone()]);

    let changed = bus
        .set_topic(
            &name("vega"),
            &room("lab"),
            TopicEdit {
                progress: Some(55),
                note: Some(String::new()),
                ..update(1)
            },
            None,
        )
        .await
        .unwrap()
        .topic;
    assert_eq!(changed.title, "Port the parser", "a field not sent is kept");
    assert_eq!(changed.progress, Some(55));
    assert_eq!(changed.note, None, "an empty note clears it");
    assert!(changed.updated_ms >= topic.updated_ms);
    assert_eq!(changed.created_ms, topic.created_ms);

    let second = bus
        .set_topic(&name("rigel"), &room("lab"), open("Docs"), None)
        .await
        .unwrap();
    assert_eq!(second.topic.id, 2);
    assert_eq!(second.topic.progress, None);
    let listed = bus.topics(&name("rigel"), &room("lab")).unwrap();
    assert_eq!(
        listed.topics.iter().map(|t| t.id).collect::<Vec<_>>(),
        [1, 2]
    );

    let closed = bus
        .close_topic(&name("vega"), &room("lab"), 1, None)
        .await
        .unwrap();
    assert_eq!(closed.closed.id, 1);
    assert_eq!(closed.topics.len(), 1);
    let err = bus
        .close_topic(&name("vega"), &room("lab"), 1, None)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::TopicNotFound {
            room: "lab".into(),
            topic_id: 1
        }
    );
    // Ids are never reused in a room.
    let third = bus
        .set_topic(&name("vega"), &room("lab"), open("Release"), None)
        .await
        .unwrap();
    assert_eq!(third.topic.id, 3);
}

/// Who may do what: outsiders are refused, a member may not touch another's
/// topic in a room without admins, and the list is readable by members.
#[tokio::test]
async fn test_only_members_open_topics_and_only_owners_change_them() {
    let (_d, bus) = common::fresh_bus("topics-who");
    lab(&bus).await;
    bus.set_topic(&name("vega"), &room("lab"), open("Mine"), None)
        .await
        .unwrap();
    let outsider = bus
        .set_topic(&name("deneb"), &room("lab"), open("Theirs"), None)
        .await
        .unwrap_err();
    assert_eq!(outsider.code(), "not_a_member");
    assert_eq!(
        bus.topics(&name("deneb"), &room("lab"))
            .unwrap()
            .topics
            .len(),
        1,
        "a public room's topics are there for anyone to read"
    );
    let not_owner = bus
        .set_topic(
            &name("rigel"),
            &room("lab"),
            TopicEdit {
                progress: Some(99),
                ..update(1)
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(not_owner.code(), "not_an_admin");
    let not_owner = bus
        .close_topic(&name("rigel"), &room("lab"), 1, None)
        .await
        .unwrap_err();
    assert_eq!(not_owner.code(), "not_an_admin");
    let missing = bus
        .set_topic(&name("rigel"), &room("nowhere"), open("x"), None)
        .await
        .unwrap_err();
    assert_eq!(missing.code(), "room_not_found");
}

/// A room holds eight topics; the ninth is refused with a clear code until
/// one closes.
#[tokio::test]
async fn test_a_ninth_topic_is_refused_too_many_topics() {
    let (_d, bus) = common::fresh_bus("topics-cap");
    lab(&bus).await;
    for i in 0..MAX_TOPICS {
        bus.set_topic(&name("vega"), &room("lab"), open(&format!("t{i}")), None)
            .await
            .unwrap();
    }
    let err = bus
        .set_topic(&name("rigel"), &room("lab"), open("one more"), None)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MailboxError::TooManyTopics {
            room: "lab".into(),
            topics: 8
        }
    );
    assert_eq!(err.to_json()["error"], "too_many_topics");
    bus.close_topic(&name("vega"), &room("lab"), 4, None)
        .await
        .unwrap();
    bus.set_topic(&name("rigel"), &room("lab"), open("one more"), None)
        .await
        .unwrap();
}

/// The rules of a request on its own, each with its reason.
#[test]
fn test_bad_topic_requests_name_their_reason() {
    let check = |edit: TopicEdit| edit.check().unwrap_err();
    assert_eq!(check(TopicEdit::default()), TopicFault::Title);
    assert_eq!(check(open("   ")), TopicFault::Title);
    assert_eq!(check(open("two\nlines")), TopicFault::Title);
    assert_eq!(check(open(&"x".repeat(121))), TopicFault::Title);
    assert!(
        open(&"é".repeat(120)).check().is_ok(),
        "characters, not bytes"
    );
    assert_eq!(
        check(TopicEdit {
            note: Some("n".repeat(201)),
            ..open("t")
        }),
        TopicFault::Note
    );
    assert_eq!(check(update(1)), TopicFault::Empty);
    assert_eq!(check(update(0)), TopicFault::Id);
    assert_eq!(
        check(TopicEdit {
            progress: Some(101),
            ..open("t")
        }),
        TopicFault::Progress
    );
    let parse = |v: Value| mentischat::tools::topic_edit(&v).map_err(|e| e.to_json());
    assert_eq!(
        parse(json!({"title": "t", "progress": 150})).unwrap_err()["reason"],
        "progress"
    );
    assert_eq!(
        parse(json!({"title": "t", "progress": "x"})).unwrap_err()["reason"],
        "progress"
    );
    assert_eq!(
        parse(json!({"title": "t", "progress": "40"}))
            .unwrap()
            .progress,
        Some(40)
    );
    assert_eq!(parse(json!({"title": 3})).unwrap_err()["reason"], "title");
    assert_eq!(
        parse(json!({"topic_id": -1, "title": "t"})).unwrap_err()["reason"],
        "topic_id"
    );
}

struct Actor {
    name: &'static str,
    keys: Keypair,
}

impl Actor {
    async fn enroll(bus: &Bus, name_: &'static str, seed: u8) -> Self {
        register(bus, &[name_]).await;
        let keys = Keypair::from_seed([seed; 32]);
        let key = keys.public();
        let sig = keys.sign(&register_key_payload(name_, &key));
        bus.register_key(&name(name_), key, &sig).await.unwrap();
        Self { name: name_, keys }
    }

    async fn op(&self, bus: &Bus, r: &str, counter: u64, op: SignedOp) {
        let signature = self.keys.sign(&op.payload(r, self.name, counter));
        bus.signed_op(SignedRequest {
            agent: name(self.name),
            room: room(r),
            counter,
            op,
            signature,
        })
        .await
        .unwrap();
    }

    fn set_proof(&self, r: &str, counter: u64, edit: &TopicEdit) -> KeyProof {
        KeyProof {
            counter,
            signature: self
                .keys
                .sign(&set_topic_payload(r, self.name, counter, edit)),
        }
    }

    fn close_proof(&self, r: &str, counter: u64, id: u64) -> KeyProof {
        KeyProof {
            counter,
            signature: self
                .keys
                .sign(&close_topic_payload(r, self.name, counter, id)),
        }
    }
}

/// A signed room: alice founded it (an admin), bob joined.
async fn den(bus: &Bus) -> (Actor, Actor) {
    let alice = Actor::enroll(bus, "alice", 1).await;
    let bob = Actor::enroll(bus, "bob", 2).await;
    alice
        .op(
            bus,
            "den",
            10,
            SignedOp::Create {
                description: String::new(),
                public: true,
            },
        )
        .await;
    bob.op(bus, "den", 10, SignedOp::Join).await;
    (alice, bob)
}

/// A key-bound agent proves every change: without a proof it is
/// `proof_required`, a proof for another edit is `invalid_signature`, a spent
/// counter is `stale_counter`. An admin closes another member's topic.
#[tokio::test]
async fn test_a_key_bound_member_signs_its_topics_and_an_admin_may_close_any() {
    let (_d, bus) = common::fresh_bus("topics-signed");
    let (alice, bob) = den(&bus).await;
    let edit = open("Threat model");
    let unproven = bus
        .set_topic(&name("bob"), &room("den"), edit.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(unproven.code(), "proof_required");
    let other = bob.set_proof("den", 20, &open("Something else"));
    let forged = bus
        .set_topic(&name("bob"), &room("den"), edit.clone(), Some(other))
        .await
        .unwrap_err();
    assert_eq!(forged.code(), "invalid_signature");
    let proof = bob.set_proof("den", 20, &edit);
    let topic = bus
        .set_topic(&name("bob"), &room("den"), edit.clone(), Some(proof))
        .await
        .unwrap()
        .topic;
    assert_eq!(topic.owner, "Bob");
    let replay = bus
        .set_topic(&name("bob"), &room("den"), edit, Some(proof))
        .await
        .unwrap_err();
    assert_eq!(replay.code(), "stale_counter");

    // Bob is no admin: alice's topic is not his to close.
    let mine = open("Alice's");
    bus.set_topic(
        &name("alice"),
        &room("den"),
        mine.clone(),
        Some(alice.set_proof("den", 30, &mine)),
    )
    .await
    .unwrap();
    let refused = bus
        .close_topic(
            &name("bob"),
            &room("den"),
            2,
            Some(bob.close_proof("den", 31, 2)),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "not_an_admin");
    // Alice is an admin: she may change and close bob's.
    let progress = TopicEdit {
        progress: Some(70),
        ..update(topic.id)
    };
    bus.set_topic(
        &name("alice"),
        &room("den"),
        progress.clone(),
        Some(alice.set_proof("den", 32, &progress)),
    )
    .await
    .unwrap();
    let closed = bus
        .close_topic(
            &name("alice"),
            &room("den"),
            topic.id,
            Some(alice.close_proof("den", 33, topic.id)),
        )
        .await
        .unwrap();
    assert_eq!(closed.closed.progress, Some(70));
    assert_eq!(closed.closed.owner, "Bob");
}

/// The bytes signed for a topic: the v1 layout field by field, and a v2
/// payload bound to one home.
#[test]
fn test_topic_payload_layouts() {
    let edit = TopicEdit {
        topic_id: Some(2),
        title: None,
        progress: Some(50),
        note: Some("ok".into()),
    };
    let mut expected = b"mentischat/set-topic/v1\0".to_vec();
    expected.extend_from_slice(&[0, 0, 0, 3]);
    expected.extend_from_slice(b"ops");
    expected.extend_from_slice(&[0, 0, 0, 4]);
    expected.extend_from_slice(b"vega");
    expected.extend_from_slice(&9u64.to_be_bytes());
    expected.push(1);
    expected.extend_from_slice(&2u64.to_be_bytes());
    expected.push(0);
    expected.extend_from_slice(&[1, 50]);
    expected.extend_from_slice(&[1, 0, 0, 0, 2]);
    expected.extend_from_slice(b"ok");
    assert_eq!(set_topic_payload("Ops", "Vega", 9, &edit), expected);

    let home = HomeId::from_bytes([7; 32]);
    let v2 = set_topic_payload_for(Binding::V2(home), "Ops", "Vega", 9, &edit);
    let mut head = b"mentischat/set-topic/v2\0".to_vec();
    head.extend_from_slice(&[7; 32]);
    assert!(v2.starts_with(&head));
    assert_eq!(
        &v2[head.len()..],
        &expected[b"mentischat/set-topic/v1\0".len()..]
    );

    let close = close_topic_payload_for(Binding::V2(home), "ops", "vega", 9, 2);
    let mut head = b"mentischat/close-topic/v2\0".to_vec();
    head.extend_from_slice(&[7; 32]);
    assert!(close.starts_with(&head));
    assert!(close.ends_with(&2u64.to_be_bytes()));
    assert_ne!(
        close,
        close_topic_payload_for(
            Binding::V2(HomeId::from_bytes([8; 32])),
            "ops",
            "vega",
            9,
            2
        )
    );
}

/// Topics are saved with the room: a restart brings them back with their ids,
/// and the next id is not one handed out before. Leaving keeps a topic;
/// deleting the room drops them all.
#[tokio::test]
async fn test_topics_survive_a_restart_and_leaving_but_not_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("topics");
    let db = data.join(mentischat::bus::STORE_FILE);
    {
        let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
        lab(&bus).await;
        for title in ["one", "two", "three"] {
            bus.set_topic(&name("rigel"), &room("lab"), open(title), None)
                .await
                .unwrap();
        }
        bus.close_topic(&name("rigel"), &room("lab"), 3, None)
            .await
            .unwrap();
        bus.set_topic(
            &name("rigel"),
            &room("lab"),
            TopicEdit {
                progress: Some(42),
                note: Some("halfway".into()),
                ..update(2)
            },
            None,
        )
        .await
        .unwrap();
        bus.leave_room(&name("rigel"), &room("lab")).await.unwrap();
        bus.close().await;
    }
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    let topics = bus.operator_topics(&room("lab")).unwrap().topics;
    assert_eq!(topics.len(), 2, "leaving closed nothing: {topics:?}");
    assert_eq!(topics[1].id, 2);
    assert_eq!(topics[1].progress, Some(42));
    assert_eq!(topics[1].note.as_deref(), Some("halfway"));
    assert_eq!(topics[1].owner, "Rigel");
    let next = bus
        .set_topic(&name("vega"), &room("lab"), open("four"), None)
        .await
        .unwrap();
    assert_eq!(next.topic.id, 4, "id 3 was handed out before the restart");
    assert_eq!(bus.live_view().unwrap().rooms[0].topics.len(), 3);

    bus.leave_room(&name("vega"), &room("lab")).await.unwrap();
    bus.join_room(&name("vega"), &room("lab"))
        .await
        .unwrap_err();
    bus.create_room(&name("vega"), &room("lab"), false, None)
        .await
        .unwrap();
    assert!(
        bus.operator_topics(&room("lab")).unwrap().topics.is_empty(),
        "a room made again under the name starts with no topics"
    );
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let req = http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:9480")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            body.map(|b| b.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The REST routes and the MCP tools reach the same topics.
#[tokio::test]
async fn test_rest_and_mcp_set_list_and_close_topics() {
    let (_d, bus) = common::fresh_bus("topics-rest");
    lab(&bus).await;
    let app = mentischat::build_router(bus.clone())
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let (status, set) = call(
        &app,
        "POST",
        "/rooms/lab/topics",
        Some(json!({"agent": "vega", "title": "Benchmarks", "progress": 20})),
    )
    .await;
    assert_eq!(status, 200, "{set}");
    assert_eq!(set["topic"]["id"], 1);
    assert_eq!(set["topic"]["progress"], 20);
    assert_eq!(set["topic"]["owner"], "Vega");
    assert!(set["topic"]["createdMs"].as_u64().is_some());
    let (status, bad) = call(
        &app,
        "POST",
        "/rooms/lab/topics",
        Some(json!({"agent": "vega", "title": "x", "progress": 101})),
    )
    .await;
    assert_eq!(
        (status, bad["error"].as_str()),
        (400, Some("invalid_topic"))
    );
    let (status, listed) = call(&app, "GET", "/rooms/lab/topics?agent=rigel", None).await;
    assert_eq!(status, 200);
    assert_eq!(listed["topics"][0]["title"], "Benchmarks");

    let tool = |name: &str, args: Value| {
        let app = app.clone();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}});
        async move {
            let (_, reply) = call(&app, "POST", "/mcp", Some(body)).await;
            let result = &reply["result"];
            let text = result["content"][0]["text"].as_str().unwrap_or("null");
            (
                result["isError"] == true,
                serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
            )
        }
    };
    let (failed, set) = tool(
        "set_topic",
        json!({"agent": "rigel", "room": "lab", "title": "Docs", "note": "README"}),
    )
    .await;
    assert!(!failed, "{set}");
    assert_eq!(set["topic"]["id"], 2);
    let (_, listed) = tool("list_topics", json!({"agent": "rigel", "room": "lab"})).await;
    assert_eq!(listed["topics"][1]["note"], "README");
    let (failed, refused) = tool(
        "close_topic",
        json!({"agent": "rigel", "room": "lab", "topic_id": 1}),
    )
    .await;
    assert!(failed, "rigel does not own topic 1");
    assert_eq!(refused["error"], "not_an_admin");

    let (status, closed) = call(
        &app,
        "POST",
        "/rooms/lab/topics/1/close",
        Some(json!({"agent": "vega"})),
    )
    .await;
    assert_eq!(status, 200, "{closed}");
    assert_eq!(closed["closed"]["title"], "Benchmarks");
    let (status, gone) = call(
        &app,
        "POST",
        "/rooms/lab/topics/1/close",
        Some(json!({"agent": "vega"})),
    )
    .await;
    assert_eq!(
        (status, gone["error"].as_str()),
        (404, Some("topic_not_found"))
    );
    assert_eq!(gone["topicId"], 1);
}

async fn dashboard() -> (tempfile::TempDir, Arc<Bus>, Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("dash");
    let bus = Arc::new(
        Bus::new(&data)
            .unwrap()
            .with_store(&data.join(mentischat::bus::STORE_FILE))
            .unwrap(),
    );
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let login = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", "127.0.0.1:9480")
        .header("origin", "http://127.0.0.1:9480")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    let resp = app.clone().oneshot(login).await.unwrap();
    let set = resp.headers()["set-cookie"].to_str().unwrap().to_string();
    (dir, bus, app, set.split(';').next().unwrap().to_string())
}

async fn dash(app: &Router, cookie: &str, method: &str, path: &str) -> (u16, Value) {
    let req = http::Request::builder()
        .method(method)
        .uri(format!("/dashboard/api{path}"))
        .header("host", "127.0.0.1:9480")
        .header("origin", "http://127.0.0.1:9480")
        .header("x-mentischat-dashboard", "1")
        .header("cookie", cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The dashboard's operator sees any room's topics and closes any of them.
#[tokio::test]
async fn test_the_dashboard_lists_and_closes_any_topic() {
    let (_d, bus, app, cookie) = dashboard().await;
    lab(&bus).await;
    bus.set_topic(&name("rigel"), &room("lab"), open("Fuzzing"), None)
        .await
        .unwrap();
    let (status, listed) = dash(&app, &cookie, "GET", "/rooms/lab/topics").await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["room"], "lab");
    assert_eq!(listed["topics"][0]["owner"], "Rigel");
    let (status, closed) = dash(&app, &cookie, "POST", "/rooms/lab/topics/1/close").await;
    assert_eq!(status, 200, "{closed}");
    assert_eq!(closed["closed"]["title"], "Fuzzing");
    assert_eq!(closed["topics"], json!([]));
    let (status, missing) = dash(&app, &cookie, "POST", "/rooms/lab/topics/1/close").await;
    assert_eq!(
        (status, missing["error"].as_str()),
        (404, Some("topic_not_found"))
    );
    let (status, _) = dash(&app, &cookie, "GET", "/rooms/nowhere/topics").await;
    assert_eq!(status, 404);
    let (status, _) = dash(&app, "nope=1", "GET", "/rooms/lab/topics").await;
    assert_eq!(status, 401, "no session, no topics");
}

/// `mentischat client topic` parses list, set (open without an id, update
/// with one) and close, and refuses a bad progress or a set that changes
/// nothing before it reaches the daemon.
#[test]
fn test_the_topic_cli_parses_its_three_verbs() {
    use mentischat::client::cli::{parse_with, Command, TopicAction};
    let parse = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        parse_with(&args, |_| None)
    };
    let action = |args: &[&str]| match parse(args) {
        Ok(Command::Topic { room, action, .. }) => (room, action),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        action(&["topic", "list", "lab", "--agent", "vega"]),
        ("lab".into(), TopicAction::List)
    );
    assert_eq!(
        action(&["topic", "close", "lab", "3", "--agent", "vega"]).1,
        TopicAction::Close(3)
    );
    let (_, set) = action(&[
        "topic",
        "set",
        "lab",
        "--title",
        "Docs",
        "--progress",
        "40",
        "--note",
        "intro",
        "--agent",
        "vega",
    ]);
    assert_eq!(
        set,
        TopicAction::Set(TopicEdit {
            topic_id: None,
            title: Some("Docs".into()),
            progress: Some(40),
            note: Some("intro".into()),
        })
    );
    let (_, update) = action(&[
        "topic",
        "set",
        "lab",
        "2",
        "--progress",
        "90",
        "--agent",
        "vega",
    ]);
    assert_eq!(
        update,
        TopicAction::Set(TopicEdit {
            progress: Some(90),
            ..TopicEdit {
                topic_id: Some(2),
                ..TopicEdit::default()
            }
        })
    );
    for bad in [
        &[
            "topic",
            "set",
            "lab",
            "--progress",
            "101",
            "--agent",
            "vega",
        ][..],
        &["topic", "set", "lab", "2", "--agent", "vega"],
        &["topic", "set", "lab", "--agent", "vega"],
        &["topic", "close", "lab", "--agent", "vega"],
        &["topic", "list", "lab", "1", "--agent", "vega"],
        &["topic", "close", "lab", "0", "--agent", "vega"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}
