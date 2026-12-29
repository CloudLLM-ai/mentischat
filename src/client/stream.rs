//! Persistent full-duplex WebSocket client for `/ws?agent=NAME`.
//!
//! Powers both:
//! - `mentischat client stream` (newline-delimited JSON on stdin/stdout,
//!   signing every write and verifying/decrypting every pushed message with
//!   zero polling overhead), and
//! - [`super::proxy`], backing `mentischat client run` with a live `/ws`
//!   connection so sends and receives stay on one low-latency socket.
//!
//! Against a daemon on this machine the stream goes over its local Unix
//! socket when there is one (see [`crate::local`]), and then asks for the
//! shared ring (see [`crate::ring`]): pushed messages arrive as references
//! that the reader task reads straight from the ring file. A record that
//! cannot be read (the ring went round before it was read) ends the stream
//! with `ring_stale`, unacknowledged, and the streams opened in the next
//! [`RING_RETRY_AFTER`] do not ask for the ring, so the daemon sends those
//! messages again inline.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{mpsc, oneshot, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;

use super::commands::{self, Parsed, RoomCommand};
use super::{Client, ClientError, Daemon, UpdatePolicy};
use crate::signed::{Binding, Envelope};

/// Maximum time to wait for a single send receipt over an open `/ws` socket.
const RPC_TIMEOUT: Duration = Duration::from_secs(15);
/// How long [`ClientStream::ack_confirmed`] waits for the daemon's `acked`
/// reply. For a daemon that announced receipts a timeout is an unknown
/// outcome ([`ClientError::AckUnconfirmed`]); for one that said nothing it
/// is read as "this daemon predates `acked`" for a while.
const ACK_RECEIPT_TIMEOUT: Duration = Duration::from_secs(2);
/// How many acks go out plain, without waiting, after a daemon that said
/// nothing about capabilities did not answer a waited-on one. Then the next
/// ack waits again, so a daemon that was only slow earns its receipts back.
pub const LEGACY_ACK_BURST: u32 = 16;
/// The capabilities this client asks the daemon to announce (`/ws?caps=`).
const WANTED_CAPS: &str = crate::ws::CAP_ACK_RECEIPTS;
/// [`WANTED_CAPS`] and the shared ring, for a stream to a local daemon.
const WANTED_CAPS_WITH_RING: &str = "ack_receipts,shared_ring";
/// How long after a ring record could not be read new streams take their
/// messages inline instead.
pub const RING_RETRY_AFTER: Duration = Duration::from_secs(60);
/// The close reason of a stream that could not read a shared ring record.
pub const RING_STALE_REASON: &str = "ring_stale";

/// When (ms since the Unix epoch) streams may ask for the shared ring again
/// after one could not read it; 0 when they may now.
static RING_RETRY_AT_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The capabilities a stream to `daemon` asks for: the shared ring too for a
/// local daemon, unless a ring record was unreadable in the last
/// [`RING_RETRY_AFTER`].
fn wanted_caps(daemon: &Daemon) -> &'static str {
    if daemon.socket_path().is_some() && now_ms() >= RING_RETRY_AT_MS.load(Ordering::Relaxed) {
        WANTED_CAPS_WITH_RING
    } else {
        WANTED_CAPS
    }
}

/// What a stream has learned about ack receipts: nothing yet (an older
/// daemon never says), or what the daemon's `hello` announced.
const CAPS_UNKNOWN: u8 = 0;
const CAPS_ACK_RECEIPTS: u8 = 1;
const CAPS_NO_ACK_RECEIPTS: u8 = 2;
/// Micro-grace when draining an empty stream with `wait_ms == 0`, so a push
/// already in flight across loopback (including under loaded CI) arrives
/// before we report an empty inbox.
const ZERO_WAIT_GRACE: Duration = Duration::from_millis(40);
/// Short quiet window on `wait_ms == 0` pulls so a second back-to-back frame
/// held inside the daemon's 1 ms `/ws` coalescing window arrives in the same
/// page.
const COALESCE_SETTLE: Duration = Duration::from_millis(6);
/// How long [`StreamKeyCache`] trusts a cached key or room pin before
/// re-checking the daemon (so key rotations and room removals are noticed
/// promptly without a round-trip per message).
const KEY_CACHE_TTL: Duration = Duration::from_secs(60);
/// Upper bound on cached agents and rooms in [`StreamKeyCache`].
const MAX_CACHED_KEYS: usize = 4096;

/// The WebSocket close code the daemon uses when a newer stream for the same
/// agent replaces this one (see `ws::stop_reason`).
const REPLACED_CLOSE_CODE: u16 = 4000;

/// A plain TCP socket (`ws://`), a TLS-wrapped one (`wss://`), or the local
/// daemon's Unix socket.
pub(crate) enum Transport {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
    Unix(UnixStream),
}

impl Transport {
    /// `unix`, `tcp` or `tls`.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Plain(_) => "tcp",
            Self::Tls(_) => "tls",
            Self::Unix(_) => "unix",
        }
    }
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
            Self::Unix(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
            Self::Unix(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            Self::Unix(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
            Self::Unix(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// One pushed event from the daemon's `/ws` stream.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Raw pushed messages (direct and room) leased by the daemon.
    Messages(Vec<Value>),
    /// Count of room messages evicted before this stream could receive them.
    Skipped(u64),
    /// The socket closed (with optional close reason).
    Closed(Option<String>),
}

/// What has arrived on a [`ClientStream`] so far: how many messages the
/// daemon pushed, and who sent the newest and to which room. It changes as
/// mail lands, while nothing is reading the stream, so a proxy can tell its
/// harness that mail is waiting before the model next calls a tool
/// ([`ClientStream::arrivals`]).
///
/// # Examples
///
/// ```
/// use mentischat::client::Arrival;
///
/// let none = Arrival::default();
/// assert_eq!(none.count, 0);
/// assert!(none.from.is_none() && none.room.is_none());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arrival {
    /// Messages pushed on this stream since it opened, direct and room.
    pub count: u64,
    /// Sender of the newest one, as the daemon names it.
    pub from: Option<String>,
    /// Room of the newest one; `None` for a direct message.
    pub room: Option<String>,
}

/// One batch popped from a [`ClientStream`]'s local receive queue.
#[derive(Debug, Clone)]
pub struct PulledBatch {
    /// Raw messages popped (up to the requested limit).
    pub messages: Vec<Value>,
    /// Number of additional messages already buffered locally.
    pub remaining: usize,
    /// Room messages evicted before delivery, if any.
    pub skipped: u64,
    /// Highest message id in [`messages`](Self::messages), to pass to
    /// [`ClientStream::ack`].
    pub max_id: Option<u64>,
}

/// Most pushed messages a stream holds locally, in its event queue and its
/// pop queue together. The daemon leases at most
/// [`MAX_STREAM_IN_FLIGHT`](crate::bus::MAX_STREAM_IN_FLIGHT) unacknowledged
/// messages per stream, so a well-behaved daemon stays under half of this; a
/// stream that goes over it is closed with `client_overloaded`.
pub const MAX_QUEUED_MESSAGES: usize = 2 * crate::bus::MAX_STREAM_IN_FLIGHT;

/// Most pushed frame bytes a stream holds locally: twice the daemon's lease
/// window ([`MAX_STREAM_BYTES`](crate::bus::MAX_STREAM_BYTES)).
pub const MAX_QUEUED_BYTES: usize = 2 * crate::bus::MAX_STREAM_BYTES;

/// Most pushed events (one `messages` or `skipped` frame each) waiting in the
/// event queue.
pub const MAX_QUEUED_EVENTS: usize = 1024;

/// Most request frames waiting to be written to the socket.
pub const MAX_OUTBOUND_FRAMES: usize = 256;

/// Most bytes of request frames waiting to be written, and the largest single
/// request frame: a request over it is refused at once.
pub const MAX_OUTBOUND_BYTES: usize = 4 * 1024 * 1024;

/// Most requests waiting for a reply at once; one more is refused as
/// overloaded.
pub const MAX_OUTSTANDING_REQUESTS: usize = 64;

/// Control frames (pongs, confirmed acks, close) that may wait for the
/// writer. They have a lane of their own, so data never queues in front of
/// them.
const CONTROL_LANE: usize = 64;

/// One pushed event with what it holds against the queue bounds.
struct Queued {
    event: StreamEvent,
    msgs: usize,
    bytes: usize,
}

/// A pushed message waiting to be popped, with the bytes it is charged.
struct Held {
    msg: Value,
    bytes: usize,
}

/// State shared by a [`ClientStream`] and its two socket tasks.
struct Link {
    alive: AtomicBool,
    /// Set when the daemon closed the socket because a newer stream for the
    /// same agent replaced it (close code 4000).
    replaced: AtomicBool,
    /// What the daemon's `hello` (or an `acked` reply) said about receipts
    /// (`CAPS_*`); written by the reader task.
    ack_caps: AtomicU8,
    inflight: parking_lot::Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    queued_msgs: AtomicUsize,
    queued_bytes: AtomicUsize,
    /// Highest plain ack waiting for the writer: acks are cumulative, so the
    /// newest replaces every older one.
    ack_up_to: AtomicU64,
    ack_wake: Notify,
    out_bytes: Arc<Semaphore>,
    stop: watch::Sender<bool>,
    close_reason: parking_lot::Mutex<Option<String>>,
    /// `unix`, `tcp` or `tls`: what the socket runs over.
    transport: &'static str,
    /// The shared ring, once the daemon offered it and it opened.
    ring: std::sync::OnceLock<crate::ring::RingReader>,
    /// Messages read from the shared ring rather than received inline.
    ring_reads: AtomicU64,
    /// True once the daemon's first frame (its `hello`, when it sends one)
    /// has been handled, or the stream closed; see [`ClientStream::greeted`].
    greeted: watch::Sender<bool>,
    /// Messages pushed so far and the newest one's sender and room; see
    /// [`ClientStream::arrivals`].
    arrivals: watch::Sender<Arrival>,
}

impl Link {
    /// End the stream: no new requests, both tasks stop, every waiter fails.
    /// Idempotent; the first reason wins.
    fn close(&self, reason: Option<String>) {
        {
            let mut slot = self.close_reason.lock();
            if slot.is_none() {
                *slot = reason;
            }
        }
        self.alive.store(false, Ordering::Release);
        self.stop.send_replace(true);
        self.greeted.send_replace(true);
        // Wake whoever watches `arrivals`: the stream owns that sender, so
        // without this an idle watcher would never learn the link died.
        self.arrivals.send_modify(|_| {});
        // Dropping the senders wakes each waiter with a closed error.
        self.inflight.lock().clear();
    }
}

/// Removes a request's reply slot when its call ends, however it ends, so a
/// cancelled call leaves no waiter behind.
struct Waiter<'a> {
    link: &'a Link,
    id: u64,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.link.inflight.lock().remove(&self.id);
    }
}

