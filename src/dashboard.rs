//! The operator's web dashboard at `http://127.0.0.1:9480/dashboard`: a live
//! view of the agents, the rooms (members, roles, key fingerprints, bans) and
//! the traffic, the same family as MentisDB's dashboard, and the console the
//! operator runs rooms from.
//!
//! # The operator agent
//!
//! Every room write is signed by an agent's own key, and the daemon holds no
//! agent's key. The dashboard acts as an agent of its own instead, `operator`
//! (or `MENTISCHAT_OPERATOR`), whose key the daemon keeps in
//! `<data dir>/operator.key` (see [`operator`]). From the dashboard the
//! operator creates public and private rooms, joins, leaves, posts, invites,
//! kicks, bans and unbans, promotes and demotes, and sends signed direct
//! mail, under the same rules as any agent: it is admin of the rooms it
//! creates and of rooms whose admins promoted it, and nothing else. End-to-end
//! encrypted rooms are run by their members' clients; the dashboard shows
//! them, and only leaves them.
//!
//! # Access
//!
//! The dashboard is served on the daemon's loopback listener, behind the same
//! loopback, `Host`, `Origin` and `Sec-Fetch-Site` checks as the rest of it,
//! and always behind a PIN (see [`pin`]): `MENTISCHAT_DASHBOARD_PIN`, or the
//! one set on the dashboard the first time it is opened, which the settings
//! page can change. Logging in answers with an `HttpOnly`, `SameSite=Strict`
//! session cookie, kept in memory for [`SESSION_TTL`]; a login that ticks "Keep me signed in on this device for 30 days" lasts [`REMEMBER_TTL`] and survives restarts. Wrong PINs are counted
//! per client address on the remote listener, so one address that has used its
//! misses does not lock out another; 96 remote failures in all, since the last
//! good sign-in, stop the remote listener until a successful local login. The
//! local listener answers misses with a short, capped backoff and is never
//! locked out for good. Changing the PIN ends every other session, remembered ones included.
//!
//! The address the copied agent prompt and a new invite point at is the
//! configured URL or the listener's bound address, never the request's `Host`
//! unless that names one of the daemon's own loopback addresses, so a forged
//! `Host` cannot send an agent that pastes the prompt unread to another server.
//!
//! API calls answer `401` JSON when the session is missing (`login_required`,
//! or `setup_required` before a PIN is set), never a redirect, so the page can
//! send the browser to the right form. Every `POST` must come from the
//! dashboard's own origin (`Origin` or `Sec-Fetch-Site`) and API posts must
//! also carry `X-MentisChat-Dashboard: 1`, which a cross-site form cannot add.

mod events;
mod limiter;
pub(crate) mod lots;
pub mod operator;
pub mod pin;
mod remote_url;
mod sessions;
pub mod ui;
pub mod world;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::extract::{
    ConnectInfo, FromRequest, FromRequestParts, OptionalFromRequest, Path, Query, Request, State,
};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::bus::{Bus, Message};
use crate::config::{ConfigError, RuntimeConfig};
use crate::errors::MailboxError;
use crate::names::{AgentName, RoomName};
use crate::prompt::{agent_prompt, PromptSpec};
use crate::signed::{hex_decode, hex_encode, Envelope, PublicKey, SignedOp};
use crate::tui::LogBuffer;

use operator::{Operator, DEFAULT_OPERATOR};
use pin::{Pin, PinRefused, PinSource};

/// Where the dashboard lives.
pub const DASHBOARD_PATH: &str = "/dashboard";
/// The session cookie's name.
pub const SESSION_COOKIE: &str = "mentischat_session";
/// The header every dashboard API post carries.
pub const CSRF_HEADER: &str = "x-mentischat-dashboard";
/// How long a session lasts.
pub const SESSION_TTL: Duration = Duration::from_secs(8 * 60 * 60);
pub use sessions::{REMEMBER_TTL, SESSIONS_FILE};
/// Five misses within a rolling day start exponential client backoff.
pub const PIN_ATTEMPTS_PER_CLIENT: usize = 5;
/// Initial client lockout, doubled for each further miss within a day.
pub const LIMIT_WINDOW: Duration = Duration::from_secs(300);
/// Most sessions kept at once; the oldest goes first.
const MAX_SESSIONS: usize = 64;
/// Most activity events one poll returns.
const MAX_ACTIVITY_PAGE: usize = 500;

const INDEX_HTML: &str = include_str!("dashboard_static/index.html");
/// The login page, with the running version under the PIN box.
static LOGIN_HTML: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| with_version(include_str!("dashboard_static/login.html")));
/// The first-run setup page, with the running version under the PIN box.
static SETUP_HTML: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| with_version(include_str!("dashboard_static/setup.html")));

/// `page` with its `{{VERSION}}` placeholder replaced by this build's version.
fn with_version(page: &str) -> String {
    page.replace("{{VERSION}}", env!("CARGO_PKG_VERSION"))
}

/// How the dashboard is set up.
#[derive(Clone, Default)]
pub struct DashboardConfig {
    /// The PIN from the environment; `None` (or empty) to use the one set on
    /// the dashboard, kept under [`dir`](Self::dir).
    pub pin: Option<String>,
    /// Where the PIN set on the dashboard and the operator's key are kept
    /// (the daemon's data directory). `None` keeps both in memory, for this
    /// process only.
    pub dir: Option<PathBuf>,
    /// The operator agent's name; `None` for [`DEFAULT_OPERATOR`].
    pub operator: Option<String>,
    /// Mark the session cookie `Secure`: for a dashboard reached over TLS
    /// from another machine, where the browser must never send it in clear.
    pub secure_cookies: bool,
    /// Shared daemon log buffer backing `GET /dashboard/api/logs`.
    pub logs: Option<LogBuffer>,
    /// Shared runtime configuration backing `/dashboard/api/env` and
    /// `/dashboard/api/restart`.
    pub config: Option<Arc<RuntimeConfig>>,
    /// Explicit dashboard URL shown to the operator (for example
    /// `http://127.0.0.1:9480/dashboard`).
    pub url: Option<String>,
    /// Shared operator signing identity (so the TUI and web dashboard share
    /// one counter when both act as the operator).
    pub operator_handle: Option<Arc<Operator>>,
    /// The code the first-time PIN setup asks for, while no PIN is set. `None`
    /// makes the dashboard generate one and print it once, to the daemon's
    /// standard error, so only whoever runs the daemon can set the first PIN
    /// (and so take the operator's powers). A configured one is for tests and
    /// for provisioning from a script.
    pub setup_secret: Option<String>,
    /// The remote listener's TLS certificate file (PEM). When it holds one
    /// self-signed certificate, the agent prompt the remote dashboard offers
    /// carries that certificate and has the agent pass `--ca-file`. `None`
    /// for the loopback dashboard and for a certificate with a public issuer.
    pub remote_cert: Option<PathBuf>,
}

impl std::fmt::Debug for DashboardConfig {
    /// Never prints the PIN.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardConfig")
            .field("pin_set", &self.pin.is_some())
            .field("dir", &self.dir)
            .field("operator", &self.operator)
            .field("secure_cookies", &self.secure_cookies)
            .field("has_logs", &self.logs.is_some())
            .field("has_config", &self.config.is_some())
            .field("url", &self.url)
            .field("has_operator_handle", &self.operator_handle.is_some())
            .finish()
    }
}

impl DashboardConfig {
    /// The dashboard set up from `MENTISCHAT_DASHBOARD_PIN` and
    /// `MENTISCHAT_OPERATOR` (both trimmed; empty means unset), keeping its
    /// files nowhere until [`with_dir`](Self::with_dir).
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| {
            var(name)
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
        };
        Self {
            pin: set("MENTISCHAT_DASHBOARD_PIN"),
            dir: None,
            operator: set("MENTISCHAT_OPERATOR"),
            secure_cookies: false,
            logs: None,
            config: None,
            url: None,
            operator_handle: None,
            setup_secret: None,
            remote_cert: None,
        }
    }

    /// Keep the dashboard's PIN and the operator's key in `dir`.
    #[must_use]
    pub fn with_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.dir = Some(dir.into());
        self
    }

    /// Attach the daemon's [`LogBuffer`] so the dashboard serves daemon logs
    /// newest-first.
    #[must_use]
    pub fn with_logs(mut self, logs: LogBuffer) -> Self {
        self.logs = Some(logs);
        self
    }

    /// Attach the daemon's [`RuntimeConfig`] for live env inspection, updates
    /// and restart staging.
    #[must_use]
    pub fn with_config(mut self, config: Arc<RuntimeConfig>) -> Self {
        self.config = Some(config);
        self
    }

    /// Set the advertised dashboard URL.
    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Share an already-opened [`Operator`] with the dashboard.
    #[must_use]
    pub fn with_operator(mut self, operator: Arc<Operator>) -> Self {
        self.operator_handle = Some(operator);
        self
    }

    /// The operator's name, checked.
    ///
    /// # Errors
    ///
    /// `invalid_name` when `MENTISCHAT_OPERATOR` is not a valid agent name.
    pub fn operator_name(&self) -> Result<AgentName, MailboxError> {
        AgentName::parse(self.operator.as_deref().unwrap_or(DEFAULT_OPERATOR))
    }
}

/// Both listeners share the verifier, lockout state and session revocation.
/// Session tokens themselves only work on the issuing listener.
pub(crate) struct Auth {
    pin: RwLock<Pin>,
    limiter: Mutex<limiter::Limiter>,
    sessions: Mutex<sessions::Sessions>,
}

/// The dashboard's shared state.
pub struct Dashboard {
    bus: Arc<Bus>,
    auth: Arc<Auth>,
    remote: bool,
    operator: Result<Arc<Operator>, String>,
    previews: AtomicBool,
    /// `"; Secure"` or `""`, appended to the session cookie.
    cookie_secure: &'static str,
    logs: LogBuffer,
    config: Arc<RuntimeConfig>,
    url: Option<String>,
    /// See [`DashboardConfig::remote_cert`].
    remote_cert: Option<PathBuf>,
    /// The code first-time setup asks for; `Some` only while no PIN is set.
    setup_secret: Mutex<Option<String>>,
}

