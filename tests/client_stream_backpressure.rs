//! `ClientStream` under backpressure (#42): every queue it owns is bounded by
//! count and bytes, acks always make progress, a cancelled request leaves no
//! waiter behind, and an overload ends the stream loudly instead of dropping
//! mail.
#![cfg(feature = "e2e")]

use std::collections::BTreeSet;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{FutureExt, SinkExt, StreamExt};
use mentischat::bus::Bus;
use mentischat::client::stream::{
    MAX_OUTBOUND_BYTES, MAX_OUTBOUND_FRAMES, MAX_OUTSTANDING_REQUESTS, MAX_QUEUED_BYTES,
    MAX_QUEUED_MESSAGES,
};
use mentischat::client::{ClientError, ClientStream, Daemon};
use mentischat::names::AgentName;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

/// What the stand-in daemon does after the handshake.
enum Script {
    /// Push these frames, then read frames into the channel until closed.
    Push(Vec<Value>),
    /// Read nothing until released, then forward every frame seen.
    DeafUntil(oneshot::Receiver<()>),
    /// Read frames into the channel and never answer.
    Silent,
    /// Push these frames, then read nothing until released.
    PushThenDeaf(Vec<Value>, oneshot::Receiver<()>),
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
            Script::PushThenDeaf(frames, gate) => {
                for f in frames {
                    if ws.send(Message::Text(f.to_string().into())).await.is_err() {
                        break;
                    }
                }
                let _ = gate.await;
            }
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
    connect_as(addr, "Blue").await
}

