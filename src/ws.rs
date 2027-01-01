//! `GET /ws?agent=NAME`: a WebSocket stream for one agent. Mail is pushed as
//! it lands, and the agent sends over the same socket. It is for scripts,
//! bridges and custom runtimes; harness agents keep pulling with
//! `check_inbox`.
//!
//! The route sits behind the same loopback and `Origin` checks as every
//! other route, so a web page on another site cannot open a stream (browsers
//! always send `Origin` on a WebSocket handshake). An unregistered agent gets
//! the contract error (status and JSON) before the upgrade.
//!
//! # Frames
//!
//! Every frame is a JSON text frame with a `type`.
//!
//! Server to client:
//! - `{"type":"messages","messages":[...]}`: pushed mail, direct and room,
//!   oldest first by id, in the shape `check_inbox` returns. Pushed mail is
//!   leased, not read, until acknowledged (see [`crate::bus`] streams).
//! - `{"type":"messages_ref","refs":[[pos,len,id],...]}`: the same push, for
//!   a stream that reads the shared ring (see below): where each message's
//!   JSON is in the ring file, oldest first. Such a stream still gets plain
//!   `messages` frames whenever the ring cannot take a batch.
//! - `{"type":"skipped","count":N}`: room messages pushed out of a full room
//!   before they could be delivered.
//! - `{"type":"hello","capabilities":[...]}`: sent once, before anything else,
//!   only to a client that asked with `?caps=a,b` (comma-separated). It lists
//!   the asked-for capabilities this daemon has; today that is `ack_receipts`
//!   (an `ack` with a `ref` is answered with `acked`) and, on the local Unix
//!   socket only, `shared_ring` (see below). A client that sends no
//!   `caps` never sees it, and a daemon that predates it ignores `caps` and
//!   sends none, which a client reads as "capabilities unknown".
//! - `{"type":"acked","ref":..,"upTo":"ID"}`: the reply to an `ack` that
//!   carried a `ref`, sent after the acknowledgement has been applied, so the
//!   messages up to `ID` are read (`history` shows them) when it arrives. An
//!   `ack` without a `ref` gets no reply; one that fails gets an `error`
//!   frame, with its `ref` if it had one. An `ack` from a stream a newer one
//!   has replaced applies nothing and gets `{"type":"error","error":
//!   "stream_superseded"}`, never `acked`. With the mail journal on
//!   `sync=full`, an `acked` whose acknowledgement could not be committed to
//!   disk also carries `"warning":"ack_not_committed: ..."`: the mail is read
//!   in memory, and a crash before the next successful commit delivers it
//!   again.
//! - `{"type":"receipt","ref":..,...}` and `{"type":"error","ref":..,"error":..}`:
//!   the reply to a `send`, with the `send_message` receipt or the contract
//!   error. `{"type":"batch","ref":..,"results":[...]}`: the replies to a
//!   `batch`, one per item in order.
//!
//! Client to server:
//! - `{"type":"ack","upTo":ID,"ref"?:..}`: everything pushed with an id up to
//!   `ID` is now read. Cumulative. At most 1000 messages / 4 MiB are in flight; pushing
//!   pauses until acks free the window.
//! - `{"type":"send","ref":..,"to":NAME|"room":NAME,"body":TEXT,"counter"?:N,"signature"?:HEX}`:
//!   like `POST /messages`, from this stream's agent (a `from` is ignored).
//!   When `counter` and `signature` are present, verifies and applies a signed
//!   direct message or signed room send.
//! - `{"type":"batch","ref":..,"items":[{send fields}, ...]}`: up to 256
//!   sends (unsigned or signed), applied like `POST /messages/batch`.
//! - `{"type":"signed_op","ref":..,"room":NAME,"op":KIND,"counter":N,"signature":HEX,...}`:
//!   one signed room operation, applied like `POST /signed/ops` as this
//!   stream's agent (`agent`, if present, must match the stream's agent).
//! - `{"type":"signed_ops","ref":..,"items":[{signed_op fields}, ...]}`: up to
//!   256 signed room operations applied in order like `POST /signed/ops` with
//!   an array, replying with `{"type":"signed_ops","ref":..,"results":[...]}`.
//!
//! - `{"type":"ring_ready","generation":"G"}`: this client has opened the
//!   shared ring the `hello` announced, and from now on wants `messages_ref`
//!   pushes instead of `messages`. Refused (`invalid_body`) on a stream that
//!   was not offered that ring.
//!
//! A malformed or unknown frame gets an `error` frame (with its `ref` if it
//! had one) and the connection stays open.
//!
//! # The shared ring
//!
//! A stream opened over the local Unix socket (see [`crate::local`]) by a
//! client that asks for `caps=shared_ring` is offered the daemon's shared ring
//! file (see [`crate::ring`]) when it has one: the `hello` lists
//! `shared_ring` and adds `"ring":{"path":"...","generation":"G","capacity":N}`
//! (the generation as a decimal string, since it may exceed what a JSON
//! number holds exactly). The client opens the file read-only, checks the
//! generation and that the file is its own user's, and answers `ring_ready`.
//! Pushes after that carry references. A client that cannot read a record
//! drops the whole push unacknowledged and reconnects without the ring; the
//! daemon then sends those messages again inline, as it would after any
//! stream that ended without an ack. A stream over TCP is never offered the
//! ring.
//!
//! # Lifetime
//!
//! One stream per agent: a new connection for the same name takes over and the
//! old one is closed with a reason. `?session=ID` (8-64 of `[A-Za-z0-9_-]`,
//! made up per process; not a key) names the connection's session: it holds
//! the agent's inbox lease while the stream lives and for a grace after, and
//! another session's `check_inbox` or stream open fails `inbox_leased`
//! meanwhile. A takeover by another session within a few seconds of the
//! holder's own is refused the same way (the error frame, then close 1011),
//! so two sessions on one name cannot cut each other off in a loop. Without
//! `session` the connection behaves as it always has. The server pings every 20 s and closes a
//! connection it has heard nothing from for 60 s. However a stream ends, what
//! it had not acknowledged returns to the inbox in order.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message as Frame, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;
use serde_json::{json, Map, Value};
use tokio::time::Instant;