impl std::fmt::Debug for Dashboard {
    /// Never prints the PIN or session tokens.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dashboard")
            .field("pin", &self.auth.pin.read().source())
            .field("operator", &self.operator)
            .field("sessions", &self.auth.sessions.lock().len(self.remote))
            .finish()
    }
}

type Ctx = Arc<Dashboard>;

impl Dashboard {
    /// The roster and rooms now, and each room's lot in the World, in the
    /// rooms' order. The view is taken under the lots' lock, so an older view
    /// never frees a lot that a newer one gave.
    fn live_with_lots(
        &self,
    ) -> Result<(crate::bus::LiveView, Vec<u32>), crate::errors::MailboxError> {
        let mut lots = self.config.world_lots.lock();
        let view = self.bus.live_view()?;
        let held = lots.settle(&view.rooms);
        Ok((view, held))
    }

    /// A dashboard over `bus`. Previews start on.
    pub fn new(bus: Arc<Bus>, config: DashboardConfig) -> Self {
        let pin = Pin::load(
            config.pin.clone().filter(|p| !p.is_empty()),
            config.dir.as_deref(),
        );
        let operator = match config.operator_handle {
            Some(op) => Ok(op),
            None => config
                .operator_name()
                .map_err(|e| e.to_string())
                .and_then(|name| {
                    Operator::open(name, config.dir.as_deref())
                        .map(Arc::new)
                        .map_err(|e| e.to_string())
                }),
        };
        if let Err(e) = &operator {
            tracing::error!(error = %e, "the dashboard's operator agent is unavailable");
        }
        let runtime_config = config.config.unwrap_or_else(|| {
            let cfg = Arc::new(RuntimeConfig::from_env(|_| None, false));
            cfg.attach_bus(bus.clone());
            cfg
        });
        let auth = runtime_config
            .dashboard_auth
            .get_or_init(|| {
                Arc::new(Auth {
                    pin: RwLock::new(pin),
                    limiter: Mutex::new(limiter::Limiter::load(
                        config.dir.as_deref(),
                        limiter::now(),
                    )),
                    sessions: Mutex::new(sessions::Sessions::load(
                        config.dir.as_deref(),
                        config.pin.clone().filter(|p| !p.is_empty()),
                        sessions::now_unix(),
                    )),
                })
            })
            .clone();
        let setup_secret = if auth.pin.read().source() == PinSource::Unset {
            let secret = choose_setup_secret(config.setup_secret.as_deref(), || {
                crate::invite::random_id()
                    .ok()
                    .map(|id| crate::signed::hex_encode(&id))
            });
            match &secret {
                Some(code) if config.setup_secret.as_deref().map(str::trim) != Some(code) => {
                    // Stderr, never the log buffer the dashboard serves: the
                    // code is for whoever runs the daemon.
                    eprintln!(
                        "mentischat: dashboard first-time setup code: {code} (the dashboard asks for it when you set its PIN, because the PIN gives its holder the operator's powers over every room)"
                    );
                }
                Some(_) => {}
                None => tracing::error!(
                    "no random setup code could be made, so the dashboard's first-time PIN setup is closed; set MENTISCHAT_DASHBOARD_PIN to use the dashboard"
                ),
            }
            secret
        } else {
            None
        };
        Self {
            previews: AtomicBool::new(true),
            bus,
            setup_secret: Mutex::new(setup_secret),
            auth,
            remote: false,
            operator,
            cookie_secure: if config.secure_cookies {
                "; Secure"
            } else {
                ""
            },
            logs: config.logs.unwrap_or_default(),
            config: runtime_config,
            url: config.url,
            remote_cert: config.remote_cert,
        }
    }

    /// The dashboard's address as this request reached it on the remote
    /// listener: `https://HOST[:PORT]/dashboard` from `MENTISCHAT_PUBLIC_HOST`
    /// when configured, else from a well-formed `Host`. `None` on the loopback
    /// listener and for a malformed `Host`.
    fn remote_page_url(&self, headers: &HeaderMap) -> Option<String> {
        if !self.remote {
            return None;
        }
        if let Some(public) = self.bus.public_host() {
            return remote_url::valid_host(public)
                .then(|| format!("https://{public}{DASHBOARD_PATH}"));
        }
        let host = headers.get(header::HOST)?.to_str().ok()?;
        remote_url::valid_host(host).then(|| format!("https://{host}{DASHBOARD_PATH}"))
    }

    /// CLI and WebSocket paths start at the daemon, not the dashboard page.
    fn agent_server(&self, headers: &HeaderMap) -> Option<String> {
        let page = if self.remote {
            self.remote_page_url(headers)?
        } else {
            self.advertised_url(headers)
        };
        let page = page.trim_end_matches('/');
        Some(page.strip_suffix(DASHBOARD_PATH).unwrap_or(page).to_owned())
    }

    fn advertised_url(&self, headers: &HeaderMap) -> String {
        if let Some(url) = self.remote_page_url(headers) {
            return url;
        }
        if let Some(url) = &self.url {
            return url.clone();
        }
        if let Some(url) = self.config.dashboard_url() {
            return url;
        }
        let scheme = if self.cookie_secure.is_empty() {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{}{DASHBOARD_PATH}", own_host(headers))
    }

    /// Start a session on this listener. `remember` keeps it for
    /// [`REMEMBER_TTL`] and across restarts; otherwise [`SESSION_TTL`].
    fn new_session(&self, remember: bool) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        self.auth.sessions.lock().insert(
            self.remote,
            &token,
            remember,
            Instant::now(),
            sessions::now_unix(),
        );
        token
    }

    /// The session cookie for `token`, living as long as its session.
    fn session_cookie(&self, token: &str, remember: bool) -> String {
        let ttl = if remember { REMEMBER_TTL } else { SESSION_TTL };
        format!(
            "{SESSION_COOKIE}={token}; Path=/dashboard; HttpOnly; SameSite=Strict{}; Max-Age={}",
            self.cookie_secure,
            ttl.as_secs()
        )
    }

    /// Whether the request may see the dashboard: a PIN is set and the
    /// request carries a live session.
    fn admitted(&self, headers: &HeaderMap) -> bool {
        self.auth.pin.read().source() != PinSource::Unset
            && session_token(headers).is_some_and(|token| {
                self.auth.sessions.lock().is_live(
                    self.remote,
                    &token,
                    Instant::now(),
                    sessions::now_unix(),
                )
            })
    }

    fn previews_on(&self) -> bool {
        self.previews.load(Ordering::Relaxed)
    }

    fn operator(&self) -> Result<&Operator, Box<Response>> {
        self.operator.as_deref().map_err(|e| {
            Box::new(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "operator_unavailable", "message": e })),
                )
                    .into_response(),
            )
        })
    }
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_string())
}

/// The client a PIN failure is counted against: an IPv4 address, or the /64
/// of an IPv6 one.
fn client_key(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let mut seg = v6.segments();
                seg[4..].fill(0);
                IpAddr::V6(seg.into())
            }
        },
        v4 => v4,
    }
}

/// The `HOST:PORT` the daemon's default listener uses, offered when nothing
/// better is known.
const DEFAULT_HOST: &str = "127.0.0.1:9480";

/// The address to put in a prompt or an invite when neither the configured
/// URL nor the listener's bound address is known: the request's `Host` only
/// when it names one of the daemon's own (loopback) addresses, else
/// [`DEFAULT_HOST`]. A forged `Host` would otherwise send an agent that pastes
/// the prompt unread to another server.
fn own_host(headers: &HeaderMap) -> &str {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|host| host_is_own(host))
        .unwrap_or(DEFAULT_HOST)
}

/// Whether `hostport` (`host`, `host:port`, `[v6]` or `[v6]:port`, nothing
/// else) is a loopback address of this machine: `127.0.0.1`, `localhost` or
/// `::1`, with a numeric port if there is one.
fn host_is_own(hostport: &str) -> bool {
    let (host, port) = match hostport.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((host, "")) => (host, None),
            Some((host, tail)) => match tail.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None => return false,
            },
            None => return false,
        },
        None => match hostport.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        },
    };
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    port_ok && matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// What `POST /dashboard/api/prompt` is asked for.
#[derive(Deserialize)]
struct PromptBody {
    /// The room the prompt joins; the prompt only registers when absent.
    room: Option<String>,
    /// An invite token for `room` to put in the prompt. Ignored without a
    /// room. It goes in the body, not the URL, so it stays out of logs.
    token: Option<String>,
}

/// `POST /dashboard/api/prompt {"room"?, "token"?}`: the text an operator
/// pastes into an agent so it registers (and joins `room`), as the terminal
/// view's `a` and `T` copy it. The server address is the one the dashboard
/// advertises; whether the room is private is read from the roster, not
/// trusted from the page. An unknown room is `room_not_found`.
async fn api_prompt(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Checked(Json(body)): Checked<Json<PromptBody>>,
) -> Response {
    let Some(url) = ctx.agent_server(&headers) else {
        return invalid_host();
    };
    let url = url.as_str();
    // A self-signed remote certificate is part of the prompt: the agent
    // cannot connect without it.
    let ca = ctx
        .remote_cert
        .as_deref()
        .filter(|_| ctx.remote)
        .and_then(remote_url::self_signed_pem);
    let Some(room) = body.room else {
        return Json(json!({ "prompt": agent_prompt(&remote_url::with_ca(PromptSpec::register(url), ca.as_deref())) }))
            .into_response();
    };
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    let view = match ctx.bus.operator_view().await {
        Ok(view) => view,
        Err(e) => return error(&e),
    };
    let Some(found) = view
        .rooms
        .iter()
        .find(|r| r.room.eq_ignore_ascii_case(room.as_str()))
    else {
        return error(&MailboxError::RoomNotFound {
            room: room.to_string(),
        });
    };
    let mut spec = PromptSpec::room(url, &found.room, !found.public || found.encrypted);
    if let Some(token) = body.token.as_deref() {
        spec = spec.with_token(token);
    }
    Json(json!({ "prompt": agent_prompt(&remote_url::with_ca(spec, ca.as_deref())) }))
        .into_response()
}

