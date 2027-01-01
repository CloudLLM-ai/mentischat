//! REST surface: same behaviors as the MCP tools, on the shared bus.
//!
//! Success is always 200 + JSON (no 201/204). Errors map once via
//! [`MailboxError::http_status`] + [`MailboxError::to_json`]. Inbox pulls
//! mutate state and history pages hold message text, so both answer with
//! `Cache-Control: no-store`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use serde_json::{json, Value};

use crate::bus::Bus;
use crate::errors::MailboxError;
use crate::gateway_link::GatewayLink;

type Ctx = Arc<Bus>;

pub use crate::tools::MAX_BATCH_SEND;
/// Largest `POST /messages/batch` request body: 16 MiB, room for a full batch
/// of bodies of a few tens of KiB (the 1 MiB limit of every other route would
/// cap a batch of large messages at 16 of them).
pub const MAX_BATCH_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Build the REST router (merged into the app next to `/mcp`).
pub fn router(bus: Ctx) -> Router {
    Router::new()
        .merge(crate::backup::api::routes(bus.clone(), false))
        .merge(crate::update::routes(bus.clone(), false))
        .route("/agents", post(register).get(list))
        .route("/agents/{agent}", delete(deregister_one))
        .route("/agents/{agent}/key", put(put_key).get(get_key))
        .route("/agents/{agent}/key/rotate", post(rotate_key))
        .route("/agents/{agent}/whois", get(whois))
        .route("/agents/{agent}/role", put(put_role))
        .route("/agents/{agent}/keypackages", put(put_key_packages))
        .route("/agents/{agent}/keypackages/take", post(take_key_package))
        .route("/messages", post(send_msg))
        // A batch may carry many messages, so it alone gets a larger body
        // limit than the 1 MiB the rest of the daemon allows.
        .route(
            "/messages/batch",
            post(send_batch).layer(DefaultBodyLimit::max(MAX_BATCH_BODY_BYTES)),
        )
        // A pull marks mail read, so HEAD (which axum would otherwise send to
        // the GET handler) is refused rather than consuming mail it does not
        // return.
        .route("/inboxes/{agent}", get(pull).head(method_not_allowed))
        .route("/inboxes/{agent}/ack", post(ack))
        .route("/history/{agent}", get(history))
        .route("/rooms", post(create_room).get(list_rooms))
        .route("/rooms/{room}/members", post(join_room))
        .route("/rooms/{room}/members/{agent}", delete(leave_room))
        .route("/rooms/{room}/invitations", post(invite))
        .route("/rooms/{room}/topics", post(set_topic).get(list_topics))
        .route("/rooms/{room}/topics/{id}/close", post(close_topic))
        .route("/signed/ops", post(signed_op))
        .route("/signed/rooms/{room}", get(signed_room))
        .route("/signed/rooms/{room}/welcome", get(signed_welcome))
        .route("/ws", get(crate::ws::upgrade))
        .route("/notify", get(crate::notify::upgrade))
        .route("/skill", get(skill))
        .route("/health", get(health))
        .route("/home", get(home))
        .route("/home/proof", get(home_proof))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .with_state(bus)
}

/// The contract error response: [`MailboxError::http_status`] and the
/// [`MailboxError::to_json`] object. Every REST and WebSocket-upgrade failure
/// goes through here, so handlers can propagate with `?`.
impl IntoResponse for MailboxError {
    fn into_response(self) -> Response {
        (self.http_status(), Json(self.to_json())).into_response()
    }
}

/// What a handler answers: 200 + JSON, or a contract error.
type Reply = Result<Json<Value>, MailboxError>;

/// Serialise a pull result with `Cache-Control: no-store` — it mutates live
/// state and must never be cached. Written straight from the page type (no
/// `Value` tree); its fields are declared in sorted key order.
fn no_store_response(value: impl serde::Serialize) -> Response {
    let mut resp = Json(value).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp
}

/// Parse a JSON request body; any extractor rejection is a client error.
fn json_body(body: Result<Json<Value>, JsonRejection>) -> Result<Value, MailboxError> {
    body.map(|Json(v)| v).map_err(|_| MailboxError::InvalidBody)
}

