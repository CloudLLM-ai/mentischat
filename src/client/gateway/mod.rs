//! The HTTP gateway: MCP over HTTP for apps that cannot run a client.
//!
//! `mentischat client run --harness gateway --http 127.0.0.1:9482` serves
//! `POST /mcp` on a loopback address. A tunnel (Cloudflare Access in front
//! of `cloudflared`) carries an app's connector to it, so a web or voice
//! session can read and send mail while the gateway holds the keys and
//! signs.
//!
//! Names belong to the gateway, not to an MCP session (the name table is
//! one entry per name behind its own lock): every
//! tool call acts as the agent named in its `agent` (or `from`) argument,
//! and a call as a name this gateway holds binds it on first use. Every
//! request passes, in order: no `Origin` header, the Access token ([`Access`]), the
//! rate limit (valid callers share one bucket, requests with no valid token
//! another of the same size, so they cannot starve valid callers), then the JSON-RPC decode. Secure rooms are refused,
//! `wait_ms` is capped at [`MAX_WAIT_MS`], and everything registered through
//! the gateway is recorded under the app's voice harness (`claude_voice`,
//! `grok_voice`, `chatgpt_voice`, `gemini_voice` or `voice`, see
//! [`voice_harness`]) with no harness version, so a recipient can tell.
//!
//! Trust: the gateway is one shared door. Anyone who passes the Access
//! check can act as any name the gateway holds, and send, read and register
//! as it; the keys never leave the machine, but the Access policy decides who
//! may use them. A name here is not tied to one session, and the gateway keeps
//! no session of its own (no `Mcp-Session-Id`).

pub mod access;
mod calls;
mod harness;
mod instructions;
mod log;
mod names;
pub mod request;
pub mod scope;
pub mod supervisor;
mod voice;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Value};
use tokio::net::TcpListener;

pub use access::{Access, AccessConfig, Denied};
pub use harness::voice_harness;
pub use request::{acting_name, decode, Malformed, Request, ToolCall, MAX_BODY};

use self::log::{Callers, Line};
use self::names::NameTable;
use self::scope::Scope;
use super::handler::{answer_without_session, rpc_error, rpc_result, tools_list, Unbound};
use super::{ClientError, Daemon, UpdatePolicy};
use crate::remote::Limiter;

/// The harness every gateway name registers under, whatever the caller sent.
pub const HARNESS: &str = "gateway";

/// The longest a call may wait for mail, in milliseconds. The daemon allows
/// 30 seconds; a connector's own request timeout is shorter.
pub const MAX_WAIT_MS: u64 = 10_000;

/// The gateway's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayConfig {
    /// Where to listen: a loopback address only.
    pub listen: SocketAddr,
    /// Which Access app's tokens are accepted.
    pub access: AccessConfig,
    /// The most names the gateway holds keys for. A name counts while its key
    /// folder exists: a name deregistered through the gateway is given up and
    /// its folder deleted, and a name the daemon refuses leaves no folder, so
    /// both free their slot.
    pub max_names: usize,
    /// The most requests a minute, from all callers together; requests with
    /// no valid Access token have a bucket of the same size to themselves.
    pub rate_limit: u32,
    /// The most tool calls run at once, waiting ones included; a call past it
    /// is refused `503`. [`MAX_IN_FLIGHT`] by default. A test can lower it to
    /// reach the cap without opening dozens of sockets.
    pub max_in_flight: usize,
    /// How long the gateway waits for a request's body before it answers
    /// `408`. [`READ_TIMEOUT`] by default. A test can shorten it to see the
    /// refusal without waiting out the production limit.
    pub read_timeout: std::time::Duration,
    /// How long the work of a gateway told to stop has to finish before it is
    /// cancelled. [`supervisor::DRAIN_TIMEOUT`] by default. A test can shorten
    /// it to see a stop that waits on a call without waiting out the
    /// production drain.
    pub drain_timeout: std::time::Duration,
    /// Whether the request log names the Access token's email beside the
    /// caller id. Off unless [`crate::GATEWAY_LOG_EMAIL_VAR`] asks for it.
    pub log_email: bool,
}