/// The dashboard's routes, to merge into the daemon's router (which adds the
/// loopback and browser checks).
pub fn router(bus: Arc<Bus>, config: DashboardConfig) -> Router {
    listener_router(bus, config, false)
}

pub(crate) fn listener_router(bus: Arc<Bus>, config: DashboardConfig, remote: bool) -> Router {
    let mut dashboard = Dashboard::new(bus, config);
    if remote && dashboard.auth.pin.read().source() == PinSource::Unset {
        tracing::warn!("remote dashboard disabled: no PIN configured");
        return Router::new();
    }
    dashboard.remote = remote;
    let ctx: Ctx = Arc::new(dashboard);
    let api = Router::new()
        .merge(
            crate::backup::api::routes(ctx.bus.clone(), true)
                .route_layer(middleware::from_fn_with_state(ctx.clone(), mark_local)),
        )
        .merge(crate::update::routes(ctx.bus.clone(), true))
        .route("/overview", get(api_overview))
        .route("/activity", get(api_activity))
        .route("/logs", get(api_logs))
        .route("/stats", get(api_stats))
        .route("/stats/history", get(api_stats_history))
        .route(
            "/env",
            get(api_env)
                .post(api_env_update)
                .route_layer(middleware::from_fn_with_state(ctx.clone(), loopback_only)),
        )
        .route(
            "/restart",
            post(api_restart)
                .route_layer(middleware::from_fn_with_state(ctx.clone(), loopback_only)),
        )
        .route(
            "/gateway",
            post(api_gateway)
                .route_layer(middleware::from_fn_with_state(ctx.clone(), loopback_only)),
        )
        .route("/previews", post(api_previews))
        .route("/sweep", post(api_sweep))
        .route("/pin", post(api_pin))
        .route("/rooms", post(api_create_room))
        .route("/rooms/{room}/messages", get(api_room_messages))
        .route("/rooms/{room}/read", post(api_room_read))
        .route("/rooms/{room}/invites", post(api_create_invite))
        .route("/rooms/{room}/topics", get(api_room_topics))
        .route("/rooms/{room}/topics/{id}/close", post(api_close_topic))
        .route("/prompt", post(api_prompt))
        .route("/rooms/{room}/{action}", post(api_room_action))
        .route("/agents/{agent}/role", post(api_agent_role))
        .route("/agents/{agent}/unread", get(api_agent_unread))
        .route("/agents/{agent}/{action}", post(api_agent_action))
        .route("/direct", post(api_direct))
        .route("/direct/all", post(api_direct_all))
        .route("/mail", get(api_mail))
        .route("/messages/{id}", get(api_message))
        .route("/events", events::route(&ctx))
        .layer(middleware::from_fn_with_state(
            ctx.clone(),
            require_session_api,
        ));
    let page = Router::new()
        .route("/", get(index))
        // The 3D World view's scripts, behind the PIN like the page (see `world`).
        .route("/assets/world/{*path}", get(world::serve))
        .layer(middleware::from_fn_with_state(
            ctx.clone(),
            require_session_page,
        ));
    let dashboard = Router::new()
        .merge(page)
        .route("/login", get(login_page).post(login))
        .route("/setup", get(setup_page).post(setup))
        .route("/logout", post(logout))
        // The theme, without the PIN: the sign-in page needs it (see `ui`).
        .route("/assets/ui/{*path}", get(ui::serve))
        .nest("/api", api)
        .layer(middleware::from_fn(same_origin_posts))
        .layer(middleware::from_fn(security_headers))
        .with_state(ctx);
    Router::new()
        .route(
            "/dashboard/",
            get(|| async { Redirect::to(DASHBOARD_PATH) }),
        )
        .nest(DASHBOARD_PATH, dashboard)
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let set = |headers: &mut HeaderMap, name: header::HeaderName, value: &'static str| {
        headers.insert(name, HeaderValue::from_static(value));
    };
    set(
        headers,
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; \
         object-src 'none'; form-action 'self'",
    );
    set(headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(headers, header::X_FRAME_OPTIONS, "DENY");
    set(headers, header::REFERRER_POLICY, "same-origin");
    // Pages and API answers are never stored; the theme's files say for
    // themselves how they may be kept (see `ui`).
    if !headers.contains_key(header::CACHE_CONTROL) {
        set(headers, header::CACHE_CONTROL, "no-store");
    }
    response
}

/// Every `POST` and `DELETE` must come from the dashboard's own origin: `Origin` naming
/// the `Host`, or `Sec-Fetch-Site: same-origin`; API posts must also carry
/// [`CSRF_HEADER`]. A loopback page on another port passes the daemon's
/// loopback checks, so this is what keeps it out.
async fn same_origin_posts(headers: HeaderMap, request: Request, next: Next) -> Response {
    if request.method() != Method::POST && request.method() != Method::DELETE {
        return next.run(request).await;
    }
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let host = text("host").unwrap_or_default();
    let same_origin = match text("origin").filter(|o| *o != "null") {
        Some(origin) => origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host)),
        None => text("sec-fetch-site") == Some("same-origin"),
    };
    let api = request.uri().path().starts_with("/api/");
    if !same_origin || (api && text(CSRF_HEADER) != Some("1")) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "cross_origin", "message": "the dashboard only takes posts from its own page" })),
        )
            .into_response();
    }
    next.run(request).await
}

async fn require_session_api(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if ctx.admitted(&headers) {
        return next.run(request).await;
    }
    let error = if ctx.auth.pin.read().source() == PinSource::Unset {
        "setup_required"
    } else {
        "login_required"
    };
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": error }))).into_response()
}

async fn require_session_page(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if ctx.admitted(&headers) {
        next.run(request).await
    } else if ctx.auth.pin.read().source() == PinSource::Unset {
        Redirect::to("/dashboard/setup").into_response()
    } else {
        Redirect::to("/dashboard/login").into_response()
    }
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn login_page(State(ctx): State<Ctx>) -> Response {
    if ctx.auth.pin.read().source() == PinSource::Unset {
        return Redirect::to("/dashboard/setup").into_response();
    }
    Html(LOGIN_HTML.as_str()).into_response()
}

async fn setup_page(State(ctx): State<Ctx>) -> Response {
    if ctx.auth.pin.read().source() != PinSource::Unset {
        return Redirect::to("/dashboard/login").into_response();
    }
    Html(SETUP_HTML.as_str()).into_response()
}

/// A response that logs the browser in with a fresh session and sends it to
/// `location`.
fn session_response(ctx: &Dashboard, location: &str, remember: bool) -> Response {
    let token = ctx.new_session(remember);
    let cookie = ctx.session_cookie(&token, remember);
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location.to_string()),
            (header::SET_COOKIE, cookie),
        ],
    )
        .into_response()
}

#[derive(Deserialize)]
struct LoginForm {
    pin: String,
    /// The "keep me signed in" box: `remember=1` (or `on`, `true`, `yes`).
    #[serde(default)]
    remember: String,
}

/// Whether a form's `remember` field asks for a 30 day session. Only the
/// values a checkbox or script sends for "yes" count; anything else (blank,
/// `0`, junk) is a plain session.
fn wants_remember(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

/// Serialize admission, comparison and any PIN or session mutation. No
/// forwarded header or proxy connection on the remote port earns recovery.
async fn checked<T: Send + 'static>(
    ctx: &Ctx,
    peer: SocketAddr,
    login: bool,
    verify: impl FnOnce(&Dashboard) -> bool + Send + 'static,
    accept: impl FnOnce(&Dashboard, u64) -> T + Send + 'static,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let ctx = ctx.clone();
    let result = tokio::task::spawn_blocking(move || {
        let local = !ctx.remote && peer.ip().to_canonical().is_loopback();
        let mut guard = ctx.auth.limiter.lock();
        match guard.check(local, client_key(peer.ip()), login, || verify(&ctx)) {
            Ok(Some(count)) => Some(accept(&ctx, count)),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, "dashboard locked: cannot save attempt counters");
                None
            }
        }
    })
    .await
    .unwrap_or_default();
    if result.is_none() {
        tokio::time::sleep_until(deadline).await;
    }
    result
}

async fn login(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Checked(Form(form)): Checked<Form<LoginForm>>,
) -> Response {
    if ctx.auth.pin.read().source() == PinSource::Unset {
        return Redirect::to("/dashboard/setup").into_response();
    }
    let remember = wants_remember(&form.remember);
    checked(
        &ctx,
        peer,
        true,
        move |ctx| ctx.auth.pin.read().matches(&form.pin),
        move |ctx, count| {
            if count == 0 {
                session_response(ctx, DASHBOARD_PATH, remember)
            } else {
                session_response(
                    ctx,
                    &format!("{DASHBOARD_PATH}?failedAttempts={count}"),
                    remember,
                )
            }
        },
    )
    .await
    .unwrap_or_else(|| Redirect::to("/dashboard/login?error=1").into_response())
}

#[derive(Deserialize)]
struct SetupForm {
    pin: String,
    confirm: String,
    /// The first-time setup code the daemon printed.
    #[serde(default)]
    secret: String,
    /// See [`LoginForm::remember`].
    #[serde(default)]
    remember: String,
}