/// Which lane a request frame travels.
#[derive(Clone, Copy)]
enum Lane {
    Data,
    Control,
}

fn overloaded(what: &str) -> ClientError {
    ClientError::Transport(format!("overloaded: {what}"))
}

/// A live, full-duplex `/ws?agent=NAME` connection with background pumping.
///
/// A reader task and a writer task pump the socket independently, so a daemon
/// that stops reading cannot stall pushed mail or pings, and one that stops
/// sending cannot stall writes. Every queue between the tasks and the caller
/// is bounded by count and bytes:
///
/// - Pushed mail: [`MAX_QUEUED_MESSAGES`] / [`MAX_QUEUED_BYTES`]. The daemon
///   already leases at most 1000 messages / 4 MiB, so going over means a
///   misbehaving daemon or a caller that never pulls: the stream closes with
///   `client_overloaded`. Nothing is dropped silently: unacknowledged mail
///   goes back to the daemon's inbox and the caller sees the close.
/// - Request frames: [`MAX_OUTBOUND_FRAMES`] / [`MAX_OUTBOUND_BYTES`] and
///   [`MAX_OUTSTANDING_REQUESTS`]. A request past them fails at once with a
///   `Transport` error starting `overloaded:`, with nothing queued.
/// - Control: plain acks coalesce into the newest `upTo`; pongs, confirmed
///   acks and close use a lane of their own, so they make progress while the
///   data lane is full.
///
/// A request future dropped mid-wait leaves no waiter behind, and when the
/// socket closes every waiter fails with a transport error.
pub struct ClientStream {
    data: mpsc::Sender<(String, OwnedSemaphorePermit)>,
    control: mpsc::Sender<WsMessage>,
    incoming: mpsc::Receiver<Queued>,
    link: Arc<Link>,
    next_ref: u64,
    pending: VecDeque<Held>,
    skipped: u64,
    agent: String,
    /// Plain acks still to send before the next waited-on one, after a
    /// daemon of unknown capabilities did not answer.
    legacy_acks_left: u32,
    /// The `warning` of the last `acked` receipt, until taken (see
    /// [`take_ack_warning`](Self::take_ack_warning)).
    ack_warning: Option<String>,
    closed_reported: bool,
}

impl Drop for ClientStream {
    fn drop(&mut self) {
        // A full control lane means the writer is stalled: stopping the tasks
        // drops the socket, which closes it.
        if self.control.try_send(WsMessage::Close(None)).is_err() {
            self.link.close(None);
        }
    }
}

impl ClientStream {
    /// Open a low-latency (`TCP_NODELAY`) `/ws?agent=NAME` connection to
    /// `daemon`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the socket or handshake fails, or
    /// [`ClientError::Daemon`] when the daemon rejects the upgrade with a
    /// contract error (e.g. `unregistered`).
    pub async fn connect(daemon: &Daemon, agent: &str) -> Result<Self, ClientError> {
        Self::connect_as(daemon, agent, None).await
    }

    /// [`connect`](Self::connect) as the session `session` (see
    /// [`SessionId`](crate::bus::SessionId)): the daemon makes it the holder
    /// of the agent's inbox lease, and refuses with `inbox_leased` while
    /// another session holds it.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect).
    pub async fn connect_as(
        daemon: &Daemon,
        agent: &str,
        session: Option<&str>,
    ) -> Result<Self, ClientError> {
        // A new connection learns (and proves) the daemon's home afresh: it
        // may have been upgraded or given another home since the last one.
        daemon.reset_binding();
        daemon.ensure_bound().await?;
        let url_str = daemon.socket_url_with("/ws", agent, session, Some(wanted_caps(daemon)))?;
        let ws = dial(daemon, url_str).await?;
        Ok(Self::from_socket(ws, agent))
    }

    fn from_socket(ws: WebSocketStream<Transport>, agent: &str) -> Self {
        let transport = ws.get_ref().kind();
        let (sink, reader) = ws.split();
        let (data_tx, data_rx) = mpsc::channel(MAX_OUTBOUND_FRAMES);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_LANE);
        let (in_tx, in_rx) = mpsc::channel(MAX_QUEUED_EVENTS);
        let (stop, stop_rx) = watch::channel(false);
        let link = Arc::new(Link {
            alive: AtomicBool::new(true),
            replaced: AtomicBool::new(false),
            ack_caps: AtomicU8::new(CAPS_UNKNOWN),
            inflight: parking_lot::Mutex::new(HashMap::new()),
            queued_msgs: AtomicUsize::new(0),
            queued_bytes: AtomicUsize::new(0),
            ack_up_to: AtomicU64::new(0),
            ack_wake: Notify::new(),
            out_bytes: Arc::new(Semaphore::new(MAX_OUTBOUND_BYTES)),
            stop,
            close_reason: parking_lot::Mutex::new(None),
            transport,
            ring: std::sync::OnceLock::new(),
            ring_reads: AtomicU64::new(0),
            greeted: watch::channel(false).0,
            arrivals: watch::channel(Arrival::default()).0,
        });

        tokio::spawn(write_loop(
            sink,
            data_rx,
            control_rx,
            link.clone(),
            stop_rx.clone(),
        ));
        tokio::spawn(read_loop(
            reader,
            in_tx,
            control_tx.clone(),
            link.clone(),
            stop_rx,
        ));

