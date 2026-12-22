//! Journal `sync=full` (#52): when a reader's acknowledgement could not be
//! committed, the reader is told. The pull still returns the mail (an
//! acknowledgement cannot be undone), but its reply carries a `warnings`
//! entry `ack_not_committed`, because a crash now delivers the mail again.
//! Covered: the bus pull, the HTTP pull, the MCP `check_inbox` and the
//! WebSocket `acked` receipt. With a healthy store, or under `normal` sync,
//! no warning appears.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use common::name;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use mentischat::bus::{Bus, JournalConfig, JournalSync, StoreFault, STORE_FILE};
use serde_json::{json, Value};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const WARNING: &str = "ack_not_committed";

/// A journaled bus with `a` and `b` registered and one message from `a` to
/// `b` waiting, committed.
async fn bus_with_mail(dir: &std::path::Path, sync: JournalSync) -> Arc<Bus> {
    let bus = Bus::new(dir)
        .unwrap()
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
        .with_journal(JournalConfig {
            sync,
            ..JournalConfig::default()
        })
        .unwrap();
    let bus = Arc::new(bus);
    bus.register(&name("a")).await.unwrap();
    bus.register(&name("b")).await.unwrap();
    bus.send(&name("a"), &name("b"), "one".into())
        .await
        .unwrap();
    bus
}

fn has_warning(page: &Value) -> bool {
    page["warnings"].as_array().is_some_and(|w| {
        w.iter()
            .any(|s| s.as_str().is_some_and(|s| s.starts_with(WARNING)))
    })
}

/// The bus pull: the mail comes, with the warning, when the commit fails.
#[tokio::test]
async fn a_pull_warns_when_the_acknowledgement_could_not_be_committed() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Full).await;
    bus.inject_store_fault(Some(StoreFault::Write));
    let page = bus.check_inbox(&name("b"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1, "the mail is still handed out");
    let wire = serde_json::to_value(&page).unwrap();
    assert!(has_warning(&wire), "{wire}");
    assert!(!wire.to_string().contains(dir.path().to_str().unwrap()));
}

/// A healthy store gives a page with no `warnings` key at all.
#[tokio::test]
async fn a_pull_with_a_healthy_store_carries_no_warning() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Full).await;
    let wire = serde_json::to_value(bus.check_inbox(&name("b"), 0).await.unwrap()).unwrap();
    assert!(wire.get("warnings").is_none(), "{wire}");
}

/// Under `normal` sync the acknowledgement is not promised to be on disk, so
/// a failing store is not announced per pull (health reports it instead).
#[tokio::test]
async fn normal_sync_does_not_warn_per_pull() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Normal).await;
    bus.inject_store_fault(Some(StoreFault::Write));
    let wire = serde_json::to_value(bus.check_inbox(&name("b"), 0).await.unwrap()).unwrap();
    assert_eq!(wire["messages"].as_array().unwrap().len(), 1);
    assert!(wire.get("warnings").is_none(), "{wire}");
}

fn router(bus: &Arc<Bus>) -> Router {
    mentischat::build_router(bus.clone()).layer(axum::extract::connect_info::MockConnectInfo(
        SocketAddr::from(([127, 0, 0, 1], 51_234)),
    ))
}

/// The HTTP pull (`GET /inboxes/{agent}`) carries the warning.
#[tokio::test]
async fn the_http_pull_reply_carries_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Full).await;
    bus.inject_store_fault(Some(StoreFault::Write));
    let req = http::Request::builder()
        .uri("/inboxes/b")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = router(&bus).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let page: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page["messages"][0]["body"], "one");
    assert!(has_warning(&page), "{page}");
}

/// The MCP `check_inbox` tool result carries the warning.
#[tokio::test]
async fn the_mcp_check_inbox_result_carries_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Full).await;
    bus.inject_store_fault(Some(StoreFault::Write));
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "check_inbox", "arguments": {"agent": "b"}}});
    let req = http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = router(&bus).oneshot(req).await.unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains(WARNING), "{text}");
}

/// The next frame of type `kind` on `ws`, skipping others.
async fn frame_of(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    kind: &str,
) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("a frame within 3 s")
            .unwrap()
            .unwrap();
        if let Message::Text(t) = frame {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["type"] == kind {
                return v;
            }
        }
    }
}

/// The WebSocket `acked` receipt carries `warning` when the commit failed,
/// and the mail is read in memory all the same.
#[tokio::test]
async fn a_stream_ack_receipt_carries_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus_with_mail(dir.path(), JournalSync::Full).await;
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
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws?agent=b"))
        .await
        .unwrap();
    let push = frame_of(&mut ws, "messages").await;
    let id: u64 = push["messages"][0]["id"].as_str().unwrap().parse().unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    ws.send(Message::Text(
        json!({"type": "ack", "upTo": id, "ref": "r1"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let reply = frame_of(&mut ws, "acked").await;
    assert!(
        reply["warning"]
            .as_str()
            .is_some_and(|s| s.starts_with(WARNING)),
        "{reply}"
    );
}