use crate::bus::{Bus, PushFrame, SessionId, StreamSession};
use crate::errors::MailboxError;
use crate::names::AgentName;
use crate::rest::MAX_BATCH_BODY_BYTES;

/// How often the server pings.
pub(crate) const PING_EVERY: Duration = Duration::from_secs(20);
/// How long a connection may be silent before it is closed.
pub(crate) const SILENCE_LIMIT: Duration = Duration::from_secs(60);
/// How long one frame may take to send before the connection is given up on.
pub(crate) const SEND_LIMIT: Duration = Duration::from_secs(30);

/// The capability name for `acked` replies to an `ack` that carries a `ref`.
pub const CAP_ACK_RECEIPTS: &str = "ack_receipts";

/// The capability name for `messages_ref` pushes from the shared ring,
/// offered only on the local Unix socket (see the [module docs](self)).
pub const CAP_SHARED_RING: &str = "shared_ring";

/// The capabilities this daemon can announce in a `hello` frame.
const SUPPORTED_CAPS: &[&str] = &[CAP_ACK_RECEIPTS];

/// The most `caps` entries read from a request; the rest are ignored.
const MAX_CAPS_ASKED: usize = 16;

/// The `hello` frame answering `?caps=`: `None` when the client asked for
/// nothing (it then gets no `hello`, as an older client never expects one),
/// else the asked-for capabilities this daemon has (possibly none).
///
/// # Examples
///
/// ```
/// use mentischat::ws::hello_for;
///
/// assert!(hello_for("").is_none());
/// let hello = hello_for("ack_receipts,future_thing").unwrap();
/// assert_eq!(hello["capabilities"], serde_json::json!(["ack_receipts"]));
/// ```
pub fn hello_for(caps: &str) -> Option<Value> {
    hello_with(caps, None)
}

