//! `ClientStream` under backpressure (#42): every queue it owns is bounded by
//! count and bytes, acks always make progress, a cancelled request leaves no
//! waiter behind, and an overload ends the stream loudly instead of dropping
//! mail.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mentischat::client::stream::{MAX_OUTBOUND_BYTES, MAX_QUEUED_BYTES, MAX_QUEUED_MESSAGES};
use mentischat::client::{ClientError, ClientStream, Daemon};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

/// What the stand-in daemon does after the handshake.
enum Script {
    /// Push these frames, then read frames into the channel until closed.
    Push(Vec<Value>),
    /// Read nothing until released, then forward every frame seen.
    DeafUntil(oneshot::Receiver<()>),
    /// Read frames into the channel and never answer.
    Silent,
}

async fn stand_in(script: Script) -> (SocketAddr, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        match script {
            Script::Push(frames) => {
                for f in frames {
                    if ws.send(Message::Text(f.to_string().into())).await.is_err() {
                        break;
                    }
                }
            }
            Script::DeafUntil(gate) => {
                let _ = gate.await;
            }
            Script::Silent => {}
        }
        while let Some(Ok(frame)) = ws.next().await {
            if let Message::Text(text) = frame {
                let _ = seen_tx.send(serde_json::from_str(text.as_str()).unwrap());
            }
        }
    });
    (addr, seen_rx)
}

async fn connect(addr: SocketAddr) -> ClientStream {
    ClientStream::connect(&Daemon::new(addr), "Blue")
        .await
        .unwrap()
}

/// A request that was cancelled while waiting for its reply leaves no waiter
/// behind, so reconnect and shutdown have nothing orphaned to settle.
#[tokio::test]
async fn a_cancelled_request_leaves_no_waiter() {
    let (addr, _seen) = stand_in(Script::Silent).await;
    let mut stream = connect(addr).await;
    for _ in 0..5 {
        let cancelled = tokio::time::timeout(
            Duration::from_millis(30),
            stream.request(json!({"type": "send", "to": "x", "body": "y"})),
        )
        .await;
        assert!(cancelled.is_err(), "the daemon never answers");
    }
    assert_eq!(stream.outstanding_requests(), 0);
}

/// A frame larger than the outbound byte budget is refused at once, before it
/// is queued or written, and the stream stays usable.
#[tokio::test]
async fn an_oversized_frame_is_refused_not_queued() {
    let (addr, mut seen) = stand_in(Script::Silent).await;
    let mut stream = connect(addr).await;
    let body = "x".repeat(MAX_OUTBOUND_BYTES + 1);
    let err = stream
        .request(json!({"type": "send", "to": "x", "body": body}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Transport(m) if m.contains("overloaded")),
        "{err:?}"
    );
    assert_eq!(stream.outstanding_requests(), 0);
    assert!(stream.is_alive());
    stream.ack(1).unwrap();
    let frame = seen.recv().await.unwrap();
    assert_eq!(frame["type"], "ack");
}

/// A daemon that stops reading cannot make acks pile up: they coalesce into
/// the newest cumulative one, and it is delivered once the daemon reads again.
#[tokio::test]
async fn acks_coalesce_while_the_daemon_is_not_reading() {
    let (release, gate) = oneshot::channel();
    let (addr, mut seen) = stand_in(Script::DeafUntil(gate)).await;
    let stream = connect(addr).await;
    for up_to in 1..=20_000u64 {
        stream.ack(up_to).unwrap();
    }
    let _ = release.send(());
    let mut frames = 0usize;
    let mut last = 0u64;
    while last < 20_000 {
        let f = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("the newest ack arrives")
            .unwrap();
        assert_eq!(f["type"], "ack");
        frames += 1;
        last = f["upTo"].as_u64().unwrap();
    }
    assert!(frames < 20_000, "{frames} ack frames were queued");
}

/// A daemon that pushes past the local queue bound ends the stream with an
/// overload instead of growing without limit; nothing was acknowledged, so the
/// daemon still holds every message.
#[tokio::test]
async fn a_push_flood_closes_the_stream_instead_of_growing() {
    let frames: Vec<Value> = (0..(MAX_QUEUED_MESSAGES as u64 + 500))
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": "m"}]}))
        .collect();
    let (addr, _seen) = stand_in(Script::Push(frames)).await;
    let mut stream = connect(addr).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut got = 0usize;
    let mut rounds = 0;
    let outcome = loop {
        rounds += 1;
        assert!(rounds < 60, "the stream never reported the overload");
        match stream.pull(100, Duration::from_millis(200)).await {
            Ok(b) => got += b.messages.len(),
            Err(e) => break e,
        }
        assert!(got <= MAX_QUEUED_MESSAGES, "{got} messages buffered");
    };
    assert!(matches!(outcome, ClientError::Transport(_)), "{outcome:?}");
    assert!(!stream.is_alive());
}

/// A caller that never pulls still gets its acks delivered and the socket
/// closed when it drops the stream: the reader's backlog does not hold up the
/// writer.
#[tokio::test]
async fn an_unread_backlog_does_not_stall_acks_or_shutdown() {
    let frames: Vec<Value> = (0..200u64)
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": "m"}]}))
        .collect();
    let (addr, mut seen) = stand_in(Script::Push(frames)).await;
    let stream = connect(addr).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(stream.is_alive());
    stream.ack(200).unwrap();
    let f = tokio::time::timeout(Duration::from_secs(5), seen.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f, json!({"type": "ack", "upTo": 200}));
    drop(stream);
    // The daemon's read loop ends when the socket closes, closing the channel.
    let ended = tokio::time::timeout(Duration::from_secs(5), seen.recv())
        .await
        .expect("the socket closed");
    assert!(ended.is_none());
}

/// The byte bound holds even when the message count stays small.
#[tokio::test]
async fn a_byte_flood_closes_the_stream() {
    let big = "z".repeat(512 * 1024);
    let n = MAX_QUEUED_BYTES / big.len() + 4;
    let frames: Vec<Value> = (0..n as u64)
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": big}]}))
        .collect();
    let (addr, _seen) = stand_in(Script::Push(frames)).await;
    let mut stream = connect(addr).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let mut got_bytes = 0usize;
    let mut rounds = 0;
    let outcome = loop {
        rounds += 1;
        assert!(rounds < 60, "the stream never reported the overload");
        match stream.pull(1, Duration::from_millis(200)).await {
            Ok(b) => {
                got_bytes += b
                    .messages
                    .iter()
                    .map(|m| m.to_string().len())
                    .sum::<usize>()
            }
            Err(e) => break e,
        }
        assert!(got_bytes <= MAX_QUEUED_BYTES + big.len(), "{got_bytes}");
    };
    assert!(matches!(outcome, ClientError::Transport(_)), "{outcome:?}");
}
