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
use mentischat::client::{stream, ClientError, ClientStream, Daemon};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;

/// How the stand-in daemon answers an `ack` frame.
#[derive(Clone)]
enum Answer {
    /// Reply `acked` with the frame's `ref` only after the gate is released.
    AfterRelease(Arc<Notify>),
    /// Reply `acked` at once, with the `warning` a daemon sets when its
    /// journal could not commit the acknowledgement.
    Warn,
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
    stand_in_script(vec![(None, answer)]).await
}

/// A daemon that serves one connection per script entry, in order. Each
/// connection first sends its `hello` frame, if it has one (a daemon that
/// predates capabilities sends none), then pushes message 1 and answers
/// `ack` frames as the entry says. All `ack` frames, from every connection,
/// arrive on the returned channel.
async fn stand_in_script(
    script: Vec<(Option<Value>, Answer)>,
) -> (SocketAddr, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for (hello, answer) in script {
            let (tcp, _) = listener.accept().await.unwrap();
            let seen_tx = seen_tx.clone();
            tokio::spawn(serve_one(tcp, hello, answer, seen_tx));
        }
    });
    (addr, seen_rx)
}

async fn serve_one(
    tcp: tokio::net::TcpStream,
    hello: Option<Value>,
    answer: Answer,
    seen_tx: mpsc::UnboundedSender<Value>,
) {
    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    if let Some(hello) = hello {
        ws.send(Message::Text(hello.to_string().into()))
            .await
            .unwrap();
    }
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
            (Answer::Warn, Some(r)) => {
                json!({"type": "acked", "ref": r, "upTo": ack["upTo"].to_string(),
                    "warning": "ack_not_committed: test"})
            }
            (Answer::Refuse, Some(r)) => {
                json!({"type": "error", "ref": r, "error": "shutting_down"})
            }
            (Answer::Hang, _) => return,
            _ => continue,
        };
        if ws
            .send(Message::Text(reply.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
    }
}

