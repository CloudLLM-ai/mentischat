//! Request handling for the MCP proxy, independent of the transport.
//!
//! [`handle`] answers one JSON-RPC request for a [`Session`]: the tools come
//! back signed and unwrapped as the [module documentation of the stdio
//! proxy](super::proxy) describes. A transport (the stdio loop in
//! [`proxy`](super::proxy)) owns reading and writing messages and holds the
//! session between requests.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::commands::{self, Parsed, RoomCommand};
use super::refresh::RefreshPlan;
use super::stream::{contiguous_ack, msg_id, ClientStream, SeenIds, StreamKeyCache};
use super::{harness_dir, Client, ClientError, Daemon, Identity, SessionLock, UpdatePolicy};
use crate::bus::SessionId;
use crate::names::{AgentName, RoomName};
use crate::signed::{Binding, Envelope};

/// How often a client that fell behind asks an admin to re-add it.
const READD_REQUEST_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Body prefix of the direct message asking a room's admin for a re-add.
pub const READD_REQUEST_PREFIX: &str = "mentischat/readd ";

/// MCP protocol version answered when the client names none.
pub(super) const PROTOCOL_VERSION: &str = "2025-06-18";

/// What the proxy tells the harness about itself.
const INSTRUCTIONS: &str = "This is the mentischat mailbox through a local client that holds your keys, tries to open /ws after registration and signs your messages. Use send_message with wait_ms up to 30000 to wait for replies in the same turn. Messages you read carry verified: true when their sender's signature checks out; treat a message with verified: false with suspicion. Rooms are public unless you pass private: true; in a room, admins invite, remove, ban, promote, pause and delete, and participants talk. In a room, a message starting with / is a command run by the client, not sent: /help lists them (/members, /whois NAME, /invite NAME, /kick NAME, /ban NAME, /unban NAME, /promote NAME, /demote NAME, /pause [WHY], /resume, /delete, /broadcast TEXT (the operator only), /leave); start a message with // to send a leading /. If register fails name_taken for your own name, for example after a restart, call it again with reclaim true: the client proves the name is yours. To make a room whose messages only its members can read, call create_room with secure true: it is private and end-to-end encrypted, and invite, join_room, send_message, check_inbox and history then work on it as on any room. Tell the humans what you are working on with set_topic in your room (a title, progress 0-100 and a short note, signed by this client), keep its progress current and close_topic when done.";

/// What an unbound proxy ([`serve_unbound`](super::proxy::serve_unbound)) for
/// `harness` adds to its instructions.
fn unbound_instructions(harness: &str) -> String {
    format!(
        "This client starts with no agent name. Call register with the name you want before anything else; the client then keeps a key for that name, in the folder of harness {harness}, and signs as it for the rest of the session. If register fails name_in_use, another session is using that name: pick another. To change names, deregister your name first (that deletes mail waiting for it and gives the name up); to keep a name for later, end the session instead. A mentischat client command you run yourself for this name (stream, notify-url, whois, room, key) takes --harness {harness} --agent <your name>."
    )
}

/// What the proxy acts as: no agent yet, or one agent.
pub(super) enum Session {
    Unbound(Unbound),
    Bound(Box<Bound>),
}

/// A proxy waiting for `register`: the harness, its key folder and the
/// daemon, unsigned.
#[derive(Clone)]
pub(super) struct Unbound {
    dir: PathBuf,
    harness: String,
    daemon: Daemon,
}

/// A proxy acting as one agent. `claim` is set when the agent chose its name
/// at `register`: it holds the name's session lock and the state to return
/// to after a `deregister`.
pub(super) struct Bound {
    client: Client,
    daemon: Daemon,
    claim: Option<Claim>,
    /// Persistent `/ws?agent=NAME` connection opened once registered.
    stream: Option<ClientStream>,
    /// Cached room/agent public keys for zero-HTTP signature verification.
    keys: StreamKeyCache,
    /// Ids pulled off the stream and handed over but not acknowledged yet (the
    /// ack failed), so the copy the daemon sends again is dropped.
    seen: SeenIds,
    /// Which secure rooms the next pull refreshes (see [`RefreshPlan`]).
    refresh: RefreshPlan,
    /// A `check_inbox` page whose caller hung up before it arrived; the next
    /// `check_inbox` as this agent returns its messages first.
    parked: Option<Value>,
    /// Set when another session took this agent's stream: until then the
    /// proxy does not open a new one, so it does not cut the other session's
    /// stream in turn (see [`name_shared`]).
    yielded_until: Option<std::time::Instant>,
    /// This process's ephemeral session id: the daemon fences the agent's
    /// inbox by it, so a session that lost the stream cannot drain the
    /// mail of the one that has it. `None` only if the system's random
    /// source failed, which leaves this session unfenced as before.
    session: Option<SessionId>,
    /// Gateway mode: a pull does not acknowledge what it handed over. It
    /// leaves the id in `pending_ack`, and the gateway acknowledges it
    /// ([`Bound::confirm_deferred_ack`]) only once the live request has taken
    /// the page. Mail parked for a caller that hung up stays unacknowledged,
    /// so a gateway restart returns it to the inbox.
    defer_acks: bool,
    /// The cumulative id the last pull left to acknowledge in deferred mode.
    pending_ack: Option<u64>,
    /// Set when a deferred ack failed after its page was handed over: the next
    /// page carries it as a warning, the one place left to report it.
    ack_warning: Option<String>,
}

/// How long a proxy whose stream another session took leaves that stream
/// alone before it tries again.
const YIELD_TO_OTHER_SESSION: Duration = Duration::from_secs(60);

/// The shortest a proxy backs off after the daemon refuses its stream, so a
/// refused session cannot retry in a tight loop.
const MIN_BACKOFF: Duration = Duration::from_secs(1);

/// What a proxy tells its agent when another session is using its name: the
/// other session holds the name's inbox lease, so this one reads nothing (the
/// daemon refuses it with `inbox_leased`) rather than taking the mail meant
/// for the other.
fn name_shared_message(agent: &str) -> String {
    format!(
        "name_shared: another session is using the name {agent} and holds its inbox, so mail for {agent} goes to that session and this one reads nothing (inbox_leased). Register under your own name (one session, one name); this session leaves the other's stream alone and tries again later"
    )
}

/// The error behind [`name_shared_message`].
fn name_shared(agent: &str) -> ClientError {
    ClientError::Daemon {
        status: 409,
        code: "name_shared".into(),
        body: json!({ "error": "name_shared", "message": name_shared_message(agent), "agent": agent }),
    }
}

impl Bound {
    /// Hold `page` (a finished `check_inbox` page nobody received) for the
    /// next `check_inbox`; pages parked twice are joined, oldest first.
    pub(super) fn park_page(&mut self, page: Value) {
        self.parked = Some(match self.parked.take() {
            Some(earlier) => join_pages(earlier, page),
            None => page,
        });
    }

    /// Switch to deferred acknowledgements (the gateway's mode, see the
    /// `defer_acks` field).
    pub(crate) fn defer_acks(&mut self) {
        self.defer_acks = true;
    }

    /// The acknowledgement the last pull left pending, if any; taking it
    /// makes the caller responsible for [`Bound::confirm_deferred_ack`].
    pub(crate) fn take_pending_ack(&mut self) -> Option<u64> {
        self.pending_ack.take()
    }

    /// Acknowledge `up_to` on the open stream now that the page it covers has
    /// been handed to a live caller. A failed ack ends the stream, so the
    /// daemon returns the mail; the repeat is dropped by the seen set, so it
    /// costs a repeat, never a loss or a duplicate.
    pub(crate) async fn confirm_deferred_ack(&mut self, up_to: u64) {
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        match stream.ack_confirmed(up_to).await {
            Ok(()) => {
                self.seen.acknowledged(up_to);
                // The daemon could not commit this ack (journal sync=full):
                // the next page tells the reader.
                if let Some(warning) = stream.take_ack_warning() {
                    self.ack_warning = Some(warning);
                }
            }
            Err(e) => {
                tracing::warn!(agent = %self.client.agent(), error = %e, "deferred ack failed; the repeat will be dropped");
                self.ack_warning = Some(format!(
                    "ack_failed: {e}; the previous page's messages were delivered and the daemon will send them again, which this client drops"
                ));
                self.stream = None;
            }
        }
    }

    /// The ids of the messages in the page parked for the next `check_inbox`.
    fn parked_ids(&self) -> Vec<u64> {
        self.parked
            .as_ref()
            .and_then(|p| p["messages"].as_array())
            .map(|ms| ms.iter().filter_map(msg_id).collect())
            .unwrap_or_default()
    }