        Self {
            data: data_tx,
            control: control_tx,
            incoming: in_rx,
            link,
            next_ref: 0,
            pending: VecDeque::new(),
            skipped: 0,
            agent: agent.to_string(),
            legacy_acks_left: 0,
            ack_warning: None,
            closed_reported: false,
        }
    }

    /// True when the daemon closed this stream because a newer stream for the
    /// same agent took its place: another session is using the name.
    pub fn was_replaced(&self) -> bool {
        self.link.replaced.load(Ordering::Acquire)
    }

    /// What the stream runs over: `unix` (the local daemon's socket), `tcp`
    /// or `tls`.
    pub fn transport(&self) -> &'static str {
        self.link.transport
    }

    /// Wait, at most `within`, until the daemon's first frame on this stream
    /// has been handled: its `hello`, which says whether acknowledgements get
    /// receipts and offers the shared ring. Until then [`reads_ring`]
    /// reads false even on a stream that is about to use the ring. True when
    /// the frame came (or the stream closed) in time.
    ///
    /// [`reads_ring`]: Self::reads_ring
    pub async fn greeted(&self, within: Duration) -> bool {
        let mut seen = self.link.greeted.subscribe();
        tokio::time::timeout(within, async move { seen.wait_for(|g| *g).await.is_ok() })
            .await
            .unwrap_or(false)
    }

    /// Whether pushed messages come from the shared ring file.
    pub fn reads_ring(&self) -> bool {
        self.link.ring.get().is_some()
    }

    /// How many pushed messages were read from the shared ring so far.
    pub fn ring_reads(&self) -> u64 {
        self.link.ring_reads.load(Ordering::Relaxed)
    }

    /// True while the underlying WebSocket task is still connected.
    pub fn is_alive(&self) -> bool {
        self.link.alive.load(Ordering::Acquire)
    }

    /// Messages received and not handed out by [`pull`](Self::pull) yet,
    /// including those still queued behind the socket reader: what is
    /// waiting for the agent in this process right now.
    pub fn waiting_len(&self) -> usize {
        self.link.queued_msgs.load(Ordering::Acquire)
    }

    /// Number of messages currently buffered locally and not yet popped.
    pub fn buffered_len(&self) -> usize {
        self.pending.len()
    }

    /// Number of requests waiting for a reply right now. A request that was
    /// answered, timed out or cancelled is no longer counted.
    pub fn outstanding_requests(&self) -> usize {
        self.link.inflight.lock().len()
    }

    /// Send a signed room message over the open `/ws` socket, retrying once on
    /// `stale_counter`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] for contract errors or [`ClientError::Transport`]
    /// if the socket dropped.
    pub async fn send_signed_room(
        &mut self,
        client: &mut Client,
        room: &str,
        text: &str,
    ) -> Result<Value, ClientError> {
        self.send_signed_room_keyed(client, room, text, &uuid::Uuid::new_v4().to_string())
            .await
    }

    pub(super) async fn send_signed_room_keyed(
        &mut self,
        client: &mut Client,
        room: &str,
        text: &str,
        key: &str,
    ) -> Result<Value, ClientError> {
        for attempt in 0..2 {
            let (counter, sig) = client.sign_room_send_frame(room, text).await?;
            let frame = json!({
                "type": "send", "idempotency_key":key,
                "room": room,
                "body": text,
                "counter": counter,
                "signature": sig,
            });
            match self.request(frame).await {
                Err(ClientError::Daemon { code, body, .. })
                    if code == "stale_counter" && attempt == 0 =>
                {
                    let last = body.get("last").and_then(Value::as_u64).unwrap_or(0);
                    client.bump_counter(last);
                }
                // The socket died with the frame possibly delivered, or an
                // older (0.3) daemon ignored `counter`/`signature` on `/ws`
                // `send`: replay the exact same signature over signed REST.
                Err(ClientError::Transport(_)) => {
                    return client
                        .replay_room_send(room, text, key, (counter, &sig))
                        .await;
                }
                Err(ClientError::Daemon { ref code, .. })
                    if code == "signature_required" || code == "unsigned_send" =>
                {
                    return client
                        .replay_room_send(room, text, key, (counter, &sig))
                        .await;
                }
                other => return other,
            }
        }
        Err(ClientError::Transport("counter kept falling behind".into()))
    }

    /// Send a signed direct message over the open `/ws` socket, retrying once
    /// on `stale_counter`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] for contract errors or [`ClientError::Transport`]
    /// if the socket dropped.
    pub async fn send_signed_direct(
        &mut self,
        client: &mut Client,
        to: &str,
        body: &str,
    ) -> Result<Value, ClientError> {
        self.send_signed_direct_keyed(client, to, body, &uuid::Uuid::new_v4().to_string())
            .await
    }

    pub(super) async fn send_signed_direct_keyed(
        &mut self,
        client: &mut Client,
        to: &str,
        body: &str,
        key: &str,
    ) -> Result<Value, ClientError> {
        for attempt in 0..2 {
            let (counter, sig) = client.sign_direct_frame(to, body).await?;
            let frame = json!({
                "type": "send", "idempotency_key":key,
                "to": to,
                "body": body,
                "counter": counter,
                "signature": sig,
            });
            match self.request(frame).await {
                Err(ClientError::Daemon { code, body, .. })
                    if code == "stale_counter" && attempt == 0 =>
                {
                    let last = body.get("last").and_then(Value::as_u64).unwrap_or(0);
                    client.bump_counter(last);
                }
                Err(ClientError::Transport(_)) => {
                    return client.replay_direct(to, body, key, (counter, &sig)).await;
                }
                Err(ClientError::Daemon { ref code, .. })
                    if code == "signature_required" || code == "unsigned_send" =>
                {
                    return client.replay_direct(to, body, key, (counter, &sig)).await;
                }
                other => return other,
            }
        }
        Err(ClientError::Transport("counter kept falling behind".into()))
    }

    /// Send a client frame with a fresh `ref` and wait for its matching
    /// `receipt` or `error` frame.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] when the daemon answers with an `error` frame,
    /// or [`ClientError::Transport`] if the socket closed or timed out.
    pub async fn request(&mut self, frame: Value) -> Result<Value, ClientError> {
        match self.roundtrip(frame, RPC_TIMEOUT, Lane::Data).await? {
            Waited::Reply(reply) => reply_body(reply),
            Waited::TimedOut => Err(ClientError::Transport("websocket request timed out".into())),
        }
    }

    /// Send `frame` with a fresh `ref` and wait up to `timeout` for the reply
    /// that carries it.
    async fn roundtrip(
        &mut self,
        mut frame: Value,
        timeout: Duration,
        lane: Lane,
    ) -> Result<Waited, ClientError> {
        self.next_ref = self.next_ref.saturating_add(1);
        let id = self.next_ref;
        if let Some(obj) = frame.as_object_mut() {
            obj.insert("ref".into(), json!(id));
        }
        let text = frame.to_string();
        if text.len() > MAX_OUTBOUND_BYTES {
            return Err(overloaded(&format!(
                "request frame of {} bytes exceeds the {MAX_OUTBOUND_BYTES} byte budget",
                text.len()
            )));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.link.inflight.lock();
            if !self.is_alive() {
                return Err(closed_error());
            }
            if map.len() >= MAX_OUTSTANDING_REQUESTS {
                return Err(overloaded("too many outstanding requests"));
            }
            map.insert(id, tx);
        }
        let waiter = Waiter {
            link: &self.link,
            id,
        };
        self.enqueue(text, lane)?;
        let outcome = tokio::time::timeout(timeout, rx).await;
        drop(waiter);
        match outcome {
            Ok(Ok(reply)) => Ok(Waited::Reply(reply)),
            Ok(Err(_)) => Err(closed_error()),
            Err(_) => Ok(Waited::TimedOut),
        }
    }

    /// Queue `text` on `lane` without waiting: a full lane is an overload.
    fn enqueue(&self, text: String, lane: Lane) -> Result<(), ClientError> {
        match lane {
            Lane::Control => {
                self.control
                    .try_send(WsMessage::Text(text.into()))
                    .map_err(|e| match e {
                        mpsc::error::TrySendError::Full(_) => overloaded("control lane is full"),
                        mpsc::error::TrySendError::Closed(_) => closed_error(),
                    })
            }
            Lane::Data => {
                // `text.len()` is at most MAX_OUTBOUND_BYTES, which fits u32.
                let permit = self
                    .link
                    .out_bytes
                    .clone()
                    .try_acquire_many_owned(text.len() as u32)
                    .map_err(|e| match e {
                        tokio::sync::TryAcquireError::NoPermits => {
                            overloaded("outbound byte budget is full")
                        }
                        tokio::sync::TryAcquireError::Closed => closed_error(),
                    })?;
                self.data.try_send((text, permit)).map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => overloaded("outbound queue is full"),
                    mpsc::error::TrySendError::Closed(_) => closed_error(),
                })
            }
        }
    }

    /// Acknowledge all pushed messages with id `<= up_to`.
    ///
    /// Plain acks never queue: the newest `up_to` replaces any ack the writer
    /// has not sent yet, so a daemon that stops reading cannot make them pile
    /// up, and an ack does not wait behind queued requests.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the socket has closed.
    pub fn ack(&self, up_to: u64) -> Result<(), ClientError> {
        if !self.is_alive() {
            return Err(closed_error());
        }
        self.link.ack_up_to.fetch_max(up_to, Ordering::AcqRel);
        self.link.ack_wake.notify_one();
        Ok(())
    }

    /// Acknowledge all pushed messages with id `<= up_to` and wait until the
    /// daemon has applied it, so the mail is read when this returns.
    ///
    /// The ack carries a `ref` and the daemon answers with `acked`. What the
    /// stream does depends on what the daemon said when it opened (`hello`,
    /// see [`crate::ws`]):
    ///
    /// - it announced `ack_receipts`: every ack waits. A reply that does not
    ///   come in two seconds is an unknown outcome
    ///   ([`ClientError::AckUnconfirmed`]), not a downgrade: the ack may still
    ///   be applied, and the next ack waits again.
    /// - it announced a capability list without `ack_receipts`: acks go out
    ///   plain and this returns at once.
    /// - it said nothing (a daemon that predates `hello`): the ack waits once.
    ///   A reply proves receipts and the stream keeps waiting; no reply in two
    ///   seconds sends the next [`LEGACY_ACK_BURST`] acks plain, then waits
    ///   again, so a slow daemon is not written off for the life of the
    ///   stream.
    ///
    /// A new stream negotiates afresh.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the socket has closed,
    /// [`ClientError::Daemon`] when the daemon refuses the ack, or
    /// [`ClientError::AckUnconfirmed`] when a daemon that sends receipts did
    /// not answer in time.
    pub async fn ack_confirmed(&mut self, up_to: u64) -> Result<(), ClientError> {
        let announced = self.link.ack_caps.load(Ordering::Acquire);
        if announced == CAPS_NO_ACK_RECEIPTS {
            return self.ack(up_to);
        }
        if announced == CAPS_UNKNOWN && self.legacy_acks_left > 0 {
            self.legacy_acks_left -= 1;
            return self.ack(up_to);
        }
        let frame = json!({ "type": "ack", "upTo": up_to });
        match self
            .roundtrip(frame, ACK_RECEIPT_TIMEOUT, Lane::Control)
            .await?
        {
            Waited::Reply(reply) => {
                if let Some(warning) = reply.get("warning").and_then(Value::as_str) {
                    self.ack_warning = Some(warning.to_owned());
                }
                let outcome = reply_body(reply).map(|_| ());
                if outcome.is_ok() {
                    // An `acked` is proof, announced or not.
                    let _ = self.link.ack_caps.compare_exchange(
                        CAPS_UNKNOWN,
                        CAPS_ACK_RECEIPTS,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                outcome
            }
            Waited::TimedOut if announced == CAPS_ACK_RECEIPTS => {
                tracing::warn!(agent = %self.agent, up_to, "ack receipt timed out; outcome unknown");
                Err(ClientError::AckUnconfirmed { up_to })
            }
            Waited::TimedOut => {
                self.legacy_acks_left = LEGACY_ACK_BURST;
                tracing::warn!(agent = %self.agent, "no ack receipt from a daemon that announced none; next acks are sent without waiting");
                Ok(())
            }
        }
    }

    /// The warning the daemon put on an `acked` receipt since the last call,
    /// if any. A daemon with the mail journal on `sync=full` sets it
    /// (`ack_not_committed: ...`) when it could not commit the
    /// acknowledgement to disk: the mail is read, but a crash of the daemon
    /// before it commits delivers it again. Callers pass it on to the reader.
    pub fn take_ack_warning(&mut self) -> Option<String> {
        self.ack_warning.take()
    }

    /// Follow what arrives on this stream: the receiver changes each time the
    /// daemon pushes messages, whether or not anything reads them yet. The
    /// signing proxy uses it to tell a harness that can be woken (Claude
    /// Code's channels) that mail is waiting while the model is idle. Each
    /// stream has its own: a reconnect starts again at zero. The receiver
    /// also changes (with the count unchanged) when the stream ends, so a
    /// watcher can tell that it should look for a new one.
    pub fn arrivals(&self) -> watch::Receiver<Arrival> {
        self.link.arrivals.subscribe()
    }

    /// Wait for the next raw [`StreamEvent`] pushed by the daemon.
    ///
    /// The close is reported once, after every event queued before it.
    pub async fn next_event(&mut self) -> Option<StreamEvent> {
        match self.incoming.recv().await {
            Some(queued) => {
                self.release(queued.msgs, queued.bytes);
                Some(queued.event)
            }
            None if !self.closed_reported => {
                self.closed_reported = true;
                Some(StreamEvent::Closed(self.link.close_reason.lock().clone()))
            }
            None => None,
        }
    }

    /// Give back what `msgs` messages and `bytes` bytes held of the queue
    /// bounds.
    fn release(&self, msgs: usize, bytes: usize) {
        self.link.queued_msgs.fetch_sub(msgs, Ordering::AcqRel);
        self.link.queued_bytes.fetch_sub(bytes, Ordering::AcqRel);
    }

    /// Move one queued event into the pop queue (it stays charged against the
    /// bounds until its messages are popped).
    fn absorb(&mut self, queued: Queued) {
        match queued.event {
            StreamEvent::Messages(msgs) => {
                let count = msgs.len();
                if count == 0 {
                    self.release(queued.msgs, queued.bytes);
                    return;
                }
                // The shares must sum to the frame charge, even across pages.
                let share = queued.bytes / count;
                let extra = queued.bytes % count;
                self.pending
                    .extend(msgs.into_iter().enumerate().map(|(i, msg)| Held {
                        msg,
                        bytes: share + usize::from(i < extra),
                    }));
            }
            StreamEvent::Skipped(n) => self.skipped = self.skipped.saturating_add(n),
            StreamEvent::Closed(_) => {}
        }
    }

    /// Drain buffered messages and, if empty, wait up to `wait` for the next
    /// push over the open WebSocket. Pops at most `limit` messages.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] if the stream closed while waiting with no
    /// buffered messages.
    pub async fn pull(&mut self, limit: usize, wait: Duration) -> Result<PulledBatch, ClientError> {
        let cap = limit.max(1);
        let mut closed = self.drain_ready();
        if self.pending.is_empty() && self.skipped == 0 && !closed {
            let budget = if wait.is_zero() {
                ZERO_WAIT_GRACE
            } else {
                wait
            };
            let deadline = Instant::now() + budget;
            while self.pending.is_empty() && self.skipped == 0 && !closed {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, self.incoming.recv()).await {
                    Ok(Some(queued)) => {
                        self.absorb(queued);
                        closed = self.drain_ready();
                    }
                    Ok(None) => {
                        closed = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        // On a non-blocking drain (`wait == 0`), wait out the daemon's 1 ms
        // coalescing window when more room remains in the page so back-to-back
        // sends land in one `check_inbox` page.
        if wait.is_zero() && !closed && !self.pending.is_empty() && self.pending.len() < cap {
            let deadline = Instant::now() + COALESCE_SETTLE;
            while self.pending.len() < cap {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, self.incoming.recv()).await {
                    Ok(Some(queued)) => {
                        self.absorb(queued);
                        closed = self.drain_ready();
                    }
                    Ok(None) => {
                        closed = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        if closed {
            // Unacknowledged leased messages on a closed stream return to the
            // daemon's inbox automatically; fail here so the caller reconnects
            // and receives them once rather than duplicating them.
            self.pending.clear();
            self.link.queued_msgs.store(0, Ordering::Release);
            self.link.queued_bytes.store(0, Ordering::Release);
            return Err(self.closed_error());
        }
        let take = self.pending.len().min(cap);
        let mut messages = Vec::with_capacity(take);
        let mut max_id: Option<u64> = None;
        let mut freed = 0usize;
        for _ in 0..take {
            if let Some(held) = self.pending.pop_front() {
                if let Some(id) = msg_id(&held.msg) {
                    max_id = Some(max_id.map_or(id, |cur| cur.max(id)));
                }
                freed = freed.saturating_add(held.bytes);
                messages.push(held.msg);
            }
        }
        self.release(messages.len(), freed);
        let skipped = std::mem::take(&mut self.skipped);
        Ok(PulledBatch {
            messages,
            remaining: self.pending.len(),
            skipped,
            max_id,
        })
    }

    fn drain_ready(&mut self) -> bool {
        loop {
            match self.incoming.try_recv() {
                Ok(queued) => self.absorb(queued),
                Err(mpsc::error::TryRecvError::Empty) => return false,
                Err(mpsc::error::TryRecvError::Disconnected) => return true,
            }
        }
    }

    /// The error for a stream that closed: an overload says so.
    fn closed_error(&self) -> ClientError {
        match self.link.close_reason.lock().as_deref() {
            Some(reason) if reason == OVERLOADED_REASON => {
                overloaded("pushed mail exceeded the local queue bound; reconnect")
            }
            _ => closed_error(),
        }
    }
}

/// Open a `TCP_NODELAY` WebSocket to the signed `url_str` (from
/// [`Daemon::socket_url_with`]), over TLS for `wss`. Shared by the `/ws`
/// stream and the `/notify` watch ([`super::listen`]).
pub(crate) async fn dial(
    daemon: &Daemon,
    url_str: String,
) -> Result<WebSocketStream<Transport>, ClientError> {
    let parsed = reqwest::Url::parse(&url_str)
        .map_err(|e| ClientError::Transport(format!("invalid ws url: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| ClientError::Transport("ws url has no host".into()))?
        .to_string();
    let is_tls = parsed.scheme() == "wss";
    if !is_tls {
        if let Some(unix) = daemon.local_socket().await {
            let (ws, _) =
                tokio_tungstenite::client_async_with_config(url_str, Transport::Unix(unix), None)
                    .await
                    .map_err(ws_handshake_error)?;
            return Ok(ws);
        }
    }
    let port = parsed.port().unwrap_or(if is_tls { 443 } else { 80 });
    let dial_host = host.trim_start_matches('[').trim_end_matches(']');
    let tcp = TcpStream::connect((dial_host, port))
        .await
        .map_err(|e| ClientError::Transport(format!("ws connect {host}:{port}: {e}")))?;
    let _ = tcp.set_nodelay(true);

    let transport = if is_tls {
        let connector = build_tls_connector(daemon.ca_file())?;
        let server_name = rustls::pki_types::ServerName::try_from(dial_host.to_string())
            .map_err(|e| ClientError::Transport(format!("invalid tls server name: {e}")))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| ClientError::Transport(format!("wss tls handshake: {e}")))?;
        Transport::Tls(Box::new(tls))
    } else {
        Transport::Plain(tcp)
    };

    let (ws, _) = tokio_tungstenite::client_async_with_config(url_str, transport, None)
        .await
        .map_err(ws_handshake_error)?;
    Ok(ws)
}

/// What [`ClientStream::roundtrip`] found when it waited for a reply.
enum Waited {
    Reply(Value),
    TimedOut,
}

/// A reply frame's body without its `type` and `ref`, or the daemon error it
/// carries.
fn reply_body(reply: Value) -> Result<Value, ClientError> {
    if reply.get("type").and_then(Value::as_str) == Some("error") {
        let code = reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let mut body = reply;
        if let Some(obj) = body.as_object_mut() {
            obj.remove("type");
            obj.remove("ref");
        }
        return Err(ClientError::Daemon {
            status: 400,
            code,
            body,
        });
    }
    let mut out = reply;
    if let Some(obj) = out.as_object_mut() {
        obj.remove("type");
        obj.remove("ref");
    }
    Ok(out)
}

/// The id to acknowledge for a pushed batch holding `ids`, when the messages
/// in `held` could not be handed over yet: the highest id below every held id,
/// or `None` when nothing can be acknowledged.
///
/// A stream ack is cumulative (`upTo` reads every leased id up to it), so
/// acknowledging past a held message would drop it. Messages above a held one
/// stay leased and come back, with the held one, when the stream is replaced.
///
/// # Examples
///
/// ```
/// use mentischat::client::stream::contiguous_ack;
///
/// assert_eq!(contiguous_ack(&[3, 4, 5], &[]), Some(5));
/// assert_eq!(contiguous_ack(&[3, 4, 5], &[4]), Some(3));
/// assert_eq!(contiguous_ack(&[3, 4, 5], &[3]), None);
/// ```
pub fn contiguous_ack(ids: &[u64], held: &[u64]) -> Option<u64> {
    let ceiling = held.iter().copied().min().unwrap_or(u64::MAX);
    ids.iter().copied().filter(|id| *id < ceiling).max()
}

pub(crate) fn msg_id(msg: &Value) -> Option<u64> {
    msg.get("id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
}

/// The close reason of a stream that went over a local queue bound.
const OVERLOADED_REASON: &str = "client_overloaded";

fn closed_error() -> ClientError {
    ClientError::Transport("websocket stream closed".into())
}

/// Route one frame read off the socket. `size` is the frame's length in bytes.
/// Returns false when the stream must close because a pushed event does not
/// fit the queue bounds: dropping it would lose mail without a trace, so the
/// stream ends and the daemon takes back what was never acknowledged.
/// Returns the reason to close with when the stream must end: a pushed event
/// that does not fit the queue bounds (dropping it would lose mail without a
/// trace, so the stream ends and the daemon takes back what was never
/// acknowledged), or a shared ring record that cannot be read.
fn route_frame(
    mut val: Value,
    size: usize,
    link: &Link,
    incoming: &mpsc::Sender<Queued>,
    control: &mpsc::Sender<WsMessage>,
) -> Result<(), &'static str> {
    let fits = |admitted: bool| {
        if admitted {
            Ok(())
        } else {
            Err(OVERLOADED_REASON)
        }
    };
    match val.get("type").and_then(Value::as_str) {
        // A malformed `hello` is ignored: the daemon's abilities stay unknown.
        Some("hello") => {
            if link.transport == "unix" {
                if let Some(info) = val.get("ring") {
                    match open_ring(info) {
                        Ok((reader, generation)) => {
                            if link.ring.set(reader).is_ok() {
                                let ready = json!({"type": "ring_ready", "generation": generation.to_string()});
                                let _ = control.try_send(WsMessage::Text(ready.to_string().into()));
                            }
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "shared ring not used; messages come inline")
                        }
                    }
                }
            }
            match crate::ws::ack_receipts_in(&val) {
                Some(crate::ws::AckReceipts::Supported) => {
                    link.ack_caps.store(CAPS_ACK_RECEIPTS, Ordering::Release)
                }
                Some(crate::ws::AckReceipts::Unsupported) => {
                    link.ack_caps.store(CAPS_NO_ACK_RECEIPTS, Ordering::Release)
                }
                None => {}
            }
            Ok(())
        }
        Some("messages") => {
            let Some(Value::Array(messages)) = val.get_mut("messages") else {
                return Ok(());
            };
            let count = messages.len();
            if count == 0 {
                return Ok(());
            }
            fits(admit(
                link,
                incoming,
                StreamEvent::Messages(std::mem::take(messages)),
                count,
                size,
            ))
        }
        Some("messages_ref") => {
            let Some(refs) = val.get("refs").and_then(Value::as_array) else {
                return Ok(());
            };
            if refs.is_empty() {
                return Ok(());
            }
            let Some((messages, bytes)) = link.ring.get().and_then(|ring| read_refs(ring, refs))
            else {
                RING_RETRY_AT_MS.store(
                    now_ms() + RING_RETRY_AFTER.as_millis() as u64,
                    Ordering::Relaxed,
                );
                tracing::warn!(
                    "a shared ring record could not be read; reconnecting without the ring"
                );
                return Err(RING_STALE_REASON);
            };
            link.ring_reads
                .fetch_add(messages.len() as u64, Ordering::Relaxed);
            let count = messages.len();
            fits(admit(
                link,
                incoming,
                StreamEvent::Messages(messages),
                count,
                bytes,
            ))
        }
        Some("skipped") => match val.get("count").and_then(Value::as_u64) {
            Some(n) if n > 0 => fits(admit(link, incoming, StreamEvent::Skipped(n), 0, 0)),
            _ => Ok(()),
        },
        Some("receipt") | Some("error") | Some("batch") | Some("signed_ops") | Some("acked") => {
            if let Some(id) = val.get("ref").and_then(Value::as_u64) {
                let waiter = link.inflight.lock().remove(&id);
                if let Some(tx) = waiter {
                    let _ = tx.send(val);
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Open the shared ring a `hello` announced (`{"path","generation"}`),
/// requiring it to be this user's file.
fn open_ring(info: &Value) -> Result<(crate::ring::RingReader, u64), String> {
    let path = info
        .get("path")
        .and_then(Value::as_str)
        .ok_or("the hello's ring has no path")?;
    let generation = info
        .get("generation")
        .and_then(|g| g.as_str()?.parse::<u64>().ok())
        .ok_or("the hello's ring has no generation")?;
    let me = crate::local::own_uid().map_err(|e| e.to_string())?;
    crate::ring::RingReader::open(Path::new(path), generation, Some(me))
        .map(|reader| (reader, generation))
        .map_err(|e| e.to_string())
}

/// The messages `refs` point at in `ring`, oldest first, and their total
/// size; `None` when any reference is malformed or its record cannot be read
/// or is not the message it names, in which case none of them is delivered.
fn read_refs(ring: &crate::ring::RingReader, refs: &[Value]) -> Option<(Vec<Value>, usize)> {
    let mut messages = Vec::with_capacity(refs.len());
    let mut bytes = 0;
    for raw in refs {
        let r = crate::ring::RingRef::from_json(raw)?;
        let payload = ring.read(&r).ok()?;
        bytes += payload.len();
        let message: Value = serde_json::from_slice(&payload).ok()?;
        if msg_id(&message) != Some(r.id) {
            return None;
        }
        messages.push(message);
    }
    Some((messages, bytes))
}

/// Charge `event` against the queue bounds and queue it; false when it does
/// not fit.
fn admit(
    link: &Link,
    incoming: &mpsc::Sender<Queued>,
    event: StreamEvent,
    msgs: usize,
    bytes: usize,
) -> bool {
    let held_msgs = link.queued_msgs.fetch_add(msgs, Ordering::AcqRel) + msgs;
    let held_bytes = link
        .queued_bytes
        .fetch_add(bytes, Ordering::AcqRel)
        .saturating_add(bytes);
    let fits = held_msgs <= MAX_QUEUED_MESSAGES && held_bytes <= MAX_QUEUED_BYTES;
    let newest = match &event {
        StreamEvent::Messages(list) => list.last().map(|m| {
            let field = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
            (field("from"), field("room"))
        }),
        _ => None,
    };
    if fits && incoming.try_send(Queued { event, msgs, bytes }).is_ok() {
        if let Some((from, room)) = newest {
            link.arrivals.send_modify(|a| {
                a.count += msgs as u64;
                a.from = from;
                a.room = room;
            });
        }
        return true;
    }
    link.queued_msgs.fetch_sub(msgs, Ordering::AcqRel);
    link.queued_bytes.fetch_sub(bytes, Ordering::AcqRel);
    false
}

type Reader = futures_util::stream::SplitStream<WebSocketStream<Transport>>;
type Sink = futures_util::stream::SplitSink<WebSocketStream<Transport>, WsMessage>;

/// Read the socket until it closes, routing frames. Never waits on the
/// consumer or on the writer: a full queue ends the stream instead.
async fn read_loop(
    mut reader: Reader,
    incoming: mpsc::Sender<Queued>,
    control: mpsc::Sender<WsMessage>,
    link: Arc<Link>,
    mut stop: watch::Receiver<bool>,
) {
    let mut close_reason: Option<String> = None;
    loop {
        let frame = tokio::select! {
            biased;
            _ = stop.changed() => break,
            frame = reader.next() => frame,
        };
        match frame {
            Some(Ok(WsMessage::Text(text))) => {
                if let Ok(val) = serde_json::from_str::<Value>(text.as_str()) {
                    let routed = route_frame(val, text.as_str().len(), &link, &incoming, &control);
                    link.greeted.send_replace(true);
                    if let Err(reason) = routed {
                        if reason == OVERLOADED_REASON {
                            tracing::warn!(
                                "pushed mail exceeded the stream's queue bound; closing"
                            );
                        }
                        close_reason = Some(reason.to_string());
                        break;
                    }
                }
            }
            // A pong lost to a full control lane is harmless: the writer is
            // stalled, and the next ping asks again.
            Some(Ok(WsMessage::Ping(payload))) => {
                let _ = control.try_send(WsMessage::Pong(payload));
            }
            Some(Ok(WsMessage::Close(frame))) => {
                link.replaced.store(
                    frame
                        .as_ref()
                        .is_some_and(|f| u16::from(f.code) == REPLACED_CLOSE_CODE),
                    Ordering::Release,
                );
                close_reason = frame.map(|f| f.reason.to_string());
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    link.close(close_reason);
    // `incoming` drops here: the consumer drains what is queued, then sees the
    // close.
}

/// Write control frames first, then the newest ack, then queued requests. A
/// stalled socket blocks only this task.
async fn write_loop(
    mut sink: Sink,
    mut data: mpsc::Receiver<(String, OwnedSemaphorePermit)>,
    mut control: mpsc::Receiver<WsMessage>,
    link: Arc<Link>,
    mut stop: watch::Receiver<bool>,
) {
    let mut acked = 0u64;
    loop {
        let next = tokio::select! {
            biased;
            _ = stop.changed() => break,
            msg = control.recv() => match msg {
                Some(msg) => Some(msg),
                None => break,
            },
            _ = link.ack_wake.notified() => {
                let up_to = link.ack_up_to.load(Ordering::Acquire);
                if up_to > acked {
                    acked = up_to;
                    Some(WsMessage::Text(json!({ "type": "ack", "upTo": up_to }).to_string().into()))
                } else {
                    None
                }
            }
            frame = data.recv() => match frame {
                // The permit frees its bytes once the frame is written.
                Some((text, permit)) => {
                    let sent = sink.send(WsMessage::Text(text.into())).await;
                    drop(permit);
                    if sent.is_err() {
                        break;
                    }
                    None
                }
                None => break,
            },
        };
        let Some(msg) = next else { continue };
        let closing = matches!(msg, WsMessage::Close(_));
        if sink.send(msg).await.is_err() || closing {
            break;
        }
    }
    let _ = sink.close().await;
    link.close(None);
}

fn ws_handshake_error(err: tokio_tungstenite::tungstenite::Error) -> ClientError {
    if let tokio_tungstenite::tungstenite::Error::Http(resp) = &err {
        let status = resp.status().as_u16();
        let body: Value = resp
            .body()
            .as_deref()
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_else(|| json!({ "error": "unknown" }));
        let code = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        return ClientError::Daemon { status, code, body };
    }
    ClientError::Transport(format!("ws handshake failed: {err}"))
}

fn build_tls_connector(ca_file: Option<&Path>) -> Result<tokio_rustls::TlsConnector, ClientError> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::CertificateDer;

    let mut roots = Vec::new();
    if let Some(path) = ca_file {
        roots = CertificateDer::pem_file_iter(path)
            .and_then(|iter| iter.collect::<Result<Vec<_>, _>>())
            .map_err(|e| ClientError::Usage(format!("--ca-file {}: {e}", path.display())))?;
        if roots.is_empty() {
            return Err(ClientError::Usage(format!(
                "--ca-file {}: no valid PEM certificates found",
                path.display()
            )));
        }
    }
    // Match reqwest's native trust policy, including hostname, time and
    // signature checks. Never special-case a failed certificate check.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier =
        rustls_platform_verifier::Verifier::new_with_extra_roots(roots, provider.clone())
            .map_err(|e| ClientError::Transport(format!("tls verifier: {e}")))?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ClientError::Transport(format!("tls config: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

/// Persistent key cache used across a streaming session so every incoming
/// signed message verifies in memory with zero HTTP round-trips, bounded by
/// [`KEY_CACHE_TTL`] and [`MAX_CACHED_KEYS`].
#[derive(Default)]
pub(crate) struct StreamKeyCache {
    bound: HashMap<String, (Instant, Option<String>)>,
    rooms: HashMap<String, (Instant, HashMap<String, String>)>,
}

/// What asking the daemon for a sender's key came back with. Only the first
/// two are answers about the sender: [`Unavailable`](Self::Unavailable) says
/// nothing about the signature, so it must not become `verified: false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyLookup {
    /// The key the daemon binds (or the room pins) for the sender, hex.
    Found(String),
    /// The daemon answered and has no such key: the sender is unknown to it.
    Unbound,
    /// The daemon could not be asked (transport failure, 5xx): try again.
    Unavailable,
}

impl KeyLookup {
    fn matches(&self, key_hex: &str) -> bool {
        matches!(self, Self::Found(k) if k == key_hex)
    }
}

/// One pushed batch after verification: what can be handed over, what has to
/// wait, and how many items were not messages at all.
#[derive(Debug, Default)]
pub(crate) struct Staged {
    /// Unwrapped messages, each with `verified` set, in push order.
    pub ready: Vec<Value>,
    /// Ids of messages whose verification could not be decided yet.
    pub held: Vec<u64>,
    /// Items that were not an object with an id: dropped, not acknowledged
    /// individually (they carry no id) and not allowed to hide their
    /// neighbours.
    pub malformed: usize,
}

impl StreamKeyCache {
    async fn bound(&mut self, client: &Client, agent: &str, refresh: bool) -> KeyLookup {
        let folded = agent.to_ascii_lowercase();
        let now = Instant::now();
        if !refresh {
            if let Some((fetched, found)) = self.bound.get(&folded) {
                if now.saturating_duration_since(*fetched) < KEY_CACHE_TTL {
                    return found.clone().map_or(KeyLookup::Unbound, KeyLookup::Found);
                }
            }
        }
        let found = match client.whois(agent).await {
            Ok(v) => v["publicKey"].as_str().map(str::to_string),
            // The daemon answered: this sender has no key. Anything else
            // (it could not be reached) is not an answer and is not cached.
            Err(ClientError::Daemon { status, .. }) if status < 500 => None,
            Err(_) => return KeyLookup::Unavailable,
        };
        if self.bound.len() >= MAX_CACHED_KEYS && !self.bound.contains_key(&folded) {
            self.bound.clear();
        }
        self.bound.insert(folded, (now, found.clone()));
        found.map_or(KeyLookup::Unbound, KeyLookup::Found)
    }

    async fn pinned(
        &mut self,
        client: &Client,
        room: &str,
        agent: &str,
        refresh: bool,
    ) -> KeyLookup {
        let folded_room = room.to_ascii_lowercase();
        let folded_agent = agent.to_ascii_lowercase();
        let now = Instant::now();
        let fresh = !refresh
            && self.rooms.get(&folded_room).is_some_and(|(fetched, _)| {
                now.saturating_duration_since(*fetched) < KEY_CACHE_TTL
            });
        if !fresh {
            let info = match client.room(room).await {
                Ok(info) => Some(info),
                // The room cannot be read (the sender left it, say): the
                // bound key answers instead. A daemon that cannot be reached
                // answers nothing.
                Err(ClientError::Daemon { status, .. }) if status < 500 => None,
                Err(_) => return KeyLookup::Unavailable,
            };
            if let Some(info) = info {
                let mut pins = HashMap::new();
                if let Some(members) = info["members"].as_array() {
                    for m in members {
                        if let (Some(a), Some(k)) = (m["agent"].as_str(), m["publicKey"].as_str()) {
                            pins.insert(a.to_ascii_lowercase(), k.to_string());
                        }
                    }
                }
                if self.rooms.len() >= MAX_CACHED_KEYS && !self.rooms.contains_key(&folded_room) {
                    self.rooms.clear();
                }
                self.rooms.insert(folded_room.clone(), (now, pins));
            }
        }
        if let Some(key) = self
            .rooms
            .get(&folded_room)
            .and_then(|(_, pins)| pins.get(&folded_agent))
        {
            return KeyLookup::Found(key.clone());
        }
        self.bound(client, agent, refresh).await
    }

    /// Unwrap and verify a pushed batch, refreshing cached keys on mismatch
    /// (e.g. after a key rotation or newly joined member).
    ///
    /// A message whose signature or key is wrong comes back `verified: false`,
    /// as a fact about it. One whose key could not be looked up is *held*, not
    /// marked: the lookup failing says nothing about the sender. An item that
    /// is not an object with an id is counted as malformed and skipped; it
    /// never stops the items around it.
    pub(crate) async fn stage(&mut self, client: &Client, messages: Vec<Value>) -> Staged {
        let mut staged = Staged::default();
        let home = client.binding().await.ok().and_then(Binding::home);
        for mut message in messages {
            let Some(id) = message.is_object().then(|| msg_id(&message)).flatten() else {
                staged.malformed += 1;
                continue;
            };
            let body = message["body"].as_str().unwrap_or_default().to_string();
            let from = message["from"].as_str().unwrap_or_default().to_string();
            let Ok(env) = Envelope::parse(&body) else {
                message["verified"] = json!(false);
                staged.ready.push(message);
                continue;
            };
            let env_hex = env.key.to_hex();
            let (signed, expected) = match message["room"].as_str() {
                Some(room) => {
                    let ok = env.verify_in(home, room, &from).is_ok();
                    let mut exp = self.pinned(client, room, &from, false).await;
                    if ok && !exp.matches(&env_hex) && exp != KeyLookup::Unavailable {
                        exp = self.pinned(client, room, &from, true).await;
                    }
                    (ok, exp)
                }
                None => {
                    let to = message["to"].as_str().unwrap_or_default();
                    let ok = env.verify_direct_in(home, &from, to).is_ok();
                    let mut exp = self.bound(client, &from, false).await;
                    if ok && !exp.matches(&env_hex) && exp != KeyLookup::Unavailable {
                        exp = self.bound(client, &from, true).await;
                    }
                    (ok, exp)
                }
            };
            // A bad signature is bad whatever the daemon says about the key.
            if signed && expected == KeyLookup::Unavailable {
                staged.held.push(id);
                continue;
            }
            message["body"] = json!(env.body);
            message["verified"] = json!(signed && expected.matches(&env_hex));
            staged.ready.push(message);
        }
        staged
    }
}

/// Ids handed over but not yet acknowledged, so a copy the daemon sends again
/// (an ack it never heard, a stream replaced meanwhile) is not handed over a
/// second time. Bounded by [`MAX_SEEN_IDS`], above the daemon's in-flight
/// window.
#[derive(Debug, Default)]
pub(crate) struct SeenIds {
    keys: std::collections::BTreeSet<(u64, String)>,
}

/// Most unacknowledged ids remembered; past it the lowest are forgotten.
const MAX_SEEN_IDS: usize = 4096;

/// The identity of a message: its id together with its creation time. The id
/// alone would collide when a daemon without persistence restarts and counts
/// from the start again; the pair does not (the same key `listen` uses).
fn seen_key(msg: &Value) -> Option<(u64, String)> {
    let at = msg
        .get("createdAt")
        .or_else(|| msg.get("created_at"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Some((msg_id(msg)?, at.to_owned()))
}

impl SeenIds {
    /// True if `msg` was handed over already and not acknowledged since.
    pub(crate) fn contains(&self, msg: &Value) -> bool {
        seen_key(msg).is_some_and(|k| self.keys.contains(&k))
    }

    /// Remember `msg` as handed over.
    pub(crate) fn insert(&mut self, msg: &Value) {
        let Some(key) = seen_key(msg) else { return };
        self.keys.insert(key);
        if self.keys.len() > MAX_SEEN_IDS {
            self.keys.pop_first();
        }
    }

    /// Forget every id up to `up_to`: the daemon will not send those again.
    pub(crate) fn acknowledged(&mut self, up_to: u64) {
        self.keys = self
            .keys
            .split_off(&(up_to.saturating_add(1), String::new()));
    }
}

/// Run the full-duplex NDJSON bridge (`mentischat client stream`) over
/// `input`/`output`.
///
/// Writes `{"type":"ready",...}` once connected, emits one
/// `{"type":"message",...}` line for every incoming message (already verified
/// and decrypted), and accepts newline-delimited JSON commands on `input`:
/// - `{"room": NAME, "body": TEXT, "ref"?: ...}` — signed room send over `/ws`
/// - `{"to": NAME, "body": TEXT, "ref"?: ...}` — signed direct send over `/ws`
/// - `{"op": "join"|"create"|"invite"|"leave", ...}` — signed room operation
///
/// # Errors
///
/// [`ClientError::Transport`] on WebSocket or stdio I/O failure, or
/// [`ClientError::Daemon`] when connecting to `/ws` is refused.
pub async fn run_stdio(
    mut client: Client,
    daemon: Daemon,
    policy: UpdatePolicy,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<(), ClientError> {
    let session = crate::bus::SessionId::generate().ok();
    let session = session.as_ref().map(crate::bus::SessionId::as_str);
    let mut stream = match ClientStream::connect_as(&daemon, client.agent(), session).await {
        Ok(s) => s,
        Err(ClientError::Daemon { code, .. }) if code == "unregistered" => {
            client.register(true).await?;
            let _ = client.enroll().await;
            ClientStream::connect_as(&daemon, client.agent(), session).await?
        }
        Err(e) => return Err(e),
    };
    let mut keys = StreamKeyCache::default();
    write_ndjson(
        &mut output,
        &json!({
            "type": "ready",
            "agent": client.agent(),
            "server": daemon.base_url(),
            "transport": stream.transport(),
        }),
    )
    .await?;

    let mut lines = input.lines();
    loop {
        tokio::select! {
            ev = stream.next_event() => {
                match ev {
                    Some(StreamEvent::Messages(raw)) => {
                        let ids: Vec<u64> = raw.iter().filter_map(msg_id).collect();
                        let secure = client.secure_rooms();
                        let mut plain = Vec::with_capacity(raw.len());
                        // Secure rooms touched, with the ids of their wake-up stubs.
                        let mut touched_secure: Vec<(String, Vec<u64>)> = Vec::new();
                        for msg in raw {
                            if let Some(r) = msg["room"].as_str() {
                                let folded = r.to_ascii_lowercase();
                                if secure.contains(&folded) {
                                    let id = msg_id(&msg);
                                    match touched_secure.iter_mut().find(|(r, _)| *r == folded) {
                                        Some((_, stubs)) => stubs.extend(id),
                                        None => touched_secure.push((folded, id.into_iter().collect())),
                                    }
                                    continue;
                                }
                            }
                            plain.push(msg);
                        }
                        let staged = keys.stage(&client, plain).await;
                        let mut held = staged.held;
                        let mut decoded = staged.ready;
                        if staged.malformed > 0 {
                            write_ndjson(
                                &mut output,
                                &json!({ "type": "warning", "message": format!("{} malformed item(s) skipped", staged.malformed) }),
                            )
                            .await?;
                        }
                        for (room, stubs) in touched_secure {
                            match client.sync(&room).await {
                                Ok(_) => {
                                    let _ = client.maybe_self_update(&room, &policy).await;
                                    if let Ok(fresh) = client.take_unread(&room) {
                                        for r in fresh {
                                            decoded.push(json!({
                                                "id": r.id.to_string(),
                                                "from": r.from,
                                                "room": room,
                                                "body": r.body,
                                                "createdAt": r.created_at,
                                                "verified": true,
                                                "encrypted": true,
                                            }));
                                        }
                                    }
                                }
                                Err(e) => {
                                    held.extend(stubs);
                                    write_ndjson(
                                        &mut output,
                                        &json!({
                                            "type": "warning",
                                            "room": room,
                                            "message": e.to_string(),
                                        }),
                                    )
                                    .await?;
                                }
                            }
                        }
                        decoded.sort_by_key(msg_id);
                        for mut msg in decoded {
                            if let Some(obj) = msg.as_object_mut() {
                                obj.insert("type".into(), json!("message"));
                            }
                            write_ndjson(&mut output, &msg).await?;
                        }
                        // Acknowledged only now that the output is written, and only up
                        // to the first message that could not be handled: a cumulative
                        // ack past it would drop it.
                        let ack_error = match contiguous_ack(&ids, &held) {
                            Some(up_to) => stream.ack_confirmed(up_to).await.err(),
                            None => None,
                        };
                        if ack_error.is_none() {
                            if let Some(message) = stream.take_ack_warning() {
                                write_ndjson(
                                    &mut output,
                                    &json!({ "type": "warning", "error": "ack_not_committed", "message": message }),
                                )
                                .await?;
                            }
                        }
                        if let Some(e) = ack_error {
                            write_ndjson(
                                &mut output,
                                &json!({ "type": "warning", "error": "ack_failed", "message": e.to_string() }),
                            )
                            .await?;
                        }
                        if !held.is_empty() {
                            // The held mail returns with the next stream; say so and
                            // end this one rather than leave it leased and silent.
                            let message = format!(
                                "{} message(s) held: sender keys could not be checked; reconnect to receive them",
                                held.len()
                            );
                            write_ndjson(&mut output, &json!({ "type": "warning", "error": "held", "message": message })).await?;
                            return Err(ClientError::Transport(message));
                        }
                    }
                    Some(StreamEvent::Skipped(count)) => {
                        write_ndjson(&mut output, &json!({ "type": "skipped", "count": count })).await?;
                    }
                    Some(StreamEvent::Closed(reason)) => {
                        write_ndjson(&mut output, &json!({ "type": "closed", "reason": reason })).await?;
                        break;
                    }
                    None => break,
                }
            }
            read = lines.next_line() => {
                match read {
                    Ok(None) => break,
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let reply = handle_stdio_command(&mut client, &mut stream, &policy, trimmed).await;
                        write_ndjson(&mut output, &reply).await?;
                    }
                    Err(e) => return Err(ClientError::Transport(format!("stdin: {e}"))),
                }
            }
        }
    }
    Ok(())
}

async fn handle_stdio_command(
    client: &mut Client,
    stream: &mut ClientStream,
    policy: &UpdatePolicy,
    raw: &str,
) -> Value {
    let Ok(cmd) = serde_json::from_str::<Value>(raw) else {
        return json!({
            "type": "error",
            "error": "invalid_body",
            "message": "expected a JSON object per line",
        });
    };
    let reference = cmd.get("ref").cloned();
    let outcome = execute_stdio_command(client, stream, policy, &cmd).await;
    match outcome {
        Ok(val) => wrap_typed("receipt", val, reference),
        Err(err) => wrap_error(err, reference),
    }
}

async fn execute_stdio_command(
    client: &mut Client,
    stream: &mut ClientStream,
    policy: &UpdatePolicy,
    cmd: &Value,
) -> Result<Value, ClientError> {
    if let Some(op) = cmd.get("op").and_then(Value::as_str) {
        return match op {
            "join" => {
                if let Some(token) = cmd.get("invite").and_then(Value::as_str) {
                    client.redeem_invite(token).await
                } else {
                    let room = cmd
                        .get("room")
                        .and_then(Value::as_str)
                        .ok_or_else(|| ClientError::Usage("room or invite is required".into()))?;
                    client.join_signed(room).await
                }
            }
            "create" => {
                let room = cmd
                    .get("room")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ClientError::Usage("room is required".into()))?;
                let description = cmd.get("description").and_then(Value::as_str).unwrap_or("");
                let private = cmd.get("private").and_then(Value::as_bool).unwrap_or(false);
                client.create_signed_room(room, description, !private).await
            }
            "invite" => {
                let room = cmd
                    .get("room")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ClientError::Usage("room is required".into()))?;
                let invitee = cmd
                    .get("invitee")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ClientError::Usage("invitee is required".into()))?;
                client.invite_signed(room, invitee).await
            }
            "leave" => {
                let room = cmd
                    .get("room")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ClientError::Usage("room is required".into()))?;
                client.leave_signed(room).await
            }
            other => Err(ClientError::Usage(format!("unknown op '{other}'"))),
        };
    }

    let body = cmd
        .get("body")
        .and_then(Value::as_str)
        .ok_or_else(|| ClientError::Usage("body is required".into()))?;
    let room = cmd
        .get("room")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let to = cmd
        .get("to")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match (room, to) {
        (Some(_), Some(_)) => Err(ClientError::Usage("pass room or to, not both".into())),
        (None, None) => Err(ClientError::Usage("pass room or to".into())),
        (Some(room), None) => {
            let text = match RoomCommand::parse(body) {
                Ok(Parsed::Command(c)) => return commands::run(client, room, &c).await,
                Ok(Parsed::Escaped(t)) => t,
                Ok(Parsed::Text) => body.to_string(),
                Err(e) => return Err(ClientError::Usage(e.0)),
            };
            if client.is_secure(room) {
                let key = crate::tools::idempotency_key(cmd)
                    .map_err(|_| ClientError::Usage("invalid idempotency_key".into()))?;
                let (sent, repeat) = client.send_encrypted(room, &text, key).await?;
                let _ = client.maybe_self_update(room, policy).await;
                let mut receipt = json!({
                    "id": sent.id.to_string(),
                    "from": sent.from,
                    "room": room,
                    "createdAt": sent.created_at,
                    "encrypted": true,
                });
                if repeat {
                    receipt["repeat"] = json!(true);
                }
                return Ok(receipt);
            }
            stream
                .send_signed_room_keyed(client, room, &text, &super::session::send_key(cmd)?)
                .await
        }
        (None, Some(to)) => {
            stream
                .send_signed_direct_keyed(client, to, body, &super::session::send_key(cmd)?)
                .await
        }
    }
}

fn wrap_typed(kind: &str, val: Value, reference: Option<Value>) -> Value {
    let mut map = match val {
        Value::Object(m) => m,
        other => Map::from_iter([("result".into(), other)]),
    };
    map.insert("type".into(), json!(kind));
    if let Some(r) = reference {
        map.insert("ref".into(), r);
    }
    Value::Object(map)
}

fn wrap_error(err: ClientError, reference: Option<Value>) -> Value {
    let mut map = match err {
        ClientError::Daemon { body, .. } => match body {
            Value::Object(m) => m,
            other => Map::from_iter([("error".into(), other)]),
        },
        other => Map::from_iter([
            ("error".into(), json!("client_error")),
            ("message".into(), json!(other.to_string())),
        ]),
    };
    map.insert("type".into(), json!("error"));
    if let Some(r) = reference {
        map.insert("ref".into(), r);
    }
    Value::Object(map)
}

async fn write_ndjson(
    output: &mut (impl AsyncWrite + Unpin),
    val: &Value,
) -> Result<(), ClientError> {
    let mut line = val.to_string();
    line.push('\n');
    output
        .write_all(line.as_bytes())
        .await
        .map_err(|e| ClientError::Transport(format!("stdout: {e}")))?;
    output
        .flush()
        .await
        .map_err(|e| ClientError::Transport(format!("stdout flush: {e}")))
}

#[cfg(test)]
mod seen_tests {
    use super::*;
    use serde_json::json;

    /// A reused id with a different creation time (a daemon restarted without
    /// persistence) is new mail, not a repeat; the same pair is a repeat.
    #[test]
    fn test_seen_ids_distinguish_a_reused_id_by_creation_time() {
        let old = json!({"id": "1", "createdAt": "2026-01-01T00:00:00Z"});
        let reused = json!({"id": "1", "createdAt": "2026-01-02T00:00:00Z"});
        let mut seen = SeenIds::default();
        seen.insert(&old);
        assert!(seen.contains(&old));
        assert!(!seen.contains(&reused));
        seen.acknowledged(1);
        assert!(!seen.contains(&old));
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn routing_inline_messages_keeps_the_body_allocations() {
        let (client, _peer) = UnixStream::pair().unwrap();
        let ws =
            WebSocketStream::from_raw_socket(Transport::Unix(client), Role::Client, None).await;
        let stream = ClientStream::from_socket(ws, "Alice");
        let (tx, mut rx) = mpsc::channel(1);
        for invalid in [json!([]), Value::Null, json!("bad")] {
            route_frame(
                json!({"type":"messages","messages":invalid}),
                42,
                &stream.link,
                &tx,
                &stream.control,
            )
            .unwrap();
        }
        assert!(rx.is_empty());
        let messages = vec![json!({"body":"x".repeat(60 * 1024)}); 60];
        let frame = json!({"type":"messages","messages":messages});
        let pointers = |items: &[Value]| {
            items
                .iter()
                .map(|m| m["body"].as_str().unwrap().as_ptr())
                .collect::<Vec<_>>()
        };
        let original = pointers(frame["messages"].as_array().unwrap());
        let size = frame.to_string().len();
        route_frame(frame, size, &stream.link, &tx, &stream.control).unwrap();
        let queued = rx.try_recv().unwrap();
        assert_eq!((queued.msgs, queued.bytes), (60, size));
        let StreamEvent::Messages(delivered) = queued.event else {
            panic!("expected messages")
        };
        assert_eq!(delivered, messages);
        assert_eq!(
            pointers(&delivered)
                .iter()
                .zip(original)
                .filter(|(a, b)| **a == *b)
                .count(),
            60
        );
    }

    #[tokio::test]
    async fn coalesced_push_returns_exact_byte_charge() {
        let (client, _peer) = UnixStream::pair().unwrap();
        let ws =
            WebSocketStream::from_raw_socket(Transport::Unix(client), Role::Client, None).await;
        let mut stream = ClientStream::from_socket(ws, "Alice");
        let (tx, rx) = mpsc::channel(4);
        stream.incoming = rx;
        for (n, bytes) in [(3, 301), (200, 20_001), (1, 80)] {
            let messages = vec![json!({"id": "1"}); n];
            assert!(admit(
                &stream.link,
                &tx,
                StreamEvent::Messages(messages),
                n,
                bytes
            ));
            let first = stream.pull(1, Duration::from_secs(1)).await.unwrap();
            assert_eq!(first.messages.len(), 1);
            if n > 1 {
                let rest = stream.pull(n, Duration::from_secs(1)).await.unwrap();
                assert_eq!(rest.messages.len(), n - 1);
            }
            assert_eq!(stream.link.queued_bytes.load(Ordering::Acquire), 0);
            assert_eq!(stream.link.queued_msgs.load(Ordering::Acquire), 0);
        }
        assert!(admit(
            &stream.link,
            &tx,
            StreamEvent::Messages(vec![]),
            0,
            17
        ));
        stream.drain_ready();
        assert_eq!(stream.link.queued_bytes.load(Ordering::Acquire), 0);
    }
}