/// Why the gateway's settings were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayConfigError {
    /// The listen address is not a loopback address.
    NotLoopback,
    /// [`crate::GATEWAY_ADDR_VAR`] is not `HOST:PORT`.
    AddrNotHostPort,
    /// The Access team or the AUD tag is not set.
    AccessMissing,
    /// The Access team is not a Cloudflare team name.
    BadTeam,
    /// The Access AUD tag is empty.
    EmptyAudience,
}

impl std::fmt::Display for GatewayConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLoopback => f.write_str(
                "the gateway address must be a loopback address: the gateway is reached through a tunnel, never directly",
            ),
            Self::AddrNotHostPort => write!(f, "{} must be HOST:PORT", crate::GATEWAY_ADDR_VAR),
            Self::AccessMissing => write!(
                f,
                "the gateway needs the Access team and AUD tag ({} and {}, or --access-team and --access-aud): it has no unguarded mode",
                crate::ACCESS_TEAM_VAR,
                crate::ACCESS_AUD_VAR
            ),
            Self::BadTeam => f.write_str(
                "the Access team is a Cloudflare team name: lower-case letters, digits and '-'",
            ),
            Self::EmptyAudience => f.write_str("the Access audience (AUD tag) is empty"),
        }
    }
}

impl std::error::Error for GatewayConfigError {}

/// Refuse a listen address that is not loopback: the gateway is reached
/// through a tunnel, never directly.
fn require_loopback(listen: SocketAddr) -> Result<(), GatewayConfigError> {
    if listen.ip().is_loopback() {
        Ok(())
    } else {
        Err(GatewayConfigError::NotLoopback)
    }
}

impl GatewayConfig {
    /// The settings for a gateway on `listen`, guarded by the Access app
    /// `team` and `audience` name. Every start path builds its settings here.
    ///
    /// # Errors
    ///
    /// [`GatewayConfigError`] for an address that is not loopback, a missing
    /// Access team or audience (the gateway has no unguarded mode), or an
    /// Access team or audience that is not valid.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::client::gateway::{GatewayConfig, DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT};
    ///
    /// let listen = "127.0.0.1:9482".parse().unwrap();
    /// let team = Some("aseryx".to_string());
    /// let audience = Some("aud-tag".to_string());
    /// let config = GatewayConfig::new(
    ///     listen,
    ///     team.clone(),
    ///     audience.clone(),
    ///     DEFAULT_MAX_NAMES,
    ///     DEFAULT_RATE_LIMIT,
    /// )
    /// .unwrap();
    /// assert_eq!(config.listen, listen);
    /// let open = "0.0.0.0:9482".parse().unwrap();
    /// assert!(GatewayConfig::new(open, team, audience, 16, 300).is_err());
    /// assert!(GatewayConfig::new(listen, None, None, 16, 300).is_err());
    /// ```
    pub fn new(
        listen: SocketAddr,
        team: Option<String>,
        audience: Option<String>,
        max_names: usize,
        rate_limit: u32,
    ) -> Result<Self, GatewayConfigError> {
        require_loopback(listen)?;
        let (Some(team), Some(audience)) = (team, audience) else {
            return Err(GatewayConfigError::AccessMissing);
        };
        let access = AccessConfig {
            team,
            audience,
            certs_url: None,
        };
        access.validate()?;
        Ok(Self {
            listen,
            access,
            max_names,
            rate_limit,
            max_in_flight: MAX_IN_FLIGHT,
            read_timeout: READ_TIMEOUT,
            drain_timeout: supervisor::DRAIN_TIMEOUT,
            log_email: false,
        })
    }

    /// These settings with the email logged beside the caller id, or not.
    #[must_use]
    pub fn with_email_logged(mut self, on: bool) -> Self {
        self.log_email = on;
        self
    }