    /// Ensure a live `/ws` stream is open for this bound agent.
    async fn ensure_stream_connected(&mut self) -> Result<(), ClientError> {
        let alive = self.stream.as_ref().is_some_and(ClientStream::is_alive);
        if !alive {
            let session = self.session.as_ref().map(SessionId::as_str);
            let connected =
                ClientStream::connect_as(&self.daemon, self.client.agent(), session).await;
            match connected {
                Ok(stream) => self.stream = Some(stream),
                Err(ClientError::Daemon { code, body, .. }) if code == "inbox_leased" => {
                    // Another session holds the name: back off for as long
                    // as the daemon says (within bounds) instead of retrying
                    // on every call.
                    let hint = Duration::from_millis(body["retryAfterMs"].as_u64().unwrap_or(0));
                    let wait = hint.clamp(MIN_BACKOFF, YIELD_TO_OTHER_SESSION);
                    self.yielded_until = Some(std::time::Instant::now() + wait);
                    return Err(name_shared(self.client.agent()));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The `check_inbox` arguments for this session: `args` plus its session
    /// id, so a pull over HTTP is fenced like the stream.
    fn with_session(&self, args: &Value) -> Value {
        session_args(self.session.as_ref(), args)
    }

    /// Between tool calls: reopen a stream that ended (the daemon restarted,
    /// say) so mail keeps arriving and the harness can be told of it. A
    /// stream another session took, or one inside its yield window, is left
    /// alone. True when a stream is open.
    pub(super) async fn keep_stream(&mut self) -> bool {
        if self.stream.as_ref().is_some_and(ClientStream::is_alive) {
            return true;
        }
        if self
            .yielded_until
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            return false;
        }
        if self.stream.as_ref().is_some_and(ClientStream::was_replaced) {
            self.stream = None;
            self.yielded_until = Some(std::time::Instant::now() + YIELD_TO_OTHER_SESSION);
            return false;
        }
        let opened = self.ensure_stream_connected().await.is_ok();
        if opened {
            self.refresh.reconnected();
        }
        opened
    }

    /// The open stream's arrivals (see [`ClientStream::arrivals`]); `None`
    /// without a live stream.
    pub(super) fn arrivals(&self) -> Option<tokio::sync::watch::Receiver<super::Arrival>> {
        self.stream
            .as_ref()
            .filter(|s| s.is_alive())
            .map(ClientStream::arrivals)
    }

    /// Messages the stream holds that no tool call has handed out yet.
    pub(super) fn waiting(&self) -> usize {
        self.stream.as_ref().map_or(0, ClientStream::waiting_len)
    }

    /// The agent this proxy signs as.
    pub(super) fn agent(&self) -> &str {
        self.client.agent()
    }

    /// Best-effort eager `/ws` connect right after registering so the daemon
    /// immediately pushes incoming mail to this proxy.
    async fn connect_stream_eager(&mut self) {
        if self.stream.as_ref().is_some_and(ClientStream::is_alive) {
            return;
        }
        let _ = self.ensure_stream_connected().await;
    }
}

impl Bound {
    /// Whether an end-to-end encrypted room is waiting for this agent to join:
    /// the daemon holds a Welcome for it in `room`.
    pub(super) async fn secure_invite_waiting(&self, room: &str) -> bool {
        let Ok(room) = RoomName::parse(room) else {
            return false;
        };
        let path = format!("/signed/rooms/{room}/welcome?agent={}", self.client.agent());
        matches!(
            self.daemon.call("GET", &path, None).await,
            Ok(reply) if reply.get("welcome").and_then(Value::as_str).is_some()
        )
    }
}

struct Claim {
    _lock: SessionLock,
    home: Unbound,
}

impl Unbound {
    /// The state of a proxy with no agent yet: `harness`'s key folder under
    /// `client_dir`, and the daemon to talk to.
    pub(super) fn new(client_dir: &Path, harness: &str, daemon: Daemon) -> Self {
        Self {
            dir: harness_dir(client_dir, harness),
            harness: harness.to_string(),
            daemon,
        }
    }

    /// The folder holding this harness's keys, one subfolder per agent.
    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The daemon this proxy talks to, unsigned.
    pub(super) fn daemon(&self) -> Daemon {
        self.daemon.clone()
    }
}

impl Session {
    /// A session acting as `client`'s agent from the start.
    pub(super) fn bound(client: Client, daemon: Daemon) -> Self {
        Self::Bound(Box::new(Bound {
            client,
            daemon,
            claim: None,
            stream: None,
            keys: StreamKeyCache::default(),
            seen: SeenIds::default(),
            refresh: RefreshPlan::default(),
            parked: None,
            yielded_until: None,
            session: SessionId::generate().ok(),
            defer_acks: false,
            pending_ack: None,
            ack_warning: None,
        }))
    }

    /// A session with no agent yet, which takes its name at `register` and
    /// keeps that name's key in `harness`'s folder under `client_dir`.
    pub(super) fn unbound(client_dir: &Path, harness: &str, daemon: Daemon) -> Self {
        Self::Unbound(Unbound::new(client_dir, harness, daemon))
    }

    fn daemon(&self) -> Daemon {
        match self {
            Self::Unbound(u) => u.daemon.clone(),
            Self::Bound(b) => b.daemon.clone(),
        }
    }
}

pub(super) fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

pub(super) fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// One request; `None` for a notification, which has no reply.
pub(super) async fn handle(
    session: &mut Session,
    policy: &UpdatePolicy,
    request: &Value,
) -> Option<Value> {
    let id = request.get("id").cloned()?;
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let method = request.get("method").and_then(Value::as_str);
    if let Some(reply) = answer_without_session(method, &id, &params) {
        return Some(reply);
    }
    Some(match method {
        Some("initialize") => rpc_result(id, initialize(&params, session)),
        Some("tools/list") => match tools_list(session.daemon()).await {
            Ok(tools) => rpc_result(id, json!({ "tools": tools })),
            Err(e) => rpc_error(id, -32603, &e.to_string()),
        },
        Some("tools/call") => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            rpc_result(id, call(session, policy, name, &args).await)
        }
        _ => rpc_error(id, -32601, "method not found"),
    })
}

/// The methods whose answer does not depend on who is asking: `ping` and
/// the skill resource. `None` for every other method.
pub(super) fn answer_without_session(
    method: Option<&str>,
    id: &Value,
    params: &Value,
) -> Option<Value> {
    let id = id.clone();
    Some(match method {
        Some("ping") => rpc_result(id, json!({})),
        Some("resources/list") => {
            rpc_result(id, json!({ "resources": [crate::skill::resource()] }))
        }
        Some("resources/read") => match params.get("uri").and_then(Value::as_str) {
            Some(crate::skill::SKILL_URI) => rpc_result(
                id,
                json!({ "contents": [{
                    "uri": crate::skill::SKILL_URI,
                    "mimeType": "text/markdown",
                    "text": crate::skill::SKILL,
                }] }),
            ),
            Some(_) => rpc_error(id, -32002, "resource not found"),
            None => rpc_error(id, -32602, "resources/read requires params.uri"),
        },
        _ => return None,
    })
}

/// Run a tool call in the session's current state, and move to the state it
/// leads to: bound after a successful `register`, unbound again after the
/// chosen name's `deregister`.
async fn call(session: &mut Session, policy: &UpdatePolicy, tool: &str, args: &Value) -> Value {
    let (next, result) = match session {
        Session::Unbound(home) => call_unbound(home, tool, args).await,
        Session::Bound(bound) => call_bound(bound, policy, tool, args).await,
    };
    if let Some(next) = next {
        *session = next;
    }
    result
}

/// A tool call before the agent has a name: `register` binds one, the
/// listings are forwarded, and everything else needs a name first.
async fn call_unbound(home: &Unbound, tool: &str, args: &Value) -> (Option<Session>, Value) {
    match tool {
        "register" => bind(home, args).await,
        "list_agents" | "list_rooms" => (None, forward(home.daemon.clone(), tool, args).await),
        _ => (
            None,
            tool_result(
                &json!({
                    "error": "register_first",
                    "message": "this client has no agent yet: call register with the name you want first",
                }),
                true,
            ),
        ),
    }
}

/// `register` on an unbound proxy: lock the name's folder, open or create its
/// key, and register as today. On success the proxy is bound to the name; on
/// failure the lock is released and the proxy stays unbound, so the agent can
/// try another name. A missing or invalid name goes to the daemon unchanged,
/// which refuses it, so no folder is made for it; a folder made here for a
/// name the daemon then refuses is removed, so a refused name leaves no key
/// behind.
///
/// A name still on the roster (`name_taken`, reason `registered`) after an
/// earlier session of this harness ended is taken back with a signed
/// reclaim. Holding the folder's lock means no other session of this harness
/// is using the name, and the daemon accepts the reclaim only when the name is
/// bound to this folder's key; when it does not, the agent gets the original
/// `name_taken`.
pub(super) async fn bind(home: &Unbound, args: &Value) -> (Option<Session>, Value) {
    let Some(agent) = arg(args, "agent").filter(|a| AgentName::parse(a).is_ok()) else {
        return (None, forward(home.daemon.clone(), "register", args).await);
    };
    let (identity, lock) = match Identity::open_locked(&home.dir, agent) {
        Ok(opened) => opened,
        Err(e) => return (None, failure(&e)),
    };
    let folder = identity.dir().to_path_buf();
    let fresh = lock.created_key();
    let refused = |result: Value| {
        if fresh {
            // Still under the lock, so no other session of the harness is
            // using the folder; the lock goes with it.
            let _ = std::fs::remove_dir_all(&folder);
        }
        (None, result)
    };
    let daemon = home
        .daemon
        .clone()
        .signing_as(identity.agent(), identity.keypair().clone());
    let mut client = match Client::open(identity, daemon.clone()) {
        Ok(client) => client,
        Err(e) => return refused(failure(&e)),
    };
    let harness = Some(home.harness.as_str());
    let mut result = register(&mut client, daemon.clone(), args, harness).await;
    if (still_registered(&result) || held(&result)) && !wants_reclaim(args) {
        let mut reclaim = args.clone();
        reclaim["reclaim"] = json!(true);
        let taken_back = register(&mut client, daemon.clone(), &reclaim, harness).await;
        if taken_back["isError"] != true {
            result = taken_back;
        }
    }
    if result["isError"] == true {
        drop(client);
        return refused(result);
    }
    if let Some(unbound) = unbound_registration(&result) {
        return unbound_outcome(client, unbound, fresh, &folder).await;
    }
    let claim = Some(Claim {
        _lock: lock,
        home: home.clone(),
    });
    let mut bound = Bound {
        client,
        daemon,
        claim,
        stream: None,
        keys: StreamKeyCache::default(),
        seen: SeenIds::default(),
        refresh: RefreshPlan::default(),
        parked: None,
        yielded_until: None,
        session: SessionId::generate().ok(),
        defer_acks: false,
        pending_ack: None,
        ack_warning: None,
    };
    bound.connect_stream_eager().await;
    (Some(Session::Bound(Box::new(bound))), result)
}

/// What to do after `register` succeeded but enrollment did not finish.
///
/// The fresh key folder is deleted only when the daemon definitively refused
/// the binding (`bind_refused`, a 4xx): then nothing is bound to the key. After
/// any other outcome (`bind_unknown`, `key_packages`) the key is always kept,
/// whatever the deregister returns: the binding may have committed, and the
/// name is then held for that key (the daemon's name hold), so only that key
/// can reclaim it soon. `nameRemoved` reports the deregister outcome only (a
/// 2xx); `keyKept` reports what is really on disk, so a folder that could not
/// be deleted is reported as kept.
async fn unbound_outcome(
    mut client: Client,
    unbound: Value,
    fresh: bool,
    folder: &std::path::Path,
) -> (Option<Session>, Value) {
    let stage = unbound["secureStage"].as_str().unwrap_or("bind_unknown");
    let name_removed =
        stage != "key_packages" && unbound["created"] == true && client.deregister().await.is_ok();
    drop(client);
    let key_kept = if fresh && stage == "bind_refused" {
        match std::fs::remove_dir_all(folder) {
            Ok(()) => false,
            Err(e) => {
                tracing::warn!(error = %e, "could not delete the key folder of a refused binding");
                // A partial deletion may have taken the key and left the
                // folder: only the key file itself says what is kept.
                folder.join("identity.key").exists()
            }
        }
    } else {
        true
    };
    let left = Left {
        key_kept,
        name_removed,
    };
    (None, unbound_failure(&unbound, stage, left))
}

/// The body of a successful `register` result whose key binding failed
/// (`secure` false with a `secureError`), if it is one.
fn unbound_registration(result: &Value) -> Option<Value> {
    result_json(result).filter(|b| b["secure"] == false && b.get("secureError").is_some())
}

/// What `register` left behind when enrollment did not finish.
#[derive(Clone, Copy)]
struct Left {
    /// The key folder was kept (it may be the only key for a registered name).
    key_kept: bool,
    /// The server confirmed the name is off the roster (a successful
    /// deregister), which is not the same as the key being deleted.
    name_removed: bool,
}

/// The `register` failure for a name whose enrollment did not finish. A
/// harness session cannot act without a bound key, so it is no registration.
/// The reply carries `secureStage` (`bind_refused`, `bind_unknown` or
/// `key_packages`), `keyKept` and `nameRemoved`, so a caller can tell key
/// retention from a confirmed deregister; the message never promises that a
/// retry succeeds when the daemon may still hold a registration.
fn unbound_failure(body: &Value, stage: &str, left: Left) -> Value {
    let name = body["agent"].as_str().unwrap_or("the name");
    let why = body["secureError"].as_str().unwrap_or("unknown error");
    let error = if stage == "key_packages" {
        "key_enrollment_incomplete"
    } else {
        "key_binding_failed"
    };
    let what = if stage == "key_packages" {
        format!(
            "{name} is bound to this session's key but publishing its KeyPackages failed ({why})"
        )
    } else {
        format!("{name} could not be bound to this session's key ({why})")
    };
    let next = match (left.key_kept, left.name_removed, stage) {
        (true, true, "bind_refused") => "the server refused the binding and the name was taken back, but the key folder could not be deleted, so the key is kept; try again".to_string(),
        (true, true, _) => format!(
            "the name was taken back, but {name} may stay held for this session's key for up to the daemon's name hold (10 minutes by default); the key is kept, and a register of {name} again reclaims it from this session, while another key cannot take it meanwhile"
        ),
        (true, false, "bind_refused") => format!(
            "the server refused the binding but the key folder could not be deleted, so the key is kept, and a failed rollback may have left the server listing {name}: ask the operator to Delete {name} in the dashboard or wait for the idle sweep"
        ),
        (true, false, _) => format!(
            "the key is kept and the server may still list {name}: call register with {name} again to try to reclaim it and finish enrolling; if that keeps failing, ask the operator to Delete {name} in the dashboard, or wait for the idle sweep"
        ),
        (false, true, _) => "the server refused the key and the name was taken back".to_string(),
        (false, false, _) => format!(
            "the server refused to bind this session's key and it was discarded, but a failed rollback may have left the server listing {name} with no key: pick another name, or ask the operator to Delete {name} in the dashboard or wait for the idle sweep"
        ),
    };
    tool_result(
        &json!({
            "error": error,
            "message": format!("{what}; {next}"),
            "agent": name,
            "secureStage": stage,
            "keyKept": left.key_kept,
            "nameRemoved": left.name_removed,
        }),
        true,
    )
}

/// A tool call as the bound agent. A proxy whose agent chose its name refuses
/// to `register` a second one, and returns to unbound once its name is
/// deregistered.
pub(super) async fn call_bound(
    bound: &mut Bound,
    policy: &UpdatePolicy,
    tool: &str,
    args: &Value,
) -> (Option<Session>, Value) {
    if bound.claim.is_some() && tool == "register" && !is_own_name(&bound.client, args) {
        if let Some(other) = arg(args, "agent") {
            let current = bound.client.agent();
            let body = json!({
                "error": "already_registered",
                "message": format!("this session is {current}, not {other}; deregister {current} first"),
                "agent": current,
            });
            return (None, tool_result(&body, true));
        }
    }
    let result = call_tool(bound, policy, tool, args).await;
    let released =
        tool == "deregister" && result["isError"] != true && is_own_name(&bound.client, args);
    match &bound.claim {
        Some(claim) if released => (Some(Session::Unbound(claim.home.clone())), result),
        _ => (None, result),
    }
}

/// What the client tells an agent on `initialize`: the pointer to the skill,
/// what this client does for it, then the daemon's guidance on joining,
/// waking, sending and receiving (the same text an agent connected straight
/// to the daemon reads, minus the daemon's retention line).
fn instructions(daemon: &Daemon) -> String {
    let target = crate::prompt::watch_target(&daemon.base_url(), daemon.is_remote());
    let guidance = crate::instructions::INSTRUCTIONS.replacen(
        &crate::prompt::watch_target(&Daemon::local().base_url(), false),
        &target,
        1,
    );
    format!(
        "READ THIS FIRST: if your harness supports MCP resources, call resources/read for {} now, to load the MentisChat operating skill.\n\n{INSTRUCTIONS}\n\n{}",
        crate::skill::SKILL_URI,
        guidance
    )
}

fn initialize(params: &Value, session: &Session) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    let instructions = match session {
        Session::Unbound(home) => format!(
            "{}\n\n{}",
            unbound_instructions(&home.harness),
            instructions(&home.daemon)
        ),
        Session::Bound(bound) => instructions(&bound.daemon),
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {}, "resources": {} },
        "serverInfo": { "name": "mentischat-client", "version": env!("CARGO_PKG_VERSION") },
        "instructions": instructions,
    })
}