/// The code first-time PIN setup asks for: the configured one when it is not
/// blank (trimmed), otherwise one from `random`. `None` closes the setup,
/// which is what an RNG failure gives: there is never a guessable or empty
/// code.
///
/// # Examples
///
/// ```
/// use mentischat::dashboard::choose_setup_secret;
///
/// assert_eq!(choose_setup_secret(Some(" abc "), || None).as_deref(), Some("abc"));
/// assert_eq!(choose_setup_secret(Some("  "), || Some("r".into())).as_deref(), Some("r"));
/// assert_eq!(choose_setup_secret(None, || None), None);
/// assert_eq!(choose_setup_secret(None, || Some(String::new())), None);
/// ```
pub fn choose_setup_secret(
    configured: Option<&str>,
    random: impl FnOnce() -> Option<String>,
) -> Option<String> {
    configured
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or_else(random)
        .filter(|c| !c.trim().is_empty())
}

/// `POST /dashboard/setup`: set the first PIN (only while there is none) and
/// log in with it.
async fn setup(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Checked(Form(form)): Checked<Form<SetupForm>>,
) -> Response {
    if ctx.auth.pin.read().source() != PinSource::Unset {
        return Redirect::to("/dashboard/login").into_response();
    }
    let remember = wants_remember(&form.remember);
    let set = checked(
        &ctx,
        peer,
        false,
        move |ctx| {
            ctx.setup_secret
                .lock()
                .as_deref()
                .is_some_and(|code| pin::same_bytes(code.as_bytes(), form.secret.trim().as_bytes()))
        },
        move |ctx, _| {
            let mut pin = ctx.auth.pin.write();
            if pin.source() != PinSource::Unset {
                return Err(None);
            }
            if !pin::same_bytes(form.pin.as_bytes(), form.confirm.as_bytes()) {
                return Err(Some("mismatch"));
            }
            pin.set(&form.pin).map_err(|e| {
                Some(if e == PinRefused::Length {
                    "length"
                } else {
                    "storage"
                })
            })
        },
    )
    .await;
    let Some(set) = set else {
        return Redirect::to("/dashboard/setup?error=secret").into_response();
    };
    match set {
        Ok(()) => {
            *ctx.setup_secret.lock() = None;
            tracing::info!("dashboard PIN set");
            session_response(&ctx, DASHBOARD_PATH, remember)
        }
        Err(None) => Redirect::to("/dashboard/login").into_response(),
        Err(Some(reason)) => {
            Redirect::to(&format!("/dashboard/setup?error={reason}")).into_response()
        }
    }
}

async fn logout(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if let Some(token) = session_token(&headers) {
        ctx.auth.sessions.lock().remove(ctx.remote, &token);
    }
    let cookie = format!(
        "{SESSION_COOKIE}=; Path=/dashboard; HttpOnly; SameSite=Strict{}; Max-Age=0",
        ctx.cookie_secure
    );
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, "/dashboard/login".to_string()),
            (header::SET_COOKIE, cookie),
        ],
    )
        .into_response()
}

fn error(e: &MailboxError) -> Response {
    (e.http_status(), Json(e.to_json())).into_response()
}

/// An extractor (`Form`, `Json`, `Query` or `Path`) whose rejection is the
/// dashboard's own JSON error instead of axum's plain-text one.
///
/// Axum answers a request its extractors cannot read with a plain-text 415,
/// 422, 413 or 400. The dashboard's contract is JSON everywhere, so a wrong
/// or missing content type, an unparsable body, a missing field, an
/// oversized body or an invalid typed query or path value is answered
/// the JSON `invalid_body` error (status 400) through [`error`]. Wrap the inner
/// extractor as `Checked(Json(body)): Checked<Json<Body>>`. For a body that
/// may be absent use `Option<Checked<Json<Value>>>`: no body is `None`, as
/// with plain `Option<Json<_>>`, and a body that is there but unreadable is
/// refused.
///
/// The extractor runs after the origin and session checks, which are
/// middleware, so those refusals (403, 401) are unchanged.
struct Checked<T>(T);

impl<S, T> FromRequest<S> for Checked<T>
where
    S: Send + Sync,
    T: FromRequest<S>,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        T::from_request(req, state)
            .await
            .map(Self)
            .map_err(|_| error(&MailboxError::InvalidBody))
    }
}

impl<S, T> FromRequestParts<S> for Checked<T>
where
    S: Send + Sync,
    T: FromRequestParts<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        T::from_request_parts(parts, state)
            .await
            .map(Self)
            .map_err(|_| error(&MailboxError::InvalidBody))
    }
}

impl<S, T> OptionalFromRequest<S> for Checked<T>
where
    S: Send + Sync,
    T: OptionalFromRequest<S>,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, Self::Rejection> {
        T::from_request(req, state)
            .await
            .map(|inner| inner.map(Self))
            .map_err(|_| error(&MailboxError::InvalidBody))
    }
}

/// Every `error` code the dashboard's own routes answer with, beside the
/// mailbox codes its API passes through from [`MailboxError`]. A refusal body
/// is `{"error": code, "message": ...}` (`login_required` and
/// `setup_required` carry no message).
///
/// | Code | Status | When |
/// |---|---|---|
/// | `cross_origin` | 403 | A `POST` not from the dashboard's own page, or an API post without the CSRF header |
/// | `login_required` | 401 | No valid session |
/// | `setup_required` | 401 | No session and no PIN set yet |
/// | `wrong_pin` | 403 | The current PIN given to change it is wrong or locked |
/// | `invalid_pin` | 400 | A new PIN of the wrong length |
/// | `pin_from_env` | 409 | `MENTISCHAT_DASHBOARD_PIN` sets the PIN |
/// | `pin_via_pin_form` | 403 | The PIN sent through the environment editor |
/// | `storage` | 500 | The PIN could not be saved |
/// | `local_only` | 403 | Environment, restart or gateway controls from another machine |
/// | `invalid_config` | 400 | A setting that does not validate |
/// | `restart_unavailable` | 409 | No way to restart this daemon |
/// | `gateway_not_configured` | 409 | Switching a gateway that is not set up |
/// | `gateway_shutting_down` | 409 | Switching a gateway while it stops |
/// | `secure_room` | 409 | Managing an end-to-end encrypted room, whose group its members' clients run |
/// | `forbidden` | 403 | An agent action aimed at the operator agent itself |
/// | `operator_unavailable` | 503 | The operator agent cannot be loaded |
/// | `too_many_streams` | 429 | The live event stream's 16 slots are all in use |
/// | `invalid_host` | 400 | The remote dashboard's prompt was asked with a malformed `Host` |
/// | `message_gone` | 404 | A message asked for by id that neither the activity feed nor the operator's rooms and mail still hold |
///
/// ```
/// use mentischat::dashboard::ERROR_CODES;
///
/// assert!(ERROR_CODES.contains(&"cross_origin"));
/// assert!(!ERROR_CODES.contains(&"unregistered"), "a mailbox code");
/// ```
pub const ERROR_CODES: [&str; 20] = [
    "cross_origin",
    "login_required",
    "setup_required",
    "wrong_pin",
    "invalid_pin",
    "pin_from_env",
    "pin_via_pin_form",
    "storage",
    "local_only",
    "invalid_config",
    "restart_unavailable",
    "gateway_not_configured",
    "gateway_shutting_down",
    "secure_room",
    "unsigned_room",
    "operator_unavailable",
    "too_many_streams",
    "invalid_host",
    "forbidden",
    "message_gone",
];

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

/// The `400` for a remote request whose `Host` is not a host name or address
/// with an optional port (see `remote_url`).
fn invalid_host() -> Response {
    refuse(
        StatusCode::BAD_REQUEST,
        "invalid_host",
        "the Host header is not a host name or address with an optional port",
    )
}

/// The `429` for a live event stream past the cap (see `events`).
fn too_many_streams() -> Response {
    refuse(
        StatusCode::TOO_MANY_REQUESTS,
        "too_many_streams",
        "the dashboard already has its maximum number of live streams open",
    )
}

/// `GET /dashboard/api/overview`: agents, rooms, counts, the operator agent
/// and the dashboard's own settings.
async fn api_overview(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    // An open dashboard is what the activity feed records for.
    ctx.bus.watch_activity();
    match ctx.bus.operator_view().await {
        Ok(view) => {
            let mut body = serde_json::to_value(&view).unwrap_or(Value::Null);
            // The World's polling fallback draws the same island as its stream:
            // each room's plot, and the topics on its hall's screen.
            if let (Ok((live, lots)), Some(rooms)) =
                (ctx.live_with_lots(), body["rooms"].as_array_mut())
            {
                let held: HashMap<&str, _> = live
                    .rooms
                    .iter()
                    .zip(lots)
                    .map(|(r, lot)| (r.name.as_str(), (lot, &r.topics)))
                    .collect();
                for room in rooms {
                    if let Some(&(lot, topics)) = room["room"].as_str().and_then(|n| held.get(n)) {
                        room["lot"] = json!(lot);
                        room["topics"] = json!(topics);
                    }
                }
            }
            // Only attach display metadata. Never expose a client session ID.
            if let Some(agents) = body["agents"].as_array_mut() {
                for agent in agents {
                    if let Some(entry) = agent["name"].as_str().and_then(crate::directory::lookup) {
                        agent["directory"] = json!({
                            "id": entry.id,
                            "display": entry.display,
                            "project": entry.project,
                            "role": entry.role,
                        });
                    }
                }
            }
            let operator = ctx.operator.as_ref().ok().map(|op| {
                let key = op.public_key();
                json!({
                    "name": op.name().as_str(),
                    "publicKey": key.to_hex(),
                    "fingerprint": key.fingerprint(),
                })
            });
            let retention = ctx.bus.retention();
            body["dashboard"] = json!({
                "pinSource": match ctx.auth.pin.read().source() {
                    PinSource::Env => "env",
                    PinSource::Dashboard => "dashboard",
                    PinSource::Unset => "unset",
                },
                "previews": ctx.previews_on(),
                "operator": operator,
                "version": env!("CARGO_PKG_VERSION"),
                "url": ctx.advertised_url(&headers),
                "needsRestart": ctx.config.needs_restart(),
                "canRestart": ctx.config.can_restart(),
                "gateway": ctx.config.gateway().to_json(SystemTime::now()),
                "retention": {
                    "readTtlSecs": retention.read_ttl.as_secs(),
                    "agentTtlSecs": retention.agent_ttl.as_secs(),
                    "nameHoldSecs": retention.name_hold.as_secs(),
                },
            });
            Json(body).into_response()
        }
        Err(e) => error(&e),
    }
}