/// The `{agent}` path segment, raw: a segment axum cannot decode (invalid
/// percent-encoding or UTF-8) is an `invalid_name` like any other bad name,
/// not axum's plain-text 400. The tools validate the name itself.
fn path_agent(path: Result<Path<String>, PathRejection>) -> Result<String, MailboxError> {
    path.map(|Path(raw)| raw)
        .map_err(|_| MailboxError::InvalidName {
            agent: String::new(),
        })
}

/// The query parameters named `keys` as the JSON object the tools take
/// (absent ones are `null`, which the tools treat as omitted).
fn query_params(q: &HashMap<String, String>, keys: &[&str]) -> Value {
    keys.iter()
        .map(|key| ((*key).to_string(), json!(q.get(*key))))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// `GET /skill`: the operating skill as Markdown, for agents that cannot read
/// MCP resources.
async fn skill() -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )],
        crate::skill::SKILL,
    )
}

/// `POST /agents` `{ "agent", "provider"?, "description"?, "reclaim"?,
/// "counter"?, "signature"? }`: register, with an optional reclaim proof.
async fn register(State(bus): State<Ctx>, body: Result<Json<Value>, JsonRejection>) -> Reply {
    Ok(Json(
        crate::signed_api::register(&bus, &json_body(body)?).await?,
    ))
}

/// `GET /agents?after=&limit=` — roster sorted by name ascending, one page,
/// plus free names.
async fn list(
    State(bus): State<Ctx>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    Ok(Json(
        crate::tools::list_agents(&bus, &query_params(&q, &["after", "limit"])).await?,
    ))
}

/// `DELETE /agents/{agent}?counter=&signature=`: deregister, with the proof
/// a key-bound name needs.
async fn deregister_one(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let params = query_params(&q, &["counter", "signature"]);
    Ok(Json(
        crate::signed_api::deregister(&bus, &path_agent(path)?, &params).await?,
    ))
}

/// `POST /messages` `{ "from", "to", "body" }` — same as send_message.
async fn send_msg(State(bus): State<Ctx>, body: Result<Json<Value>, JsonRejection>) -> Reply {
    Ok(Json(
        crate::tools::send_message(&bus, &json_body(body)?).await?,
    ))
}

/// `POST /messages/batch` `[{ "from", "to" | "room", "body" }, ...]` — up to
/// [`MAX_BATCH_SEND`] sends in one request. Each item is validated and
/// applied exactly like `POST /messages`, in order, and answers with its
/// receipt or its contract error object at the same position of the response
/// array: one failing item does not stop or undo the others. A body that is
/// not an array of 1 to [`MAX_BATCH_SEND`] items is `invalid_body`.
async fn send_batch(State(bus): State<Ctx>, body: Result<Json<Value>, JsonRejection>) -> Reply {
    let body = json_body(body)?;
    let Value::Array(items) = &body else {
        return Err(MailboxError::InvalidBody);
    };
    let results = crate::tools::send_batch(&bus, items, Cow::Borrowed).await?;
    Ok(Json(Value::Array(results)))
}