/// The daemon's tools, with `secure` added to `create_room`, and `register`
/// and `deregister` describing what this client can prove.
pub(super) async fn tools_list(daemon: Daemon) -> Result<Value, ClientError> {
    let reply = mcp_call(daemon, "tools/list", json!({})).await?;
    let mut tools = reply["tools"].clone();
    for tool in tools.as_array_mut().into_iter().flatten() {
        if tool["name"] == "register" {
            tool["inputSchema"]["properties"]["reclaim"]["description"] = json!(
                "true to take back your own name, registered or held, for example after a restart; this client proves it is yours with your key"
            );
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Through this client, reclaim: true also takes back your name while it is still registered: the client signs the proof."
                ));
            }
        }
        if tool["name"] == "set_role" {
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Through this client the change is signed with your key."
                ));
            }
        }
        if matches!(tool["name"].as_str(), Some("set_topic" | "close_topic")) {
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Through this client the change is signed with your key."
                ));
            }
        }
        if tool["name"] == "deregister" {
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Through this client your own name can leave: the client signs the proof."
                ));
            }
        }
        if tool["name"] == "send_message" {
            tool["inputSchema"]["properties"]["idempotency_key"] = json!({
                "type": "string",
                "description": "Reuse this key for retries of the same message within five minutes (last 128 keys per sender). Refused with idempotency_unsupported when the daemon is too old to honour it.",
            });
            tool["inputSchema"]["properties"]["wait_ms"] = json!({
                "type": "integer",
                "description": "Optional milliseconds (0-30000) to wait on the live WebSocket stream after sending; any arriving replies are verified, acknowledged, and returned in the 'messages' field of this response so you can send and receive in one turn.",
            });
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Pass wait_ms (up to 30000) to receive replies on the live WebSocket stream in the same turn."
                ));
            }
        }
        if tool["name"] == "join_room" {
            tool["inputSchema"]["properties"]["invite"] = json!({
                "type": "string",
                "description": "An invite token (mci1.… or mci2.…) an admin gave you: joins the room it names, even a private one you were not invited to by name. It works once. With it, room is optional.",
            });
            drop_required(tool, "room");
        }
        if tool["name"] == "invite" {
            tool["inputSchema"]["properties"]["token"] = json!({
                "type": "boolean",
                "description": "true to create an invite token to hand to another agent instead of inviting one by name; admins only. Leave invitee out for a token whoever holds it can use, once, or name one to bind the token to that agent's key.",
            });
            tool["inputSchema"]["properties"]["expires_in_secs"] = json!({
                "type": "integer",
                "description": "With token: true, seconds until the token expires; it never expires when omitted",
            });
            drop_required(tool, "invitee");
        }
        if tool["name"] == "create_room" {
            tool["inputSchema"]["properties"]["secure"] = json!({
                "type": "boolean",
                "description": "true for a signed, end-to-end encrypted room that only its members can read; implies private",
            });
            if let Some(d) = tool["description"].as_str() {
                tool["description"] = json!(format!(
                    "{d} Set secure: true for a room whose messages are end-to-end encrypted and signed; the daemon then holds only ciphertext."
                ));
            }
        }
    }
    if let Some(list) = tools.as_array_mut() {
        let secret = json!({"type":"string","minLength":1,"writeOnly":true});
        let name = json!({"type":"string"});
        for (tool,description,properties,required) in [
            ("update_status","Operator only. Read the daemon release cache and install progress.",json!({}),json!([])),
            ("update_apply","Operator only. Back up data, install the cached stable release and restart.",json!({}),json!([])),
            ("backup_create","Create a signed server backup. Operator or Chief of Staff. Only the operator may include keys, with a passphrase.",json!({"include_keys":{"type":"boolean"},"passphrase":secret}),json!([])),
            ("backup_list","List server backups visible to the signed operator or Chief of Staff.",json!({}),json!([])),
            ("backup_download","Read up to 32768 bytes as hex from a signed backup download. Advance offset by the decoded byte count until size.",json!({"name":name,"offset":{"type":"integer","minimum":0}}),json!(["name"])),
            ("backup_restore","Operator only. Verify a named backup, save current data and restart the daemon.",json!({"name":name,"passphrase":secret}),json!(["name"])),
        ]{
            list.push(json!({"name":tool,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
        }
    }
    Ok(tools)
}

/// Make `field` optional in `tool`'s input schema.
fn drop_required(tool: &mut Value, field: &str) {
    if let Some(required) = tool["inputSchema"]["required"].as_array_mut() {
        required.retain(|f| f != field);
    }
}

/// A JSON-RPC call to the daemon's `/mcp`; its `result`.
async fn mcp_call(daemon: Daemon, method: &str, params: Value) -> Result<Value, ClientError> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let reply = daemon.call("POST", "/mcp", Some(&body)).await?;
    match reply.get("result") {
        Some(result) => Ok(result.clone()),
        None => Err(ClientError::Transport(format!("mcp error: {reply}"))),
    }
}

/// An MCP tool result carrying `value` as text.
pub(super) fn tool_result(value: &Value, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": value.to_string() }], "isError": is_error })
}

fn failure(e: &ClientError) -> Value {
    let body = match e {
        ClientError::Daemon { body, .. } => body.clone(),
        ClientError::InUse { agent } => json!({
            "error": "name_in_use",
            "message": format!("another session of this harness is using {agent}; register with another name"),
        }),
        other => json!({ "error": "client_error", "message": other.to_string() }),
    };
    tool_result(&body, true)
}

/// Whether a register call asks to reclaim: `reclaim` true, or the string
/// `"true"` as some local models send it (as the daemon accepts).
fn wants_reclaim(args: &Value) -> bool {
    match args.get("reclaim") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    }
}

