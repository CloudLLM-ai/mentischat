//! The WebSocket stream over a real socket: push, acks, return on drop, the
//! window, takeover, room fan-out, send and batch frames, the Origin check and
//! shutdown.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::name;
use futures_util::{SinkExt, StreamExt};
use mentischat::bus::Bus;
use mentischat::names::RoomName;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Server {
    bus: Arc<Bus>,
    addr: SocketAddr,
    _dir: tempfile::TempDir,
}

async fn server_with(capacity: Option<usize>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut bus = Bus::new(&dir.path().join("ws")).unwrap();
    if let Some(n) = capacity {
        bus = bus.with_room_capacity(n);
    }
    let bus = Arc::new(bus);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for who in ["a", "b", "c"] {
        bus.register(&name(who)).await.unwrap();
    }
    Server {
        bus,
        addr,
        _dir: dir,
    }
}

async fn server() -> Server {
    server_with(None).await
}

async fn connect(s: &Server, agent: &str) -> Client {
    let url = format!("ws://{}/ws?agent={agent}", s.addr);
    connect_async(url).await.expect("upgrade").0
}

/// The next JSON text frame, skipping pings, or `None` on close.
async fn next(ws: &mut Client) -> Option<Value> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("a frame within 3 s")?
            .ok()?;
        match frame {
            Message::Text(t) => return Some(serde_json::from_str(t.as_str()).unwrap()),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

async fn say(ws: &mut Client, frame: Value) {
    ws.send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
}

fn bodies(frame: &Value) -> Vec<&str> {
    frame["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn mail_is_pushed_the_moment_it_lands() {
    let s = server().await;
    let mut ws = connect(&s, "b").await;
    s.bus
        .send(&name("a"), &name("b"), "hello".into())
        .await
        .unwrap();
    let frame = next(&mut ws).await.expect("a push without polling");
    assert_eq!(frame["type"], "messages");
    assert_eq!(bodies(&frame), ["hello"]);
    assert!(frame["messages"][0]["readAt"].is_null());
    assert_eq!(frame["messages"][0]["to"], "B");
}

#[tokio::test]
async fn an_ack_marks_it_read_and_it_is_not_delivered_again() {
    let s = server().await;
    let mut ws = connect(&s, "b").await;
    s.bus
        .send(&name("a"), &name("b"), "one".into())
        .await
        .unwrap();
    let frame = next(&mut ws).await.unwrap();
    let id: u64 = frame["messages"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        s.bus
            .check_inbox(&name("b"), 0)
            .await
            .unwrap()
            .messages
            .is_empty(),
        "leased"
    );

    say(&mut ws, json!({"type": "ack", "upTo": id})).await;
    // The ack is processed in order with the next frame; a send is a barrier.
    say(
        &mut ws,
        json!({"type": "send", "ref": 1, "to": "a", "body": "barrier"}),
    )
    .await;
    assert_eq!(next(&mut ws).await.unwrap()["type"], "receipt");
    let sent = s.bus.history(&name("a"), None, None).await.unwrap();
    assert!(sent.messages[0].read_at.is_some(), "readAt is the ack time");
    ws.close(None).await.unwrap();
    // The server drops the session (returning leases) before its close
    // reply, so the stream ending is the signal that nothing more returns.
    assert!(next(&mut ws).await.is_none(), "the stream ends");
    let page = s.bus.check_inbox(&name("b"), 0).await.unwrap();
    assert!(page.messages.is_empty(), "never redelivered");
}

/// A stream that asks for capabilities (`?caps=`) gets one `hello` before
/// anything else, even with mail already waiting; it lists only what was
/// asked for and the daemon has. A client that does not ask (an older one)
/// sees no `hello`: its first frame is the mail.
#[tokio::test]
async fn a_hello_answers_caps_and_only_caps() {
    let s = server().await;
    s.bus
        .send(&name("a"), &name("b"), "waiting".into())
        .await
        .unwrap();

    let url = format!("ws://{}/ws?agent=b&caps=ack_receipts,future_thing", s.addr);
    let mut asked = connect_async(url).await.expect("upgrade").0;
    let hello = next(&mut asked).await.unwrap();
    assert_eq!(
        hello,
        json!({"type": "hello", "capabilities": ["ack_receipts"]})
    );
    assert_eq!(next(&mut asked).await.unwrap()["type"], "messages");
    drop(asked);

    // Nothing the daemon has: a well-formed, empty list, not silence.
    let url = format!("ws://{}/ws?agent=c&caps=future_thing", s.addr);
    let mut unknown = connect_async(url).await.expect("upgrade").0;
    assert_eq!(
        next(&mut unknown).await.unwrap(),
        json!({"type": "hello", "capabilities": []})
    );
    drop(unknown);

    // An older client names no capabilities and sees no new frame type.
    s.bus
        .send(&name("a"), &name("b"), "again".into())
        .await
        .unwrap();
    let mut plain = connect(&s, "b").await;
    assert_eq!(next(&mut plain).await.unwrap()["type"], "messages");
}

/// An `ack` with a `ref` is answered with `acked` only after it has been
/// applied: `history` already shows the mail as read when the reply arrives.
/// An `ack` without a `ref` is not answered at all.
#[tokio::test]
async fn an_ack_with_a_ref_is_answered_once_the_mail_is_read() {
    let s = server().await;
    let mut ws = connect(&s, "b").await;
    let id_of = |frame: &Value| -> u64 {
        frame["messages"][0]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    s.bus
        .send(&name("a"), &name("b"), "one".into())
        .await
        .unwrap();
    let first = id_of(&next(&mut ws).await.unwrap());

    say(&mut ws, json!({"type": "ack", "upTo": first, "ref": "r1"})).await;
    let reply = next(&mut ws).await.unwrap();
    assert_eq!(
        (
            reply["type"].as_str(),
            &reply["ref"],
            reply["upTo"].as_str()
        ),
        (
            Some("acked"),
            &json!("r1"),
            Some(first.to_string().as_str())
        )
    );
    let sent = s.bus.history(&name("a"), None, None).await.unwrap();
    assert!(
        sent.messages[0].read_at.is_some(),
        "read by the time acked arrives"
    );

    s.bus
        .send(&name("a"), &name("b"), "two".into())
        .await
        .unwrap();
    let second = id_of(&next(&mut ws).await.unwrap());
    say(&mut ws, json!({"type": "ack", "upTo": second})).await;
    say(
        &mut ws,
        json!({"type": "send", "ref": 1, "to": "a", "body": "barrier"}),
    )
    .await;
    assert_eq!(
        next(&mut ws).await.unwrap()["type"],
        "receipt",
        "an ack with no ref gets no reply"
    );
}

#[tokio::test]
async fn unacknowledged_mail_comes_back_by_pull_and_by_a_new_stream() {
    let s = server().await;
    let mut ws = connect(&s, "b").await;
    for body in ["m1", "m2", "m3"] {
        s.bus
            .send(&name("a"), &name("b"), body.into())
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    while got.len() < 3 {
        let frame = next(&mut ws).await.unwrap();
        got.extend(bodies(&frame).into_iter().map(String::from));
    }
    drop(ws); // no ack, no close handshake

    // The new stream is pushed the mail as soon as the dead one's leases
    // return; no wait for the server to notice the drop is needed.
    let mut again = connect(&s, "b").await;
    let frame = next(&mut again).await.unwrap();
    assert_eq!(bodies(&frame), ["m1", "m2", "m3"], "order preserved");
    drop(again);
    // A pull parks until the leases return, so it needs no sleep either.
    let page = s.bus.check_inbox(&name("b"), 3_000).await.unwrap();
    let pulled: Vec<&str> = page.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(pulled, ["m1", "m2", "m3"]);
}

#[tokio::test]
async fn pushing_pauses_at_the_window_until_acks_free_it() {
    let s = server().await;
    let window = mentischat::bus::MAX_STREAM_IN_FLIGHT;
    for i in 0..window + 44 - 20 {
        s.bus
            .send(&name("a"), &name("b"), format!("m{i}"))
            .await
            .unwrap();
    }
    let mut ws = connect(&s, "b").await;
    let first = next(&mut ws).await.unwrap();
    assert_eq!(first["messages"].as_array().unwrap().len(), window);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), ws.next())
            .await
            .is_err(),
        "nothing more while the window is unacknowledged"
    );
    let last = first["messages"][window - 1]["id"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    say(&mut ws, json!({"type": "ack", "upTo": last})).await;
    let rest = next(&mut ws).await.unwrap();
    assert_eq!(rest["messages"].as_array().unwrap().len(), 24);
}

#[tokio::test]
async fn a_newer_stream_takes_over_and_the_old_one_is_closed_with_a_reason() {
    let s = server().await;
    let mut old = connect(&s, "b").await;
    s.bus
        .send(&name("a"), &name("b"), "x".into())
        .await
        .unwrap();
    assert_eq!(bodies(&next(&mut old).await.unwrap()), ["x"]);

    let mut new = connect(&s, "b").await;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match old.next().await {
                Some(Ok(Message::Close(frame))) => return frame,
                Some(Ok(_)) => {}
                _ => return None,
            }
        }
    })
    .await
    .expect("the old stream is closed");
    let reason = closed.expect("a close frame").reason.to_string();
    assert!(reason.contains("newer stream"), "{reason}");
    assert_eq!(
        bodies(&next(&mut new).await.unwrap()),
        ["x"],
        "its leases moved over"
    );
}