async fn connect_as(addr: SocketAddr, agent: &str) -> ClientStream {
    ClientStream::connect(&Daemon::new(addr), agent)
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

/// Poll `fut` once and leak it: its reply slot stays registered, as if the
/// caller had forgotten the future. The stream's own `&mut` API cannot have two
/// requests waiting at once any other way.
async fn leak_one_poll<F: Future>(fut: F) {
    let mut boxed = Box::pin(fut);
    std::future::poll_fn(|cx| {
        let _ = boxed.as_mut().poll(cx);
        std::task::Poll::Ready(())
    })
    .await;
    std::mem::forget(boxed);
}

fn is_overloaded(err: &ClientError) -> bool {
    matches!(err, ClientError::Transport(m) if m.starts_with("overloaded:"))
}

/// The 65th request is refused at once as overloaded (nothing queued), however
/// the first 64 got to be waiting. The public `&mut self` API serializes
/// requests, so the waiters are made by polling a request once and leaking it;
/// the cap is the backstop for that.
#[tokio::test]
async fn the_outstanding_request_cap_refuses_the_next_request() {
    let (addr, mut seen) = stand_in(Script::Silent).await;
    let mut stream = connect(addr).await;
    for _ in 0..MAX_OUTSTANDING_REQUESTS {
        leak_one_poll(stream.request(json!({"type": "ping_me"}))).await;
    }
    assert_eq!(stream.outstanding_requests(), MAX_OUTSTANDING_REQUESTS);
    let err = stream
        .request(json!({"type": "one_more"}))
        .await
        .unwrap_err();
    assert!(is_overloaded(&err), "{err:?}");
    assert!(
        matches!(&err, ClientError::Transport(m) if m.contains("outstanding")),
        "{err:?}"
    );
    assert_eq!(stream.outstanding_requests(), MAX_OUTSTANDING_REQUESTS);
    assert!(stream.is_alive());
    // The refused frame was never written; the 64 admitted ones were.
    let mut types = Vec::new();
    for _ in 0..MAX_OUTSTANDING_REQUESTS {
        let f = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("an admitted frame reaches the daemon")
            .unwrap();
        types.push(f["type"].as_str().unwrap().to_string());
    }
    assert!(types.iter().all(|t| t == "ping_me"), "{types:?}");
    assert!(seen.try_recv().is_err(), "the refused frame was written");
    // Closing fails every leaked waiter: nothing is left registered.
    stream.ack(1).unwrap();
}

/// Fill a deaf daemon's socket buffers, then the outbound queue: sends whose
/// callers gave up (cancelled) keep their frame queued, so the frame cap is
/// reachable without 256 concurrent requests. Returns how many frames were
/// accepted before the refusal and that refusal.
async fn flood_cancelled(stream: &mut ClientStream, pad: &str) -> (usize, ClientError) {
    let mut accepted = 0usize;
    loop {
        assert!(accepted < 2_000_000, "the outbound queue never filled");
        let frame = json!({"type": "send", "to": "x", "body": pad});
        // Let the writer run, so the socket buffers fill before the queue does.
        tokio::task::yield_now().await;
        match stream.request(frame).now_or_never() {
            // Polled once: enqueued, now waiting for a reply that never comes;
            // dropping the future is the cancellation.
            None => accepted += 1,
            Some(Err(e)) => return (accepted, e),
            Some(Ok(v)) => panic!("a deaf daemon answered {v}"),
        }
    }
}

/// With the daemon not reading, cancelled requests pile up behind the socket
/// until `MAX_OUTBOUND_FRAMES` frames wait; the next is refused as overloaded,
/// acks still coalesce, and once the daemon reads again every accepted frame
/// arrives: none is dropped silently.
#[tokio::test]
async fn the_outbound_frame_cap_refuses_the_next_frame_and_drops_none() {
    let (release, gate) = oneshot::channel();
    let (addr, mut seen) = stand_in(Script::DeafUntil(gate)).await;
    let mut stream = connect(addr).await;
    let pad = "p".repeat(4096);
    let (accepted, err) = flood_cancelled(&mut stream, &pad).await;
    assert!(is_overloaded(&err), "{err:?}");
    assert!(
        matches!(&err, ClientError::Transport(m) if m.contains("outbound queue is full")),
        "the frame cap, not the byte budget, ended it: {err:?}"
    );
    assert!(accepted >= MAX_OUTBOUND_FRAMES, "{accepted} accepted");
    assert_eq!(stream.outstanding_requests(), 0, "cancelled: no waiter");
    assert!(stream.is_alive());
    stream.ack(7).unwrap();
    let _ = release.send(());
    let mut frames = 0usize;
    let mut acked = false;
    while frames < accepted || !acked {
        let f = tokio::time::timeout(Duration::from_secs(10), seen.recv())
            .await
            .expect("every accepted frame reaches the daemon")
            .unwrap();
        match f["type"].as_str() {
            Some("send") => frames += 1,
            Some("ack") => acked = f["upTo"] == 7,
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert_eq!(frames, accepted);
}

/// A byte-exact relay between a client and the daemon that the test can pause
/// (stop reading the client's side, so the client's writer stalls) and cut.
struct Relay {
    addr: SocketAddr,
    pause: watch::Sender<bool>,
    cut: watch::Sender<u64>,
    parked: Arc<AtomicBool>,
}

impl Relay {
    async fn start(daemon: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (pause, pause_rx) = watch::channel(false);
        let (cut, cut_rx) = watch::channel(0u64);
        let parked = Arc::new(AtomicBool::new(false));
        let flag = parked.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = TcpStream::connect(daemon).await else {
                    continue;
                };
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                let mut up_cut = cut_rx.clone();
                let mut down_cut = cut_rx.clone();
                up_cut.mark_unchanged();
                down_cut.mark_unchanged();
                tokio::spawn(pump(cr, sw, Some((pause_rx.clone(), flag.clone())), up_cut));
                tokio::spawn(pump(sr, cw, None, down_cut));
            }
        });
        Self {
            addr,
            pause,
            cut,
            parked,
        }
    }

    /// Stop forwarding client frames and wait until the relay has stopped
    /// reading, so nothing sent afterwards can slip through.
    async fn pause(&self) {
        self.parked.store(false, Ordering::SeqCst);
        self.pause.send_replace(true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.parked.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the relay never parked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn resume(&self) {
        self.pause.send_replace(false);
    }

    /// Close every connection the relay holds now.
    fn cut(&self) {
        self.cut.send_modify(|n| *n += 1);
    }
}

async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    gate: Option<(watch::Receiver<bool>, Arc<AtomicBool>)>,
    mut cut: watch::Receiver<u64>,
) {
    let mut buf = vec![0u8; 16 * 1024];
    let mut gate = gate;
    loop {
        if let Some((pause, parked)) = gate.as_mut() {
            while *pause.borrow() {
                parked.store(true, Ordering::SeqCst);
                tokio::select! {
                    _ = pause.changed() => {}
                    _ = cut.changed() => return,
                }
            }
        }
        let n = tokio::select! {
            n = from.read(&mut buf) => n,
            _ = cut.changed() => return,
            _ = async {
                match gate.as_mut() {
                    Some((pause, _)) => { let _ = pause.changed().await; }
                    None => std::future::pending::<()>().await,
                }
            } => continue,
        };
        match n {
            Ok(n) if n > 0 => {
                if to.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
            _ => return,
        }
    }
}

fn name(s: &str) -> AgentName {
    AgentName::parse(s).unwrap()
}

/// A pushed message's id: a string from the real daemon, a number from the
/// stand-in.
fn id_of(m: &Value) -> u64 {
    m["id"]
        .as_u64()
        .or_else(|| m["id"].as_str().and_then(|s| s.parse().ok()))
        .expect("a message id")
}

/// Pull from `stream` until `want` messages arrived (a deadline, not a count
/// of rounds) and return their ids and highest id.
async fn take(stream: &mut ClientStream, want: usize) -> (Vec<u64>, u64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ids = Vec::new();
    let mut max = 0;
    while ids.len() < want {
        assert!(Instant::now() < deadline, "only {} of {want}", ids.len());
        let batch = stream
            .pull(want - ids.len(), Duration::from_millis(200))
            .await
            .unwrap();
        ids.extend(batch.messages.iter().map(id_of));
        max = max.max(batch.max_id.unwrap_or(0));
    }
    (ids, max)
}

/// Overload a stream against a real bus, reconnect, and account for every
/// message. 300 messages queue for Bob; the first 100 are pulled and
/// acknowledged with a receipt. The link then stalls: the next 200 reach the
/// caller but their ack never leaves, and the outbound queue is driven to its
/// cap and refuses. After the link is cut, a new stream gets exactly those 200
/// again (they were never acknowledged, so the bus still owns them) and none
/// of the first 100; the bus ends with an empty inbox; and a request waiting
/// when the link is cut fails at once and leaves no waiter behind.
#[tokio::test]
async fn an_overloaded_stream_reconnects_and_every_message_arrives_once() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
    for who in ["alice", "bob"] {
        bus.register(&name(who)).await.unwrap();
    }
    const TOTAL: usize = 300;
    for i in 0..TOTAL {
        bus.send(&name("alice"), &name("bob"), format!("m{i}"))
            .await
            .unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_addr = listener.local_addr().unwrap();
    let router = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    let relay = Relay::start(daemon_addr).await;

    // Stage 1: 100 acknowledged with a receipt, then the link stalls.
    let mut first = connect_as(relay.addr, "bob").await;
    let (confirmed, max) = take(&mut first, 100).await;
    first
        .ack_confirmed(max)
        .await
        .expect("receipt for the first 100");
    relay.pause().await;
    let (unacked, max) = take(&mut first, TOTAL - 100).await;
    first.ack(max).unwrap();
    let pad = "p".repeat(4096);
    let (accepted, err) = flood_cancelled(&mut first, &pad).await;
    assert!(is_overloaded(&err), "{err:?}");
    assert!(accepted >= MAX_OUTBOUND_FRAMES, "{accepted} accepted");
    assert_eq!(first.outstanding_requests(), 0);
    assert!(
        first.is_alive(),
        "an overload refuses requests, not the stream"
    );
    first.ack(max).unwrap();

    // Stage 2: the link is cut. The stalled ack never reached the bus.
    relay.cut();
    let deadline = Instant::now() + Duration::from_secs(10);
    while first.is_alive() {
        assert!(Instant::now() < deadline, "the cut never closed the stream");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(first.outstanding_requests(), 0);
    assert!(first.request(json!({"type": "x"})).await.is_err());
    relay.resume();

    // Stage 3: a new stream gets the 200 again, once each, and not the 100.
    let mut second = connect_as(relay.addr, "bob").await;
    let (again, max) = take(&mut second, unacked.len()).await;
    let got: BTreeSet<u64> = again.iter().copied().collect();
    assert_eq!(got.len(), again.len(), "a message came twice: {again:?}");
    assert_eq!(got, unacked.iter().copied().collect::<BTreeSet<_>>());
    assert!(confirmed.iter().all(|id| !got.contains(id)));
    second
        .ack_confirmed(max)
        .await
        .expect("receipt for the rest");
    let all: BTreeSet<u64> = confirmed.iter().chain(&again).copied().collect();
    assert_eq!(all.len(), TOTAL, "every message arrived");

    // A request waiting when the link is cut fails at once, leaving no waiter.
    let cut_soon = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        relay.cut();
        std::future::pending::<()>().await
    };
    let started = Instant::now();
    let outcome = tokio::select! {
        r = second.request(json!({"type": "send", "to": "nobody", "body": "x"})) => r,
        _ = cut_soon => unreachable!("never completes"),
    };
    assert!(outcome.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "waited for the timeout"
    );
    assert_eq!(second.outstanding_requests(), 0);

    // The bus has nothing left for Bob.
    let page = bus.check_inbox(&name("bob"), 0).await.unwrap();
    assert!(page.messages.is_empty(), "{} left", page.messages.len());
}

/// Peak memory, latency and throughput of one stream with a stalled reader and,
/// separately, a stalled writer. Printed as `MEASURE ...` lines, not asserted
/// beyond the bounds. Run by hand on a quiet machine:
/// `cargo test --release --features e2e --test client_stream_backpressure stalled_stream_measurements -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: prints figures, run by hand"]
async fn stalled_stream_measurements() {
    // Stalled reader: the caller never pulls while the daemon floods.
    let body = "z".repeat(1024);
    let frames: Vec<Value> = (0..(MAX_QUEUED_MESSAGES as u64 * 2))
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": body}]}))
        .collect();
    let (addr, _seen) = stand_in(Script::Push(frames)).await;
    // The frames above live in this process too, so measure from here.
    let rss0 = rss_kib();
    let t = Instant::now();
    let stream = connect(addr).await;
    while stream.is_alive() {
        assert!(t.elapsed() < Duration::from_secs(30), "never overloaded");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let closed_after = t.elapsed();
    let rss_reader = rss_kib();
    eprintln!(
        "MEASURE stalled_reader: closed with client_overloaded after {closed_after:?} \
         (bound {MAX_QUEUED_MESSAGES} msgs / {MAX_QUEUED_BYTES} bytes, 1 KiB bodies), \
         rss {rss0} -> {rss_reader} KiB (+{} KiB)",
        rss_reader.saturating_sub(rss0)
    );
    drop(stream);

    // Stalled writer: the daemon pushes 500 messages and reads nothing.
    let rss1 = rss_kib();
    let pushed: Vec<Value> = (0..500u64)
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": "m"}]}))
        .collect();
    let (release, gate) = oneshot::channel();
    let (addr, _seen) = stand_in(Script::PushThenDeaf(pushed, gate)).await;
    let mut stream = connect(addr).await;
    let pad = "p".repeat(4096);
    let t = Instant::now();
    let (accepted, err) = flood_cancelled(&mut stream, &pad).await;
    let fill = t.elapsed();
    let rss_writer = rss_kib();
    let (mut refusals, mut admitted) = (Vec::new(), 0usize);
    for _ in 0..1000 {
        let t = Instant::now();
        let r = stream
            .request(json!({"type": "send", "body": pad}))
            .now_or_never();
        let spent = t.elapsed();
        match r {
            // Refused at once: the queue was full.
            Some(Err(e)) => {
                assert!(is_overloaded(&e), "{e:?}");
                refusals.push(spent);
            }
            // The socket took a frame meanwhile, so this one queued.
            None => admitted += 1,
            Some(Ok(v)) => panic!("a deaf daemon answered {v}"),
        }
        tokio::task::yield_now().await;
    }
    assert!(!refusals.is_empty(), "never refused");
    refusals.sort();
    let t = Instant::now();
    let (_, _) = take(&mut stream, 500).await;
    let pull_while_stalled = t.elapsed();
    eprintln!(
        "MEASURE stalled_writer: {accepted} frames of 4 KiB accepted in {fill:?} \
         ({:.0} frames/s) until `{err:?}`; after the fill, of 1000 more requests {admitted} queued and {} were refused at once (refusal latency p50={:?} max={:?}); \
         500 pushed messages still pulled in {pull_while_stalled:?} while the writer was stalled; \
         rss {rss1} -> {rss_writer} KiB (+{} KiB)",
        accepted as f64 / fill.as_secs_f64(),
        refusals.len(),
        refusals[refusals.len() / 2],
        refusals[refusals.len() - 1],
        rss_writer.saturating_sub(rss1)
    );
    let _ = release.send(());

    // Throughput with nothing stalled: 2000 pushed messages pulled and acked.
    let frames: Vec<Value> = (0..2000u64)
        .map(|i| json!({"type": "messages", "messages": [{"id": i + 1, "body": "m"}]}))
        .collect();
    let (addr, _seen) = stand_in(Script::Push(frames)).await;
    let t = Instant::now();
    let mut stream = connect(addr).await;
    let (_, max) = take(&mut stream, 2000).await;
    stream.ack(max).unwrap();
    let took = t.elapsed();
    eprintln!(
        "MEASURE unstalled: 2000 messages pulled in {took:?} ({:.0} msg/s)",
        2000.0 / took.as_secs_f64()
    );
}

/// This process's resident set in KiB, from `ps`.
fn rss_kib() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}