/// `GET /dashboard/api/logs`: recent daemon log lines, newest first.
async fn api_logs(State(ctx): State<Ctx>) -> Response {
    let mut lines = ctx.logs.lines();
    if !ctx.previews_on() {
        for line in &mut lines {
            redact_preview(line);
        }
    }
    lines.reverse();
    Json(json!({ "lines": lines })).into_response()
}

/// Cut the message text a traffic line carries after its size (`(id 7, 12 B)
/// "text"`), so hiding previews also hides them in the log view.
fn redact_preview(line: &mut String) {
    if let Some(start) = line.find("(id ") {
        if let Some(end) = line[start..].find(") \"") {
            line.truncate(start + end + 1);
        }
    }
}

/// Tag a request that came from this machine through the local listener, so
/// the backup routes can keep key archives, restore and delete off a remote
/// session (`MENTISCHAT_REMOTE_BACKUP_ADMIN=1` lifts that).
async fn mark_local(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    if !ctx.remote && client_key(peer.ip()).is_loopback() {
        req.extensions_mut()
            .insert(crate::backup::api::LocalDashboard);
    }
    next.run(req).await
}

/// Refuse a request that did not come from this machine: the environment,
/// restart and gateway controls can switch off persistence or TLS, or close
/// the gateway's port, so a session reached through the remote listener must
/// not hold them.
async fn loopback_only(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if !ctx.remote && client_key(peer.ip()).is_loopback() {
        next.run(req).await
    } else {
        refuse(
            StatusCode::FORBIDDEN,
            "local_only",
            "the environment, restart and gateway controls are only available on this machine",
        )
    }
}

/// `GET /dashboard/api/stats?window=1h|24h|7d|all`: durable SQLite telemetry
/// totals, latency histogram, minute timeline, top rooms, top agents and
/// recent lifecycle audit events.
async fn api_stats(
    State(ctx): State<Ctx>,
    Checked(Query(q)): Checked<Query<HashMap<String, String>>>,
) -> Response {
    let window = crate::bus::StatsWindow::parse(q.get("window").map(String::as_str));
    Json(ctx.bus.stats_report(window)).into_response()
}

/// `GET /dashboard/api/stats/history` returns nonempty UTC hours as
/// `[hourMs, sent, direct, room]` for grouping in the viewer's calendar.
/// Includes the current UTC hour and the preceding 87,599 hour slots.
/// Older counts remain on disk. Serialize on the blocking pool as well.
async fn api_stats_history(State(ctx): State<Ctx>) -> Response {
    match tokio::task::spawn_blocking(move || {
        ctx.bus
            .stats_history()
            .map(|history| Json(history).into_response())
    })
    .await
    {
        Ok(Ok(response)) => response,
        _ => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage",
            "message history could not be loaded",
        ),
    }
}