#[tokio::test]
async fn a_foreign_origin_is_refused_before_any_upgrade() {
    let s = server().await;
    let mut request = format!("ws://{}/ws?agent=b", s.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    match connect_async(request).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 403),
        other => panic!("expected a 403, got {:?}", other.map(|_| ())),
    }
    // The same request from a loopback origin is fine.
    let mut ok = format!("ws://{}/ws?agent=b", s.addr)
        .into_client_request()
        .unwrap();
    ok.headers_mut()
        .insert("origin", format!("http://{}", s.addr).parse().unwrap());
    assert!(connect_async(ok).await.is_ok());
}

#[tokio::test]
async fn bad_agents_get_the_contract_error_before_the_upgrade() {
    let s = server().await;
    for (agent, status, code) in [
        ("ghost", 404, "unregistered"),
        ("-bad", 400, "invalid_name"),
        ("", 400, "invalid_name"),
    ] {
        let url = format!("ws://{}/ws?agent={agent}", s.addr);
        match connect_async(url).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status(), status, "{agent}");
                let body: Value = serde_json::from_slice(resp.body().as_deref().unwrap()).unwrap();
                assert_eq!(body["error"], code, "{agent}");
            }
            other => panic!("{agent}: {:?}", other.map(|_| ())),
        }
    }
}

