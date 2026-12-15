//! Persistent full-duplex WebSocket client for `/ws?agent=NAME`.
//!
//! Powers both:
//! - `mentischat client stream` (newline-delimited JSON on stdin/stdout,
//!   signing every write and verifying/decrypting every pushed message with
//!   zero polling overhead), and
//! - [`super::proxy`], backing `mentischat client run` with a live `/ws`
//!   connection so sends and receives stay on one low-latency socket.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;

use super::commands::{self, Parsed, RoomCommand};
use super::{Client, ClientError, Daemon, UpdatePolicy};
use crate::signed::Envelope;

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

/// Standard system CA bundle paths tried when connecting `wss://` without
/// `--ca-file`.
const SYSTEM_CA_PATHS: &[&str] = &[
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
];

/// The WebSocket close code the daemon uses when a newer stream for the same
/// agent replaces this one (see `ws::stop_reason`).
const REPLACED_CLOSE_CODE: u16 = 4000;

/// Either a plain TCP socket (`ws://`) or a TLS-wrapped socket (`wss://`).
enum Transport {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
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
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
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

/// A live, full-duplex `/ws?agent=NAME` connection with background pumping.
///
/// The background task continuously reads pushed mail and routes send receipts
/// by `ref` while keeping WebSocket pings answered, so callers never lose
/// frames or stall on polling.
pub struct ClientStream {
    outbound: mpsc::UnboundedSender<String>,
    incoming: mpsc::UnboundedReceiver<StreamEvent>,
    inflight: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    alive: Arc<AtomicBool>,
    /// Set when the daemon closed the socket because a newer stream for the
    /// same agent replaced it (close code 4000).
    replaced: Arc<AtomicBool>,
    next_ref: u64,
    pending: VecDeque<Value>,
    skipped: u64,
    agent: String,
    /// What the daemon's `hello` (or an `acked` reply) said about receipts;
    /// written by the reader task.
    ack_caps: Arc<AtomicU8>,
    /// Plain acks still to send before the next waited-on one, after a
    /// daemon of unknown capabilities did not answer.
    legacy_acks_left: u32,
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
        let url_str = daemon.socket_url_with("/ws", agent, session, Some(WANTED_CAPS))?;
        let parsed = reqwest::Url::parse(&url_str)
            .map_err(|e| ClientError::Transport(format!("invalid ws url: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| ClientError::Transport("ws url has no host".into()))?
            .to_string();
        let is_tls = parsed.scheme() == "wss";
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

        Ok(Self::from_socket(ws, agent))
    }

    fn from_socket(ws: WebSocketStream<Transport>, agent: &str) -> Self {
        let (mut sink, mut reader) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<StreamEvent>();
        let inflight: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let replaced = Arc::new(AtomicBool::new(false));
        let ack_caps = Arc::new(AtomicU8::new(CAPS_UNKNOWN));

        let ack_caps_bg = ack_caps.clone();
        let inflight_bg = inflight.clone();
        let alive_bg = alive.clone();
        let replaced_bg = replaced.clone();
        tokio::spawn(async move {
            let mut close_reason: Option<String> = None;
            loop {
                tokio::select! {
                    msg = out_rx.recv() => {
                        let Some(text) = msg else {
                            let _ = sink.close().await;
                            break;
                        };
                        if sink.send(WsMessage::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    frame = reader.next() => {
                        match frame {
                            Some(Ok(WsMessage::Text(text))) => {
                                if let Ok(val) = serde_json::from_str::<Value>(text.as_str()) {
                                    route_frame(val, &inflight_bg, &in_tx, &ack_caps_bg).await;
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                if sink.send(WsMessage::Pong(payload)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Close(frame))) => {
                                replaced_bg.store(
                                    frame.as_ref().is_some_and(|f| u16::from(f.code) == REPLACED_CLOSE_CODE),
                                    Ordering::Release,
                                );
                                close_reason = frame.map(|f| f.reason.to_string());
                                break;
                            }
                            Some(Ok(_)) => {}
                            Some(Err(_)) | None => break,
                        }
                    }
                }
            }
            alive_bg.store(false, Ordering::Release);
            let mut map = inflight_bg.lock().await;
            map.clear();
            let _ = in_tx.send(StreamEvent::Closed(close_reason));
        });

        Self {
            outbound: out_tx,
            incoming: in_rx,
            inflight,
            alive,
            replaced,
            next_ref: 0,
            pending: VecDeque::new(),
            skipped: 0,
            agent: agent.to_string(),
            ack_caps,
            legacy_acks_left: 0,
        }
    }

    /// True when the daemon closed this stream because a newer stream for the
    /// same agent took its place: another session is using the name.
    pub fn was_replaced(&self) -> bool {
        self.replaced.load(Ordering::Acquire)
    }

    /// True while the underlying WebSocket task is still connected.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Number of messages currently buffered locally and not yet popped.
    pub fn buffered_len(&self) -> usize {
        self.pending.len()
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
        for attempt in 0..2 {
            let (counter, sig) = client.sign_room_send_frame(room, text);
            let frame = json!({
                "type": "send",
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
                    return client.replay_room_send(room, text, (counter, &sig)).await;
                }
                Err(ClientError::Daemon { ref code, .. })
                    if code == "signature_required" || code == "unsigned_send" =>
                {
                    return client.replay_room_send(room, text, (counter, &sig)).await;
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
        for attempt in 0..2 {
            let (counter, sig) = client.sign_direct_frame(to, body);
            let frame = json!({
                "type": "send",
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
                    return client.replay_direct(to, body, (counter, &sig)).await;
                }
                Err(ClientError::Daemon { ref code, .. })
                    if code == "signature_required" || code == "unsigned_send" =>
                {
                    return client.replay_direct(to, body, (counter, &sig)).await;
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
        match self.roundtrip(frame, RPC_TIMEOUT).await? {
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
    ) -> Result<Waited, ClientError> {
        self.next_ref = self.next_ref.saturating_add(1);
        let id = self.next_ref;
        if let Some(obj) = frame.as_object_mut() {
            obj.insert("ref".into(), json!(id));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.inflight.lock().await;
            if !self.is_alive() {
                return Err(ClientError::Transport("websocket stream closed".into()));
            }
            map.insert(id, tx);
        }
        if self.outbound.send(frame.to_string()).is_err() {
            self.inflight.lock().await.remove(&id);
            return Err(ClientError::Transport("websocket stream closed".into()));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => Ok(Waited::Reply(reply)),
            Ok(Err(_)) => Err(ClientError::Transport("websocket stream closed".into())),
            Err(_) => {
                self.inflight.lock().await.remove(&id);
                Ok(Waited::TimedOut)
            }
        }
    }

    /// Acknowledge all pushed messages with id `<= up_to`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the socket has closed.
    pub fn ack(&self, up_to: u64) -> Result<(), ClientError> {
        self.outbound
            .send(json!({ "type": "ack", "upTo": up_to }).to_string())
            .map_err(|_| ClientError::Transport("websocket stream closed".into()))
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
        let announced = self.ack_caps.load(Ordering::Acquire);
        if announced == CAPS_NO_ACK_RECEIPTS {
            return self.ack(up_to);
        }
        if announced == CAPS_UNKNOWN && self.legacy_acks_left > 0 {
            self.legacy_acks_left -= 1;
            return self.ack(up_to);
        }
        let frame = json!({ "type": "ack", "upTo": up_to });
        match self.roundtrip(frame, ACK_RECEIPT_TIMEOUT).await? {
            Waited::Reply(reply) => {
                let outcome = reply_body(reply).map(|_| ());
                if outcome.is_ok() {
                    // An `acked` is proof, announced or not.
                    let _ = self.ack_caps.compare_exchange(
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

    /// Wait for the next raw [`StreamEvent`] pushed by the daemon.
    pub async fn next_event(&mut self) -> Option<StreamEvent> {
        self.incoming.recv().await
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
                    Ok(Some(StreamEvent::Messages(msgs))) => {
                        self.pending.extend(msgs);
                        closed = self.drain_ready();
                    }
                    Ok(Some(StreamEvent::Skipped(n))) => {
                        self.skipped = self.skipped.saturating_add(n);
                        closed = self.drain_ready();
                    }
                    Ok(Some(StreamEvent::Closed(_))) | Ok(None) => {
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
                    Ok(Some(StreamEvent::Messages(msgs))) => {
                        self.pending.extend(msgs);
                        closed = self.drain_ready();
                    }
                    Ok(Some(StreamEvent::Skipped(n))) => {
                        self.skipped = self.skipped.saturating_add(n);
                    }
                    Ok(Some(StreamEvent::Closed(_))) | Ok(None) => {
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
            return Err(ClientError::Transport("websocket stream closed".into()));
        }
        let take = self.pending.len().min(cap);
        let mut messages = Vec::with_capacity(take);
        let mut max_id: Option<u64> = None;
        for _ in 0..take {
            if let Some(m) = self.pending.pop_front() {
                if let Some(id) = msg_id(&m) {
                    max_id = Some(max_id.map_or(id, |cur| cur.max(id)));
                }
                messages.push(m);
            }
        }
        let skipped = std::mem::take(&mut self.skipped);
        Ok(PulledBatch {
            messages,
            remaining: self.pending.len(),
            skipped,
            max_id,
        })
    }

    fn drain_ready(&mut self) -> bool {
        let mut closed = false;
        while let Ok(ev) = self.incoming.try_recv() {
            match ev {
                StreamEvent::Messages(msgs) => self.pending.extend(msgs),
                StreamEvent::Skipped(n) => self.skipped = self.skipped.saturating_add(n),
                StreamEvent::Closed(_) => closed = true,
            }
        }
        closed
    }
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

async fn route_frame(
    val: Value,
    inflight: &Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    incoming: &mpsc::UnboundedSender<StreamEvent>,
    ack_caps: &AtomicU8,
) {
    match val.get("type").and_then(Value::as_str) {
        // A malformed `hello` is ignored: the daemon's abilities stay unknown.
        Some("hello") => match crate::ws::ack_receipts_in(&val) {
            Some(crate::ws::AckReceipts::Supported) => {
                ack_caps.store(CAPS_ACK_RECEIPTS, Ordering::Release)
            }
            Some(crate::ws::AckReceipts::Unsupported) => {
                ack_caps.store(CAPS_NO_ACK_RECEIPTS, Ordering::Release)
            }
            None => {}
        },
        Some("messages") => {
            if let Some(arr) = val.get("messages").and_then(Value::as_array) {
                if !arr.is_empty() {
                    let _ = incoming.send(StreamEvent::Messages(arr.clone()));
                }
            }
        }
        Some("skipped") => {
            if let Some(n) = val.get("count").and_then(Value::as_u64) {
                if n > 0 {
                    let _ = incoming.send(StreamEvent::Skipped(n));
                }
            }
        }
        Some("receipt") | Some("error") | Some("batch") | Some("signed_ops") | Some("acked") => {
            if let Some(id) = val.get("ref").and_then(Value::as_u64) {
                if let Some(tx) = inflight.lock().await.remove(&id) {
                    let _ = tx.send(val);
                }
            }
        }
        _ => {}
    }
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

    let mut roots = rustls::RootCertStore::empty();
    let mut loaded = 0usize;
    if let Some(path) = ca_file {
        let mut ca_loaded = 0usize;
        let iter = CertificateDer::pem_file_iter(path)
            .map_err(|e| ClientError::Usage(format!("--ca-file {}: {e}", path.display())))?;
        for cert in iter {
            let cert =
                cert.map_err(|e| ClientError::Usage(format!("--ca-file {}: {e}", path.display())))?;
            if roots.add(cert).is_ok() {
                ca_loaded += 1;
            }
        }
        if ca_loaded == 0 {
            return Err(ClientError::Usage(format!(
                "--ca-file {}: no valid PEM certificates found",
                path.display()
            )));
        }
        loaded += ca_loaded;
    }
    for path in SYSTEM_CA_PATHS {
        if let Ok(iter) = CertificateDer::pem_file_iter(path) {
            let mut sys_loaded = 0usize;
            for cert in iter.flatten() {
                if roots.add(cert).is_ok() {
                    sys_loaded += 1;
                }
            }
            if sys_loaded > 0 {
                loaded += sys_loaded;
                break;
            }
        }
    }
    if loaded == 0 {
        return Err(ClientError::Transport(
            "no CA certificates found for wss:// (pass --ca-file)".into(),
        ));
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ClientError::Transport(format!("tls config: {e}")))?
        .with_root_certificates(roots)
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
                    let ok = env.verify(room, &from).is_ok();
                    let mut exp = self.pinned(client, room, &from, false).await;
                    if ok && !exp.matches(&env_hex) && exp != KeyLookup::Unavailable {
                        exp = self.pinned(client, room, &from, true).await;
                    }
                    (ok, exp)
                }
                None => {
                    let to = message["to"].as_str().unwrap_or_default();
                    let ok = env.verify_direct(&from, to).is_ok();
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
    ids: std::collections::BTreeSet<u64>,
}

/// Most unacknowledged ids remembered; past it the lowest are forgotten.
const MAX_SEEN_IDS: usize = 4096;

impl SeenIds {
    /// True if `id` was handed over already and not acknowledged since.
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    /// Remember `id` as handed over.
    pub(crate) fn insert(&mut self, id: u64) {
        self.ids.insert(id);
        if self.ids.len() > MAX_SEEN_IDS {
            self.ids.pop_first();
        }
    }

    /// Forget every id up to `up_to`: the daemon will not send those again.
    pub(crate) fn acknowledged(&mut self, up_to: u64) {
        self.ids = self.ids.split_off(&up_to.saturating_add(1));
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
                let sent = client.send(room, &text).await?;
                let _ = client.maybe_self_update(room, policy).await;
                return Ok(json!({
                    "id": sent.id.to_string(),
                    "from": sent.from,
                    "room": room,
                    "createdAt": sent.created_at,
                    "encrypted": true,
                }));
            }
            stream.send_signed_room(client, room, &text).await
        }
        (None, Some(to)) => stream.send_signed_direct(client, to, body).await,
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