/// `GET /inboxes/{agent}?wait_ms=&limit=&session=&lease_ms=` — same as
/// check_inbox: returned messages are marked read. `session` names this
/// running session (see [`crate::bus::SessionId`]); another session holding
/// the inbox lease makes the call fail `inbox_leased`.
///
/// With `lease_ms` the pull is opt-in *leased*: the page is not marked read
/// but held for that many milliseconds (1 to 300000), and the reply's `lease`
/// object gives the id to acknowledge with `POST /inboxes/{agent}/ack`. See
/// [`crate::bus::Bus::check_inbox_leased`]. Without it nothing differs from a
/// plain pull.
async fn pull(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Response, MailboxError> {
    let agent = path_agent(path)?;
    let Query(q) = query.map_err(|_| MailboxError::InvalidWait)?;
    let mut params = query_params(&q, &["wait_ms", "limit", "session", "lease_ms"]);
    params["agent"] = json!(agent);
    Ok(no_store_response(
        crate::tools::check_inbox_leased(&bus, &params).await?,
    ))
}

/// `POST /inboxes/{agent}/ack` `{ "up_to", "page"?, "session"? }` — acknowledge
/// the page a leased pull returned (`up_to` is its `lease.ack`, `page` its
/// `lease.page`, which binds the ack to that page): the mail is
/// marked read and the lease ends. Answers `{ acked, agent, upTo,
/// warnings? }`; `acked` 0 means nothing was left to acknowledge. Safe to
/// repeat.
async fn ack(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, MailboxError> {
    let mut params = json_body(body)?;
    let Some(object) = params.as_object_mut() else {
        return Err(MailboxError::InvalidBody);
    };
    object.insert("agent".to_string(), json!(path_agent(path)?));
    Ok(no_store_response(crate::tools::ack_inbox(&bus, &params)?))
}

/// `GET /history/{agent}?with=&room=&before=` — same as the history tool.
async fn history(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Response, MailboxError> {
    let agent = path_agent(path)?;
    let Query(q) = query.map_err(|_| MailboxError::InvalidCursor)?;
    let mut params = query_params(&q, &["with", "room", "before"]);
    params["agent"] = json!(agent);
    Ok(no_store_response(
        crate::tools::history(&bus, &params).await?,
    ))
}

/// `POST /rooms` `{ "agent", "room", "private"?, "description"? }` — same as
/// create_room.
async fn create_room(State(bus): State<Ctx>, body: Result<Json<Value>, JsonRejection>) -> Reply {
    Ok(Json(
        crate::tools::create_room(&bus, &json_body(body)?).await?,
    ))
}

/// `GET /rooms?agent=&after=&limit=` — same as list_rooms.
async fn list_rooms(
    State(bus): State<Ctx>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let params = query_params(&q, &["agent", "after", "limit"]);
    Ok(Json(crate::tools::list_rooms(&bus, &params).await?))
}

/// The `{room}` path segment, as `path_name` does for agents.
fn path_room(path: Result<Path<String>, PathRejection>) -> Result<String, MailboxError> {
    path.map(|Path(raw)| raw)
        .map_err(|_| MailboxError::InvalidRoom {
            room: String::new(),
        })
}

/// A request body that must be a JSON object, with the path's `room` set in
/// it (the path wins over a `room` in the body).
fn body_with_room(
    body: Result<Json<Value>, JsonRejection>,
    room: String,
) -> Result<Value, MailboxError> {
    let mut v = json_body(body)?;
    let Some(object) = v.as_object_mut() else {
        return Err(MailboxError::InvalidBody);
    };
    object.insert("room".to_string(), Value::String(room));
    Ok(v)
}

/// The JSON body of a `/rooms/{room}/...` request with the path's room set
/// in it.
fn room_request(
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Value, MailboxError> {
    let room = path_room(path)?;
    body_with_room(body, room)
}

/// `POST /rooms/{room}/members` `{ "agent" }` — same as join_room.
async fn join_room(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    Ok(Json(
        crate::tools::join_room(&bus, &room_request(path, body)?).await?,
    ))
}

/// `POST /rooms/{room}/invitations` `{ "agent", "invitee" }` — same as invite.
async fn invite(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    Ok(Json(
        crate::tools::invite(&bus, &room_request(path, body)?).await?,
    ))
}

/// `DELETE /rooms/{room}/members/{agent}` — same as leave_room.
async fn leave_room(
    State(bus): State<Ctx>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Reply {
    let Path((room, agent)) = path.map_err(|_| MailboxError::InvalidRoom {
        room: String::new(),
    })?;
    Ok(Json(
        crate::tools::leave_room(&bus, &json!({ "agent": agent, "room": room })).await?,
    ))
}

/// `PUT /agents/{agent}/key` `{ "public_key", "signature" }` — bind an
/// Ed25519 key to the roster name (see `docs/SIGNED_ROOMS.md`).
async fn put_key(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let agent = path_agent(path)?;
    Ok(Json(
        crate::signed_api::register_key(&bus, &agent, &json_body(body)?).await?,
    ))
}

/// `GET /agents/{agent}/key` — the bound key, `publicKey` null when none.
async fn get_key(State(bus): State<Ctx>, path: Result<Path<String>, PathRejection>) -> Reply {
    Ok(Json(
        crate::signed_api::get_key(&bus, &path_agent(path)?).await?,
    ))
}

/// `POST /agents/{agent}/key/rotate` `{ "new_key", "counter", "signature", "proof" }`
/// — replace the bound key, signed by the old one.
async fn rotate_key(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let agent = path_agent(path)?;
    Ok(Json(
        crate::signed_api::rotate_key(&bus, &agent, &json_body(body)?).await?,
    ))
}

/// `PUT /agents/{agent}/role` `{ "role", "target"?, "counter"?, "signature"? }` — the
/// caller's own role or a signed assignment to another agent via `target`.
async fn put_role(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let agent = path_agent(path)?;
    Ok(Json(
        crate::signed_api::set_role(&bus, &agent, &json_body(body)?).await?,
    ))
}

/// `POST /rooms/{room}/topics` `{ "agent", "topic_id"?, "title"?, "progress"?,
/// "note"?, "counter"?, "signature"? }` — open or change a topic of the room.
async fn set_topic(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let room = path_room(path)?;
    Ok(Json(
        crate::signed_api::set_topic(&bus, &room, &json_body(body)?).await?,
    ))
}

/// `POST /rooms/{room}/topics/{id}/close` `{ "agent", "counter"?, "signature"? }`
/// — close a topic of the room.
async fn close_topic(
    State(bus): State<Ctx>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let Path((room, id)) = path.map_err(|_| MailboxError::InvalidRoom {
        room: String::new(),
    })?;
    Ok(Json(
        crate::signed_api::close_topic(&bus, &room, &id, &json_body(body)?).await?,
    ))
}

/// `GET /rooms/{room}/topics?agent=` — the room's active topics.
async fn list_topics(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let room = path_room(path)?;
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let params = json!({ "agent": q.get("agent"), "room": room });
    Ok(Json(crate::tools::list_topics(&bus, &params)?))
}

/// `GET /agents/{agent}/whois` — key, fingerprint, provider, description.
async fn whois(State(bus): State<Ctx>, path: Result<Path<String>, PathRejection>) -> Reply {
    Ok(Json(
        crate::signed_api::whois(&bus, &path_agent(path)?).await?,
    ))
}

/// `PUT /agents/{agent}/keypackages` `{ "counter", "key_packages", "signature" }`
/// — offer MLS KeyPackages (see `docs/SIGNED_ROOMS.md`, phase 2).
async fn put_key_packages(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let agent = path_agent(path)?;
    Ok(Json(
        crate::signed_api::publish_key_packages(&bus, &agent, &json_body(body)?).await?,
    ))
}

/// `POST /agents/{agent}/keypackages/take` `{ "requester" }` — one KeyPackage;
/// an ordinary one is used up, the last-resort one is not. Rate limited.
async fn take_key_package(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    Ok(Json(
        crate::signed_api::take_key_package(&bus, &path_agent(path)?, &json_body(body)?).await?,
    ))
}

/// `GET /signed/rooms/{room}/welcome?agent=` — the invitee's pending MLS Welcome.
async fn signed_welcome(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let room = path_room(path)?;
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let agent = q.get("agent").map_or("", String::as_str);
    Ok(Json(
        crate::signed_api::signed_welcome(&bus, &room, agent).await?,
    ))
}

/// `POST /signed/ops` — one signed room operation (create, invite, join,
/// leave, remove, send), or an array of them applied in order.
async fn signed_op(State(bus): State<Ctx>, body: Result<Json<Value>, JsonRejection>) -> Reply {
    let body = json_body(body)?;
    Ok(Json(match &body {
        Value::Array(items) => crate::signed_api::signed_ops(&bus, items).await?,
        one => crate::signed_api::signed_op(&bus, one).await?,
    }))
}

/// `GET /signed/rooms/{room}?agent=` — a signed room's members and their keys.
async fn signed_room(
    State(bus): State<Ctx>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let room = path_room(path)?;
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let agent = q.get("agent").map_or("", String::as_str);
    Ok(Json(
        crate::signed_api::signed_room(&bus, &room, agent).await?,
    ))
}

/// `GET /health` — `{ ok, agents, pending, read, ready, persistence, journal, version, features }`;
/// `features` lists what this daemon honours beyond 0.5 (see [`crate::FEATURES`],
/// and `signed_v2` when it has a home id), and `home` is that id (see
/// [`crate::home`]);
/// counts and a failure class only. `journal` is the mail journal's
/// [`JournalHealth`](crate::bus::JournalHealth): `mode` (`off`, `unsynced`,
/// `normal`, `full`), `pending_ops`, `pending_bytes`, `dropped_ops` and
/// `last_commit_age_ms` (null before the first commit). `ok` keeps meaning the daemon answers;
/// `ready` is false while a required SQLite write is waiting to be
/// reconciled. On the loopback listener of a daemon it adds `gateway`: the
/// HTTP gateway's state (see
/// [`GatewayState::to_json`](crate::gateway_link::GatewayState::to_json)). The
/// remote listener and a router built without a runtime configuration carry
/// no `gateway` field.
/// A random id fixed for this process's lifetime and reported in `/health` as
/// `boot_id`. A restart gives the new process a different one, so a page can
/// tell "the daemon restarted" from "the old daemon is still answering".
pub fn boot_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

async fn health(State(bus): State<Ctx>, gateway: Option<Extension<Arc<GatewayLink>>>) -> Reply {
    let stats = bus.stats().await?;
    let persistence = bus.persistence_health();
    let mut features = crate::FEATURES.to_vec();
    if bus.signed_v2() {
        features.push(crate::FEATURE_SIGNED_V2);
    }
    let mut body = json!({
        "ok": true,
        "agents": stats.agents,
        "pending": stats.unread,
        "read": stats.read,
        "ready": persistence.status == crate::bus::PersistenceStatus::Healthy,
        "persistence": persistence,
        "journal": bus.journal_health(),
        "welcome": bus.welcome_stats().snapshot(),
        "version": env!("CARGO_PKG_VERSION"),
        "boot_id": boot_id(),
        "features": features,
    });
    if let Some(home) = bus.home() {
        body["home"] = json!(home.to_hex());
    }
    if let Some(Extension(link)) = gateway {
        body["gateway"] = link.state().to_json(std::time::SystemTime::now());
    }
    Ok(Json(body))
}

/// `GET /home`: this daemon's identity, `{"home": "<64 hex>", "fingerprint":
/// "<eight groups of four hex digits>"}`, for a client to pin on first
/// contact (see [`crate::home`]). Needs no signature. A bus without a home id
/// answers `not_found`.
async fn home(State(bus): State<Ctx>) -> Reply {
    let home = bus.home().ok_or(MailboxError::NotFound)?;
    Ok(Json(json!({
        "home": home.to_hex(),
        "fingerprint": home.fingerprint(),
    })))
}

/// `GET /home/proof?nonce=<32 hex digits>`: the daemon's proof that it holds
/// the key behind its home id, `{"home": "<64 hex>", "sig": "<128 hex>"}`:
/// a signature by `home.key` over
/// [`home_proof_payload`](crate::home::home_proof_payload) for the client's
/// nonce and the request's `Host` (the authority the client dialed). Needs no
/// signature. `invalid_body` for a missing or malformed nonce or `Host`;
/// `not_found` for a bus without a home key, and, over the remote listener,
/// for a `Host` other than the configured `MENTISCHAT_PUBLIC_HOST`.
async fn home_proof(
    State(bus): State<Ctx>,
    headers: axum::http::HeaderMap,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Reply {
    let Query(q) = query.map_err(|_| MailboxError::InvalidBody)?;
    let nonce = q
        .get("nonce")
        .filter(|n| {
            n.len() == 2 * crate::home::PROOF_NONCE_LEN && n.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .and_then(|n| crate::signed::hex_decode::<{ crate::home::PROOF_NONCE_LEN }>(n).ok())
        .ok_or(MailboxError::InvalidBody)?;
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| h.len() <= 255)
        .ok_or(MailboxError::InvalidBody)?;
    if crate::home::Origin::current() == crate::home::Origin::Remote && !bus.host_is_ours(host) {
        return Err(MailboxError::NotFound);
    }
    let sig = bus.prove_home(&nonce, host).ok_or(MailboxError::NotFound)?;
    let home = bus.home().ok_or(MailboxError::NotFound)?;
    Ok(Json(json!({ "home": home.to_hex(), "sig": sig.to_hex() })))
}

/// Unknown REST path.
async fn not_found() -> MailboxError {
    MailboxError::NotFound
}

/// Known REST path, method it does not serve.
async fn method_not_allowed() -> MailboxError {
    MailboxError::MethodNotAllowed
}

#[cfg(test)]
mod boot_tests {
    /// The boot id is stable inside a process and a 32-hex random value, so a
    /// restarted daemon reports a different one.
    #[test]
    fn boot_id_is_stable_and_random_looking() {
        let id = super::boot_id();
        assert_eq!(id, super::boot_id());
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