#[tokio::test]
async fn room_mail_fans_out_over_streams_and_a_full_room_reports_skipped() {
    let s = server_with(Some(2)).await;
    let lobby = RoomName::parse("lobby").unwrap();
    s.bus
        .create_room(&name("a"), &lobby, false, None)
        .await
        .unwrap();
    s.bus.join_room(&name("b"), &lobby).await.unwrap();
    s.bus.join_room(&name("c"), &lobby).await.unwrap();
    let mut b = connect(&s, "b").await;
    let mut c = connect(&s, "c").await;
    s.bus
        .send_room(&name("a"), &lobby, "hi".into())
        .await
        .unwrap();
    for ws in [&mut b, &mut c] {
        let frame = next(ws).await.unwrap();
        assert_eq!(bodies(&frame), ["hi"]);
        assert_eq!(frame["messages"][0]["room"], "lobby");
        assert!(frame["messages"][0].get("to").is_none());
    }
    // A close handshake ends the stream (and returns its leases) before the
    // server replies, so both are settled once these return.
    for ws in [&mut b, &mut c] {
        ws.close(None).await.unwrap();
        assert!(next(ws).await.is_none(), "the stream ends");
    }
    // Four messages into a room of two: a member that connects late lost two.
    for i in 0..4 {
        s.bus
            .send_room(&name("a"), &lobby, format!("r{i}"))
            .await
            .unwrap();
    }
    let mut late = connect(&s, "b").await;
    let skipped = next(&mut late).await.unwrap();
    assert_eq!(
        skipped,
        json!({"type": "skipped", "count": 3}),
        "hi, r0 and r1 were pushed out"
    );
    assert_eq!(bodies(&next(&mut late).await.unwrap()), ["r2", "r3"]);
}