    /// The daemon's gateway settings from `var`: [`crate::GATEWAY_ADDR_VAR`]
    /// (`HOST:PORT`, unset or empty means no gateway),
    /// [`crate::ACCESS_TEAM_VAR`] and [`crate::ACCESS_AUD_VAR`], with the
    /// default name and rate limits.
    ///
    /// # Errors
    ///
    /// [`GatewayConfigError::AddrNotHostPort`] for an address that is not
    /// `HOST:PORT`, and whatever [`GatewayConfig::new`] refuses.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::client::gateway::GatewayConfig;
    ///
    /// assert!(GatewayConfig::from_env(|_| None).unwrap().is_none());
    /// let env = |k: &str| match k {
    ///     "MENTISCHAT_GATEWAY_ADDR" => Some("127.0.0.1:9482".to_string()),
    ///     "MENTISCHAT_ACCESS_TEAM" => Some("aseryx".to_string()),
    ///     "MENTISCHAT_ACCESS_AUD" => Some("aud-tag".to_string()),
    ///     _ => None,
    /// };
    /// assert!(GatewayConfig::from_env(env).unwrap().is_some());
    /// ```
    pub fn from_env(
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, GatewayConfigError> {
        let get = |name: &str| var(name).filter(|v| !v.is_empty());
        let Some(raw) = get(crate::GATEWAY_ADDR_VAR) else {
            return Ok(None);
        };
        let listen = raw
            .parse()
            .map_err(|_| GatewayConfigError::AddrNotHostPort)?;
        Self::new(
            listen,
            get(crate::ACCESS_TEAM_VAR),
            get(crate::ACCESS_AUD_VAR),
            DEFAULT_MAX_NAMES,
            DEFAULT_RATE_LIMIT,
        )
        .map(|config| {
            Some(
                config.with_email_logged(get(crate::GATEWAY_LOG_EMAIL_VAR).as_deref() == Some("1")),
            )
        })
    }
}

/// The longest the gateway waits for a request's body once its headers have
/// passed the Access check. A caller that stalls gets `408` and the
/// connection is closed. (Slow *headers* are the tunnel's to refuse:
/// `cloudflared` reads and forwards whole requests, and the gateway listens
/// on loopback only.)
pub const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The most tool calls the gateway runs at once, waiting ones included. A call
/// past it is refused `503` with `Retry-After`, so callers cannot queue
/// without bound behind a name's lock or the daemon.
pub const MAX_IN_FLIGHT: usize = 64;

/// Default for [`GatewayConfig::max_names`].
pub const DEFAULT_MAX_NAMES: usize = 16;

/// Default for [`GatewayConfig::rate_limit`].
pub const DEFAULT_RATE_LIMIT: u32 = 300;

/// The state every request shares.
struct Gateway {
    voice_target: Option<crate::names::AgentName>,
    home: Unbound,
    policy: UpdatePolicy,
    names: NameTable,
    max_names: usize,
    /// One permit per tool call in flight, see [`GatewayConfig::max_in_flight`].
    in_flight: Arc<tokio::sync::Semaphore>,
    /// See [`GatewayConfig::read_timeout`].
    read_timeout: std::time::Duration,
    access: Access,
    /// Every request is counted against one address: behind a tunnel,
    /// `cloudflared` makes every caller a loopback connection, so the peer
    /// address says nothing about who is calling.
    limiter: Limiter,
    /// The same limit, counted apart, for requests with no valid token.
    failures: Limiter,
    started: Instant,
    /// How the request log names callers.
    callers: Callers,
    /// Every request and detached call of this generation.
    scope: Scope,
}

/// A gateway bound to its port and not yet serving.
pub struct BoundGateway {
    gateway: Arc<Gateway>,
    listener: TcpListener,
}

/// Bind the gateway's listener.
///
/// # Errors
///
/// [`ClientError::Usage`] when `config.listen` is not a loopback address,
/// [`ClientError::Transport`] when the port cannot be bound or the Access
/// verifier cannot be built.
pub async fn bind(
    client_dir: &Path,
    daemon: Daemon,
    policy: UpdatePolicy,
    config: GatewayConfig,
) -> Result<BoundGateway, ClientError> {
    bind_with_target(client_dir, daemon, policy, config, None).await
}

/// Bind a gateway, optionally restricting its caller to ChatGPT-Voice
/// and a single direct-message recipient.
///
/// # Errors
///
/// Same as [`bind`].
pub async fn bind_with_target(
    client_dir: &Path,
    daemon: Daemon,
    policy: UpdatePolicy,
    config: GatewayConfig,
    voice_target: Option<crate::names::AgentName>,
) -> Result<BoundGateway, ClientError> {
    require_loopback(config.listen).map_err(|e| ClientError::Usage(e.to_string()))?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|e| ClientError::Transport(format!("bind {}: {e}", config.listen)))?;
    let home = Unbound::new(client_dir, HARNESS, daemon);
    let callers = Callers::load(home.dir(), config.log_email)?;
    let gateway = Gateway {
        voice_target,
        home,
        policy,
        names: NameTable::new(),
        max_names: config.max_names,
        in_flight: Arc::new(tokio::sync::Semaphore::new(config.max_in_flight)),
        read_timeout: config.read_timeout,
        access: Access::new(config.access)?,
        limiter: Limiter::new(config.rate_limit),
        failures: Limiter::new(config.rate_limit),
        started: Instant::now(),
        callers,
        scope: Scope::new(),
    };
    let bound = BoundGateway {
        gateway: Arc::new(gateway),
        listener,
    };
    tracing::info!(addr = %bound.addr()?, "gateway listening at /mcp");
    Ok(bound)
}