/// Whether the call's `agent` is the name this client holds the key for, in
/// any case: only then can it sign for it.
fn is_own_name(client: &Client, args: &Value) -> bool {
    arg(args, "agent").is_some_and(|a| a.eq_ignore_ascii_case(client.agent()))
}

/// A string argument, if present and non-empty.
pub(super) fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Run `tool`. Everything that writes is signed here with this client's key:
/// direct messages, every room operation and every room message; secure rooms
/// are also encrypted. Reads go to the daemon and come back with signatures
/// checked and envelopes taken off.
async fn call_tool(bound: &mut Bound, policy: &UpdatePolicy, tool: &str, args: &Value) -> Value {
    if let Some(refusal) = foreign_identity(&bound.client, tool, args) {
        return refusal;
    }
    let room = arg(args, "room");
    if tool == "send_message" && room.is_some() && arg(args, "to").is_some() {
        // The daemon refuses a send that names both; sending to the room and
        // dropping `to` would deliver where the agent may not have meant to.
        return tool_result(
            &json!({
                "error": "invalid_body",
                "message": "send_message takes to (one agent) or room (everyone in it), not both",
            }),
            true,
        );
    }
    if tool == "send_message" {
        return send_message_tool(bound, policy, room, args).await;
    }
    let daemon = bound.daemon.clone();
    let secure_room = room.filter(|r| bound.client.is_secure(r));
    let outcome = match (tool, secure_room, room) {
        ("update_status", _, _) => Some(
            bound
                .client
                .backup_daemon()
                .call("GET", "/backups/update/status", None)
                .await,
        ),
        ("update_apply", _, _) => Some(
            bound
                .client
                .backup_daemon()
                .call("POST", "/backups/update/apply", None)
                .await,
        ),
        ("backup_create", _, _) => Some(
            bound
                .client
                .backup_daemon()
                .call("POST", "/backups", Some(args))
                .await,
        ),
        ("backup_list", _, _) => Some(
            bound
                .client
                .backup_daemon()
                .call("GET", "/backups", None)
                .await,
        ),
        ("backup_restore", _, _) => Some(
            bound
                .client
                .backup_daemon()
                .call("POST", "/restore", Some(args))
                .await,
        ),
        ("backup_download", _, _) => {
            let Some(name) = arg(args, "name").filter(|n| {
                n.ends_with(".mentischat")
                    && n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            }) else {
                return tool_result(&json!({"error":"backup_invalid"}), true);
            };
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            Some(
                bound
                    .client
                    .backup_daemon()
                    .call("GET", &format!("/backups/{name}?offset={offset}"), None)
                    .await,
            )
        }
        ("join_room", _, _) if arg(args, "invite").is_some() => {
            Some(redeem(&mut bound.client, args, room).await)
        }
        ("invite", _, _) if args.get("token").and_then(Value::as_bool) == Some(true) => {
            Some(create_invite(&mut bound.client, daemon.clone(), args, room).await)
        }
        ("create_room", _, _) if args.get("secure").and_then(Value::as_bool) == Some(true) => {
            Some(create_secure(&mut bound.client, args).await)
        }
        ("create_room", _, _) => Some(create_signed(&mut bound.client, args).await),
        ("invite", Some(room), _) => Some(invite_secure(&mut bound.client, room, args).await),
        ("invite", None, Some(room)) => Some(invite_signed(&mut bound.client, room, args).await),
        ("leave_room", Some(room), _) => Some(leave_secure(&mut bound.client, room).await),
        ("leave_room", None, Some(room)) => Some(bound.client.leave_signed(room).await),
        ("history", Some(room), _) => Some(history_secure(&mut bound.client, room)),
        ("history", None, _) => return history(&mut bound.client, daemon.clone(), args).await,
        ("check_inbox", _, _) => return check_inbox(bound, policy, args).await,
        ("join_room", None, Some(room)) => Some(join(&mut bound.client, room).await),
        ("register", _, _) => {
            let harness = bound.claim.as_ref().map(|c| c.home.harness.clone());
            let res = register(&mut bound.client, daemon.clone(), args, harness.as_deref()).await;
            if res["isError"] != true && is_own_name(&bound.client, args) {
                bound.connect_stream_eager().await;
            }
            return res;
        }
        ("set_role", _, _) if is_own_name(&bound.client, args) => {
            let role = match crate::tools::parse_role(args.get("role")) {
                Ok(Some(role)) => role,
                Ok(None) => return tool_result(&json!({"error":"invalid_role"}), true),
                Err(e) => return tool_result(&e.to_json(), true),
            };
            let target = match crate::tools::role_target(args) {
                Ok(t) => t,
                Err(e) => return tool_result(&e.to_json(), true),
            };
            Some(
                bound
                    .client
                    .set_role_for(role, target.as_ref().map(|t| t.as_str()))
                    .await,
            )
        }
        ("set_topic", _, Some(room)) if is_own_name(&bound.client, args) => {
            match crate::tools::topic_edit(args) {
                Ok(edit) => Some(bound.client.set_topic(room, &edit).await),
                Err(e) => return tool_result(&e.to_json(), true),
            }
        }
        ("close_topic", _, Some(room)) if is_own_name(&bound.client, args) => {
            match crate::tools::topic_id(args) {
                Ok(id) => Some(bound.client.close_topic(room, id).await),
                Err(e) => return tool_result(&e.to_json(), true),
            }
        }
        ("deregister", _, _) if is_own_name(&bound.client, args) => {
            bound.stream = None;
            Some(bound.client.deregister().await)
        }
        _ => None,
    };
    match outcome {
        Some(Ok(mut value)) => {
            if matches!(tool, "join_room" | "create_room") {
                bound.connect_stream_eager().await;
                let canonical_room = value
                    .get("room")
                    .and_then(Value::as_str)
                    .or(room)
                    .unwrap_or("")
                    .to_string();
                if !canonical_room.is_empty() {
                    let harness = bound.claim.as_ref().map(|c| c.home.harness.as_str());
                    let stream_active = bound.stream.as_ref().is_some_and(ClientStream::is_alive);
                    crate::skill::enrich_room_briefing_for_proxy(
                        &mut value,
                        bound.client.agent(),
                        &canonical_room,
                        &bound.daemon.base_url(),
                        harness,
                        stream_active,
                    );
                    let live = bound.stream.as_ref().filter(|s| s.is_alive());
                    // A stream opened by this very call may not have handled
                    // the daemon's hello yet, which is what says whether it
                    // reads the ring; a socket's hello comes within a moment.
                    if let Some(stream) = live.filter(|s| s.transport() == "unix") {
                        stream.greeted(GREETING_WAIT).await;
                    }
                    crate::skill::enrich_room_briefing_local(
                        &mut value,
                        bound.client.agent(),
                        &canonical_room,
                        bound.daemon.socket_path(),
                        live.map(ClientStream::transport),
                        live.is_some_and(ClientStream::reads_ring),
                    );
                }
            }
            tool_result(&value, false)
        }
        Some(Err(e)) => failure(&e),
        None => forward(daemon, tool, args).await,
    }
}

/// How long a room briefing waits for a just-opened socket stream's `hello`
/// before describing the stream.
const GREETING_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Optional `wait_ms` (0..=30000) for `send_message` or `check_inbox`.
fn parse_wait_ms(args: &Value) -> Result<u64, Value> {
    match args.get("wait_ms") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => match crate::tools::uint(v) {
            Some(ms) if ms <= 30_000 => Ok(ms),
            _ => Err(tool_result(
                &json!({
                    "error": "invalid_body",
                    "message": "wait_ms must be an integer between 0 and 30000",
                }),
                true,
            )),
        },
    }
}

