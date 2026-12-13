//! `ClientStream::ack_confirmed` against a stand-in daemon whose `acked`
//! replies the test controls: it waits for the reply, falls back to plain acks
//! when the daemon never sends one, and reports a refused or lost ack.
#![cfg(feature = "e2e")]

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mentischat::client::{ClientError, ClientStream, Daemon};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;

/// How the stand-in daemon answers an `ack` frame.
#[derive(Clone)]
enum Answer {
    /// Reply `acked` with the frame's `ref` only after the gate is released.
    AfterRelease(Arc<Notify>),
    /// Never reply, like a daemon that predates `acked`.
    Never,
    /// Reply with an `error` frame carrying the `ref`.
    Refuse,
    /// Drop the connection.
    Hang,
}

/// A one-connection daemon that pushes message 1, then answers each `ack` as
/// told. The returned channel yields every `ack` frame it receives.
async fn stand_in(answer: Answer) -> (SocketAddr, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let push = json!({"type": "messages", "messages": [{"id": "1", "body": "hi"}]});
        ws.send(Message::Text(push.to_string().into()))
            .await
            .unwrap();
        while let Some(Ok(frame)) = ws.next().await {
            let Message::Text(text) = frame else { continue };
            let ack: Value = serde_json::from_str(text.as_str()).unwrap();
            let _ = seen_tx.send(ack.clone());
            let reference = ack.get("ref").cloned();
            let reply = match (&answer, reference) {
                (Answer::AfterRelease(gate), Some(r)) => {
                    gate.notified().await;
                    json!({"type": "acked", "ref": r, "upTo": ack["upTo"].to_string()})
                }
                (Answer::Refuse, Some(r)) => {
                    json!({"type": "error", "ref": r, "error": "shutting_down"})
                }
                (Answer::Hang, _) => return,
                _ => continue,
            };
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
    });
    (addr, seen_rx)
}

/// Connect and take message 1, as `check_inbox` does before it acks.
async fn connected_with_mail(addr: SocketAddr) -> ClientStream {
    let mut stream = ClientStream::connect(&Daemon::new(addr), "Blue")
        .await
        .unwrap();
    let batch = stream.pull(10, Duration::from_secs(5)).await.unwrap();
    assert_eq!(batch.max_id, Some(1));
    stream
}

/// Poll `future` once: its output if it was already done, `None` if pending.
async fn poll_once<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *future).poll(cx) {
        Poll::Ready(out) => Poll::Ready(Some(out)),
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

/// The ack is held back until the daemon's `acked` reply arrives: once the
/// daemon has the frame, the call is still waiting, and it ends when the reply
/// is released. A second ack waits the same way.
#[tokio::test]
async fn an_ack_waits_for_the_daemons_acked_reply() {
    let gate = Arc::new(Notify::new());
    let (addr, mut seen) = stand_in(Answer::AfterRelease(gate.clone())).await;
    let mut stream = connected_with_mail(addr).await;

    for round in 0..2 {
        let mut ack = Box::pin(stream.ack_confirmed(1));
        // The first poll sends the frame; the daemon then holds its reply.
        assert!(poll_once(&mut ack).await.is_none());
        let frame = seen.recv().await.unwrap();
        assert_eq!(frame["type"], "ack");
        assert!(frame.get("ref").is_some(), "round {round}: {frame}");
        assert!(
            poll_once(&mut ack).await.is_none(),
            "round {round}: returned before acked"
        );
        gate.notify_one();
        ack.await.unwrap();
    }
}

/// A daemon that never answers is waited on once: the first ack gives up after
/// the receipt timeout, and every later ack goes out plain and returns at once.
#[tokio::test(start_paused = true)]
async fn a_daemon_that_never_sends_acked_is_waited_on_once() {
    // No mail is read here: with the clock paused a `pull` would give up on
    // its wait before the push arrived.
    let (addr, mut seen) = stand_in(Answer::Never).await;
    let mut stream = ClientStream::connect(&Daemon::new(addr), "Blue")
        .await
        .unwrap();

    stream.ack_confirmed(1).await.unwrap();
    let first = seen.recv().await.unwrap();
    assert!(first.get("ref").is_some(), "{first}");

    let mut second = Box::pin(stream.ack_confirmed(1));
    let done = poll_once(&mut second).await;
    assert!(
        matches!(done, Some(Ok(()))),
        "the second ack does not wait: {done:?}"
    );
    let plain = seen.recv().await.unwrap();
    assert_eq!(plain, json!({"type": "ack", "upTo": 1}));
}

/// An ack the daemon refuses is a daemon error carrying its code, and one on a
/// connection the daemon drops is a transport error.
#[tokio::test]
async fn a_refused_or_lost_ack_is_reported() {
    let (addr, _seen) = stand_in(Answer::Refuse).await;
    let mut stream = connected_with_mail(addr).await;
    match stream.ack_confirmed(1).await {
        Err(ClientError::Daemon { code, .. }) => assert_eq!(code, "shutting_down"),
        other => panic!("expected a daemon error, got {other:?}"),
    }

    let (addr, _seen) = stand_in(Answer::Hang).await;
    let mut stream = connected_with_mail(addr).await;
    let lost = stream.ack_confirmed(1).await;
    assert!(matches!(lost, Err(ClientError::Transport(_))), "{lost:?}");
}