impl BoundGateway {
    /// The address the gateway listens on.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the socket has no local address.
    pub fn addr(&self) -> Result<SocketAddr, ClientError> {
        self.listener
            .local_addr()
            .map_err(|e| ClientError::Transport(e.to_string()))
    }

    /// The work of this generation: the supervisor closes it, drains it and
    /// cancels what remains when the gateway is told to stop.
    pub fn scope(&self) -> Scope {
        self.gateway.scope.clone()
    }

    /// Serve until the process is told to stop (Ctrl-C or SIGTERM).
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the server fails.
    pub async fn run(self) -> Result<(), ClientError> {
        self.run_until(shutdown_signal()).await
    }

    /// Serve until `stop` completes.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the server fails.
    pub async fn run_until(
        self,
        stop: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<(), ClientError> {
        let app = Router::new()
            .route("/mcp", any(mcp))
            .with_state(self.gateway.clone());
        axum::serve(self.listener, app)
            .with_graceful_shutdown(stop)
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))
    }
}

/// Bind and serve the gateway.
///
/// # Errors
///
/// As [`bind`] and [`BoundGateway::run`].
pub async fn serve_http(
    client_dir: &Path,
    daemon: Daemon,
    policy: UpdatePolicy,
    config: GatewayConfig,
) -> Result<(), ClientError> {
    bind(client_dir, daemon, policy, config).await?.run().await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

impl Gateway {
    /// The names this gateway holds: those bound now and those whose key
    /// folder it keeps, without duplicates. Key folders are lower-case; a
    /// bound name keeps the spelling it was bound with.
    fn held(&self) -> Vec<String> {
        let mut names = self.names.bound_names();
        // A small directory read, once per request that needs the list.
        if let Ok(dir) = std::fs::read_dir(self.home.dir()) {
            for entry in dir.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if entry.path().join("identity.key").exists()
                    && !names.iter().any(|n| n.eq_ignore_ascii_case(&name))
                {
                    names.push(name);
                }
            }
        }
        names.sort_by_key(|n| n.to_ascii_lowercase());
        names
    }
}

/// The one route: every request to `/mcp`.
async fn mcp(
    State(gateway): State<Arc<Gateway>>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // Held until the response is built; a request that arrives once the
    // generation is stopping is refused before it touches any state.
    let Some(_admitted) = gateway.scope.admit() else {
        return stopping();
    };
    let mut line = Line::default();
    let response = tokio::select! {
        biased;
        () = gateway.scope.cancelled() => stopping(),
        response = answer(&gateway, &method, &headers, body, &mut line) => response,
    };
    log::emit(
        &method,
        &headers,
        &line,
        &gateway.callers,
        response.status(),
    );
    response
}

