//! `persisted: false` on the wire (#43): a success reply to a change whose
//! required SQLite write failed says so, on REST, MCP and `/ws`, and the field
//! is absent when the change is stored. The change is never turned into an
//! error, and the reply carries no name, path or SQLite text.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use common::name;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use mentischat::bus::{Bus, StoreFault, STORE_FILE};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const FAULTS: [StoreFault; 3] = [StoreFault::Busy, StoreFault::DiskFull, StoreFault::Write];

fn bus_in(dir: &std::path::Path) -> Arc<Bus> {
    Arc::new(
        Bus::new(dir)
            .unwrap()
            .with_store(&dir.join(STORE_FILE))
            .unwrap(),
    )
}

fn stored(v: &Value) -> bool {
    v.get("persisted").is_none()
}

fn not_stored(v: &Value) -> bool {
    v.get("persisted") == Some(&json!(false))
}

async fn rest(app: &Router, method: &str, uri: &str, body: Value) -> (u16, Value) {
    let req = http::Request::builder()
        .method(method)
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

/// Over REST a register and a join succeed with `persisted: false` while the
/// write fails, and without the field once it works.
#[tokio::test]
async fn rest_replies_carry_persisted_false_only_when_the_write_failed() {
    for fault in FAULTS {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_in(dir.path());
        let app = mentischat::rest::router(bus.clone());
        let (_, ok) = rest(&app, "POST", "/agents", json!({"agent": "Orion"})).await;
        assert!(stored(&ok), "{ok}");
        rest(&app, "POST", "/agents", json!({"agent": "Agy"})).await;
        rest(
            &app,
            "POST",
            "/rooms",
            json!({"agent": "Orion", "room": "lab"}),
        )
        .await;

        bus.inject_store_fault(Some(fault));
        let (status, v) = rest(&app, "POST", "/agents", json!({"agent": "Zed"})).await;
        assert_eq!(status, 200, "{fault:?}");
        assert!(not_stored(&v), "{fault:?}: {v}");
        let text = v.to_string();
        assert!(
            !text.contains(dir.path().to_str().unwrap()),
            "no path: {text}"
        );
        let (status, v) = rest(&app, "POST", "/rooms/lab/members", json!({"agent": "Agy"})).await;
        assert_eq!(status, 200, "{fault:?}");
        assert!(not_stored(&v), "{fault:?}: {v}");

        bus.inject_store_fault(None);
        bus.reconcile_persistence();
        let (_, v) = rest(&app, "POST", "/agents", json!({"agent": "Yan"})).await;
        assert!(stored(&v), "{v}");
    }
}

/// The MCP `register` and `join_room` tools report it the same way.
#[tokio::test]
async fn mcp_tool_results_carry_persisted_false_only_when_the_write_failed() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_in(dir.path());
    let app = mentischat::build_router(bus.clone()).layer(
        axum::extract::connect_info::MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 51_234))),
    );
    let call = |tool: &'static str, args: Value| {
        let app = app.clone();
        async move {
            let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": tool, "arguments": args}});
            let req = http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["result"]["isError"], false, "{v}");
            serde_json::from_str::<Value>(v["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        }
    };
    let ok = call("register", json!({"agent": "Orion"})).await;
    assert!(stored(&ok), "{ok}");
    call("create_room", json!({"agent": "Orion", "room": "lab"})).await;
    call("register", json!({"agent": "Agy"})).await;

    bus.inject_store_fault(Some(StoreFault::DiskFull));
    let reg = call("register", json!({"agent": "Zed"})).await;
    assert!(not_stored(&reg), "{reg}");
    let joined = call("join_room", json!({"agent": "Agy", "room": "lab"})).await;
    assert!(not_stored(&joined), "{joined}");

    bus.inject_store_fault(None);
    bus.reconcile_persistence();
    let ok = call("register", json!({"agent": "Yan"})).await;
    assert!(stored(&ok), "{ok}");
}

/// Signed room operations over `/ws` (`signed_op` and `signed_ops` frames)
/// carry the field too, and over REST (`/signed/ops`).
#[tokio::test]
async fn signed_ops_over_ws_and_rest_carry_persisted_false() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_in(dir.path());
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
    let keys = Keypair::from_seed([9; 32]);
    bus.register(&name("Orion")).await.unwrap();
    let sig = keys.sign(&register_key_payload("Orion", &keys.public()));
    bus.register_key(&name("Orion"), keys.public(), &sig)
        .await
        .unwrap();
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws?agent=Orion"))
        .await
        .unwrap();
    let signed = |room: &str, counter: u64| {
        let op = SignedOp::Create {
            description: "d".into(),
            public: true,
        };
        json!({
            "room": room, "op": "create", "description": "d", "public": true,
            "counter": counter,
            "signature": keys.sign(&op.payload(room, "Orion", counter)).to_hex(),
        })
    };

    bus.inject_store_fault(Some(StoreFault::Write));
    let mut one = signed("lab", 1);
    one["type"] = json!("signed_op");
    one["ref"] = json!("a");
    ws.send(Message::Text(one.to_string().into()))
        .await
        .unwrap();
    let reply = next_text(&mut ws, "a").await;
    assert_eq!(reply["type"], "receipt", "{reply}");
    assert!(
        not_stored(&reply["result"]) || not_stored(&reply),
        "{reply}"
    );

    let batch = json!({"type": "signed_ops", "ref": "b", "items": [signed("lab2", 2)]});
    ws.send(Message::Text(batch.to_string().into()))
        .await
        .unwrap();
    let reply = next_text(&mut ws, "b").await;
    assert!(not_stored(&reply["results"][0]), "{reply}");

    // REST: the same operation family.
    let app = mentischat::rest::router(bus.clone());
    let mut body = signed("lab3", 3);
    body["agent"] = json!("Orion");
    let (status, v) = rest(&app, "POST", "/signed/ops", body).await;
    assert_eq!(status, 200);
    assert!(not_stored(&v), "{v}");

    bus.inject_store_fault(None);
    bus.reconcile_persistence();
    let mut body = signed("lab4", 4);
    body["agent"] = json!("Orion");
    let (_, v) = rest(&app, "POST", "/signed/ops", body).await;
    assert!(stored(&v), "{v}");
}

/// The next frame with `ref` equal to `reference`.
async fn next_text(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    reference: &str,
) -> Value {
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
            .await
            .expect("a frame")
            .expect("open")
            .expect("ok");
        if let Message::Text(t) = frame {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["ref"] == reference {
                return v;
            }
        }
    }
}