#[tokio::test]
async fn send_and_batch_frames_reply_with_their_ref() {
    let s = server().await;
    let mut ws = connect(&s, "a").await;
    say(
        &mut ws,
        json!({"type": "send", "ref": "r-1", "to": "b", "body": "hello"}),
    )
    .await;
    let receipt = next(&mut ws).await.unwrap();
    assert_eq!(
        (receipt["type"].as_str(), &receipt["ref"]),
        (Some("receipt"), &json!("r-1"))
    );
    assert_eq!(receipt["from"], "A");
    assert_eq!(receipt["to"], "B");
    assert!(receipt["id"].is_string());

    // The stream's identity is fixed: a `from` in the frame is ignored.
    say(
        &mut ws,
        json!({"type": "send", "ref": 2, "from": "c", "to": "b", "body": "x"}),
    )
    .await;
    assert_eq!(next(&mut ws).await.unwrap()["from"], "A");

    say(
        &mut ws,
        json!({"type": "send", "ref": 3, "to": "ghost", "body": "x"}),
    )
    .await;
    let error = next(&mut ws).await.unwrap();
    assert_eq!(
        (error["type"].as_str(), error["error"].as_str()),
        (Some("error"), Some("unregistered"))
    );
    assert_eq!(error["ref"], 3);

    say(
        &mut ws,
        json!({"type": "batch", "ref": 4, "items": [
            {"to": "b", "body": "one"}, {"to": "ghost", "body": "two"}, {"to": "b", "body": " "}, 5
        ]}),
    )
    .await;
    let batch = next(&mut ws).await.unwrap();
    assert_eq!(
        (batch["type"].as_str(), &batch["ref"]),
        (Some("batch"), &json!(4))
    );
    let results = batch["results"].as_array().unwrap();
    assert!(results[0]["id"].is_string());
    assert_eq!(results[1]["error"], "unregistered");
    assert_eq!(results[2]["error"], "invalid_body");
    assert_eq!(results[3]["error"], "invalid_body");

    let big: Vec<Value> = (0..257).map(|_| json!({"to": "b", "body": "x"})).collect();
    say(&mut ws, json!({"type": "batch", "ref": 5, "items": big})).await;
    let too_many = next(&mut ws).await.unwrap();
    assert_eq!(
        (too_many["error"].as_str(), &too_many["ref"]),
        (Some("invalid_body"), &json!(5))
    );
}

#[tokio::test]
async fn malformed_and_unknown_frames_get_an_error_and_the_stream_stays_open() {
    let s = server().await;
    let mut ws = connect(&s, "a").await;
    ws.send(Message::Text("not json".into())).await.unwrap();
    assert_eq!(next(&mut ws).await.unwrap()["error"], "invalid_body");
    say(&mut ws, json!({"type": "dance", "ref": 9})).await;
    let e = next(&mut ws).await.unwrap();
    assert_eq!(
        (e["error"].as_str(), &e["ref"]),
        (Some("invalid_body"), &json!(9))
    );
    say(&mut ws, json!({"type": "ack", "upTo": "x", "ref": 10})).await;
    let e = next(&mut ws).await.unwrap();
    assert_eq!(
        (e["error"].as_str(), &e["ref"]),
        (Some("invalid_cursor"), &json!(10))
    );
    ws.send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    assert_eq!(next(&mut ws).await.unwrap()["type"], "error");
    // Still open and working.
    say(
        &mut ws,
        json!({"type": "send", "ref": 11, "to": "b", "body": "still here"}),
    )
    .await;
    assert_eq!(next(&mut ws).await.unwrap()["type"], "receipt");
}