/// `GET /dashboard/api/env`: every `MENTISCHAT_*` environment variable with
/// its apply mode, default, current value (secrets masked), and restart state.
async fn api_env(State(ctx): State<Ctx>) -> Response {
    let pending: Vec<String> = ctx
        .config
        .pending_restart_keys()
        .into_iter()
        .map(|k| k.as_str().to_string())
        .collect();
    Json(json!({
        "entries": ctx.config.entries(),
        "needsRestart": !pending.is_empty(),
        "pendingKeys": pending,
        "canRestart": ctx.config.can_restart(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct EnvUpdateBody {
    key: String,
    #[serde(default)]
    value: Option<String>,
}

/// `POST /dashboard/api/env {"key", "value"?}`: validate and apply a live
/// variable immediately, or stage a restart-required variable.
async fn api_env_update(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<EnvUpdateBody>>,
) -> Response {
    // The PIN changes through `/pin`, which asks for the current one; setting
    // it here would skip that check at the next restart.
    if body.key.eq_ignore_ascii_case("MENTISCHAT_DASHBOARD_PIN") {
        return refuse(
            StatusCode::FORBIDDEN,
            "pin_via_pin_form",
            "change the PIN with the PIN form, which asks for the current one",
        );
    }
    match ctx.config.set_by_name(&body.key, body.value) {
        Ok(entry) => {
            let pending: Vec<String> = ctx
                .config
                .pending_restart_keys()
                .into_iter()
                .map(|k| k.as_str().to_string())
                .collect();
            Json(json!({
                "entry": entry,
                "needsRestart": !pending.is_empty(),
                "pendingKeys": pending,
                "canRestart": ctx.config.can_restart(),
            }))
            .into_response()
        }
        Err(e) => refuse(StatusCode::BAD_REQUEST, "invalid_config", &e.to_string()),
    }
}

/// `POST /dashboard/api/restart`: validate staged restart settings and trigger
/// an in-place daemon restart after flushing the response.
async fn api_restart(State(ctx): State<Ctx>) -> Response {
    match ctx.config.request_restart(false) {
        Ok(plan) => {
            let cfg = ctx.config.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                cfg.trigger_shutdown();
            });
            Json(plan).into_response()
        }
        Err(ConfigError::RestartUnavailable) => refuse(
            StatusCode::CONFLICT,
            "restart_unavailable",
            &ConfigError::RestartUnavailable.to_string(),
        ),
        Err(e) => refuse(StatusCode::BAD_REQUEST, "invalid_config", &e.to_string()),
    }
}

#[derive(Deserialize)]
struct ActivityQuery {
    after: Option<u64>,
}

/// `GET /dashboard/api/activity?after=SEQ`: what was sent and read since
/// `after`, oldest first, with previews only while they are on.
async fn api_activity(
    State(ctx): State<Ctx>,
    Checked(Query(q)): Checked<Query<ActivityQuery>>,
) -> Response {
    let (mut events, latest) = ctx.bus.activity(q.after.unwrap_or(0), MAX_ACTIVITY_PAGE);
    if !ctx.previews_on() {
        for event in &mut events {
            event.preview = None;
        }
    }
    Json(json!({ "events": events, "latest": latest, "previews": ctx.previews_on() }))
        .into_response()
}

#[derive(Deserialize)]
struct GatewayBody {
    wanted: bool,
}

/// `POST /dashboard/api/gateway {"wanted": bool}`: close the HTTP gateway's
/// port or open it again, until the daemon next starts. `409` when no gateway
/// is configured.
async fn api_gateway(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<GatewayBody>>,
) -> Response {
    let link = ctx.config.gateway();
    match link.set_wanted(body.wanted) {
        Ok(()) => Json(json!({
            "wanted": body.wanted,
            "gateway": link.to_json(SystemTime::now()),
        }))
        .into_response(),
        Err(e) => refuse(
            StatusCode::CONFLICT,
            match e {
                crate::gateway_link::SwitchError::NotConfigured => "gateway_not_configured",
                crate::gateway_link::SwitchError::ShuttingDown => "gateway_shutting_down",
            },
            &e.to_string(),
        ),
    }
}

#[derive(Deserialize)]
struct PreviewsBody {
    on: bool,
}

/// `POST /dashboard/api/previews {"on": bool}`: show or hide message text in
/// the activity feed.
async fn api_previews(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<PreviewsBody>>,
) -> Response {
    ctx.previews.store(body.on, Ordering::Relaxed);
    Json(json!({ "previews": ctx.previews_on() })).into_response()
}

/// `POST /dashboard/api/sweep`: run the expiry sweep now (read mail past its
/// time, and idle agents with the mail addressed to them), as the timer
/// would.
async fn api_sweep(State(ctx): State<Ctx>) -> Response {
    match ctx.bus.sweep_at(std::time::SystemTime::now()).await {
        Ok(outcome) => Json(json!({
            "expiredRead": outcome.expired_read,
            "discarded": outcome.discarded,
            "droppedAgents": outcome.dropped_agents,
        }))
        .into_response(),
        Err(e) => error(&e),
    }
}

#[derive(Deserialize)]
struct PinBody {
    current: String,
    new: String,
}

/// `POST /dashboard/api/pin {"current", "new"}`: change a PIN set on the
/// dashboard. Every other session ends; this one gets a fresh cookie.
async fn api_pin(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Checked(Json(body)): Checked<Json<PinBody>>,
) -> Response {
    if ctx.auth.pin.read().source() == PinSource::Env {
        return refuse(
            StatusCode::CONFLICT,
            "pin_from_env",
            "MENTISCHAT_DASHBOARD_PIN sets the PIN; change it there",
        );
    }
    let Some(set) = checked(
        &ctx,
        peer,
        false,
        move |ctx| ctx.auth.pin.read().matches(&body.current),
        move |ctx, _| {
            ctx.auth.pin.write().set(&body.new)?;
            ctx.auth.sessions.lock().clear();
            Ok(ctx.new_session(false))
        },
    )
    .await
    else {
        return refuse(
            StatusCode::FORBIDDEN,
            "wrong_pin",
            "the current PIN is wrong or temporarily locked",
        );
    };
    match set {
        Ok(token) => {
            tracing::info!("dashboard PIN changed; other sessions ended");
            let cookie = ctx.session_cookie(&token, false);
            (
                [(header::SET_COOKIE, cookie)],
                Json(json!({ "changed": true })),
            )
                .into_response()
        }
        Err(PinRefused::Length) => refuse(
            StatusCode::BAD_REQUEST,
            "invalid_pin",
            &format!(
                "a PIN has {} to {} characters",
                pin::MIN_PIN_CHARS,
                pin::MAX_PIN_CHARS
            ),
        ),
        Err(PinRefused::FromEnv) => refuse(
            StatusCode::CONFLICT,
            "pin_from_env",
            "MENTISCHAT_DASHBOARD_PIN sets the PIN; change it there",
        ),
        Err(PinRefused::Storage) => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage",
            "the PIN could not be saved",
        ),
    }
}

#[derive(Deserialize)]
struct CreateBody {
    room: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    public: bool,
}

/// `POST /dashboard/api/rooms {"room", "description"?, "public"?}`: create a
/// signed room with the operator as its admin.
async fn api_create_room(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<CreateBody>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let room = match RoomName::parse(&body.room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    let create = SignedOp::Create {
        description: body.description.trim().to_string(),
        public: body.public,
    };
    match op.act(&ctx.bus, &room, create).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(e) => error(&e),
    }
}

/// The key bound to `agent`, if any.
async fn bound_key(bus: &Bus, agent: &AgentName) -> Result<Option<PublicKey>, MailboxError> {
    Ok(bus
        .agent_key(agent)
        .await?
        .and_then(|b| b.public_key.parse().ok()))
}

/// The `agent` field of an action's body.
fn target(body: &Value) -> Result<AgentName, MailboxError> {
    AgentName::parse(
        body.get("agent")
            .and_then(Value::as_str)
            .ok_or(MailboxError::InvalidBody)?,
    )
}

#[derive(Deserialize)]
struct InviteBody {
    /// An agent whose bound key may redeem it; anyone when neither this nor
    /// `public_key` is given.
    #[serde(rename = "for")]
    agent: Option<String>,
    /// A key (64 hex digits) that may redeem it.
    public_key: Option<String>,
    /// Seconds until it expires; never when absent.
    expires_in_secs: Option<u64>,
}

/// Longest an invite may live: a year.
const MAX_INVITE_SECS: u64 = 366 * 24 * 3600;

/// A missing lifetime means no expiry. Both operator interfaces use the same bounds.
pub(crate) fn invite_ttl(seconds: Option<u64>) -> Result<Option<Duration>, MailboxError> {
    match seconds {
        None => Ok(None),
        Some(seconds @ 1..=MAX_INVITE_SECS) => Ok(Some(Duration::from_secs(seconds))),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// `POST /dashboard/api/rooms/{room}/invites {"for"?, "public_key"?,
/// "expires_in_secs"?}`: sign an invite to the room as the operator and hand
/// back the token to copy, with the server to present it to. Nothing is
/// stored; revoke it with the `revoke_invite` action and its `id`.
async fn api_create_invite(
    State(ctx): State<Ctx>,
    Checked(Path(room)): Checked<Path<String>>,
    headers: HeaderMap,
    Checked(Json(body)): Checked<Json<InviteBody>>,
) -> Response {
    let Some(server) = ctx.agent_server(&headers) else {
        return invalid_host();
    };
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    match ctx.bus.room_encrypted(&room) {
        Ok(Some(false)) => {}
        Ok(Some(true)) => {
            return refuse(
                StatusCode::CONFLICT,
                "secure_room",
                "an end-to-end encrypted room's group is run by its members' clients",
            )
        }
        Ok(None) => {
            return error(&MailboxError::RoomNotFound {
                room: room.to_string(),
            })
        }
        Err(e) => return error(&e),
    }
    let audience = match (&body.agent, &body.public_key) {
        (Some(_), Some(_)) => return error(&MailboxError::InvalidBody),
        (Some(agent), None) => {
            let agent = match AgentName::parse(agent) {
                Ok(a) => a,
                Err(e) => return error(&e),
            };
            match bound_key(&ctx.bus, &agent).await {
                Ok(Some(key)) => Some(key),
                Ok(None) => {
                    return error(&MailboxError::KeyRequired {
                        agent: agent.to_string(),
                    })
                }
                Err(e) => return error(&e),
            }
        }
        (None, Some(hex)) => match hex.parse::<PublicKey>() {
            Ok(key) => Some(key),
            Err(_) => return error(&MailboxError::InvalidKey),
        },
        (None, None) => None,
    };
    let ttl = match invite_ttl(body.expires_in_secs) {
        Ok(ttl) => ttl,
        Err(e) => return error(&e),
    };
    match op.issue_invite(&ctx.bus, &room, audience, ttl).await {
        Ok(token) => Json(json!({
            "room": token.invite.room,
            "token": token.to_token(),
            "id": hex_encode(&token.invite.id),
            "issuer": token.invite.issuer,
            "for": body.agent,
            "publicKey": token.invite.audience.map(|k| k.to_hex()),
            "expiresAtMs": token.invite.expires_ms,
            "server": server,
        }))
        .into_response(),
        Err(e) => error(&e),
    }
}

/// `POST /dashboard/api/rooms/{room}/{action}`: one room action as the
/// operator. `join`, `leave`; `send` with `{"text"}`; `invite`, `kick`,
/// `ban`, `unban`, `promote`, `demote` with `{"agent"}`. In an end-to-end
/// encrypted room only `leave`, `promote` and `demote` (which change no
/// group) are taken: the rest belong to the members' clients.
async fn api_room_action(
    State(ctx): State<Ctx>,
    Checked(Path((room, action))): Checked<Path<(String, String)>>,
    body: Option<Checked<Json<Value>>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let body = body.map(|Checked(Json(v))| v).unwrap_or(Value::Null);
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    // `/broadcast <text>` typed in any room's message box goes to every room
    // the operator is in, not to this one alone.
    if action == "send" {
        if let Some(text) = body
            .get("text")
            .and_then(Value::as_str)
            .and_then(crate::broadcast::parse)
        {
            return match op.broadcast(&ctx.bus, text).await {
                Ok(report) => Json(json!({
                    "broadcast": report,
                    "summary": report.bare_summary(),
                }))
                .into_response(),
                Err(e) => error(&e),
            };
        }
    }
    let encrypted = match ctx.bus.room_encrypted(&room) {
        Ok(Some(encrypted)) => encrypted,
        Ok(None) => {
            return error(&MailboxError::RoomNotFound {
                room: room.to_string(),
            })
        }
        Err(e) => return error(&e),
    };
    if matches!(ctx.bus.room_signed(&room), Ok(Some(false))) {
        return refuse(
            StatusCode::CONFLICT,
            "unsigned_room",
            "this room was made without signatures: the operator signs everything it does, so it has no seat or powers here",
        );
    }
    if encrypted
        && !matches!(
            action.as_str(),
            "leave" | "promote" | "demote" | "pause" | "resume" | "delete"
        )
    {
        return refuse(
            StatusCode::CONFLICT,
            "secure_room",
            "an end-to-end encrypted room's group is run by its members' clients",
        );
    }
    let signed = async {
        let named = || target(&body);
        Ok::<_, MailboxError>(match action.as_str() {
            "join" => SignedOp::Join,
            "leave" => SignedOp::Leave,
            "send" => SignedOp::Send {
                body: body
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(MailboxError::InvalidBody)?
                    .to_string(),
            },
            "invite" => {
                let invitee = named()?;
                let invitee_key = bound_key(&ctx.bus, &invitee).await?.ok_or_else(|| {
                    MailboxError::KeyRequired {
                        agent: invitee.to_string(),
                    }
                })?;
                SignedOp::Invite {
                    invitee: invitee.to_string(),
                    invitee_key,
                }
            }
            "kick" => SignedOp::Remove {
                target: named()?.to_string(),
            },
            "ban" => {
                let banned = named()?;
                let target_key = match bound_key(&ctx.bus, &banned).await {
                    Ok(key) => key,
                    Err(MailboxError::Unregistered { .. }) => None,
                    Err(e) => return Err(e),
                };
                SignedOp::Ban {
                    target: banned.to_string(),
                    target_key,
                }
            }
            "unban" => SignedOp::Unban {
                target: named()?.to_string(),
            },
            "promote" => SignedOp::Promote {
                target: named()?.to_string(),
            },
            "demote" => SignedOp::Demote {
                target: named()?.to_string(),
            },
            "pause" => SignedOp::Pause,
            "resume" => SignedOp::Resume,
            "delete" => SignedOp::DeleteRoom,
            "revoke_invite" => SignedOp::RevokeInvite {
                id: hex_decode(
                    body.get("id")
                        .and_then(Value::as_str)
                        .ok_or(MailboxError::InvalidBody)?,
                )
                .map_err(|_| MailboxError::InvalidBody)?,
            },
            _ => return Err(MailboxError::NotFound),
        })
    }
    .await;
    let signed = match signed {
        Ok(signed) => signed,
        Err(e) => return error(&e),
    };
    let reason = body.get("reason").and_then(Value::as_str);
    match act_with_notice(&ctx.bus, op, &room, signed, reason).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(e) => error(&e),
    }
}

/// What the dashboard may do to one agent, from the path of
/// `POST /dashboard/api/agents/{agent}/{action}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentAction {
    /// Close its live connections; it stays registered.
    Disconnect,
    /// Remove it from every room it is in.
    KickAll,
    /// Drop it from the roster; its key binding keeps the name reserved.
    Deregister,
    /// Drop it from the roster and unbind its key: the name is free.
    Delete,
}

impl AgentAction {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "disconnect" => Self::Disconnect,
            "kick-all" => Self::KickAll,
            "deregister" => Self::Deregister,
            "delete" => Self::Delete,
            _ => return None,
        })
    }
}