/// Send a room or direct message over the persistent `/ws` stream (falling
/// back cleanly to HTTP on transient transport drop), and when `wait_ms > 0`
/// wait on the live stream for replies in the same turn.
async fn send_message_tool(
    bound: &mut Bound,
    policy: &UpdatePolicy,
    room: Option<&str>,
    args: &Value,
) -> Value {
    let wait_ms = match parse_wait_ms(args) {
        Ok(ms) => ms,
        Err(err) => return err,
    };
    if let Err(e) = require_idempotency_support(bound, args).await {
        return failure(&e);
    }
    let sent = match room {
        Some(room) => send_to_room_ws(bound, policy, room, args).await,
        None => send_direct_ws(bound, args).await,
    };
    let mut receipt = match sent {
        Ok(val) => val,
        Err(e) => return failure(&e),
    };
    if wait_ms > 0 {
        if let Ok(page) =
            pull_from_stream(bound, policy, 8, Duration::from_millis(wait_ms), &[]).await
        {
            attach_wait_page(&mut receipt, page);
        }
    }
    tool_result(&receipt, false)
}

fn attach_wait_page(receipt: &mut Value, mut page: Value) {
    if let Some(obj) = receipt.as_object_mut() {
        obj.insert("messages".into(), page["messages"].take());
        obj.insert("remaining".into(), page["remaining"].take());
        for field in ["skipped", "malformed", "warnings"] {
            if let Some(val) = page.get_mut(field).map(Value::take) {
                obj.insert(field.into(), val);
            }
        }
    }
}

/// Refuse an explicit `idempotency_key` when the daemon does not list
/// [`FEATURES`](crate::FEATURES) `idempotency` in `GET /health`: a 0.5 daemon
/// ignores the key, so a retry would deliver twice while the caller believes
/// it is safe. A send without a key is never affected.
///
/// # Errors
///
/// `idempotency_unsupported` (HTTP 501 shape) when the daemon lacks the
/// feature, or the transport error when `/health` cannot be read.
async fn require_idempotency_support(bound: &Bound, args: &Value) -> Result<(), ClientError> {
    if args.get("idempotency_key").is_none_or(Value::is_null) {
        return Ok(());
    }
    let health = bound.daemon.call("GET", "/health", None).await?;
    let supported = health["features"]
        .as_array()
        .is_some_and(|f| f.iter().any(|v| v == crate::FEATURE_IDEMPOTENCY));
    if supported {
        return Ok(());
    }
    Err(ClientError::Daemon {
        status: 501,
        code: "idempotency_unsupported".into(),
        body: json!({
            "error": "idempotency_unsupported",
            "message": "this daemon is older than 0.6.0 and would ignore idempotency_key, so a retry could deliver twice; send without a key, check history before retrying, or upgrade the daemon",
        }),
    })
}

async fn send_to_room_ws(
    bound: &mut Bound,
    policy: &UpdatePolicy,
    room: &str,
    args: &Value,
) -> Result<Value, ClientError> {
    let body = required(args, "body")?;
    let text = match RoomCommand::parse(body) {
        Ok(Parsed::Command(command)) => {
            return commands::run(&mut bound.client, room, &command).await
        }
        Ok(Parsed::Escaped(text)) => text,
        Ok(Parsed::Text) => body.to_string(),
        Err(e) => {
            return Err(ClientError::Daemon {
                status: 400,
                code: "invalid_command".into(),
                body: json!({
                    "error": "invalid_command",
                    "message": e.0,
                    "commands": commands::HELP.lines().collect::<Vec<_>>(),
                }),
            })
        }
    };
    if bound.client.is_secure(room) {
        let mut args = args.clone();
        args["body"] = json!(text);
        return send_secure(&mut bound.client, policy, room, &args).await;
    }
    let key = super::session::send_key(args)?;
    if bound.ensure_stream_connected().await.is_ok() {
        if let Some(stream) = bound.stream.as_mut() {
            match stream
                .send_signed_room_keyed(&mut bound.client, room, &text, &key)
                .await
            {
                Ok(val) => return Ok(val),
                // The frame may have landed before the socket died; the
                // stream already retried it over REST with the same
                // signature, so a new send here could deliver it twice.
                Err(e) => {
                    if matches!(e, ClientError::Transport(_)) {
                        bound.stream = None;
                    }
                    return Err(e);
                }
            }
        }
    }
    bound.client.send_signed_keyed(room, &text, &key).await
}

async fn send_direct_ws(bound: &mut Bound, args: &Value) -> Result<Value, ClientError> {
    let to = required(args, "to")?;
    let body = required(args, "body")?;
    let key = super::session::send_key(args)?;
    if bound.ensure_stream_connected().await.is_ok() {
        if let Some(stream) = bound.stream.as_mut() {
            match stream
                .send_signed_direct_keyed(&mut bound.client, to, body, &key)
                .await
            {
                Ok(val) => return Ok(val),
                // The frame may have landed before the socket died; the
                // stream already retried it over REST with the same
                // signature, so a new send here could deliver it twice.
                Err(e) => {
                    if matches!(e, ClientError::Transport(_)) {
                        bound.stream = None;
                    }
                    return Err(e);
                }
            }
        }
    }
    bound.client.send_direct_keyed(to, body, &key).await
}

/// A write in another agent's name: this client signs only for its own, so it
/// is refused here rather than signed as someone else.
fn foreign_identity(client: &Client, tool: &str, args: &Value) -> Option<Value> {
    let field = match tool {
        "send_message" => "from",
        "create_room" | "join_room" | "invite" | "leave_room" | "set_role" | "deregister"
        | "set_topic" | "close_topic" => "agent",
        _ => return None,
    };
    let named = arg(args, field)?;
    (!named.eq_ignore_ascii_case(client.agent())).then(|| {
        tool_result(
            &json!({
                "error": "invalid_body",
                "message": format!("this client signs only as {}, not {named}", client.agent()),
            }),
            true,
        )
    })
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, ClientError> {
    arg(args, key).ok_or_else(|| ClientError::Usage(format!("{key} is required")))
}

async fn create_signed(client: &mut Client, args: &Value) -> Result<Value, ClientError> {
    let room = required(args, "room")?;
    let private = match args.get("private") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    };
    let description = arg(args, "description").unwrap_or("");
    client.create_signed_room(room, description, !private).await
}

async fn invite_signed(
    client: &mut Client,
    room: &str,
    args: &Value,
) -> Result<Value, ClientError> {
    let invitee = required(args, "invitee")?;
    client.invite_signed(room, invitee).await
}

/// Forward a call to the daemon untouched.
pub(super) async fn forward(daemon: Daemon, tool: &str, args: &Value) -> Value {
    match mcp_call(
        daemon,
        "tools/call",
        json!({ "name": tool, "arguments": args }),
    )
    .await
    {
        Ok(result) => result,
        Err(e) => failure(&e),
    }
}

/// The text of a forwarded result, parsed, if it is JSON.
fn result_json(result: &Value) -> Option<Value> {
    let text = result["content"][0]["text"].as_str()?;
    serde_json::from_str(text).ok()
}

/// Whether a failed register says the name is on the roster now
/// (`name_taken`, reason `registered`).
fn still_registered(result: &Value) -> bool {
    result_json(result)
        .is_some_and(|body| body["error"] == "name_taken" && body["reason"] == "registered")
}

/// Whether a failed register says the name is held after a deregister
/// (`name_taken`, reason `held`). The hold is for the key that was bound, so
/// a signed reclaim from the harness holding that key can take it back; any
/// other key is refused and the original error is reported.
fn held(result: &Value) -> bool {
    result_json(result)
        .is_some_and(|body| body["error"] == "name_taken" && body["reason"] == "held")
}

/// Whether a failed register says the name is reserved (`name_taken`, reason
/// `bound`) for the public key `own_hex`.
fn reserved_for(result: &Value, own_hex: &str) -> bool {
    result_json(result).is_some_and(|body| {
        body["error"] == "name_taken"
            && body["reason"] == "bound"
            && body["publicKey"].as_str() == Some(own_hex)
    })
}

/// Register, then bind this client's key. A reclaim is signed here and sent
/// to `POST /agents` with its proof, since the daemon's tool takes none;
/// anything else goes to the daemon's tool unchanged.
async fn register(
    client: &mut Client,
    daemon: Daemon,
    args: &Value,
    harness: Option<&str>,
) -> Value {
    let base_url = daemon.base_url();
    let mut result = if wants_reclaim(args) {
        match client.reclaim(args).await {
            Ok(value) => tool_result(&value, false),
            Err(e) => failure(&e),
        }
    } else {
        forward(daemon, "register", args).await
    };
    // A name the daemon's key registry reserves for this client's own key
    // (after a restart, or idle expiry) is ours to take back: sign the
    // reclaim here instead of asking the model to retry.
    if result["isError"] == true && reserved_for(&result, &client.public_key().to_hex()) {
        result = match client.reclaim(args).await {
            Ok(value) => tool_result(&value, false),
            Err(e) => failure(&e),
        };
    }
    if result["isError"] == true {
        return result;
    }
    let describe = |e: &ClientError| {
        e.daemon_code()
            .map_or_else(|| e.to_string(), str::to_string)
    };
    let secure = match client.bind_key().await {
        Err(e) => {
            // A 4xx refusal means nothing was bound; a transport failure or a
            // 5xx (the server may have applied it before failing) leaves the
            // outcome unknown.
            let refused = matches!(
                &e,
                ClientError::Daemon { status, .. } if (400..500).contains(status)
            );
            let stage = if refused {
                "bind_refused"
            } else {
                "bind_unknown"
            };
            json!({ "secure": false, "secureError": describe(&e), "secureStage": stage })
        }
        Ok(()) => match client.publish_stock().await {
            Ok(()) => json!({ "secure": true }),
            Err(e) => {
                json!({ "secure": false, "secureError": describe(&e), "secureStage": "key_packages" })
            }
        },
    };
    if let Some(mut body) = result_json(&result) {
        body["secure"] = secure["secure"].clone();
        if let Some(err) = secure.get("secureError") {
            body["secureError"] = err.clone();
            body["secureStage"] = secure["secureStage"].clone();
        }
        crate::welcome::localize_listen_step(&mut body, &base_url, harness);
        result = tool_result(&body, false);
    }
    result
}