/// A `hello` frame announcing `caps`.
fn hello(caps: Value) -> Option<Value> {
    Some(json!({"type": "hello", "capabilities": caps}))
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

/// Connect, take message 1 (so any `hello` has been read), then freeze the
/// clock so a receipt timeout elapses without real waiting.
async fn connected_paused(addr: SocketAddr) -> ClientStream {
    let stream = connected_with_mail(addr).await;
    tokio::time::pause();
    stream
}

/// Whether the next ack frame the daemon saw carried a `ref` (the client
/// waited on it) rather than being plain.
async fn next_ack_waited(seen: &mut mpsc::UnboundedReceiver<Value>) -> bool {
    let frame = seen.recv().await.unwrap();
    assert_eq!(frame["type"], "ack", "{frame}");
    frame.get("ref").is_some()
}

/// A daemon that said nothing about capabilities and never answers (one that
/// predates `acked`) is waited on once, then acks go out plain for a bounded
/// burst, and the client waits again after it: no permanent downgrade.
#[tokio::test]
async fn a_silent_daemon_is_given_a_bounded_legacy_fallback_then_probed_again() {
    let (addr, mut seen) = stand_in(Answer::Never).await;
    let mut stream = connected_paused(addr).await;

    stream.ack_confirmed(1).await.unwrap();
    assert!(
        next_ack_waited(&mut seen).await,
        "the first ack is waited on"
    );

    // Plain acks coalesce into the newest `upTo` (#42), and one that repeats
    // an id already sent is not sent again, so each plain ack names a new id,
    // as a real stream's acks do.
    for n in 0..stream::LEGACY_ACK_BURST {
        let mut plain = Box::pin(stream.ack_confirmed(2 + u64::from(n)));
        let done = poll_once(&mut plain).await;
        assert!(
            matches!(done, Some(Ok(()))),
            "plain ack {n} returns at once"
        );
        drop(plain);
        assert!(
            !next_ack_waited(&mut seen).await,
            "plain ack {n} has no ref"
        );
    }

    stream.ack_confirmed(100).await.unwrap();
    assert!(
        next_ack_waited(&mut seen).await,
        "after the burst the client waits for a receipt again"
    );
}

/// A silent daemon that does answer is learned from the reply: every later
/// ack waits, and a timeout after that is an unknown outcome.
#[tokio::test]
async fn a_receipt_from_a_daemon_that_never_announced_it_turns_waiting_on() {
    let gate = Arc::new(Notify::new());
    let (addr, mut seen) = stand_in(Answer::AfterRelease(gate.clone())).await;
    let mut stream = connected_with_mail(addr).await;

    gate.notify_one();
    stream.ack_confirmed(1).await.unwrap();
    assert!(next_ack_waited(&mut seen).await);

    tokio::time::pause();
    let late = stream.ack_confirmed(1).await;
    assert!(
        matches!(late, Err(ClientError::AckUnconfirmed { up_to: 1 })),
        "{late:?}"
    );
    assert!(next_ack_waited(&mut seen).await, "still waiting, not plain");
}

/// A daemon that announced receipts and is slow: the ack that timed out is an
/// unknown outcome, not a refusal and not a downgrade. Its receipt arriving
/// late is ignored, and the next ack waits for, and gets, its own receipt.
#[tokio::test]
async fn a_slow_and_late_receipt_is_unknown_outcome_without_downgrade() {
    let gate = Arc::new(Notify::new());
    let (addr, mut seen) = stand_in_script(vec![(
        hello(json!(["ack_receipts"])),
        Answer::AfterRelease(gate.clone()),
    )])
    .await;
    let mut stream = connected_paused(addr).await;

    let first = stream.ack_confirmed(1).await;
    assert!(
        matches!(first, Err(ClientError::AckUnconfirmed { up_to: 1 })),
        "a timeout is an unknown outcome, not a daemon error: {first:?}"
    );
    assert!(next_ack_waited(&mut seen).await);

    // From here replies travel over real loopback, so the clock must run:
    // a paused clock auto-advances while the runtime waits on that I/O and
    // would fire the receipt timeout before the reply arrives.
    tokio::time::resume();
    // The receipt for the first ack lands now, after its caller gave up.
    gate.notify_one();
    let mut second = Box::pin(stream.ack_confirmed(2));
    assert!(poll_once(&mut second).await.is_none(), "waits, not plain");
    assert!(
        next_ack_waited(&mut seen).await,
        "the second ack carries a ref"
    );
    assert!(
        poll_once(&mut second).await.is_none(),
        "the first ack's late receipt does not complete the second"
    );
    gate.notify_one();
    second.await.unwrap();
}

/// A well-formed capability list without `ack_receipts` means acks go out
/// plain from the start, with no probe and no wait.
#[tokio::test]
async fn a_daemon_that_announces_no_receipts_gets_plain_acks() {
    let (addr, mut seen) =
        stand_in_script(vec![(hello(json!(["future_thing"])), Answer::Never)]).await;
    let mut stream = connected_paused(addr).await;

    // Each ack names a new id: a repeated one is not sent again (#42).
    for up_to in 1..=3 {
        let mut ack = Box::pin(stream.ack_confirmed(up_to));
        assert!(matches!(poll_once(&mut ack).await, Some(Ok(()))));
        drop(ack);
        assert!(!next_ack_waited(&mut seen).await);
    }
}

/// A malformed `hello` is ignored: the daemon's abilities stay unknown, so
/// the client probes as it does for a silent daemon (and does not panic or
/// believe the frame).
#[tokio::test]
async fn malformed_capabilities_are_ignored() {
    let hellos = vec![
        hello(json!("ack_receipts")),
        hello(json!(7)),
        hello(json!(null)),
        hello(json!({"ack_receipts": true})),
        // No `capabilities` field at all.
        Some(json!({"type": "hello"})),
    ];
    // Every stream reads its mail before the clock is frozen, once.
    let mut open = Vec::new();
    for bad in hellos {
        let (addr, seen) = stand_in_script(vec![(bad.clone(), Answer::Never)]).await;
        open.push((connected_with_mail(addr).await, seen, bad));
    }
    tokio::time::pause();
    for (mut stream, mut seen, bad) in open {
        stream.ack_confirmed(1).await.unwrap();
        assert!(
            next_ack_waited(&mut seen).await,
            "{bad:?} must leave the daemon unknown, so the ack is probed"
        );
    }
}

/// Non-string entries in an otherwise well-formed list are skipped, so a
/// listed `ack_receipts` still counts.
#[tokio::test]
async fn non_string_capability_entries_are_skipped() {
    let (addr, mut seen) = stand_in_script(vec![(
        hello(json!([1, null, "ack_receipts"])),
        Answer::Never,
    )])
    .await;
    let mut stream = connected_paused(addr).await;
    let outcome = stream.ack_confirmed(1).await;
    assert!(
        matches!(outcome, Err(ClientError::AckUnconfirmed { .. })),
        "{outcome:?}"
    );
    assert!(next_ack_waited(&mut seen).await);
}

/// What was learned on one connection does not carry to the next: a stream
/// that fell back to plain acks against an old daemon negotiates afresh after
/// a reconnect and waits on a daemon that now announces receipts.
#[tokio::test]
async fn a_reconnect_negotiates_again() {
    let gate = Arc::new(Notify::new());
    let (addr, mut seen) = stand_in_script(vec![
        (None, Answer::Never),
        (
            hello(json!(["ack_receipts"])),
            Answer::AfterRelease(gate.clone()),
        ),
    ])
    .await;
    // Both connections read their mail before the clock is frozen.
    let mut old = connected_with_mail(addr).await;
    let mut fresh = connected_with_mail(addr).await;
    tokio::time::pause();
    old.ack_confirmed(1).await.unwrap();
    assert!(next_ack_waited(&mut seen).await);
    let mut plain = Box::pin(old.ack_confirmed(1));
    assert!(matches!(poll_once(&mut plain).await, Some(Ok(()))));
    drop(plain);
    assert!(
        !next_ack_waited(&mut seen).await,
        "fallen back on the old daemon"
    );
    drop(old);

    // The ack's frame and reply cross real loopback. Once the ack has armed its
    // receipt timeout, a paused clock would auto-advance past it while the
    // runtime waits for that I/O, so the clock runs before the ack is polled.
    tokio::time::resume();
    let mut ack = Box::pin(fresh.ack_confirmed(1));
    assert!(poll_once(&mut ack).await.is_none());
    assert!(next_ack_waited(&mut seen).await, "the new connection waits");
    gate.notify_one();
    ack.await.unwrap();
}

/// A refusal stays a daemon error and a timeout on an announcing daemon stays
/// an unknown outcome: callers can tell them apart.
#[tokio::test]
async fn a_refusal_is_not_an_unknown_outcome() {
    let (addr, _seen) =
        stand_in_script(vec![(hello(json!(["ack_receipts"])), Answer::Refuse)]).await;
    let mut stream = connected_with_mail(addr).await;
    let refused = stream.ack_confirmed(1).await;
    assert!(
        matches!(&refused, Err(ClientError::Daemon { code, .. }) if code == "shutting_down"),
        "{refused:?}"
    );
    assert!(!matches!(refused, Err(ClientError::AckUnconfirmed { .. })));
}

/// Against the real daemon the client asks for capabilities, is told
/// `ack_receipts`, and `ack_confirmed` returns only once the mail is read.
#[tokio::test]
async fn a_real_daemon_and_client_negotiate_receipts() {
    use mentischat::bus::Bus;
    use mentischat::names::AgentName;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    let blue = AgentName::parse("Blue").unwrap();
    let red = AgentName::parse("Red").unwrap();
    bus.register(&blue).await.unwrap();
    bus.register(&red).await.unwrap();
    bus.send(&red, &blue, "hi".into()).await.unwrap();

    let mut stream = ClientStream::connect(&Daemon::new(addr), "Blue")
        .await
        .unwrap();
    let batch = stream.pull(10, Duration::from_secs(5)).await.unwrap();
    stream.ack_confirmed(batch.max_id.unwrap()).await.unwrap();
    let sent = bus.history(&red, None, None).await.unwrap();
    assert!(
        sent.messages[0].read_at.is_some(),
        "read by the time ack_confirmed returns"
    );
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

/// An `acked` receipt with a `warning` still confirms the ack, and the
/// warning is kept for the reader until taken once.
#[tokio::test]
async fn an_acked_warning_is_kept_for_the_reader_and_taken_once() {
    let (addr, _seen) = stand_in(Answer::Warn).await;
    let mut stream = connected_with_mail(addr).await;
    assert_eq!(stream.take_ack_warning(), None);
    stream.ack_confirmed(1).await.unwrap();
    let warning = stream.take_ack_warning().expect("the daemon's warning");
    assert!(warning.starts_with("ack_not_committed"), "{warning}");
    assert_eq!(stream.take_ack_warning(), None, "taken once");
}