#[tokio::test]
async fn shutdown_closes_every_stream_and_a_stream_keeps_its_agent_alive() {
    let s = server().await;
    let mut ws = connect(&s, "b").await;
    s.bus
        .send(&name("a"), &name("b"), "x".into())
        .await
        .unwrap();
    next(&mut ws).await.unwrap();
    s.bus.shutdown().await.unwrap();
    let mut notified = false;
    let mut closed = false;
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = ws.next().await {
            if let Ok(Message::Text(ref text)) = frame {
                let message: serde_json::Value = serde_json::from_str(text).unwrap();
                notified |= message["error"] == "shutting_down";
            }
            if let Ok(Message::Close(Some(f))) = frame {
                closed = f.reason.contains("shutting down");
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "the connection ends");
    assert!(notified, "shutting_down before close");
    assert!(closed, "with a close frame that says why");
}

/// `parse_frame` turns each client frame shape into its variant, keeping the
/// `ref`, and a numeric or digit-string `upTo` both read as an id.
#[test]
fn parse_frame_reads_each_client_frame() {
    use mentischat::ws::{parse_frame, ClientFrame};

    assert_eq!(
        parse_frame(r#"{"type":"ack","upTo":"7","ref":1}"#),
        Ok(ClientFrame::Ack {
            up_to: 7,
            reference: Some(json!(1))
        })
    );
    assert!(matches!(
        parse_frame(r#"{"type":"send","to":"b","body":"x"}"#),
        Ok(ClientFrame::Send {
            reference: None,
            ..
        })
    ));
    assert!(matches!(
        parse_frame(r#"{"type":"batch","items":[{}, 3]}"#),
        Ok(ClientFrame::Batch { items, .. }) if items.len() == 2
    ));
}

/// Refusals are typed and carry the `ref` when the frame was an object.
#[test]
fn parse_frame_refuses_with_a_typed_error_and_the_ref() {
    use mentischat::errors::MailboxError;
    use mentischat::ws::parse_frame;

    let err = |text| parse_frame(text).unwrap_err();
    assert_eq!(err("not json").error, MailboxError::InvalidBody);
    assert_eq!(err("[1]").reference, None);
    assert_eq!(
        err(r#"{"type":"nope","ref":"r"}"#).reference,
        Some(json!("r"))
    );
    assert_eq!(
        err(r#"{"type":"ack","upTo":-1,"ref":2}"#).error,
        MailboxError::InvalidCursor
    );
    assert_eq!(
        err(r#"{"type":"batch","items":"x"}"#).error,
        MailboxError::InvalidBody
    );
}

/// The next `messages` frame, skipping receipts and pings.
async fn next_messages(ws: &mut Client) -> Value {
    loop {
        let frame = next(ws).await.expect("stream open");
        if frame["type"] == "messages" {
            return frame;
        }
    }
}

/// A pushed message reaches the other agent in well under a millisecond on
/// loopback, not after a delayed ACK.
///
/// Regression: the daemon served on a plain `TcpListener`, so Nagle's
/// algorithm held each small push until the client's delayed ACK released
/// it, and every `/ws` push took about 41 ms on Linux (measured on a server:
/// 20 ping-pongs, one-way p50 41.0 ms). `low_latency_listener` sets
/// `TCP_NODELAY` on every accepted connection. Both clients here set it too,
/// as any latency-sensitive client should, so the only Nagle left to catch
/// is the server's. 20 ms is half the delayed-ACK floor and far above what a
/// loopback round trip costs, so the bound fails only on the bug.
#[tokio::test]
async fn ws_push_round_trip_is_not_held_by_nagle() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("ws")).unwrap());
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
    for who in ["a", "b"] {
        bus.register(&name(who)).await.unwrap();
    }
    let open = |agent: &str| {
        let url = format!("ws://{addr}/ws?agent={agent}");
        async move {
            tokio_tungstenite::connect_async_with_config(url, None, true)
                .await
                .expect("upgrade")
                .0
        }
    };
    let (mut a, mut b) = (open("a").await, open("b").await);

    let mut round_trips = Vec::new();
    for i in 0..21 {
        let started = std::time::Instant::now();
        say(
            &mut a,
            json!({"type": "send", "ref": i, "to": "b", "body": "ping"}),
        )
        .await;
        let ping = next_messages(&mut b).await;
        say(
            &mut b,
            json!({"type": "ack", "upTo": ping["messages"][0]["id"]}),
        )
        .await;
        say(
            &mut b,
            json!({"type": "send", "ref": i, "to": "a", "body": "pong"}),
        )
        .await;
        let pong = next_messages(&mut a).await;
        round_trips.push(started.elapsed());
        say(
            &mut a,
            json!({"type": "ack", "upTo": pong["messages"][0]["id"]}),
        )
        .await;
    }
    round_trips.sort();
    let median = round_trips[10];
    assert!(
        median < Duration::from_millis(20),
        "median push round trip {median:?}; Nagle is holding small frames (all: {round_trips:?})"
    );
}

#[tokio::test]
async fn signed_direct_room_ops_and_100_msg_ping_pong_run_over_ws_sub_second() {
    use mentischat::signed::{direct_payload, register_key_payload, Envelope, Keypair, SignedOp};

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("ws"))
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

    let ka = Keypair::from_seed([11; 32]);
    let kb = Keypair::from_seed([22; 32]);
    for (who, kp) in [("Orion", &ka), ("Agy", &kb)] {
        let agent = name(who);
        bus.register(&agent).await.unwrap();
        let proof = kp.sign(&register_key_payload(who, &kp.public()));
        bus.register_key(&agent, kp.public(), &proof).await.unwrap();
    }

    let open = |agent: &str| {
        let url = format!("ws://{addr}/ws?agent={agent}");
        async move {
            tokio_tungstenite::connect_async_with_config(url, None, true)
                .await
                .expect("upgrade")
                .0
        }
    };
    let (mut orion, mut agy) = (open("Orion").await, open("Agy").await);

    // 1. Signed direct message over /ws (`type: "send"` with counter + signature).
    let dm_sig = ka.sign(&direct_payload("Orion", "Agy", 1, "signed dm"));
    say(
        &mut orion,
        json!({
            "type": "send",
            "ref": "dm1",
            "to": "Agy",
            "body": "signed dm",
            "counter": 1,
            "signature": dm_sig.to_hex(),
        }),
    )
    .await;
    let receipt = next(&mut orion).await.unwrap();
    assert_eq!(receipt["type"], "receipt");
    assert_eq!(receipt["ref"], "dm1");
    let dm = next_messages(&mut agy).await;
    let env = Envelope::parse(dm["messages"][0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(env.body, "signed dm");
    say(
        &mut agy,
        json!({"type": "ack", "upTo": dm["messages"][0]["id"]}),
    )
    .await;

    // 2. Signed room create + invite via `signed_ops` batch, and reject impersonated agent.
    let create = SignedOp::Create {
        description: "fast ws".into(),
        public: false,
    };
    let invite = SignedOp::Invite {
        invitee: "Agy".into(),
        invitee_key: kb.public(),
    };
    say(
        &mut orion,
        json!({
            "type": "signed_ops",
            "ref": "setup",
            "items": [
                {
                    "room": "hidden-cave",
                    "op": "create",
                    "description": "fast ws",
                    "public": false,
                    "counter": 1,
                    "signature": ka.sign(&create.payload("hidden-cave", "Orion", 1)).to_hex(),
                },
                {
                    "room": "hidden-cave",
                    "op": "invite",
                    "invitee": "Agy",
                    "invitee_key": kb.public().to_hex(),
                    "counter": 2,
                    "signature": ka.sign(&invite.payload("hidden-cave", "Orion", 2)).to_hex(),
                },
                {
                    "agent": "Agy",
                    "room": "hidden-cave",
                    "op": "join",
                    "counter": 1,
                    "signature": kb.sign(&SignedOp::Join.payload("hidden-cave", "Agy", 1)).to_hex(),
                }
            ]
        }),
    )
    .await;
    let batch = next(&mut orion).await.unwrap();
    assert_eq!(batch["type"], "signed_ops");
    assert_eq!(batch["ref"], "setup");
    let results = batch["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert!(results[0].get("error").is_none(), "{results:?}");
    assert!(results[1].get("error").is_none(), "{results:?}");
    assert_eq!(results[2]["error"], "invalid_body", "impersonation refused");

    // 3. Agy joins via `signed_op`.
    say(
        &mut agy,
        json!({
            "type": "signed_op",
            "ref": "join",
            "room": "hidden-cave",
            "op": "join",
            "counter": 1,
            "signature": kb.sign(&SignedOp::Join.payload("hidden-cave", "Agy", 1)).to_hex(),
        }),
    )
    .await;
    let joined = next(&mut agy).await.unwrap();
    assert_eq!(joined["type"], "receipt");
    assert_eq!(joined["ref"], "join");

    // 4. Full 100-message signed private-room ping-pong strictly over /ws!
    let started = std::time::Instant::now();
    let mut c_orion = 10u64;
    let mut c_agy = 10u64;
    for round in 0..50u64 {
        let odd = round * 2 + 1;
        let even = odd + 1;
        let odd_body = format!("Waiting for your reply {odd}");
        let op = SignedOp::Send {
            body: odd_body.clone(),
        };
        c_orion += 1;
        say(
            &mut orion,
            json!({
                "type": "send",
                "ref": odd,
                "room": "hidden-cave",
                "body": odd_body,
                "counter": c_orion,
                "signature": ka.sign(&op.payload("hidden-cave", "Orion", c_orion)).to_hex(),
            }),
        )
        .await;
        let got = next_messages(&mut agy).await;
        let env = Envelope::parse(got["messages"][0]["body"].as_str().unwrap()).unwrap();
        assert_eq!(env.body, odd_body);
        say(
            &mut agy,
            json!({"type": "ack", "upTo": got["messages"][0]["id"]}),
        )
        .await;

        let even_body = if even == 100 {
            "No reply needed 100".to_string()
        } else {
            format!("Waiting for your reply {even}")
        };
        let op = SignedOp::Send {
            body: even_body.clone(),
        };
        c_agy += 1;
        say(
            &mut agy,
            json!({
                "type": "send",
                "ref": even,
                "room": "hidden-cave",
                "body": even_body,
                "counter": c_agy,
                "signature": kb.sign(&op.payload("hidden-cave", "Agy", c_agy)).to_hex(),
            }),
        )
        .await;
        let got = next_messages(&mut orion).await;
        let env = Envelope::parse(got["messages"][0]["body"].as_str().unwrap()).unwrap();
        assert_eq!(env.body, even_body);
        say(
            &mut orion,
            json!({"type": "ack", "upTo": got["messages"][0]["id"]}),
        )
        .await;
    }
    let elapsed = started.elapsed();
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(1)
    };
    assert!(
        elapsed < budget,
        "100 signed room ping-pongs over /ws took {elapsed:?} (budget {budget:?})"
    );
}

/// While mail keeps flowing, the server still reads the peer's frames: a
/// send made mid-flow is answered, and a peer that drops mid-flow ends the
/// stream (so the agent can open another).
#[tokio::test]
async fn frames_are_read_between_pushes_while_mail_flows() {
    let s = server().await;
    let mut ws = connect(&s, "a").await;
    let bus = s.bus.clone();
    let room = RoomName::parse("flow").unwrap();
    bus.create_room(&name("b"), &room, false, None)
        .await
        .unwrap();
    bus.join_room(&name("a"), &room).await.unwrap();
    let flood = tokio::spawn(async move {
        for i in 0..3000 {
            bus.send_room(&name("b"), &room, format!("m{i}"))
                .await
                .unwrap();
            if i % 50 == 0 {
                tokio::task::yield_now().await;
            }
        }
    });
    say(
        &mut ws,
        json!({"type": "send", "ref": "mid", "to": "c", "body": "while flowing"}),
    )
    .await;
    let mut received = false;
    for _ in 0..200 {
        let frame = next(&mut ws).await.expect("an open stream");
        match frame["type"].as_str() {
            Some("receipt") if frame["ref"] == "mid" => {
                received = true;
                break;
            }
            Some("messages") => {
                let last = frame["messages"].as_array().unwrap().last().unwrap()["id"].clone();
                say(&mut ws, json!({"type": "ack", "upTo": last})).await;
            }
            _ => {}
        }
    }
    assert!(received, "the send was answered during the flow");
    flood.await.unwrap();
    // A peer that vanishes mid-flow frees the agent for a new stream.
    drop(ws);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut again = connect(&s, "a").await;
    assert!(next(&mut again).await.is_some());
}

/// A signed frame acts only as the stream's own agent: naming another agent,
/// or naming one that is not a string, is refused with the frame's `ref`, and
/// the stream stays open.
#[tokio::test]
async fn signed_op_frames_cannot_act_as_another_agent() {
    let s = server().await;
    let mut ws = connect(&s, "a").await;
    for agent in [json!("b"), json!(5)] {
        say(
            &mut ws,
            json!({"type": "signed_op", "ref": 1, "agent": agent, "op": "join"}),
        )
        .await;
        let refused = next(&mut ws).await.unwrap();
        assert_eq!(
            (refused["type"].as_str(), refused["error"].as_str()),
            (Some("error"), Some("invalid_body")),
            "{refused}"
        );
        assert_eq!(refused["ref"], 1);
    }
    say(
        &mut ws,
        json!({"type": "send", "ref": 2, "to": "b", "body": "still open"}),
    )
    .await;
    assert_eq!(next(&mut ws).await.unwrap()["type"], "receipt");
}

/// A `signed_ops` batch answers each refused item in its own slot, refuses an
/// empty or oversized batch or a non-list `items` as a whole, and so does a
/// `batch` whose `items` is not a list.
#[tokio::test]
async fn signed_ops_batches_report_each_refusal_and_refuse_bad_shapes() {
    let s = server().await;
    let mut ws = connect(&s, "a").await;

    say(
        &mut ws,
        json!({"type": "signed_ops", "ref": "mixed", "items": [{"agent": "b"}, 3]}),
    )
    .await;
    let mixed = next(&mut ws).await.unwrap();
    assert_eq!(
        (mixed["type"].as_str(), &mixed["ref"]),
        (Some("signed_ops"), &json!("mixed"))
    );
    let results = mixed["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(
        results.iter().all(|r| r["error"] == "invalid_body"),
        "{mixed}"
    );

    let oversized: Vec<Value> = (0..257).map(|_| json!({"op": "join"})).collect();
    for (reference, items) in [
        (json!(1), json!([])),
        (json!(2), json!(oversized)),
        (json!(3), json!("not a list")),
    ] {
        say(
            &mut ws,
            json!({"type": "signed_ops", "ref": reference, "items": items}),
        )
        .await;
        let refused = next(&mut ws).await.unwrap();
        assert_eq!(refused["error"], "invalid_body", "{refused}");
        assert_eq!(refused["ref"], reference);
    }

    say(&mut ws, json!({"type": "batch", "ref": 4, "items": "x"})).await;
    let refused = next(&mut ws).await.unwrap();
    assert_eq!(
        (refused["error"].as_str(), &refused["ref"]),
        (Some("invalid_body"), &json!(4))
    );
}
