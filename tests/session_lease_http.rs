//! The inbox lease over the wire: `/ws?session=` and `GET /inboxes/NAME?session=`
//! refuse a session that does not hold the lease with a plain 409
//! `inbox_leased`, before any upgrade, and a client that names no session is
//! served exactly as before. Real socket on an ephemeral port, temporary data.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::name;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use mentischat::bus::Bus;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Server {
    bus: Arc<Bus>,
    addr: SocketAddr,
    _dir: tempfile::TempDir,
}

async fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("lease")).unwrap());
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
    for who in ["a", "b"] {
        bus.register(&name(who)).await.unwrap();
    }
    Server {
        bus,
        addr,
        _dir: dir,
    }
}

/// The upgrade for `b` with `query` appended, or the refusal's status and body.
async fn connect(s: &Server, query: &str) -> Result<Socket, (u16, Value)> {
    let url = format!("ws://{}/ws?agent=b{query}", s.addr);
    match connect_async(url).await {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::Error::Http(resp)) => {
            let body = resp.body().as_deref().unwrap_or_default();
            Err((
                resp.status().as_u16(),
                serde_json::from_slice(body).unwrap_or(Value::Null),
            ))
        }
        Err(other) => panic!("unexpected {other:?}"),
    }
}

/// `GET /inboxes/b?query` through the REST router, on the same bus.
async fn pull(s: &Server, query: &str) -> (u16, Value) {
    let app = mentischat::rest::router(s.bus.clone());
    let req = http::Request::builder()
        .uri(format!("/inboxes/b?{query}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn next_bodies(ws: &mut Socket) -> Vec<String> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("a frame within 3 s")
            .expect("open")
            .expect("frame");
        if let Message::Text(t) = frame {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["type"] == "messages" {
                return v["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["body"].as_str().unwrap().to_string())
                    .collect();
            }
        }
    }
}

/// A session that is not the holder is refused with a readable 409 on both
/// transports, its mail-reading HTTP fallback reads nothing, and the holder
/// still gets the mail.
#[tokio::test]
async fn a_displaced_session_is_refused_on_ws_and_http_and_the_holder_keeps_the_mail() {
    let s = server().await;
    let mut holder = connect(&s, "&session=session-holder")
        .await
        .expect("holder");
    s.bus
        .send(&name("a"), &name("b"), "private".into())
        .await
        .unwrap();

    let (status, body) = connect(&s, "&session=session-other")
        .await
        .expect_err("refused");
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("inbox_leased"))
    );
    assert!(body["retryAfterMs"].as_u64().is_some());
    let (status, body) = pull(&s, "wait_ms=0&session=session-other").await;
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("inbox_leased"))
    );
    // An old client (no session) is fenced while a named session holds it.
    assert_eq!(connect(&s, "").await.expect_err("refused").0, 409);
    assert_eq!(pull(&s, "wait_ms=0").await.0, 409);

    assert_eq!(next_bodies(&mut holder).await, ["private"]);
    // The holder's own HTTP fallback is served.
    let (status, body) = pull(&s, "wait_ms=0&session=session-holder").await;
    assert_eq!(status, 200);
    assert_eq!(body["messages"], json!([]), "leased mail is not for pulls");
}

/// A malformed session id is a 400 `invalid_body` on both transports, never a
/// silent fall back to the anonymous session.
#[tokio::test]
async fn a_malformed_session_id_is_rejected() {
    let s = server().await;
    let (status, body) = connect(&s, "&session=bad").await.expect_err("rejected");
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid_body"))
    );
    let (status, body) = pull(&s, "wait_ms=0&session=has%20space").await;
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid_body"))
    );
}

/// With no named session anywhere, nothing changes for old clients: a second
/// stream takes over at once and pulls are served.
#[tokio::test]
async fn a_client_that_names_no_session_is_served_as_before() {
    let s = server().await;
    let _first = connect(&s, "").await.expect("first");
    let _second = connect(&s, "").await.expect("takeover, as always");
    s.bus
        .send(&name("a"), &name("b"), "x".into())
        .await
        .unwrap();
    assert_eq!(pull(&s, "wait_ms=0").await.0, 200);
}