/// `POST /dashboard/api/agents/{agent}/{action}`: one operator action on one
/// agent: `disconnect`, `kick-all`, `deregister` or `delete`. The operator is
/// god here, so no room role is needed, but the operator agent itself is
/// refused (`forbidden`). Behind the session and the same-origin checks like
/// every other post, and available on the remote dashboard too.
///
/// * `disconnect` closes its streams and notify sockets; it stays registered.
/// * `kick-all` removes it from every room the operator may act in, each room
///   told as for a room kick; end-to-end encrypted rooms are reported under
///   `skipped` because their group belongs to the members' clients.
/// * `deregister` removes it from the roster and discards its waiting mail;
///   its key binding stays, so only its own key can take the name again. It
///   also closes its notify sockets (code 4002) and takes it out of every
///   room, end-to-end encrypted ones included (unlike `kick-all`, which
///   leaves those alone: a removed agent cannot keep a membership).
/// * `delete` does that and unbinds the key, so any key may take the name.
///   The removal, the unbinding and the end of the name's hold are one step
///   against a racing reclaim. If the key registry cannot be written the
///   answer is `503 storage_unavailable` (never `nameFreed: true`), nothing
///   changed, and the same request can be repeated.
async fn api_agent_action(
    State(ctx): State<Ctx>,
    Checked(Path((agent, action))): Checked<Path<(String, String)>>,
) -> Response {
    let Some(action) = AgentAction::parse(&action) else {
        return error(&MailboxError::NotFound);
    };
    let name = match AgentName::parse(&agent) {
        Ok(name) => name,
        Err(e) => return error(&e),
    };
    if ctx
        .operator()
        .is_ok_and(|op| op.name().folded() == name.folded())
    {
        return refuse(
            StatusCode::FORBIDDEN,
            "forbidden",
            "the operator agent is the dashboard's own identity: it cannot be disconnected, kicked or removed",
        );
    }
    let done = match action {
        AgentAction::Disconnect => ctx.bus.disconnect_agent(&name).await.map(|d| {
            json!({ "agent": d.agent, "action": "disconnect", "streams": d.streams, "watchers": d.watchers })
        }),
        AgentAction::KickAll => kick_everywhere(&ctx, &name).await,
        AgentAction::Deregister | AgentAction::Delete => {
            let free = action == AgentAction::Delete;
            ctx.bus.operator_deregister(&name, free).await.map(|out| {
                json!({
                    "agent": out.agent,
                    "action": if free { "delete" } else { "deregister" },
                    "discarded": out.discarded,
                    "nameFreed": free,
                })
            })
        }
    };
    match done {
        Ok(body) => Json(body).into_response(),
        Err(e) => error(&e),
    }
}

/// The body of `POST /dashboard/api/agents/{agent}/role`.
#[derive(Deserialize)]
struct RoleBody {
    /// Chain of command role (any case).
    role: String,
}

/// Most waiting messages `GET /dashboard/api/agents/{agent}/unread` lists:
/// the newest ones, with the total of all.
const MAX_UNREAD_SHOWN: usize = 200;

/// `GET /dashboard/api/agents/{agent}/unread`: the messages waiting for
/// `agent`, the ones its unread count counts (direct mail and room posts),
/// the newest [`MAX_UNREAD_SHOWN`] oldest first. Answers `{agent, total,
/// messages, previews}`, each message in the shape of
/// [`api_message`]'s, `hidden` included: its `text` is `null` while message
/// previews are off, as in the Activity feed, and for an end-to-end
/// encrypted post, which the daemon cannot read. Looking reads nothing: the
/// agent still finds every message waiting.
///
/// # Errors
///
/// `invalid_name`, `unregistered`.
async fn api_agent_unread(
    State(ctx): State<Ctx>,
    Checked(Path(agent)): Checked<Path<String>>,
) -> Response {
    let name = match AgentName::parse(&agent) {
        Ok(name) => name,
        Err(e) => return error(&e),
    };
    let waiting = match ctx.bus.waiting(&name, MAX_UNREAD_SHOWN).await {
        Ok(waiting) => waiting,
        Err(e) => return error(&e),
    };
    let previews = ctx.previews_on();
    let mut messages = Vec::with_capacity(waiting.messages.len());
    for m in &waiting.messages {
        let mut message = shown_checked(&ctx.bus, m).await;
        let hidden = !previews && message["text"].is_string();
        if hidden {
            message["text"] = Value::Null;
        }
        message["hidden"] = json!(hidden);
        messages.push(message);
    }
    Json(json!({
        "agent": waiting.agent,
        "total": waiting.total,
        "messages": messages,
        "previews": previews,
    }))
    .into_response()
}

/// `POST /dashboard/api/agents/{agent}/role` accepts `chief_of_staff`, `lead`
/// or `member`. Only this operator action can appoint a Chief of Staff.
/// The operator agent is protected. Room administration is independent.
/// Behind the session and same-origin checks like every other post, so the
/// remote dashboard has it too. The event stream shows the change at once.
///
/// # Errors
///
/// `invalid_role`, `invalid_name`, `unregistered`, `403 forbidden` for the
/// operator agent.
async fn api_agent_role(
    State(ctx): State<Ctx>,
    Checked(Path(agent)): Checked<Path<String>>,
    Checked(Json(body)): Checked<Json<RoleBody>>,
) -> Response {
    let name = match AgentName::parse(&agent) {
        Ok(name) => name,
        Err(e) => return error(&e),
    };
    let Ok(role) = body.role.parse::<crate::bus::AgentRole>() else {
        return error(&MailboxError::InvalidRole);
    };
    if ctx
        .operator()
        .is_ok_and(|op| op.name().folded() == name.folded())
    {
        return refuse(
            StatusCode::FORBIDDEN,
            "forbidden",
            "the operator agent has a fixed role",
        );
    }
    match ctx.bus.operator_set_role(&name, role).await {
        Ok(out) => {
            tracing::info!(agent = %name, role = %role, "agent role set by the operator");
            let mut reply = json!(out);
            reply["action"] = json!("role");
            if !out.warnings.is_empty() {
                reply["persisted"] = json!(false);
            }
            Json(reply).into_response()
        }
        Err(e) => error(&e),
    }
}

/// Kick `name` out of every room it is in, as the operator.
async fn kick_everywhere(ctx: &Ctx, name: &AgentName) -> Result<Value, MailboxError> {
    ctx.bus.whois(name).await?;
    let op = ctx.operator().map_err(|_| MailboxError::NotFound)?;
    let view = ctx.bus.operator_view().await?;
    let rooms: Vec<String> = view
        .rooms
        .iter()
        .filter(|r| {
            r.members
                .iter()
                .any(|m| m.agent.eq_ignore_ascii_case(name.as_str()))
        })
        .map(|r| r.room.clone())
        .collect();
    let (mut kicked, mut skipped) = (Vec::new(), Vec::new());
    for room in rooms {
        let outcome = kick_in(ctx, op, &room, name).await;
        match outcome {
            Ok(()) => kicked.push(room),
            Err(code) => skipped.push(json!({ "room": room, "reason": code })),
        }
    }
    tracing::info!(agent = %name, action = "kick-all", kicked = kicked.len(), skipped = skipped.len(), "agent kicked by the operator");
    Ok(
        json!({ "agent": name.as_str(), "action": "kick-all", "kicked": kicked, "skipped": skipped }),
    )
}

/// One room's kick, or the code of why it was not made.
async fn kick_in(ctx: &Ctx, op: &Operator, room: &str, name: &AgentName) -> Result<(), String> {
    let room = RoomName::parse(room).map_err(|e| e.code().to_string())?;
    if ctx.bus.room_encrypted(&room).ok().flatten() == Some(true) {
        return Err("secure_room".into());
    }
    let signed = SignedOp::Remove {
        target: name.to_string(),
    };
    act_with_notice(&ctx.bus, op, &room, signed, None)
        .await
        .map(|_| ())
        .map_err(|e| e.code().to_string())
}

/// Apply an operator action and announce successful pause/resume changes in
/// cleartext rooms. A failed announcement must not undo a successful change.
pub(crate) async fn act_with_notice(
    bus: &Bus,
    op: &Operator,
    room: &RoomName,
    signed: SignedOp,
    reason: Option<&str>,
) -> Result<crate::bus::SignedOutcome, MailboxError> {
    let notice = match signed {
        SignedOp::Pause => Some(pause_text(op.name().as_str(), reason)),
        SignedOp::Resume => Some(format!(
            "Room resumed by {}: everyone can post and join again.",
            op.name()
        )),
        _ => None,
    };
    let outcome = op.act(bus, room, signed).await?;
    if let Some(body) = notice {
        if matches!(bus.room_encrypted(room), Ok(Some(false))) {
            let _ = op.act(bus, room, SignedOp::Send { body }).await;
        }
    }
    Ok(outcome)
}

/// The message every member gets when an admin pauses a room, with the
/// admin's `reason` when it gave one.
pub fn pause_notice(admin: &str, body: &Value) -> String {
    pause_text(admin, body.get("reason").and_then(Value::as_str))
}

fn pause_text(admin: &str, reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(reason) => format!(
            "Room paused by {admin}: {reason}. Only admins can post, and nobody can join, until an admin resumes it."
        ),
        None => format!(
            "Room paused by {admin}. Only admins can post, and nobody can join, until an admin resumes it."
        ),
    }
}

