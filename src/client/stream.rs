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
use std::sync::atomic::{AtomicBool, Ordering};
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
    replaced: Arc<AtomicBool>,
    next_ref: u64,
    pending: VecDeque<Value>,
    skipped: u64,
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
        tokio::time::timeout(RPC_TIMEOUT, Self::dial(daemon, agent))
            .await
            .map_err(|_| ClientError::Transport("websocket connection timed out".into()))?
    }

    async fn dial(daemon: &Daemon, agent: &str) -> Result<Self, ClientError> {
        let url_str = daemon.socket_url("/ws", agent)?;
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

        Ok(Self::from_socket(ws))
    }

    fn from_socket<S>(ws: WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sink, mut reader) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<StreamEvent>();
        let inflight: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let inflight_bg = inflight.clone();
        let alive_bg = alive.clone();
        let replaced = Arc::new(AtomicBool::new(false));
        let replaced_bg = replaced.clone();
        tokio::spawn(async move {
            let mut close_reason: Option<String> = None;
            // The daemon pings every 20s. Outgoing traffic cannot prove that
            // the reverse path is healthy.
            let silence = tokio::time::sleep(crate::ws::SILENCE_LIMIT);
            tokio::pin!(silence);
            loop {
                tokio::select! {
                    () = &mut silence => {
                        close_reason = Some("websocket peer silent".into());
                        break;
                    }
                    text = out_rx.recv() => {
                        // Drain queued ACKs, then release the socket and its leases.
                        let Some(text) = text else {
                            let _ = tokio::time::timeout(RPC_TIMEOUT, sink.close()).await;
                            break;
                        };
                        if !matches!(tokio::time::timeout(RPC_TIMEOUT, sink.send(WsMessage::Text(text.into()))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    frame = reader.next() => {
                        silence.as_mut().reset(tokio::time::Instant::now() + crate::ws::SILENCE_LIMIT);
                        match frame {
                            Some(Ok(WsMessage::Text(text))) => {
                                if let Ok(val) = serde_json::from_str::<Value>(text.as_str()) {
                                    route_frame(val, &inflight_bg, &in_tx).await;
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                if !matches!(tokio::time::timeout(RPC_TIMEOUT, sink.send(WsMessage::Pong(payload))).await, Ok(Ok(()))) {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Close(frame))) => {
                                if frame.as_ref().is_some_and(|f| u16::from(f.code)==4000) {
                                    replaced_bg.store(true, Ordering::Release);
                                }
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
        }
    }

    pub(super) fn replaced(&self) -> bool {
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
    pub async fn request(&mut self, mut frame: Value) -> Result<Value, ClientError> {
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
        let reply = match tokio::time::timeout(RPC_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => return Err(ClientError::Transport("websocket stream closed".into())),
            Err(_) => {
                self.inflight.lock().await.remove(&id);
                return Err(ClientError::Transport("websocket request timed out".into()));
            }
        };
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

pub(super) fn msg_id(msg: &Value) -> Option<u64> {
    msg.get("id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
}

async fn route_frame(
    mut val: Value,
    inflight: &Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    incoming: &mpsc::UnboundedSender<StreamEvent>,
) {
    match val.get("type").and_then(Value::as_str) {
        Some("messages") => {
            if let Some(Value::Array(arr)) = val.get_mut("messages") {
                if !arr.is_empty() {
                    let _ = incoming.send(StreamEvent::Messages(std::mem::take(arr)));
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
        Some("receipt") | Some("error") | Some("batch") | Some("signed_ops") => {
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

impl StreamKeyCache {
    async fn bound(&mut self, client: &Client, agent: &str, refresh: bool) -> Option<String> {
        let folded = agent.to_ascii_lowercase();
        let now = Instant::now();
        if !refresh {
            if let Some((fetched, found)) = self.bound.get(&folded) {
                if now.saturating_duration_since(*fetched) < KEY_CACHE_TTL {
                    return found.clone();
                }
            }
        }
        let found = client
            .whois(agent)
            .await
            .ok()
            .and_then(|v| v["publicKey"].as_str().map(str::to_string));
        if self.bound.len() >= MAX_CACHED_KEYS && !self.bound.contains_key(&folded) {
            self.bound.clear();
        }
        self.bound.insert(folded, (now, found.clone()));
        found
    }

    async fn pinned(
        &mut self,
        client: &Client,
        room: &str,
        agent: &str,
        refresh: bool,
    ) -> Option<String> {
        let folded_room = room.to_ascii_lowercase();
        let folded_agent = agent.to_ascii_lowercase();
        let now = Instant::now();
        let fresh = !refresh
            && self.rooms.get(&folded_room).is_some_and(|(fetched, _)| {
                now.saturating_duration_since(*fetched) < KEY_CACHE_TTL
            });
        if !fresh {
            if let Ok(info) = client.room(room).await {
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
            return Some(key.clone());
        }
        self.bound(client, agent, refresh).await
    }

    /// Unwrap and verify a batch of signed messages, refreshing cached keys on
    /// mismatch (e.g. after a key rotation or newly joined member).
    pub(crate) async fn unwrap_signed(
        &mut self,
        client: &Client,
        messages: Vec<Value>,
    ) -> Vec<Value> {
        let mut out = Vec::with_capacity(messages.len());
        for mut message in messages {
            let body = message["body"].as_str().unwrap_or_default().to_string();
            let from = message["from"].as_str().unwrap_or_default().to_string();
            let Ok(env) = Envelope::parse(&body) else {
                message["verified"] = json!(false);
                out.push(message);
                continue;
            };
            let env_hex = env.key.to_hex();
            let (signed, expected) = match message["room"].as_str() {
                Some(room) => {
                    let ok = env.verify(room, &from).is_ok();
                    let mut exp = self.pinned(client, room, &from, false).await;
                    if ok && exp.as_deref() != Some(env_hex.as_str()) {
                        exp = self.pinned(client, room, &from, true).await;
                    }
                    (ok, exp)
                }
                None => {
                    let to = message["to"].as_str().unwrap_or_default();
                    let ok = env.verify_direct(&from, to).is_ok();
                    let mut exp = self.bound(client, &from, false).await;
                    if ok && exp.as_deref() != Some(env_hex.as_str()) {
                        exp = self.bound(client, &from, true).await;
                    }
                    (ok, exp)
                }
            };
            let verified = signed && expected.as_deref() == Some(env_hex.as_str());
            message["body"] = json!(env.body);
            message["verified"] = json!(verified);
            out.push(message);
        }
        out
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
    output: impl AsyncWrite + Unpin,
) -> Result<(), ClientError> {
    let stream = match ClientStream::connect(&daemon, client.agent()).await {
        Ok(s) => s,
        Err(ClientError::Daemon { code, .. }) if code == "unregistered" => {
            client.register(true).await?;
            let _ = client.enroll().await;
            ClientStream::connect(&daemon, client.agent()).await?
        }
        Err(e) => return Err(e),
    };
    bridge(client, daemon, policy, input, output, stream).await
}

async fn bridge(
    mut client: Client,
    daemon: Daemon,
    policy: UpdatePolicy,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    mut stream: ClientStream,
) -> Result<(), ClientError> {
    let mut keys = StreamKeyCache::default();
    write_ndjson(
        &mut output,
        &json!({
            "type": "ready",
            "guide": crate::skill::guide(),
            "agent": client.agent(),
            "server": daemon.base_url(),
        }),
    )
    .await?;

    // Lines retains partial input when the WebSocket wins select!.
    let mut lines = input.lines();
    loop {
        tokio::select! {
            ev = stream.next_event() => {
                match ev {
                    Some(StreamEvent::Messages(raw)) => {
                        let max_id = raw.iter().filter_map(msg_id).max();
                        let secure = client.secure_rooms();
                        let mut plain = Vec::with_capacity(raw.len());
                        let mut touched_secure = Vec::new();
                        for msg in raw {
                            if let Some(r) = msg["room"].as_str() {
                                let folded = r.to_ascii_lowercase();
                                if secure.contains(&folded) {
                                    if !touched_secure.contains(&folded) {
                                        touched_secure.push(folded);
                                    }
                                    continue;
                                }
                            }
                            plain.push(msg);
                        }
                        let mut decoded = keys.unwrap_signed(&client, plain).await;
                        let mut secure_failed = false;
                        for room in touched_secure {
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
                                    secure_failed = true;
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
                        if !secure_failed {
                            if let Some(up_to) = max_id {
                                let _ = stream.ack(up_to);
                            }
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

pub(super) async fn handle_stdio_command(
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

#[cfg(test)]
pub(super) async fn test_pair() -> (ClientStream, WebSocketStream<tokio::io::DuplexStream>) {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let (a, b) = tokio::io::duplex(8192);
    let stream =
        ClientStream::from_socket(WebSocketStream::from_raw_socket(a, Role::Client, None).await);
    (
        stream,
        WebSocketStream::from_raw_socket(b, Role::Server, None).await,
    )
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn silent_peer_expires_even_without_tcp_eof() {
        let (mut stream, _peer) = test_pair().await;
        tokio::task::yield_now().await;
        tokio::time::advance(crate::ws::SILENCE_LIMIT).await;
        assert!(
            matches!(stream.next_event().await, Some(StreamEvent::Closed(Some(reason))) if reason.contains("silent"))
        );
    }

    #[tokio::test]
    async fn push_mid_command_preserves_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::new("127.0.0.1:9480".parse().unwrap());
        let client = Client::open(
            super::super::Identity::open(dir.path(), "Bob").unwrap(),
            daemon.clone(),
        )
        .unwrap();
        let (stream, mut peer) = test_pair().await;
        let (mut writer, input) = tokio::io::duplex(512);
        let (output, reader) = tokio::io::duplex(512);
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let task = tokio::spawn(bridge(
            client,
            daemon,
            UpdatePolicy::default(),
            tokio::io::BufReader::new(input),
            output,
            stream,
        ));
        lines.next_line().await.unwrap().unwrap();
        writer.write_all(br#"{"ref":"half","#).await.unwrap();
        tokio::task::yield_now().await;
        peer.send(WsMessage::text(r#"{"type":"skipped","count":1}"#))
            .await
            .unwrap();
        assert!(lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("skipped"));
        writer.write_all(b"\"op\":\"invalid\"}\n").await.unwrap();
        let reply: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(reply["ref"], "half");
        drop(writer);
        task.await.unwrap().unwrap();
    }
}