/// [`hello_for`] on a stream that may be offered the shared `ring`: when the
/// client asked for [`CAP_SHARED_RING`] and there is a ring, the `hello` lists
/// it and says where the ring is.
///
/// # Examples
///
/// ```
/// use mentischat::ring::{RingWriter, MIN_CAPACITY};
/// use mentischat::ws::hello_with;
///
/// let dir = tempfile::tempdir().unwrap();
/// let ring = RingWriter::create(&dir.path().join("r"), MIN_CAPACITY, 9).unwrap();
/// let hello = hello_with("shared_ring", Some(&ring)).unwrap();
/// assert_eq!(hello["capabilities"], serde_json::json!(["shared_ring"]));
/// assert_eq!(hello["ring"]["generation"], "9");
/// assert!(hello_with("ack_receipts", Some(&ring)).unwrap().get("ring").is_none());
/// ```
pub fn hello_with(caps: &str, ring: Option<&crate::ring::RingWriter>) -> Option<Value> {
    let asked: Vec<&str> = caps
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .take(MAX_CAPS_ASKED)
        .collect();
    if asked.is_empty() {
        return None;
    }
    let mut have: Vec<&str> = SUPPORTED_CAPS
        .iter()
        .copied()
        .filter(|c| asked.contains(c))
        .collect();
    let ring = ring.filter(|_| asked.contains(&CAP_SHARED_RING));
    if ring.is_some() {
        have.push(CAP_SHARED_RING);
    }
    let mut hello = json!({"type": "hello", "capabilities": have});
    if let Some(ring) = ring {
        hello["ring"] = json!({
            "path": ring.path().display().to_string(),
            "generation": ring.generation().to_string(),
            "capacity": ring.capacity(),
        });
    }
    Some(hello)
}

/// What a `hello` frame says about acknowledgement receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckReceipts {
    /// The daemon answers an `ack` with a `ref` by `acked`.
    Supported,
    /// A well-formed `hello` that does not list `ack_receipts`.
    Unsupported,
}

/// Read a `hello` frame as a client: `None` when it is not a `hello` or its
/// `capabilities` is not an array (malformed: the daemon's abilities stay
/// unknown), else whether `ack_receipts` is listed. Entries that are not
/// strings are skipped.
///
/// # Examples
///
/// ```
/// use mentischat::ws::{ack_receipts_in, AckReceipts};
/// use serde_json::json;
///
/// let hello = json!({"type": "hello", "capabilities": ["ack_receipts"]});
/// assert_eq!(ack_receipts_in(&hello), Some(AckReceipts::Supported));
/// assert_eq!(ack_receipts_in(&json!({"type": "hello", "capabilities": "x"})), None);
/// ```
pub fn ack_receipts_in(frame: &Value) -> Option<AckReceipts> {
    if frame.get("type").and_then(Value::as_str) != Some("hello") {
        return None;
    }
    let caps = frame.get("capabilities")?.as_array()?;
    let listed = caps
        .iter()
        .take(MAX_CAPS_ASKED * 4)
        .any(|c| c.as_str() == Some(CAP_ACK_RECEIPTS));
    Some(if listed {
        AckReceipts::Supported
    } else {
        AckReceipts::Unsupported
    })
}