/// The answer to a request that meets a gateway that is stopping.
fn stopping() -> Response {
    let mut response = status(StatusCode::SERVICE_UNAVAILABLE);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

async fn answer(
    gateway: &Arc<Gateway>,
    method: &Method,
    headers: &HeaderMap,
    body: Body,
    line: &mut Line,
) -> Response {
    // A browser page cannot reach this: connectors are servers, which send
    // no Origin.
    if headers.contains_key(header::ORIGIN) {
        return status(StatusCode::FORBIDDEN);
    }
    let now = u64::try_from(gateway.started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // The token is checked first and the two kinds of request are counted in
    // separate buckets, so callers with no valid token cannot use up the
    // limit the valid ones share.
    let verdict = match log::header(headers, "cf-access-jwt-assertion") {
        None => Err("missing"),
        Some(token) => gateway
            .access
            .verify(&token)
            .await
            .map_err(|denied| denied.label()),
    };
    let bucket = if verdict.is_ok() {
        &gateway.limiter
    } else {
        &gateway.failures
    };
    if let Err(wait) = bucket.hit(IpAddr::V4(Ipv4Addr::LOCALHOST), now) {
        let mut response = status(StatusCode::TOO_MANY_REQUESTS);
        if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        line.denied = verdict.err();
        return response;
    }
    match verdict {
        Ok(caller) => line.email = caller.email,
        Err(word) => {
            line.denied = Some(word);
            return status(StatusCode::UNAUTHORIZED);
        }
    }
    match *method {
        Method::POST => {}
        _ => {
            let mut response = status(StatusCode::METHOD_NOT_ALLOWED);
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("POST"));
            return response;
        }
    }
    let bytes = match tokio::time::timeout(
        gateway.read_timeout,
        axum::body::to_bytes(body, MAX_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return status(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => return status(StatusCode::REQUEST_TIMEOUT),
    };
    let request = match decode(&bytes) {
        Ok(request) => request,
        Err(malformed) => {
            let reply = rpc_error(Value::Null, malformed.code(), malformed.message());
            line.note_outcome(&reply);
            return json_reply(StatusCode::BAD_REQUEST, &reply);
        }
    };
    line.rpc_method = Some(request.method.clone());
    let user_agent = log::header(headers, "user-agent");
    dispatch(gateway, user_agent.as_deref(), request, line).await
}

async fn dispatch(
    gateway: &Arc<Gateway>,
    user_agent: Option<&str>,
    request: Request,
    line: &mut Line,
) -> Response {
    let Some(id) = request.id.clone() else {
        return status(StatusCode::ACCEPTED);
    };
    let reply = if let Some(reply) =
        answer_without_session(Some(&request.method), &id, &request.params)
    {
        reply
    } else if request.method == "initialize" {
        initialize(gateway, &request, line)
    } else if request.method == "tools/list" {
        match tools_list(gateway.home.daemon()).await {
            Ok(tools) => {
                let mut tools = gateway_tools(tools);
                if gateway.voice_target.is_some() {
                    voice::restrict_tools(&mut tools);
                }
                rpc_result(id, json!({ "tools": tools }))
            }
            Err(e) => rpc_error(id, -32603, &e.to_string()),
        }
    } else if request.method == "tools/call" {
        match request.tool_call() {
            Some(call)
                if gateway
                    .voice_target
                    .as_ref()
                    .is_some_and(|t| !voice::allows(t.as_str(), call.tool, call.args)) =>
            {
                rpc_result(
                    id,
                    super::handler::tool_result(&json!({"error":"voice_restricted"}), true),
                )
            }
            Some(call) => {
                let Ok(permit) = gateway.in_flight.clone().try_acquire_owned() else {
                    let mut response = status(StatusCode::SERVICE_UNAVAILABLE);
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                    return response;
                };
                line.tool = Some(call.tool.to_string());
                line.agent = acting_name(call.args).map(str::to_string);
                let result = call_detached(gateway, call.tool, call.args, user_agent, permit).await;
                rpc_result(id, result)
            }
            None => rpc_error(id, -32602, "tools/call needs params.name"),
        }
    } else {
        rpc_error(id, -32601, "method not found")
    };
    line.note_outcome(&reply);
    json_reply(StatusCode::OK, &reply)
}

/// Run a tool call to the end even if its HTTP request is dropped.
///
/// A caller that hangs up (a timeout, a closed tab) makes the server drop the
/// request's future. A `check_inbox` dropped between pulling mail off the
/// stream and acknowledging it would lose that mail, so the call runs in its
/// own task and the request only waits for its answer. The mail a
/// `check_inbox` pulled is acknowledged at the daemon only once the request
/// has taken the answer ([`Gateway::confirm`]). When nobody is left to take it,
/// [`Gateway::park_undelivered`] keeps the page for the name's next
/// `check_inbox` and the mail stays unacknowledged, so a gateway restart
/// returns it to the inbox (at least once). The HTTP fallback, used when the
/// name has no stream, still marks mail read when the daemon answers.
async fn call_detached(
    gateway: &Arc<Gateway>,
    tool: &str,
    args: &Value,
    user_agent: Option<&str>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Value {
    let (reply, answer) = tokio::sync::oneshot::channel();
    let (gateway, tool, args) = (gateway.clone(), tool.to_string(), args.clone());
    let user_agent = user_agent.map(str::to_string);
    let scope = gateway.scope.clone();
    scope.spawn(async move {
        // Held until the call itself ends, even when its request is gone.
        let _permit = permit;
        let (result, ticket) = gateway
            .call_ticketed(&tool, &args, user_agent.as_deref())
            .await;
        match reply.send(result) {
            // The request took the page: only now is its mail acknowledged.
            Ok(()) => {
                if let Some(ticket) = ticket {
                    gateway.confirm(ticket).await;
                }
            }
            // Nobody took it: park it, and leave its mail unacknowledged at
            // the daemon so a restart returns it to the inbox. The ticket
            // (and with it the gate) is dropped without an ack.
            Err(result) => {
                gateway.park_undelivered(&tool, &args, &result).await;
                drop(ticket);
            }
        }
    });
    answer.await.unwrap_or_else(|_| {
        super::handler::tool_result(
            &json!({ "error": "internal", "message": "the call did not finish" }),
            true,
        )
    })
}

/// The `initialize` reply. The gateway keeps no session, so it issues no
/// session id, and a call needs no `initialize` before it.
fn initialize(gateway: &Gateway, request: &Request, line: &mut Line) -> Value {
    let info = request.params.get("clientInfo");
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    line.client_name = text(info.and_then(|i| i.get("name")));
    line.client_version = text(info.and_then(|i| i.get("version")));
    line.protocol = text(request.params.get("protocolVersion"));
    let protocol = line
        .protocol
        .clone()
        .unwrap_or_else(|| super::handler::PROTOCOL_VERSION.to_string());
    let result = json!({
        "protocolVersion": protocol,
        "capabilities": { "tools": {}, "resources": {} },
        "serverInfo": { "name": "mentischat-gateway", "version": env!("CARGO_PKG_VERSION") },
        "instructions": gateway.voice_target.as_ref().map_or_else(||instructions::initialize(&gateway.held()), |t| voice::instructions(t.as_str())),
    });
    rpc_result(request.id.clone().unwrap_or(Value::Null), result)
}

/// The daemon's tool list as the gateway offers it: no `secure` option on
/// `create_room`, and the wait cap in the descriptions.
fn gateway_tools(tools: Value) -> Value {
    let mut tools = tools;
    let cap = MAX_WAIT_MS.to_string();
    for tool in tools.as_array_mut().into_iter().flatten() {
        if tool["name"] == "create_room" {
            if let Some(properties) = tool["inputSchema"]["properties"].as_object_mut() {
                properties.remove("secure");
            }
        }
        retext(tool, &cap);
    }
    tools
}

/// Replace the daemon's 30000 millisecond wait with `cap` in every string
/// under `value`.
fn retext(value: &mut Value, cap: &str) {
    match value {
        // Equivalent mutant (guard -> `true`): `replace("30000", cap)` leaves
        // strings without `"30000"` unchanged; `contains` only avoids allocation.
        Value::String(text) if text.contains("30000") => *text = text.replace("30000", cap),
        Value::Array(items) => items.iter_mut().for_each(|v| retext(v, cap)),
        Value::Object(map) => map.values_mut().for_each(|v| retext(v, cap)),
        _ => {}
    }
}

fn status(code: StatusCode) -> Response {
    code.into_response()
}

fn json_reply(code: StatusCode, body: &Value) -> Response {
    let mut response = (code, body.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retext_rewrites_strings_inside_arrays() {
        let mut v = json!({ "examples": ["wait up to 30000 ms", 42] });
        retext(&mut v, "10000");
        assert_eq!(v, json!({ "examples": ["wait up to 10000 ms", 42] }));
    }

    #[tokio::test]
    async fn park_undelivered_ignores_other_tools_and_error_results() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(crate::bus::Bus::new(&dir.path().join("daemon")).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon_addr = listener.local_addr().unwrap();
        let app = crate::build_router(bus.clone());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        let config = GatewayConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            Some("team".into()),
            Some("aud".into()),
            4,
            100,
        )
        .unwrap();
        let bound = bind(
            &dir.path().join("clients"),
            Daemon::new(daemon_addr),
            UpdatePolicy::default(),
            config,
        )
        .await
        .unwrap();
        let gw = bound.gateway;
        let (reg, _) = gw
            .call_ticketed("register", &json!({ "agent": "Vega" }), None)
            .await;
        assert_ne!(reg["isError"], true, "{reg}");

        // A `history` result carrying non-empty messages must NOT be parked.
        let history_res = super::super::handler::tool_result(
            &json!({ "messages": [{ "id": "1", "body": "old" }] }),
            false,
        );
        gw.park_undelivered("history", &json!({ "agent": "Vega" }), &history_res)
            .await;
        // An error result carrying non-empty messages must NOT be parked.
        let err_res = super::super::handler::tool_result(
            &json!({ "messages": [{ "id": "2", "body": "err" }] }),
            true,
        );
        gw.park_undelivered("check_inbox", &json!({ "agent": "Vega" }), &err_res)
            .await;

        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let text = inbox["content"][0]["text"].as_str().unwrap();
        let page: Value = serde_json::from_str(text).unwrap();
        assert_eq!(page["messages"], json!([]), "{page}");

        // Close the daemon so `check_inbox` returns the parked page directly (without `join_pages`).
        bus.close().await;

        // Parking a `send_message` result shapes it as an inbox page (`agent`, no `id`).
        let send_res = super::super::handler::tool_result(
            &json!({
                "id": "99",
                "from": "Vega",
                "messages": [{ "id": "100", "body": "reply" }],
                "remaining": 0,
            }),
            false,
        );
        gw.park_undelivered("send_message", &json!({ "from": "Vega" }), &send_res)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let text = inbox["content"][0]["text"].as_str().unwrap();
        let page: Value = serde_json::from_str(text).unwrap();
        assert_eq!(page["agent"], "Vega", "{page}");
        assert!(page.get("id").is_none(), "{page}");
        assert_eq!(page["messages"][0]["body"], "reply", "{page}");

        // Parking a `check_inbox` page preserves extra fields like `skipped` (not rewritten as send_message).
        let skip_res = super::super::handler::tool_result(
            &json!({
                "agent": "Vega",
                "messages": [],
                "remaining": 0,
                "skipped": 3,
            }),
            false,
        );
        gw.park_undelivered("check_inbox", &json!({ "agent": "Vega" }), &skip_res)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let text = inbox["content"][0]["text"].as_str().unwrap();
        let page: Value = serde_json::from_str(text).unwrap();
        assert_eq!(page["skipped"], 3, "{page}");
    }

    #[tokio::test]
    async fn park_undelivered_preserves_skipped_and_warnings_across_send_and_join() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(crate::bus::Bus::new(&dir.path().join("daemon")).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon_addr = listener.local_addr().unwrap();
        let app = crate::build_router(bus.clone());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        let config = GatewayConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            Some("team".into()),
            Some("aud".into()),
            4,
            100,
        )
        .unwrap();
        let bound = bind(
            &dir.path().join("clients"),
            Daemon::new(daemon_addr),
            UpdatePolicy::default(),
            config,
        )
        .await
        .unwrap();
        let gw = bound.gateway;
        let (reg, _) = gw
            .call_ticketed("register", &json!({ "agent": "Vega" }), None)
            .await;
        assert_ne!(reg["isError"], true, "{reg}");

        // 1. Park a skipped-only `send_message` wait reply, then pull an empty live page.
        let send_skip = super::super::handler::tool_result(
            &json!({
                "id": "10",
                "from": "Vega",
                "messages": [],
                "remaining": 0,
                "skipped": 3,
                "warnings": ["evicted during send wait"],
            }),
            false,
        );
        gw.park_undelivered("send_message", &json!({ "from": "Vega" }), &send_skip)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let page: Value =
            serde_json::from_str(inbox["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["skipped"], 3, "{page}");
        assert_eq!(
            page["warnings"],
            json!(["evicted during send wait"]),
            "{page}"
        );

        // 2. Park a skipped-only `check_inbox` page, then join with an empty live pull.
        let skip_only = super::super::handler::tool_result(
            &json!({
                "agent": "Vega",
                "messages": [],
                "remaining": 1,
                "skipped": 3,
                "warnings": ["earlier warning"],
            }),
            false,
        );
        gw.park_undelivered("check_inbox", &json!({ "agent": "Vega" }), &skip_only)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let page: Value =
            serde_json::from_str(inbox["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["skipped"], 3, "{page}");
        assert_eq!(page["remaining"], 0, "{page}");
        assert_eq!(page["warnings"], json!(["earlier warning"]), "{page}");

        // 3. Park two consecutive skipped pages (3 then 2) and combine on live empty pull.
        gw.park_undelivered("check_inbox", &json!({ "agent": "Vega" }), &skip_only)
            .await;
        let more_skips = super::super::handler::tool_result(
            &json!({
                "agent": "Vega",
                "messages": [],
                "remaining": 4,
                "skipped": 2,
                "warnings": ["later warning"],
            }),
            false,
        );
        gw.park_undelivered("send_message", &json!({ "from": "Vega" }), &more_skips)
            .await;
        bus.close().await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 0 }),
                None,
            )
            .await;
        let page: Value =
            serde_json::from_str(inbox["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["skipped"], 5, "{page}");
        assert_eq!(page["remaining"], 4, "{page}");
        assert_eq!(
            page["warnings"],
            json!(["earlier warning", "later warning"]),
            "{page}"
        );
    }

    #[tokio::test]
    async fn park_undelivered_and_waiting_pull_preserve_malformed_and_warning_only_pages() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(crate::bus::Bus::new(&dir.path().join("daemon")).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon_addr = listener.local_addr().unwrap();
        let app = crate::build_router(bus.clone());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        let config = GatewayConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            Some("team".into()),
            Some("aud".into()),
            4,
            100,
        )
        .unwrap();
        let bound = bind(
            &dir.path().join("clients"),
            Daemon::new(daemon_addr),
            UpdatePolicy::default(),
            config,
        )
        .await
        .unwrap();
        let gw = bound.gateway;
        let (reg, _) = gw
            .call_ticketed("register", &json!({ "agent": "Vega" }), None)
            .await;
        assert_ne!(reg["isError"], true, "{reg}");

        // Malformed-only page parked from `send_message` must survive parking and waiting pull.
        let malformed_only = super::super::handler::tool_result(
            &json!({
                "id": "42",
                "from": "Vega",
                "messages": [],
                "remaining": 0,
                "malformed": 2,
            }),
            false,
        );
        gw.park_undelivered("send_message", &json!({ "from": "Vega" }), &malformed_only)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 500 }),
                None,
            )
            .await;
        let page: Value =
            serde_json::from_str(inbox["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["malformed"], 2, "{page}");

        // Warning-only page parked from `check_inbox` must survive parking and waiting pull.
        let warning_only = super::super::handler::tool_result(
            &json!({
                "agent": "Vega",
                "messages": [],
                "remaining": 0,
                "warnings": ["session shared"],
            }),
            false,
        );
        gw.park_undelivered("check_inbox", &json!({ "agent": "Vega" }), &warning_only)
            .await;
        let (inbox, _) = gw
            .call_ticketed(
                "check_inbox",
                &json!({ "agent": "Vega", "wait_ms": 500 }),
                None,
            )
            .await;
        let page: Value =
            serde_json::from_str(inbox["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["warnings"], json!(["session shared"]), "{page}");
    }
}