/// One message as the dashboard shows it: the text out of its envelope, and
/// whether the envelope's signature holds.
fn shown(message: &Message, verified: impl Fn(&Envelope<'_>) -> bool) -> Value {
    let envelope = Envelope::parse(&message.body).ok();
    let encrypted = envelope
        .as_ref()
        .is_some_and(|e| e.body.starts_with("mls/"));
    let text = match &envelope {
        Some(_) if encrypted => None,
        Some(e) => Some(e.body),
        None => Some(message.body.as_str()),
    };
    json!({
        "id": message.id,
        "from": message.from,
        "to": (!message.to.is_empty()).then_some(&message.to),
        "room": message.room,
        "createdAt": message.created_at,
        "text": text,
        "signed": envelope.is_some(),
        "verified": envelope.as_ref().is_some_and(&verified),
        "encrypted": encrypted,
    })
}

#[derive(Deserialize)]
struct BeforeQuery {
    before: Option<i64>,
}

/// `GET /dashboard/api/rooms/{room}/messages?before=`: the room's messages as
/// the operator, a member, sees them; `not_a_member` otherwise.
async fn api_room_messages(
    State(ctx): State<Ctx>,
    Checked(Path(room)): Checked<Path<String>>,
    Checked(Query(q)): Checked<Query<BeforeQuery>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    if let Err(e) = op.present(&ctx.bus).await {
        return error(&e);
    }
    match ctx
        .bus
        .room_history_with_signing(op.name(), &room, q.before)
    {
        Ok((page, signed)) => {
            let messages: Vec<Value> = page.messages.iter().map(|m| shown(m, |_| signed)).collect();
            Json(json!({ "room": room.as_str(), "messages": messages, "next": page.next }))
                .into_response()
        }
        Err(e) => error(&e),
    }
}

/// `GET /dashboard/api/rooms/{room}/topics`: the room's active topics,
/// `{room, topics}`, in any room (empty in an end-to-end encrypted one).
///
/// # Errors
///
/// `invalid_room`, `room_not_found`.
async fn api_room_topics(
    State(ctx): State<Ctx>,
    Checked(Path(room)): Checked<Path<String>>,
) -> Response {
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    match ctx.bus.operator_topics(&room) {
        Ok(list) => Json(json!(list)).into_response(),
        Err(e) => error(&e),
    }
}

/// `POST /dashboard/api/rooms/{room}/topics/{id}/close`: the operator closes
/// any topic of the room; `{room, closed, topics}`.
///
/// # Errors
///
/// `invalid_room`, `invalid_topic` for an id that is not a positive integer,
/// `room_not_found`, `topic_not_found`.
async fn api_close_topic(
    State(ctx): State<Ctx>,
    Checked(Path((room, id))): Checked<Path<(String, String)>>,
) -> Response {
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    let id = match crate::tools::topic_id(&json!({ "topic_id": id })) {
        Ok(id) => id,
        Err(e) => return error(&e),
    };
    match ctx.bus.operator_close_topic(&room, id).await {
        Ok(closed) => {
            tracing::info!(room = %room, topic = id, "topic closed by the operator");
            let mut reply = json!(closed);
            crate::tools::mark_unpersisted(&ctx.bus, &mut reply, None, Some(&room));
            Json(reply).into_response()
        }
        Err(e) => error(&e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadBody {
    up_to: u64,
}

/// `POST /dashboard/api/rooms/{room}/read {"upTo"}`: the page has shown the
/// room up to message `upTo`, so that much of it is read for the operator.
async fn api_room_read(
    State(ctx): State<Ctx>,
    Checked(Path(room)): Checked<Path<String>>,
    Checked(Json(body)): Checked<Json<ReadBody>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let room = match RoomName::parse(&room) {
        Ok(room) => room,
        Err(e) => return error(&e),
    };
    if let Err(e) = op.present(&ctx.bus).await {
        return error(&e);
    }
    match ctx.bus.mark_room_read(op.name(), &room, body.up_to) {
        Ok(mark) => Json(with_warnings(json!({ "ok": true }), &mark)).into_response(),
        Err(e) => error(&e),
    }
}

/// `reply` with the read mark's durability warnings added as `warnings`, only
/// when there are any (the shape an inbox page has): the page shows them and
/// asks again, which retries the commit.
fn with_warnings(mut reply: Value, mark: &crate::bus::ReadMark) -> Value {
    let warnings = mark.warnings();
    if !warnings.is_empty() {
        reply["warnings"] = json!(warnings);
    }
    reply
}

#[derive(Deserialize)]
struct MessageQuery {
    room: Option<String>,
}

/// `GET /dashboard/api/messages/{id}?room=`: one message whole, for the
/// Activity feed's reader and the World's replies tray, in the shape of the
/// room page's messages (`id`, `from`, `to`, `room`, `createdAt`, `text`,
/// `signed`, `verified`, `encrypted`) plus `hidden` and `previews`.
///
/// It is looked up in the activity feed first (what the feed's rows point
/// at); a message the feed no longer holds is looked up as the operator
/// reads it: in `room` when one is named and the operator sits in it,
/// otherwise in the operator's own direct mail. Nothing is marked read.
/// `text` is the body exactly as written (every line and space), and `null`
/// for an end-to-end encrypted message, which the daemon cannot read, and
/// while message previews are off (then `hidden` is `true`): the setting
/// that hides the feed's text hides the whole text too.
/// `404 message_gone` when nothing holds it any more.
async fn api_message(
    State(ctx): State<Ctx>,
    Checked(Path(id)): Checked<Path<u64>>,
    Checked(Query(q)): Checked<Query<MessageQuery>>,
) -> Response {
    let found = match ctx.bus.activity_message(id) {
        Some(m) => Some(shown_checked(&ctx.bus, &m).await),
        None => held_by_operator(&ctx, id, q.room.as_deref()).await,
    };
    let Some(mut message) = found else {
        return refuse(
            StatusCode::NOT_FOUND,
            "message_gone",
            "that message is no longer in the activity feed, nor in a room or mail the operator can read",
        );
    };
    let previews = ctx.previews_on();
    let hidden = !previews && message["text"].is_string();
    if hidden {
        message["text"] = Value::Null;
    }
    message["hidden"] = json!(hidden);
    message["previews"] = json!(previews);
    Json(message).into_response()
}

/// `m` as the dashboard shows it, its signature checked the way the room
/// page and the mail page check theirs: a room message is verified when its
/// room accepts only signed sends or its envelope verifies under the key
/// bound to its sender; a direct message when its envelope verifies under
/// that key.
async fn shown_checked(bus: &Bus, m: &Message) -> Value {
    let key = match AgentName::parse(&m.from) {
        Ok(name) => bound_key(bus, &name).await.ok().flatten(),
        Err(_) => None,
    };
    let room_signed = m
        .room
        .as_deref()
        .and_then(|r| RoomName::parse(r).ok())
        .is_some_and(|room| matches!(bus.room_signed(&room), Ok(Some(true))));
    shown(m, |e| match m.room.as_deref() {
        Some(room) => {
            room_signed || (key == Some(e.key) && e.verify_in(bus.home(), room, &m.from).is_ok())
        }
        None => key == Some(e.key) && e.verify_direct_in(bus.home(), &m.from, &m.to).is_ok(),
    })
}

/// Message `id` as the operator can read it without the feed: in `room`
/// (when it sits there), or else in its own direct mail. `None` when there is
/// no operator, no such message, or the operator may not read the room.
async fn held_by_operator(ctx: &Ctx, id: u64, room: Option<&str>) -> Option<Value> {
    let op = ctx.operator().ok()?;
    let before = i64::try_from(id).ok()?.checked_add(1)?;
    let want = id.to_string();
    op.present(&ctx.bus).await.ok()?;
    match room {
        Some(room) => {
            let room = RoomName::parse(room).ok()?;
            let (page, signed) = ctx
                .bus
                .room_history_with_signing(op.name(), &room, Some(before))
                .ok()?;
            page.messages
                .iter()
                .find(|m| m.id == want)
                .map(|m| shown(m, |_| signed))
        }
        None => {
            let page = ctx.bus.history(op.name(), None, Some(before)).await.ok()?;
            let m = page.messages.iter().find(|m| m.id == want)?;
            Some(shown_checked(&ctx.bus, m).await)
        }
    }
}

#[derive(Deserialize)]
struct DirectBody {
    to: String,
    text: String,
}

/// `POST /dashboard/api/direct {"to", "text"}`: a signed direct message from
/// the operator.
async fn api_direct(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<DirectBody>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    let to = match AgentName::parse(&body.to) {
        Ok(to) => to,
        Err(e) => return error(&e),
    };
    match op.direct(&ctx.bus, &to, &body.text).await {
        Ok(receipt) => Json(receipt).into_response(),
        Err(e) => error(&e),
    }
}

#[derive(Deserialize)]
struct DirectAllBody {
    text: String,
}

/// `POST /dashboard/api/direct/all {"text"}`: a signed direct message from the
/// operator to every registered agent. Answers `{"sent": [name], "failed":
/// [{"agent", "code"}]}`.
async fn api_direct_all(
    State(ctx): State<Ctx>,
    Checked(Json(body)): Checked<Json<DirectAllBody>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    match op.direct_all(&ctx.bus, &body.text).await {
        Ok(report) => {
            tracing::info!(
                sent = report.sent.len(),
                failed = report.failed.len(),
                "operator message to every agent"
            );
            Json(report).into_response()
        }
        Err(e) => error(&e),
    }
}

/// `GET /dashboard/api/mail?before=`: the operator's direct mail, both ways,
/// newest page first; what was waiting is marked read. A message counts as
/// verified when its envelope's key is the one bound to its sender.
async fn api_mail(
    State(ctx): State<Ctx>,
    Checked(Query(q)): Checked<Query<BeforeQuery>>,
) -> Response {
    let op = match ctx.operator() {
        Ok(op) => op,
        Err(r) => return *r,
    };
    match operator_mail(&ctx.bus, op, q.before).await {
        Ok(page) => Json(page).into_response(),
        Err(e) => error(&e),
    }
}

/// Read and verify the same signed mail in the terminal and browser.
pub(crate) async fn operator_mail(
    bus: &Bus,
    op: &Operator,
    before: Option<i64>,
) -> Result<Value, MailboxError> {
    op.present(bus).await?;
    let mark = bus.read_direct_mail(op.name()).await?;
    let page = bus.history(op.name(), None, before).await?;
    let mut keys: HashMap<String, Option<PublicKey>> = HashMap::new();
    for m in &page.messages {
        if !keys.contains_key(&m.from) {
            let key = match AgentName::parse(&m.from) {
                Ok(name) => bound_key(bus, &name).await.ok().flatten(),
                Err(_) => None,
            };
            keys.insert(m.from.clone(), key);
        }
    }
    let messages: Vec<Value> = page
        .messages
        .iter()
        .map(|m| {
            shown(m, |e| {
                keys.get(&m.from).copied().flatten() == Some(e.key)
                    && e.verify_direct_in(bus.home(), &m.from, &m.to).is_ok()
            })
        })
        .collect();
    Ok(with_warnings(
        json!({ "agent": op.name().as_str(), "messages": messages, "next": page.next }),
        &mark,
    ))
}