/// Upgrade to a stream for `?agent=`.
pub async fn upgrade(
    State(bus): State<Arc<Bus>>,
    local: Option<axum::Extension<crate::local::LocalTransport>>,
    query: Result<Query<HashMap<String, String>>, axum::extract::rejection::QueryRejection>,
    ws: WebSocketUpgrade,
) -> Response {
    let Ok(Query(q)) = query else {
        return MailboxError::InvalidBody.into_response();
    };
    let agent = match AgentName::parse(q.get("agent").map_or("", String::as_str)) {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = bus.check_registered(&agent) {
        return e.into_response();
    }
    let session = match q.get("session").filter(|s| !s.is_empty()) {
        Some(raw) => match SessionId::parse(raw) {
            Ok(id) => Some(id),
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    // Refused before the upgrade, a session gets a plain 409 it can read.
    if let Err(e) = bus.check_stream_open(&agent, session.as_ref()) {
        return e.into_response();
    }
    let offered = local.and_then(|axum::Extension(local)| local.ring);
    let hello = q
        .get("caps")
        .and_then(|caps| hello_with(caps, offered.as_deref()));
    // Only a stream whose hello named the ring may switch to it.
    let ring = RingUse {
        offered: offered.filter(|_| hello.as_ref().is_some_and(|h| h.get("ring").is_some())),
        on: std::sync::atomic::AtomicBool::new(false),
    };
    // The socket task is spawned by the upgrade, outside this request's
    // scope: carry the origin into it.
    let origin = crate::home::Origin::current();
    ws.max_message_size(MAX_BATCH_BODY_BYTES)
        .on_upgrade(move |socket| origin.scope(run(bus, agent, session, hello, ring, socket)))
        .into_response()
}

/// The shared ring as one stream uses it: offered in its `hello`, and on once
/// the client answered `ring_ready`.
struct RingUse {
    offered: Option<Arc<crate::ring::RingWriter>>,
    on: std::sync::atomic::AtomicBool,
}

impl RingUse {
    /// The ring to push through, once the client is ready for it.
    fn active(&self) -> Option<&crate::ring::RingWriter> {
        self.offered
            .as_deref()
            .filter(|_| self.on.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// Why a socket's loop ended; shared with the notify route.
pub(crate) enum Ending {
    /// The peer is gone or stopped answering: nothing to say.
    Dropped,
    /// Close with this code and reason.
    Close(u16, &'static str),
}

async fn run(
    bus: Arc<Bus>,
    agent: AgentName,
    who: Option<SessionId>,
    hello: Option<Value>,
    ring: RingUse,
    mut socket: WebSocket,
) {
    let session = match bus.open_stream_as(&agent, who.as_ref()) {
        Ok(session) => session,
        Err(e) => {
            let _ = send_json(&mut socket, error_frame(&e, None)).await;
            let reason = match e {
                MailboxError::InboxLeased { .. } => "inbox leased by another session",
                _ => "stream unavailable",
            };
            return close(socket, Ending::Close(1011, reason)).await;
        }
    };
    // First on the wire, before any push: a client that asked for
    // capabilities has them before it can read mail and acknowledge it.
    if let Some(hello) = hello {
        if send_json(&mut socket, hello).await.is_err() {
            return;
        }
    }
    let ending = serve(&bus, &session, &ring, &mut socket).await;
    // Leases return when the session drops, before the close handshake.
    drop(session);
    // Only /ws accepts error frames. The shared close helper also serves
    // /notify, whose text frames are exclusively mail wakeups.
    if matches!(ending, Ending::Close(1001, _)) {
        let _ = send_json(&mut socket, error_frame(&MailboxError::ShuttingDown, None)).await;
    }
    close(socket, ending).await;
}

pub(crate) async fn close(mut socket: WebSocket, ending: Ending) {
    if let Ending::Close(code, reason) = ending {
        let frame = CloseFrame {
            code,
            reason: reason.into(),
        };
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            socket.send(Frame::Close(Some(frame))),
        )
        .await;
    }
}

/// The shortest gap between two pushes to one stream: what arrives inside it
/// rides the next frame.
const COALESCE: Duration = Duration::from_millis(1);

/// Push mail and handle frames until something ends the stream.
async fn serve(
    bus: &Bus,
    session: &StreamSession,
    ring: &RingUse,
    socket: &mut WebSocket,
) -> Ending {
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    let mut last_heard = Instant::now();
    let mut last_push = Instant::now()
        .checked_sub(COALESCE)
        .unwrap_or_else(Instant::now);
    loop {
        // Both are enabled before the inbox is looked at: a send, or a newer
        // stream, that lands in between is not missed.
        let wake = session.wake();
        tokio::pin!(wake);
        wake.as_mut().enable();
        let gone = session.takeover();
        tokio::pin!(gone);
        gone.as_mut().enable();
        if let Some(ending) = stop_reason(bus, session) {
            return ending;
        }
        // A stream pushed to a moment ago waits out the rest of the window
        // first, so a busy room's messages leave in one frame instead of one
        // frame (one syscall, one wakeup) each. An idle stream never waits.
        let since = last_push.elapsed();
        if since < COALESCE {
            tokio::time::sleep(COALESCE - since).await;
        }
        match push_mail(bus, session, ring.active(), socket).await {
            Ok(true) => {
                last_push = Instant::now();
                // Under a steady flow this loop never reaches the select
                // below, so look at the socket between pushes: a frame the
                // peer already sent (an ack, a send, a pong) must not wait
                // for the flow to pause.
                if let Some(frame) = socket.recv().now_or_never() {
                    let ended = match frame {
                        None | Some(Err(_)) => Some(Ending::Dropped),
                        Some(Ok(frame)) => {
                            last_heard = Instant::now();
                            on_frame(bus, session, ring, socket, frame).await
                        }
                    };
                    if let Some(ending) = ended {
                        return ending;
                    }
                }
                if ping.tick().now_or_never().is_some() {
                    if let Some(ending) = on_ping(socket, last_heard).await {
                        return ending;
                    }
                }
                continue;
            }
            Ok(false) => {}
            Err(ending) => return ending,
        }
        let ended = tokio::select! {
            () = &mut wake => None,
            () = &mut gone => None,
            _ = ping.tick() => on_ping(socket, last_heard).await,
            frame = socket.recv() => match frame {
                None | Some(Err(_)) => Some(Ending::Dropped),
                Some(Ok(frame)) => {
                    last_heard = Instant::now();
                    on_frame(bus, session, ring, socket, frame).await
                }
            },
        };
        if let Some(ending) = ended {
            return ending;
        }
    }
}

/// Why the stream must end now, if it must: the server is shutting down or a
/// newer stream took this agent over.
fn stop_reason(bus: &Bus, session: &StreamSession) -> Option<Ending> {
    if bus.is_closed() {
        return Some(Ending::Close(1001, "server shutting down"));
    }
    session.taken_over().then_some(Ending::Close(
        4000,
        "replaced by a newer stream for this agent",
    ))
}

/// Send the next push, if one is ready: `Ok(true)` when it was sent (look
/// again), `Ok(false)` when there was nothing to push.
async fn push_mail(
    bus: &Bus,
    session: &StreamSession,
    ring: Option<&crate::ring::RingWriter>,
    socket: &mut WebSocket,
) -> Result<bool, Ending> {
    match bus.stream_push_frame_via(session, ring) {
        Ok(Some(push)) => send_push(socket, push)
            .await
            .map(|()| true)
            .map_err(|()| Ending::Dropped),
        Ok(None) => Ok(false),
        Err(MailboxError::ShuttingDown) => Err(Ending::Close(1001, "server shutting down")),
        Err(e) => {
            let _ = send_json(socket, error_frame(&e, None)).await;
            Err(Ending::Close(1011, "stream ended"))
        }
    }
}

/// A ping tick: close a peer silent past [`SILENCE_LIMIT`], else ping it.
async fn on_ping(socket: &mut WebSocket, last_heard: Instant) -> Option<Ending> {
    if last_heard.elapsed() > SILENCE_LIMIT {
        return Some(Ending::Close(1008, "no answer to pings"));
    }
    send_frame(socket, Frame::Ping(Vec::new().into()))
        .await
        .err()
        .map(|()| Ending::Dropped)
}

/// One received WebSocket message; `Some` when it ends the stream.
async fn on_frame(
    bus: &Bus,
    session: &StreamSession,
    ring: &RingUse,
    socket: &mut WebSocket,
    frame: Frame,
) -> Option<Ending> {
    let reply = match frame {
        Frame::Text(text) => reply_to(bus, session, ring, text.as_str()).await,
        Frame::Binary(_) => Some(error_frame(&MailboxError::InvalidBody, None)),
        Frame::Close(_) => return Some(Ending::Dropped),
        Frame::Ping(_) | Frame::Pong(_) => None,
    };
    match reply {
        Some(reply) => send_json(socket, reply)
            .await
            .err()
            .map(|()| Ending::Dropped),
        None => None,
    }
}

/// Send one frame, giving up on a peer that will not take it.
pub(crate) async fn send_frame(socket: &mut WebSocket, frame: Frame) -> Result<(), ()> {
    match tokio::time::timeout(SEND_LIMIT, socket.send(frame)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

async fn send_json(socket: &mut WebSocket, value: Value) -> Result<(), ()> {
    send_frame(socket, Frame::Text(value.to_string().into())).await
}

/// The frames for one push: `skipped` first, then the messages.
async fn send_push(socket: &mut WebSocket, push: PushFrame) -> Result<(), ()> {
    if push.skipped > 0 {
        send_json(socket, json!({"type": "skipped", "count": push.skipped})).await?;
    }
    if push.count > 0 {
        send_frame(socket, Frame::Text(push.json.into())).await?;
    }
    Ok(())
}

/// `{"type":"error","error":"stream_superseded"}`: the reply to an `ack` from a
/// stream a newer one replaced. Nothing was acknowledged, so the client must
/// not treat the mail as read: it is redelivered to the new holder.
fn superseded_frame(reference: Option<&Value>) -> Value {
    typed("error", json!({ "error": "stream_superseded" }), reference)
}

/// `{"type":"acked","ref":..,"upTo":"ID"}`: the reply to an `ack` that carried
/// a `ref`, sent once the acknowledgement has been applied. `upTo` is the id
/// acknowledged, as a string like every other message id on the wire.
pub fn acked_frame(up_to: u64, reference: &Value) -> Value {
    typed(
        "acked",
        json!({ "upTo": up_to.to_string() }),
        Some(reference),
    )
}

/// An `error` frame for `e`, carrying the request's `ref` if it had one.
fn error_frame(e: &MailboxError, reference: Option<&Value>) -> Value {
    typed("error", e.to_json(), reference)
}

/// `body` (a JSON object) with `type` and, when there is one, `ref` added.
fn typed(kind: &str, body: Value, reference: Option<&Value>) -> Value {
    let mut object = match body {
        Value::Object(map) => map,
        other => Map::from_iter([("result".to_string(), other)]),
    };
    object.insert("type".into(), json!(kind));
    if let Some(reference) = reference {
        object.insert("ref".into(), reference.clone());
    }
    Value::Object(object)
}

/// A frame a client may send, validated by [`parse_frame`].
#[derive(Debug, Clone, PartialEq)]
pub enum ClientFrame {
    /// `{"type":"ack","upTo":ID}`: everything pushed up to `up_to` is read.
    Ack {
        /// The highest message id acknowledged.
        up_to: u64,
        /// The frame's `ref`, echoed on the `acked` reply or on an error.
        reference: Option<Value>,
    },
    /// `{"type":"ring_ready","generation":"G"}`: the client reads the shared
    /// ring of generation `G` and wants references from now on.
    RingReady {
        /// The generation the client opened, as the `hello` gave it.
        generation: u64,
        /// The frame's `ref`, echoed on an error.
        reference: Option<Value>,
    },
    /// `{"type":"send","to"|"room":..,"body":..}`: one send from this
    /// stream's agent.
    Send {
        /// The frame's `ref`, echoed on the reply.
        reference: Option<Value>,
        /// The whole frame object, whose `to`, `room` and `body` are read.
        item: Value,
    },
    /// `{"type":"batch","items":[..]}`: sends applied in order.
    Batch {
        /// The frame's `ref`, echoed on the reply.
        reference: Option<Value>,
        /// The send objects; their count is checked when applied.
        items: Vec<Value>,
    },
    /// `{"type":"signed_op", ...}`: one signed room operation as this stream's
    /// agent.
    SignedOp {
        /// The frame's `ref`, echoed on the reply.
        reference: Option<Value>,
        /// The signed operation JSON object.
        item: Value,
    },
    /// `{"type":"signed_ops","items":[..]}`: signed room operations applied in
    /// order as this stream's agent.
    SignedOps {
        /// The frame's `ref`, echoed on the reply.
        reference: Option<Value>,
        /// The signed operation JSON objects.
        items: Vec<Value>,
    },
}

/// Why a client frame was refused, with its `ref` if it had one.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameError {
    /// The contract error to answer with.
    pub error: MailboxError,
    /// The frame's `ref`, if it was an object that had one.
    pub reference: Option<Value>,
}

/// Parse one client text frame.
///
/// # Errors
///
/// `invalid_body` for text that is not a JSON object, an unknown or missing
/// `type`, or a `batch` without an `items` array; `invalid_cursor` for an
/// `ack` whose `upTo` is not an id (a number, or a string of digits).
pub fn parse_frame(text: &str) -> Result<ClientFrame, FrameError> {
    let Ok(Value::Object(mut frame)) = serde_json::from_str::<Value>(text) else {
        return Err(FrameError {
            error: MailboxError::InvalidBody,
            reference: None,
        });
    };
    let reference = frame.get("ref").cloned();
    let refuse = |error| FrameError {
        error,
        reference: reference.clone(),
    };
    match frame.get("type").and_then(Value::as_str) {
        Some("ack") => frame
            .get("upTo")
            .and_then(crate::tools::uint)
            .map(|up_to| ClientFrame::Ack {
                up_to,
                reference: reference.clone(),
            })
            .ok_or_else(|| refuse(MailboxError::InvalidCursor)),
        Some("ring_ready") => frame
            .get("generation")
            .and_then(|g| g.as_str()?.parse::<u64>().ok())
            .map(|generation| ClientFrame::RingReady {
                generation,
                reference: reference.clone(),
            })
            .ok_or_else(|| refuse(MailboxError::InvalidBody)),
        Some("send") => Ok(ClientFrame::Send {
            reference: reference.clone(),
            item: Value::Object(frame),
        }),
        Some("batch") => match frame.remove("items") {
            Some(Value::Array(items)) => Ok(ClientFrame::Batch { reference, items }),
            _ => Err(refuse(MailboxError::InvalidBody)),
        },
        Some("signed_op") => Ok(ClientFrame::SignedOp {
            reference: reference.clone(),
            item: Value::Object(frame),
        }),
        Some("signed_ops") => match frame.remove("items") {
            Some(Value::Array(items)) => Ok(ClientFrame::SignedOps { reference, items }),
            _ => Err(refuse(MailboxError::InvalidBody)),
        },
        _ => Err(refuse(MailboxError::InvalidBody)),
    }
}

/// Handle one client text frame; the reply to send, if any.
async fn reply_to(bus: &Bus, session: &StreamSession, ring: &RingUse, text: &str) -> Option<Value> {
    match parse_frame(text) {
        Err(e) => Some(error_frame(&e.error, e.reference.as_ref())),
        Ok(ClientFrame::RingReady {
            generation,
            reference,
        }) => {
            if ring
                .offered
                .as_ref()
                .is_some_and(|r| r.generation() == generation)
            {
                ring.on.store(true, std::sync::atomic::Ordering::Relaxed);
                None
            } else {
                Some(error_frame(&MailboxError::InvalidBody, reference.as_ref()))
            }
        }
        Ok(ClientFrame::Ack { up_to, reference }) => match bus.stream_ack_report(session, up_to) {
            Ok(Some(report)) => reference.map(|r| {
                let mut frame = acked_frame(up_to, &r);
                if report.uncommitted {
                    frame["warning"] = json!(crate::bus::ACK_NOT_COMMITTED);
                }
                frame
            }),
            Ok(None) => Some(superseded_frame(reference.as_ref())),
            Err(e) => Some(error_frame(&e, reference.as_ref())),
        },
        Ok(ClientFrame::Send { reference, item }) => {
            Some(send_one(bus, session, &item, reference.as_ref()).await)
        }
        Ok(ClientFrame::Batch { reference, items }) => {
            Some(send_batch(bus, session, &items, reference.as_ref()).await)
        }
        Ok(ClientFrame::SignedOp { reference, item }) => {
            Some(signed_op_one(bus, session, &item, reference.as_ref()).await)
        }
        Ok(ClientFrame::SignedOps { reference, items }) => {
            Some(signed_op_batch(bus, session, &items, reference.as_ref()).await)
        }
    }
}

/// The `send_message` parameters for one send from this stream's agent.
fn send_params(session: &StreamSession, item: &Value) -> Value {
    let mut map = Map::new();
    map.insert("from".into(), Value::String(session.name().to_string()));
    if let Some(v) = item.get("to") {
        map.insert("to".into(), v.clone());
    }
    if let Some(v) = item.get("room") {
        map.insert("room".into(), v.clone());
    }
    if let Some(v) = item.get("body") {
        map.insert("body".into(), v.clone());
    }
    if let Some(v) = item.get("idempotency_key") {
        map.insert("idempotency_key".into(), v.clone());
    }
    if let Some(v) = item.get("counter") {
        map.insert("counter".into(), v.clone());
    }
    if let Some(v) = item.get("signature") {
        map.insert("signature".into(), v.clone());
    }
    Value::Object(map)
}

/// Bind `item`'s `agent` to `session.name()`, rejecting a frame that tries to
/// act as another agent.
fn bind_signed_agent(session: &StreamSession, item: &Value) -> Result<Value, MailboxError> {
    let Some(obj) = item.as_object() else {
        return Err(MailboxError::InvalidBody);
    };
    if let Some(given) = obj.get("agent").filter(|v| !v.is_null()) {
        let Some(name) = given.as_str() else {
            return Err(MailboxError::InvalidBody);
        };
        if !name.eq_ignore_ascii_case(session.name()) {
            return Err(MailboxError::InvalidBody);
        }
    }
    let mut bound = obj.clone();
    bound.insert("agent".into(), Value::String(session.name().to_string()));
    Ok(Value::Object(bound))
}

async fn signed_op_one(
    bus: &Bus,
    session: &StreamSession,
    item: &Value,
    reference: Option<&Value>,
) -> Value {
    let bound = match bind_signed_agent(session, item) {
        Ok(v) => v,
        Err(e) => return error_frame(&e, reference),
    };
    match crate::signed_api::signed_op(bus, &bound).await {
        Ok(outcome) => typed("receipt", outcome, reference),
        Err(e) => error_frame(&e, reference),
    }
}

async fn signed_op_batch(
    bus: &Bus,
    session: &StreamSession,
    items: &[Value],
    reference: Option<&Value>,
) -> Value {
    if !(1..=crate::signed_api::MAX_SIGNED_BATCH).contains(&items.len()) {
        return error_frame(&MailboxError::InvalidBody, reference);
    }
    let mut out = vec![Value::Null; items.len()];
    let mut good = Vec::new();
    let mut order = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match bind_signed_agent(session, item) {
            Ok(bound) => {
                good.push(bound);
                order.push(i);
            }
            Err(e) => out[i] = e.to_json(),
        }
    }
    if !good.is_empty() {
        match crate::signed_api::signed_ops(bus, &good).await {
            Ok(Value::Array(results)) => {
                for (i, res) in order.into_iter().zip(results) {
                    out[i] = res;
                }
            }
            Ok(_) => return error_frame(&MailboxError::InvalidBody, reference),
            Err(e) => return error_frame(&e, reference),
        }
    }
    typed("signed_ops", json!({ "results": out }), reference)
}

async fn send_one(
    bus: &Bus,
    session: &StreamSession,
    item: &Value,
    reference: Option<&Value>,
) -> Value {
    match crate::tools::send_message(bus, &send_params(session, item)).await {
        Ok(receipt) => typed("receipt", receipt, reference),
        Err(e) => error_frame(&e, reference),
    }
}

async fn send_batch(
    bus: &Bus,
    session: &StreamSession,
    items: &[Value],
    reference: Option<&Value>,
) -> Value {
    match crate::tools::send_batch(bus, items, |item| Cow::Owned(send_params(session, item))).await
    {
        Ok(results) => typed("batch", json!({ "results": results }), reference),
        Err(e) => error_frame(&e, reference),
    }
}