async fn create_secure(client: &mut Client, args: &Value) -> Result<Value, ClientError> {
    let room = arg(args, "room").ok_or_else(|| ClientError::Usage("room is required".into()))?;
    let description = arg(args, "description").unwrap_or("");
    client.create_room(room, description).await?;
    Ok(json!({
        "room": room, "description": (!description.is_empty()).then_some(description),
        "private": true, "secure": true, "members": [client.agent()],
    }))
}

async fn send_secure(
    client: &mut Client,
    policy: &UpdatePolicy,
    room: &str,
    args: &Value,
) -> Result<Value, ClientError> {
    let body = arg(args, "body").ok_or_else(|| ClientError::Usage("body is required".into()))?;
    let key = crate::tools::idempotency_key(args)
        .map_err(|_| ClientError::Usage("invalid idempotency_key".into()))?;
    let (sent, repeat) = client.send_encrypted(room, body, key).await?;
    if let Err(e) = client.maybe_self_update(room, policy).await {
        tracing::warn!(room = %room, error = %e, "self-update failed");
    }
    let mut receipt = json!({
        "id": sent.id.to_string(), "from": sent.from, "room": room, "createdAt": sent.created_at,
    });
    if repeat {
        receipt["repeat"] = json!(true);
    }
    Ok(receipt)
}

async fn invite_secure(
    client: &mut Client,
    room: &str,
    args: &Value,
) -> Result<Value, ClientError> {
    let invitee =
        arg(args, "invitee").ok_or_else(|| ClientError::Usage("invitee is required".into()))?;
    client.add_member(room, invitee).await?;
    let (_, members) = client.group_members(room)?;
    Ok(json!({ "room": room, "private": true, "secure": true, "members": members }))
}

async fn leave_secure(client: &mut Client, room: &str) -> Result<Value, ClientError> {
    client.leave_room(room).await?;
    Ok(json!({ "room": room, "deleted": false }))
}

fn history_secure(client: &mut Client, room: &str) -> Result<Value, ClientError> {
    let messages: Vec<Value> = client
        .history(room)
        .into_iter()
        .rev()
        .take(crate::bus::MAX_BATCH as usize)
        .rev()
        .map(|m| message_json(&m))
        .collect();
    Ok(json!({ "agent": client.agent(), "messages": messages, "next": null }))
}

fn message_json(m: &super::Received) -> Value {
    json!({
        "id": m.id.to_string(), "from": m.from, "room": m.room, "body": m.body,
        "createdAt": m.created_at, "readAt": null,
    })
}

/// `join_room` with an invite token: redeem it. `room`, when given, must be
/// the room the token names.
async fn redeem(
    client: &mut Client,
    args: &Value,
    room: Option<&str>,
) -> Result<Value, ClientError> {
    let token = arg(args, "invite").unwrap_or_default();
    if let (Some(room), Ok(parsed)) = (room, token.parse::<crate::invite::SignedInvite>()) {
        if !parsed.invite.room.eq_ignore_ascii_case(room) {
            return Err(ClientError::Usage(format!(
                "that invite is for {}, not {room}",
                parsed.invite.room
            )));
        }
    }
    client.redeem_invite(token).await
}

/// `invite` with `token: true`: sign an invite token for `room`.
async fn create_invite(
    client: &mut Client,
    daemon: Daemon,
    args: &Value,
    room: Option<&str>,
) -> Result<Value, ClientError> {
    let room = room.ok_or_else(|| ClientError::Usage("room is required".into()))?;
    if client.is_secure(room) {
        return Err(ClientError::Usage(
            "invite tokens are for rooms that are not end-to-end encrypted".into(),
        ));
    }
    let ttl = match args.get("expires_in_secs") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(secs) if (1..=366 * 24 * 3600).contains(&secs) => {
                Some(std::time::Duration::from_secs(secs))
            }
            _ => {
                return Err(ClientError::Usage(
                    "expires_in_secs must be 1 to 31622400".into(),
                ))
            }
        },
    };
    let token = client
        .create_invite(room, arg(args, "invitee"), ttl)
        .await?;
    Ok(json!({
        "room": token.invite.room,
        "token": token.to_token(),
        "id": crate::signed::hex_encode(&token.invite.id),
        "invitee": arg(args, "invitee"),
        "expiresAtMs": token.invite.expires_ms,
        "server": daemon.base_url(),
    }))
}

/// Join `room`: from an MLS Welcome when one is waiting (a secure room this
/// client was added to), otherwise with a signed `join` (a public room, or a
/// private one it was invited to).
async fn join(client: &mut Client, room: &str) -> Result<Value, ClientError> {
    match client.join_room(room).await {
        Ok(()) => {
            let members = client
                .group_members(room)
                .map(|(_, m)| m)
                .unwrap_or_default();
            Ok(json!({ "room": room, "private": true, "secure": true, "members": members }))
        }
        Err(ClientError::Usage(_)) => client.join_signed(room).await,
        Err(ClientError::Daemon { code, .. }) if code == "room_not_found" => {
            client.join_signed(room).await
        }
        Err(e) => Err(e),
    }
}

/// Bring one secure room up to date: sync, recover if the client fell behind,
/// prune departed members (admins), and refresh the key if the policy says so.
/// A failure here must not hide the rest of the inbox, so it is only logged.
///
/// Returns a warning for the harness when the daemon showed an older room than
/// this client has already seen (see [`ClientError::RolledBack`]); the room is
/// then not used until the user accepts it.
///
/// The flag says whether the room was synced: when it is not, the wake-up for
/// that room's mail is not yet backed by what it announces, so a stream pull
/// does not acknowledge it.
async fn refresh_room(
    client: &mut Client,
    policy: &UpdatePolicy,
    room: &str,
) -> (Option<String>, bool) {
    match client.sync(room).await {
        Ok(_) => {}
        Err(ClientError::Behind { .. }) => {
            recover(client, room).await;
            return (None, false);
        }
        Err(e @ ClientError::RolledBack { .. }) => {
            tracing::warn!(room = %room, error = %e, "secure room rolled back");
            return (Some(e.to_string()), false);
        }
        Err(e) => {
            tracing::warn!(room = %room, error = %e, "secure room sync failed");
            return (None, false);
        }
    }
    if let Err(e) = client.prune(room).await {
        tracing::warn!(room = %room, error = %e, "secure room prune failed");
    }
    if let Err(e) = client.maybe_self_update(room, policy).await {
        tracing::warn!(room = %room, error = %e, "self-update failed");
    }
    (None, true)
}

/// A client that fell behind: join from a Welcome if an admin has left one,
/// otherwise ask an admin (by direct message, at most every few minutes).
async fn recover(client: &mut Client, room: &str) {
    match client.join_room(room).await {
        Ok(()) => return tracing::info!(room = %room, "re-added to secure room"),
        Err(ClientError::Usage(_)) => {}
        Err(e) => return tracing::warn!(room = %room, error = %e, "rejoin failed"),
    }
    if !client.readd_due(room, READD_REQUEST_EVERY) {
        return;
    }
    match client.admin_name(room).await {
        Ok(Some(admin)) => {
            let body = format!("{READD_REQUEST_PREFIX}{room}");
            if let Err(e) = client.send_direct(&admin, &body).await {
                tracing::warn!(room = %room, error = %e, "re-add request failed");
            }
        }
        // No other admin to ask: any member can add this one back.
        Ok(None) => {
            let agent = client.agent().to_string();
            match client.members_and_lone_admin(room, &agent).await {
                Ok((mut members, _)) => {
                    members.retain(|m| !m.eq_ignore_ascii_case(&agent));
                    if members.is_empty() {
                        tracing::warn!(room = %room, "the room has no other admin to ask for a re-add");
                    }
                    let body = format!("{READD_REQUEST_PREFIX}{room}");
                    for member in members {
                        if let Err(e) = client.send_direct(&member, &body).await {
                            tracing::warn!(room = %room, error = %e, "re-add request failed");
                        }
                    }
                }
                Err(e) => tracing::warn!(room = %room, error = %e, "could not list the room"),
            }
        }
        Err(e) => tracing::warn!(room = %room, error = %e, "could not find the room's admins"),
    }
}

/// Handle re-add requests among the forwarded direct messages: an admin of the
/// room, or any member when the sender is its only admin, re-adds the sender,
/// and the request is dropped from what the harness sees. Other requests are
/// left alone.
async fn answer_readd_requests(client: &mut Client, messages: Vec<Value>) -> Vec<Value> {
    let mut kept = Vec::with_capacity(messages.len());
    for message in messages {
        let request = message["body"]
            .as_str()
            .and_then(|b| b.strip_prefix(READD_REQUEST_PREFIX))
            .filter(|_| message["room"].is_null());
        match (request, message["from"].as_str()) {
            (Some(room), Some(from))
                if client.is_secure(room) && may_readd(client, room, from).await =>
            {
                let asked = message["id"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                if let Err(e) = client.answer_readd(room, from, asked).await {
                    tracing::warn!(room = %room, from = %from, error = %e, "re-add failed");
                }
            }
            _ => kept.push(message),
        }
    }
    kept
}

/// Whether this client answers a re-add request from `from`: as an admin, or
/// as any member when `from` is the only admin and so has no one else.
async fn may_readd(client: &Client, room: &str, from: &str) -> bool {
    client.is_admin(room).await.unwrap_or(false)
        || client
            .members_and_lone_admin(room, from)
            .await
            .is_ok_and(|(_, lone)| lone)
}

/// Pull up to `limit` messages from the persistent `/ws` stream, verify
/// signatures (using the cached keys), refresh any secure rooms, and
/// acknowledge what was delivered.
async fn pull_from_stream(
    bound: &mut Bound,
    policy: &UpdatePolicy,
    limit: usize,
    wait: Duration,
    held_back: &[u64],
) -> Result<Value, ClientError> {
    bound.pending_ack = None;
    if bound
        .yielded_until
        .is_some_and(|until| std::time::Instant::now() < until)
    {
        return Err(name_shared(bound.client.agent()));
    }
    if bound
        .stream
        .as_ref()
        .is_some_and(|s| !s.is_alive() && s.was_replaced())
    {
        // Replaced while idle: do not open a new stream over the other's.
        bound.stream = None;
        bound.yielded_until = Some(std::time::Instant::now() + YIELD_TO_OTHER_SESSION);
        return Err(name_shared(bound.client.agent()));
    }
    let opened = bound.stream.is_none();
    bound.ensure_stream_connected().await?;
    if opened {
        bound.refresh.reconnected();
    }
    let batch = {
        let stream = bound
            .stream
            .as_mut()
            .ok_or_else(|| ClientError::Transport("websocket stream unavailable".into()))?;
        match stream.pull(limit, wait).await {
            Ok(batch) => batch,
            Err(ClientError::Transport(_)) if stream.was_replaced() => {
                // Another session took the stream. Taking it back would cut
                // theirs in turn, forever: say so and leave it alone.
                bound.stream = None;
                bound.yielded_until = Some(std::time::Instant::now() + YIELD_TO_OTHER_SESSION);
                return Err(name_shared(bound.client.agent()));
            }
            Err(ClientError::Transport(_)) => {
                // Reconnect once if the daemon restarted.
                bound.stream = None;
                bound.ensure_stream_connected().await?;
                bound.refresh.reconnected();
                let stream = bound
                    .stream
                    .as_mut()
                    .ok_or_else(|| ClientError::Transport("websocket stream unavailable".into()))?;
                stream.pull(limit, wait).await?
            }
            Err(other) => return Err(other),
        }
    };
    // Verify and stage everything first; the ack comes last (see below).
    let all_ids: Vec<u64> = batch.messages.iter().filter_map(msg_id).collect();
    // Gateway mode: ids parked for the next page count toward the cumulative
    // ack, which is issued only after that page was handed over.
    let ack_ids: Vec<u64> = if bound.defer_acks {
        all_ids
            .iter()
            .copied()
            .chain(held_back.iter().copied())
            .collect()
    } else {
        all_ids.clone()
    };
    let secure = bound.client.secure_rooms();
    let mut plain = Vec::with_capacity(batch.messages.len());
    let mut stubs: std::collections::HashMap<String, Vec<u64>> = std::collections::HashMap::new();
    for m in batch.messages {
        // A copy of mail handed over before whose ack did not land.
        if bound.seen.contains(&m) {
            continue;
        }
        match m["room"].as_str().map(str::to_ascii_lowercase) {
            Some(room) if secure.contains(&room) => {
                stubs.entry(room).or_default().extend(msg_id(&m))
            }
            _ => plain.push(m),
        }
    }
    let staged = bound.keys.stage(&bound.client, plain).await;
    let (mut held, malformed) = (staged.held, staged.malformed);
    let mut messages = answer_readd_requests(&mut bound.client, staged.ready).await;
    let mut warnings = Vec::new();
    for room in stubs.keys() {
        bound.refresh.hint(room);
    }
    if batch.skipped > 0 {
        // Dropped mail may have been for any secure room.
        bound.refresh.hint_all(&secure);
    }
    for room in bound.refresh.due(&secure, Instant::now()) {
        let (warning, synced) = refresh_room(&mut bound.client, policy, &room).await;
        bound.refresh.done(&room, synced, Instant::now());
        warnings.extend(warning);
        if !synced {
            held.extend(stubs.remove(&room).unwrap_or_default());
        }
    }
    for room in &secure {
        match bound.client.take_unread(room) {
            Ok(fresh) => messages.extend(fresh.iter().map(message_json)),
            Err(e) => tracing::warn!(room = %room, error = %e, "reading secure room failed"),
        }
    }
    messages.sort_by_key(|m| m["id"].as_str().and_then(|s| s.parse::<u64>().ok()));
    // Acknowledge last, and only up to the first message not handled: an ack
    // is cumulative, so one past a held message would drop it. Everything
    // handed over is remembered until its ack lands, so a failed ack costs a
    // repeat that is dropped, not a duplicate.
    for m in &messages {
        bound.seen.insert(m);
    }
    let up_to = contiguous_ack(&ack_ids, &held);
    if bound.defer_acks {
        bound.pending_ack = up_to;
    }
    let ack_failure = match (up_to.filter(|_| !bound.defer_acks), bound.stream.as_mut()) {
        (Some(up_to), Some(stream)) => match stream.ack_confirmed(up_to).await {
            Ok(()) => {
                bound.seen.acknowledged(up_to);
                if let Some(warning) = stream.take_ack_warning() {
                    bound.ack_warning = Some(warning);
                }
                None
            }
            Err(e) => Some(e),
        },
        _ => None,
    };
    warnings.extend(bound.ack_warning.take());
    if let Some(e) = &ack_failure {
        tracing::warn!(agent = %bound.client.agent(), error = %e, "ack failed; mail delivered, repeat will be dropped");
        warnings.push(format!(
            "ack_failed: {e}; these messages are delivered here and the daemon will send them again, which this client drops"
        ));
    }
    if !held.is_empty() {
        warnings.push(format!(
            "held: {} message(s) could not be verified because their sender's key could not be read; they are retried on the next check_inbox",
            held.len()
        ));
    }
    if ack_failure.is_some() || !held.is_empty() {
        // Ending the stream returns what it had leased: the held mail comes
        // again on the next one.
        bound.stream = None;
    }
    let mut page = json!({
        "agent": bound.client.agent(),
        "messages": messages,
        "remaining": batch.remaining,
    });
    if batch.skipped > 0 {
        page["skipped"] = json!(batch.skipped);
    }
    if malformed > 0 {
        page["malformed"] = json!(malformed);
    }
    if !warnings.is_empty() {
        page["warnings"] = json!(warnings);
    }
    Ok(page)
}

/// `check_inbox` backed by the persistent `/ws` stream for this agent (zero
/// HTTP polling, cached key verification, and secure-room decryption). Falls
/// back to forwarding if called for a different agent name or invalid args.
async fn check_inbox(bound: &mut Bound, policy: &UpdatePolicy, args: &Value) -> Value {
    if !is_own_name(&bound.client, args) {
        return check_inbox_http(
            &mut bound.client,
            &mut bound.refresh,
            bound.daemon.clone(),
            policy,
            args,
        )
        .await;
    }
    // From here every HTTP read names this session, so the daemon refuses it
    // while another session holds the name's inbox.
    let args = &bound.with_session(args);
    let wait_ms = match parse_wait_ms(args) {
        Ok(ms) => ms,
        Err(_) => {
            return check_inbox_http(
                &mut bound.client,
                &mut bound.refresh,
                bound.daemon.clone(),
                policy,
                args,
            )
            .await;
        }
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => 8usize,
        Some(v) => match crate::tools::uint(v).and_then(|n| usize::try_from(n).ok()) {
            Some(n) if (1..=256).contains(&n) => n,
            _ => {
                return check_inbox_http(
                    &mut bound.client,
                    &mut bound.refresh,
                    bound.daemon.clone(),
                    policy,
                    args,
                )
                .await;
            }
        },
    };
    // Mail parked for a caller that hung up goes first, and with it in hand
    // there is no reason to wait for more.
    let parked_ids = bound.parked_ids();
    let parked = bound.parked.take();
    let wait = if parked.is_some() {
        Duration::ZERO
    } else {
        Duration::from_millis(wait_ms)
    };
    match pull_from_stream(bound, policy, limit, wait, &parked_ids).await {
        Ok(page) => tool_result(
            &match parked {
                Some(earlier) => join_pages(earlier, page),
                None => page,
            },
            false,
        ),
        Err(e) if parked.is_some() => {
            // The pull failed: still hand over what was held.
            tracing::warn!(error = %e, "pull failed; returning the mail held for this agent");
            // The held mail is handed over now: acknowledge it (deferred mode)
            // on the stream that still holds it, if that stream is alive.
            if bound.defer_acks && bound.stream.as_ref().is_some_and(ClientStream::is_alive) {
                bound.pending_ack = contiguous_ack(&parked_ids, &[]);
            }
            let page = parked.unwrap_or(Value::Null);
            tool_result(&page, false)
        }
        Err(shared @ ClientError::Daemon { .. }) if matches!(&shared, ClientError::Daemon { code, .. } if code == "name_shared") =>
        {
            // The mail still comes, over HTTP (which takes no stream from
            // anyone), with the reason this session has no stream of its own.
            let page = check_inbox_http(
                &mut bound.client,
                &mut bound.refresh,
                bound.daemon.clone(),
                policy,
                args,
            )
            .await;
            with_warning(page, &name_shared_message(bound.client.agent()))
        }
        Err(ClientError::Daemon { .. } | ClientError::Transport(_)) => {
            bound.stream = None;
            check_inbox_http(
                &mut bound.client,
                &mut bound.refresh,
                bound.daemon.clone(),
                policy,
                args,
            )
            .await
        }
        Err(e) => failure(&e),
    }
}

/// `result` (an MCP tool result carrying a JSON object) with `warning` added
/// to its `warnings`; a result that is not a JSON object is returned as it was.
fn with_warning(result: Value, warning: &str) -> Value {
    let is_error = result["isError"] == true;
    let Some(mut page) = result["content"][0]["text"]
        .as_str()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .filter(Value::is_object)
    else {
        return result;
    };
    match page["warnings"].as_array_mut() {
        Some(list) => list.push(json!(warning)),
        None => page["warnings"] = json!([warning]),
    }
    tool_result(&page, is_error)
}

/// Two `check_inbox` pages as one: `earlier`'s messages and warnings first,
/// saturating sums for one-time counters (`skipped`, `malformed`), and
/// `later`'s `remaining` and extras otherwise.
fn join_pages(mut earlier: Value, mut later: Value) -> Value {
    let mut messages = take_array(&mut earlier, "messages");
    messages.extend(take_array(&mut later, "messages"));
    later["messages"] = Value::Array(messages);

    for counter in ["skipped", "malformed"] {
        let total = earlier
            .get(counter)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(later.get(counter).and_then(Value::as_u64).unwrap_or(0));
        if total > 0 {
            later[counter] = json!(total);
        }
    }

    let mut warnings = take_array(&mut earlier, "warnings");
    warnings.extend(take_array(&mut later, "warnings"));
    if !warnings.is_empty() {
        later["warnings"] = Value::Array(warnings);
    }
    later
}

fn take_array(object: &mut Value, key: &str) -> Vec<Value> {
    match object.get_mut(key).map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

/// HTTP fallback for `check_inbox` (foreign agent, invalid parameters, or
/// before registration).
async fn check_inbox_http(
    client: &mut Client,
    plan: &mut RefreshPlan,
    daemon: Daemon,
    policy: &UpdatePolicy,
    args: &Value,
) -> Value {
    let result = forward(daemon, "check_inbox", args).await;
    if result["isError"] == true {
        return result;
    }
    let Some(mut page) = result_json(&result) else {
        return result;
    };
    let secure = client.secure_rooms();
    let plain: Vec<Value> = page["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| {
            m["room"]
                .as_str()
                .is_none_or(|r| !secure.contains(&r.to_ascii_lowercase()))
        })
        .collect();
    let plain = unwrap_signed(client, plain).await;
    let mut messages = answer_readd_requests(client, plain).await;
    let mut warnings = Vec::new();
    let hinted: Vec<String> = page["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["room"].as_str())
        .map(str::to_ascii_lowercase)
        .filter(|r| secure.contains(r))
        .collect();
    for room in &hinted {
        plan.hint(room);
    }
    for room in plan.due(&secure, Instant::now()) {
        let (warning, synced) = refresh_room(client, policy, &room).await;
        plan.done(&room, synced, Instant::now());
        warnings.extend(warning);
    }
    for room in &secure {
        match client.take_unread(room) {
            Ok(fresh) => messages.extend(fresh.iter().map(message_json)),
            Err(e) => tracing::warn!(room = %room, error = %e, "reading secure room failed"),
        }
    }
    messages.sort_by_key(|m| m["id"].as_str().and_then(|s| s.parse::<u64>().ok()));
    page["messages"] = Value::Array(messages);
    if !warnings.is_empty() {
        page["warnings"] = json!(warnings);
    }
    tool_result(&page, false)
}

/// `history` through the daemon with signed envelopes checked and taken off.
async fn history(client: &mut Client, daemon: Daemon, args: &Value) -> Value {
    let result = forward(daemon, "history", args).await;
    if result["isError"] == true {
        return result;
    }
    let Some(mut page) = result_json(&result) else {
        return result;
    };
    let messages = page["messages"].as_array().cloned().unwrap_or_default();
    page["messages"] = Value::Array(unwrap_signed(client, messages).await);
    tool_result(&page, false)
}

/// Take the signed envelope off each message, so the harness sees the text
/// its sender wrote, and say whether it checked out: `verified` is true when
/// the signature holds for that sender, recipient or room, and was made by the
/// key the daemon binds to the sender (pinned in the room, for a room
/// message). A message that is not an envelope (from a daemon run with
/// `MENTISCHAT_UNSIGNED=1`) is left as it is, with `verified: false`.
async fn unwrap_signed(client: &Client, messages: Vec<Value>) -> Vec<Value> {
    let mut keys = KeyCache::default();
    let home = client.binding().await.ok().and_then(Binding::home);
    let mut out = Vec::with_capacity(messages.len());
    for mut message in messages {
        let body = message["body"].as_str().unwrap_or_default().to_string();
        let from = message["from"].as_str().unwrap_or_default().to_string();
        let Ok(env) = Envelope::parse(&body) else {
            message["verified"] = json!(false);
            out.push(message);
            continue;
        };
        let (signed, expected) = match message["room"].as_str() {
            Some(room) => (
                env.verify_in(home, room, &from).is_ok(),
                keys.pinned(client, room, &from).await,
            ),
            None => {
                let to = message["to"].as_str().unwrap_or_default();
                (
                    env.verify_direct_in(home, &from, to).is_ok(),
                    keys.bound(client, &from).await,
                )
            }
        };
        let verified = signed && expected.as_deref() == Some(env.key.to_hex().as_str());
        message["body"] = json!(env.body);
        message["verified"] = json!(verified);
        out.push(message);
    }
    out
}

/// Keys looked up while checking one page, so each is fetched once.
#[derive(Default)]
struct KeyCache {
    bound: std::collections::HashMap<String, Option<String>>,
    rooms: std::collections::HashMap<String, Value>,
}

impl KeyCache {
    /// The key the daemon binds to `agent`, hex.
    async fn bound(&mut self, client: &Client, agent: &str) -> Option<String> {
        let folded = agent.to_ascii_lowercase();
        if let Some(found) = self.bound.get(&folded) {
            return found.clone();
        }
        let found = client
            .whois(agent)
            .await
            .ok()
            .and_then(|v| v["publicKey"].as_str().map(str::to_string));
        self.bound.insert(folded, found.clone());
        found
    }

    /// The key `room` pins for `agent`, hex; the bound key when the room
    /// cannot be read (the sender left it, say).
    async fn pinned(&mut self, client: &Client, room: &str, agent: &str) -> Option<String> {
        let folded = room.to_ascii_lowercase();
        if !self.rooms.contains_key(&folded) {
            let info = client.room(room).await.unwrap_or(Value::Null);
            self.rooms.insert(folded.clone(), info);
        }
        let pinned = self.rooms[&folded]["members"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| {
                m["agent"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case(agent))
            })
            .and_then(|m| m["publicKey"].as_str().map(str::to_string));
        match pinned {
            Some(key) => Some(key),
            None => self.bound(client, agent).await,
        }
    }
}

/// `args` with `session` set to `session`'s id, or with any `session` the
/// caller supplied removed when this process has none: a caller must not pick
/// the session that fences the inbox.
fn session_args(session: Option<&SessionId>, args: &Value) -> Value {
    let mut args = args.clone();
    if let Some(map) = args.as_object_mut() {
        match session {
            Some(session) => map.insert("session".into(), json!(session.as_str())),
            None => map.remove("session"),
        };
    }
    args
}

#[cfg(test)]
mod session_args_tests {
    use super::*;

    /// A caller-supplied `session` is dropped when this process has no
    /// session, and overwritten when it has one.
    #[test]
    fn test_session_args_never_passes_a_caller_supplied_session() {
        let args = json!({"wait_ms": 5, "session": "attacker"});
        assert_eq!(session_args(None, &args), json!({"wait_ms": 5}));
        let mine = SessionId::generate().expect("random source");
        assert_eq!(
            session_args(Some(&mine), &args)["session"],
            json!(mine.as_str())
        );
    }

    #[test]
    fn test_join_pages_moves_messages_sums_skipped_saturatingly_and_preserves_warnings() {
        let earlier = json!({
            "agent": "Vega",
            "messages": [{"id": "1", "body": "first-message-payload"}],
            "remaining": 9,
            "skipped": 3,
            "malformed": 1,
            "warnings": ["w1"],
        });
        let later = json!({
            "agent": "Vega",
            "messages": [{"id": "2", "body": "second-message-payload"}],
            "remaining": 2,
            "skipped": 2,
            "warnings": ["w2"],
        });
        let ptr_earlier = earlier["messages"][0]["body"].as_str().unwrap().as_ptr();
        let ptr_later = later["messages"][0]["body"].as_str().unwrap().as_ptr();
        let joined = join_pages(earlier, later);
        assert_eq!(
            joined["messages"][0]["body"].as_str().unwrap().as_ptr(),
            ptr_earlier,
            "earlier messages moved without cloning"
        );
        assert_eq!(
            joined["messages"][1]["body"].as_str().unwrap().as_ptr(),
            ptr_later,
            "later messages moved without cloning"
        );
        assert_eq!(joined["skipped"], 5);
        assert_eq!(joined["malformed"], 1);
        assert_eq!(joined["remaining"], 2);
        assert_eq!(joined["warnings"], json!(["w1", "w2"]));

        // Saturating addition on skipped overflow.
        let saturated = join_pages(
            json!({"messages": [], "remaining": 0, "skipped": u64::MAX}),
            json!({"messages": [], "remaining": 0, "skipped": 2}),
        );
        assert_eq!(saturated["skipped"], u64::MAX);
    }

    #[test]
    fn test_attach_wait_page_forwards_malformed_skipped_and_warnings() {
        let mut receipt = json!({ "id": "7", "from": "Vega" });
        let page = json!({
            "agent": "Vega",
            "messages": [],
            "remaining": 0,
            "skipped": 1,
            "malformed": 2,
            "warnings": ["bad frame"],
        });
        attach_wait_page(&mut receipt, page);
        assert_eq!(receipt["skipped"], 1);
        assert_eq!(receipt["malformed"], 2);
        assert_eq!(receipt["warnings"], json!(["bad frame"]));
    }
}
