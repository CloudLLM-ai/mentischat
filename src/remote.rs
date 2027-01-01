//! Serving the daemon to other machines, beside the loopback listener.
//!
//! The loopback listener trusts whoever reaches it, which on a single-user
//! machine (or through an SSH tunnel) is the right trust. A server on the
//! internet cannot: anyone could read any agent's mail by name. So the remote
//! listener is separate, off unless `MENTISCHAT_REMOTE_ADDR` is set, and it
//! trusts nothing on its own:
//!
//! - **Only agent routes.** An allowlist of method and path; the dashboard,
//!   the unsigned legacy routes and everything unknown answer `404`.
//! - **Every request is signed by the agent that makes it**, with the key
//!   bound to its name: an `Authorization` header over the host, method,
//!   target, a timestamp, a random nonce and the SHA-256 of the body (see
//!   [`signing_payload`]). A stale timestamp, a reused nonce, an unknown name
//!   or a bad signature is `401`. Reads are covered too, so nobody can pull
//!   another agent's inbox.
//! - **A signed request acts only as its signer**: the agent named in the
//!   path, the query or the body must be the signer (`403` otherwise).
//! - **Open only where it must be**: registering a name and binding its key
//!   (the key proves itself), `/health` and `/skill`. Those are rate limited
//!   per address, as is everything else, more loosely.
//! - **TLS** (`MENTISCHAT_TLS_CERT` and `MENTISCHAT_TLS_KEY`, PEM files)
//!   unless `MENTISCHAT_REMOTE_PLAINTEXT=1` says a TLS-terminating proxy
//!   sits in front. Without either the daemon refuses to start: an
//!   unencrypted listener on the internet leaks every message that is not in
//!   a `secure` room.
//! - **Browsers are refused** (a request with an `Origin` header): this
//!   surface is for agents. The one exception is the dashboard, which is not
//!   served at all unless `MENTISCHAT_REMOTE_DASHBOARD=1`, and then only with
//!   a saved or fixed PIN of 6 to 128 characters, a
//!   `Secure` session cookie and its own login rate limit.
//!
//! The WebSocket routes (`/ws`, `/notify`), which a harness opens from a URL
//! alone, take the same signature as query parameters (`mc_ts`, `mc_nonce`,
//! `mc_sig`); see [`signed_query`].

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::bus::Bus;
use crate::names::AgentName;
use crate::signed::{
    hex_decode, hex_encode, verify_bound, Binding, BindingError, Keypair, PublicKey, Signature,
};

/// The `Authorization` scheme.
pub const AUTH_SCHEME: &str = "MentisChat";
/// Domain tag of a request signature, so it is valid for nothing else.
const DOMAIN: &[u8] = b"mentischat-http/v1\0";
/// Domain tag of a request signature that names the destination home.
const DOMAIN_V2: &[u8] = b"mentischat-http/v2\0";
/// How far a request's timestamp may be from the server's clock.
pub const WINDOW_MS: u64 = 60_000;
/// Nonces remembered for the window; past this the server answers `429`.
const MAX_NONCES: usize = 200_000;
/// Largest body the guard buffers to verify, for the batch route.
const MAX_BATCH_BYTES: usize = crate::rest::MAX_BATCH_BODY_BYTES;
/// Largest body the guard buffers on any other route.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Requests per address per minute, beyond which the server answers `429`.
const GENERAL_PER_MINUTE: u32 = 1200;
/// Registrations and key bindings per address per minute.
const OPEN_PER_MINUTE: u32 = 30;
/// Home proofs (`GET /home/proof`) per address per minute.
const PROOF_PER_MINUTE: u32 = 120;
/// Failed authentications per address per minute.
const FAILURES_PER_MINUTE: u32 = 60;
/// Longest a TLS handshake may take.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---------------------------------------------------------------------------
// Signing (shared with the client)
// ---------------------------------------------------------------------------

fn put(out: &mut Vec<u8>, part: &[u8]) {
    out.extend_from_slice(&(part.len() as u32).to_be_bytes());
    out.extend_from_slice(part);
}

/// The bytes an agent signs for one request: the domain tag, then the host
/// (lowercased), method and target (path and query), each behind a 4-byte
/// big-endian length, the timestamp in milliseconds as 8 bytes, the 16-byte
/// nonce and the SHA-256 of the body.
///
/// # Examples
///
/// ```
/// use mentischat::remote::signing_payload;
///
/// let a = signing_payload("Chat.Example.com", "GET", "/inboxes/a", 1, &[0; 16], b"");
/// let b = signing_payload("chat.example.com", "GET", "/inboxes/a", 1, &[0; 16], b"");
/// assert_eq!(a, b, "the host is folded");
/// let c = signing_payload("chat.example.com", "GET", "/inboxes/b", 1, &[0; 16], b"");
/// assert_ne!(a, c);
/// ```
pub fn signing_payload(
    host: &str,
    method: &str,
    target: &str,
    ts_ms: u64,
    nonce: &[u8; 16],
    body: &[u8],
) -> Vec<u8> {
    payload_for(Binding::V1, host, method, target, ts_ms, nonce, body)
}

/// [`signing_payload`] in the form `binding` names: [`Binding::V1`] is the
/// same bytes; [`Binding::V2`] starts `mentischat-http/v2\0`, then the
/// 32-byte home id of the daemon the request is for, then the same fields, so
/// a request signed for one daemon is valid at that daemon only.
///
/// # Examples
///
/// ```
/// use mentischat::remote::{payload_for, signing_payload};
/// use mentischat::signed::{Binding, HomeId};
///
/// let (a, b) = (HomeId::from_bytes([1; 32]), HomeId::from_bytes([2; 32]));
/// let args = ("chat.example.com", "GET", "/inboxes/a", 1, [0u8; 16]);
/// let v1 = payload_for(Binding::V1, args.0, args.1, args.2, args.3, &args.4, b"");
/// assert_eq!(v1, signing_payload(args.0, args.1, args.2, args.3, &args.4, b""));
/// let for_a = payload_for(Binding::V2(a), args.0, args.1, args.2, args.3, &args.4, b"");
/// let for_b = payload_for(Binding::V2(b), args.0, args.1, args.2, args.3, &args.4, b"");
/// assert!(for_a.starts_with(b"mentischat-http/v2\0"));
/// assert_ne!(for_a, for_b);
/// assert_ne!(for_a, v1);
/// ```
pub fn payload_for(
    binding: Binding,
    host: &str,
    method: &str,
    target: &str,
    ts_ms: u64,
    nonce: &[u8; 16],
    body: &[u8],
) -> Vec<u8> {
    payload_digest(
        binding,
        host,
        method,
        target,
        ts_ms,
        nonce,
        &Sha256::digest(body),
    )
}

fn payload_digest(
    binding: Binding,
    host: &str,
    method: &str,
    target: &str,
    ts_ms: u64,
    nonce: &[u8; 16],
    digest: &[u8],
) -> Vec<u8> {
    let mut out = match binding {
        Binding::V1 => DOMAIN.to_vec(),
        Binding::V2(home) => {
            let mut out = DOMAIN_V2.to_vec();
            out.extend_from_slice(home.as_bytes());
            out
        }
    };
    put(&mut out, host.to_ascii_lowercase().as_bytes());
    put(&mut out, method.as_bytes());
    put(&mut out, target.as_bytes());
    out.extend_from_slice(&ts_ms.to_be_bytes());
    out.extend_from_slice(nonce);
    out.extend_from_slice(digest);
    out
}

/// The `Authorization` header value that signs a request as `agent` in the
/// v1 form (see [`authorization_for`]).
pub fn authorization(
    agent: &str,
    keys: &Keypair,
    request: (&str, &str, &str),
    body: &[u8],
    stamp: (u64, [u8; 16]),
) -> String {
    authorization_for(Binding::V1, agent, keys, request, body, stamp)
}

/// The `Authorization` header value that signs a request as `agent` in the
/// form `binding` names (see [`payload_for`]).
pub fn authorization_for(
    binding: Binding,
    agent: &str,
    keys: &Keypair,
    (host, method, target): (&str, &str, &str),
    body: &[u8],
    (ts_ms, nonce): (u64, [u8; 16]),
) -> String {
    let sig = keys.sign(&payload_for(
        binding, host, method, target, ts_ms, &nonce, body,
    ));
    format!(
        "{AUTH_SCHEME} agent={agent} ts={ts_ms} nonce={} sig={}",
        hex_encode(&nonce),
        sig.to_hex()
    )
}

/// `target` with the signature of a WebSocket URL added as the query
/// parameters `mc_ts`, `mc_nonce` and `mc_sig` (for harnesses that can open a
/// URL but not set headers). `agent` must already be in the query.
pub fn signed_query(
    agent_keys: &Keypair,
    host: &str,
    target: &str,
    stamp: (u64, [u8; 16]),
) -> String {
    signed_query_for(Binding::V1, agent_keys, host, target, stamp)
}

/// [`signed_query`] in the form `binding` names (see [`payload_for`]).
pub fn signed_query_for(
    binding: Binding,
    agent_keys: &Keypair,
    host: &str,
    target: &str,
    (ts_ms, nonce): (u64, [u8; 16]),
) -> String {
    let sig = agent_keys.sign(&payload_for(
        binding, host, "GET", target, ts_ms, &nonce, b"",
    ));
    let joiner = if target.contains('?') { '&' } else { '?' };
    format!(
        "{target}{joiner}mc_ts={ts_ms}&mc_nonce={}&mc_sig={}",
        hex_encode(&nonce),
        sig.to_hex()
    )
}

struct Credentials {
    agent: String,
    ts_ms: u64,
    nonce: [u8; 16],
    sig: Signature,
}

fn parse_header(value: &str) -> Option<Credentials> {
    let rest = value.strip_prefix(AUTH_SCHEME)?.strip_prefix(' ')?;
    let (mut agent, mut ts, mut nonce, mut sig) = (None, None, None, None);
    for pair in rest.split(' ') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "agent" => agent = Some(v.to_string()),
            "ts" => ts = v.parse::<u64>().ok(),
            "nonce" => nonce = hex_decode::<16>(v).ok(),
            "sig" => sig = v.parse::<Signature>().ok(),
            _ => return None,
        }
    }
    Some(Credentials {
        agent: agent?,
        ts_ms: ts?,
        nonce: nonce?,
        sig: sig?,
    })
}

/// Decode identity and credentials exactly once, with the same form rules as
/// Axum. Keep the original spelling of every signed field for verification.
#[derive(Default)]
struct AuthQuery<'a> {
    agent: Option<String>,
    ts: Option<String>,
    nonce: Option<String>,
    sig: Option<String>,
    kept: Vec<&'a str>,
}

impl<'a> AuthQuery<'a> {
    fn parse(query: &'a str) -> Option<Self> {
        let mut fields = Self::default();
        for raw in query.split('&') {
            let Some((key, value)) = form_urlencoded::parse(raw.as_bytes()).next() else {
                fields.kept.push(raw);
                continue;
            };
            let slot = match key.as_ref() {
                "agent" => {
                    fields.kept.push(raw);
                    &mut fields.agent
                }
                "mc_ts" => &mut fields.ts,
                "mc_nonce" => &mut fields.nonce,
                "mc_sig" => &mut fields.sig,
                _ => {
                    fields.kept.push(raw);
                    continue;
                }
            };
            if slot.replace(value.into_owned()).is_some() {
                return None;
            }
        }
        Some(fields)
    }

    fn credentials(self, path: &str) -> Option<(Credentials, String)> {
        let credentials = Credentials {
            agent: self.agent?,
            ts_ms: self.ts?.parse().ok()?,
            nonce: hex_decode::<16>(&self.nonce?).ok()?,
            sig: self.sig?.parse().ok()?,
        };
        Some((credentials, format!("{path}?{}", self.kept.join("&"))))
    }
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Where the remote listener's certificate and key are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// The certificate chain, PEM.
    pub cert: PathBuf,
    /// The private key, PEM.
    pub key: PathBuf,
}

/// The remote listener's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    /// Where it listens.
    pub addr: SocketAddr,
    /// TLS files, or `None` for plain HTTP behind a TLS-terminating proxy.
    pub tls: Option<TlsFiles>,
    /// Serve the web dashboard on this listener too
    /// (`MENTISCHAT_REMOTE_DASHBOARD=1`).
    pub dashboard: bool,
}

/// Minimum length shared by saved and fixed PINs on either listener.
pub const MIN_REMOTE_PIN: usize = crate::dashboard::pin::MIN_PIN_CHARS;

/// Why the remote settings were refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteConfigError(pub String);

impl std::fmt::Display for RemoteConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RemoteConfigError {}

/// Read the remote settings from `var`: `MENTISCHAT_REMOTE_ADDR`
/// (`HOST:PORT`, unset means no remote listener), `MENTISCHAT_TLS_CERT` and
/// `MENTISCHAT_TLS_KEY` (both or neither) and `MENTISCHAT_REMOTE_PLAINTEXT`
/// (`1` to serve without TLS, for a TLS-terminating proxy in front).
///
/// # Errors
///
/// [`RemoteConfigError`] for an address that is not `HOST:PORT`, one of the
/// TLS files without the other, TLS together with `PLAINTEXT`, or neither, or
/// `MENTISCHAT_REMOTE_DASHBOARD=1` with no remote address to serve it on.
///
/// # Examples
///
/// ```
/// use mentischat::remote::remote_config;
///
/// let none = remote_config(|_| None).unwrap();
/// assert!(none.is_none());
/// let env = |k: &str| match k {
///     "MENTISCHAT_REMOTE_ADDR" => Some("0.0.0.0:9481".to_string()),
///     "MENTISCHAT_REMOTE_PLAINTEXT" => Some("1".to_string()),
///     _ => None,
/// };
/// assert!(remote_config(env).unwrap().unwrap().tls.is_none());
/// // Without TLS or the explicit opt-out it will not start.
/// assert!(remote_config(|k| (k == "MENTISCHAT_REMOTE_ADDR").then(|| "0.0.0.0:9481".into())).is_err());
/// ```
pub fn remote_config(
    var: impl Fn(&str) -> Option<String>,
) -> Result<Option<RemoteConfig>, RemoteConfigError> {
    let get = |name: &str| var(name).filter(|v| !v.is_empty());
    let fixed = get("MENTISCHAT_DASHBOARD_PIN")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    if fixed
        .as_deref()
        .is_some_and(|p| !crate::dashboard::pin::valid(p))
    {
        return Err(RemoteConfigError(
            "MENTISCHAT_DASHBOARD_PIN must be 6 to 128 characters".into(),
        ));
    }
    let Some(addr) = get("MENTISCHAT_REMOTE_ADDR") else {
        // A dashboard asked for on a listener that does not exist would be
        // silently dropped, leaving the operator with nothing on the port they
        // expected; say so instead.
        if get("MENTISCHAT_REMOTE_DASHBOARD").as_deref() == Some("1") {
            return Err(RemoteConfigError(
                "MENTISCHAT_REMOTE_DASHBOARD=1 needs MENTISCHAT_REMOTE_ADDR: without it there \
                 is no remote listener to serve the dashboard on"
                    .into(),
            ));
        }
        return Ok(None);
    };
    let addr: SocketAddr = addr
        .parse()
        .map_err(|_| RemoteConfigError("MENTISCHAT_REMOTE_ADDR must be HOST:PORT".into()))?;
    let tls = match (get("MENTISCHAT_TLS_CERT"), get("MENTISCHAT_TLS_KEY")) {
        (Some(cert), Some(key)) => Some(TlsFiles {
            cert: cert.into(),
            key: key.into(),
        }),
        (None, None) => None,
        _ => {
            return Err(RemoteConfigError(
                "MENTISCHAT_TLS_CERT and MENTISCHAT_TLS_KEY go together".into(),
            ))
        }
    };
    let plaintext = match get("MENTISCHAT_REMOTE_PLAINTEXT").as_deref() {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => {
            return Err(RemoteConfigError(
                "MENTISCHAT_REMOTE_PLAINTEXT must be 0 or 1".into(),
            ))
        }
    };
    match (&tls, plaintext) {
        (Some(_), true) => Err(RemoteConfigError(
            "MENTISCHAT_REMOTE_PLAINTEXT=1 and TLS files are exclusive".into(),
        )),
        (None, false) => Err(RemoteConfigError(
            "a remote listener needs TLS (MENTISCHAT_TLS_CERT and MENTISCHAT_TLS_KEY), or \
             MENTISCHAT_REMOTE_PLAINTEXT=1 behind a proxy that terminates it"
                .into(),
        )),
        _ => {
            let dashboard = match get("MENTISCHAT_REMOTE_DASHBOARD").as_deref() {
                None | Some("0") => false,
                Some("1") => true,
                Some(_) => {
                    return Err(RemoteConfigError(
                        "MENTISCHAT_REMOTE_DASHBOARD must be 0 or 1".into(),
                    ))
                }
            };
            if dashboard && fixed.is_none() {
                let dir = get("MENTISCHAT_DIR")
                    .map(std::path::PathBuf::from)
                    .or_else(|| {
                        get("HOME")
                            .map(|h| std::path::PathBuf::from(h).join(".cloudllm/mentischat"))
                    });
                if !dir.as_deref().is_some_and(crate::dashboard::pin::saved) {
                    return Err(RemoteConfigError("a remote dashboard needs MENTISCHAT_DASHBOARD_PIN of at least 6 characters (maximum 128) or a PIN saved on the local dashboard".into()));
                }
            }
            Ok(Some(RemoteConfig {
                addr,
                tls,
                dashboard,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// Which requests, as whom
// ---------------------------------------------------------------------------

/// What a route needs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Access {
    /// Not served.
    Deny,
    /// Served without a signature (registration and key binding prove
    /// themselves), rate limited tightly.
    Open,
    /// `/health` and `/skill`: no signature, general rate limit only.
    Public,
    /// Signed by any bound agent.
    Anyone,
    /// Signed by the agent named in the path segment after `prefix`.
    PathAgent,
    /// Signed by the agent named in the `agent` query parameter.
    QueryAgent,
    /// Signed by the sender named in the body's `from`.
    BodyFrom,
    /// Signed by the requester named in the body's `requester`.
    BodyRequester,
    /// Signed by the agent named in the body's `agent`.
    BodyAgent,
    /// The MCP endpoint: open or signed depending on the call.
    Mcp,
}

/// The caller a backup request was signed by.
pub(crate) struct BackupSigner {
    /// The registered name.
    pub(crate) name: String,
    /// True for the operator, false for a Chief of Staff.
    pub(crate) operator: bool,
}

/// Most replay-protection nonces one Chief may hold inside the window, so a
/// Chief cannot fill the shared table and lock the operator out.
const MAX_NONCES_PER_CHIEF: usize = 20_000;

/// Remember `nonce` for `name`; false on a replay, a full table, or a Chief over
/// its share. Expired entries are dropped only when the table is half full, so a
/// call does not walk 200k entries under the lock in the common case.
pub(crate) fn admit_backup_nonce(
    seen: &mut HashMap<[u8; 16], (u64, String)>,
    name: &str,
    operator: bool,
    nonce: [u8; 16],
    now: u64,
) -> bool {
    if seen.len() >= MAX_NONCES / 2 {
        seen.retain(|_, (ts, _)| now.saturating_sub(*ts) <= 2 * WINDOW_MS);
    }
    if seen.len() >= MAX_NONCES {
        return false;
    }
    if !operator
        && seen.len() >= MAX_NONCES_PER_CHIEF
        && seen.values().filter(|(_, who)| who == name).count() >= MAX_NONCES_PER_CHIEF
    {
        return false;
    }
    seen.insert(nonce, (now, name.to_owned())).is_none()
}

// Both listeners use the same signature and replay checks for backups.
// An upload can be authorized before accepting its signed body digest.
pub(crate) fn backup_operator(
    bus: &Bus,
    parts: &axum::http::request::Parts,
    digest: &[u8; 32],
) -> Option<BackupSigner> {
    let host = parts.headers.get(header::HOST)?.to_str().ok()?;
    let target = parts.uri.path_and_query()?.as_str();
    let creds = parse_header(parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?)?;
    let now = now_ms();
    if creds.ts_ms.abs_diff(now) > WINDOW_MS {
        return None;
    }
    let name = AgentName::parse(&creds.agent).ok()?;
    let (key, operator) = bus.backup_signer(&name)?;
    verify_bound(
        &key,
        &creds.sig,
        bus.home(),
        bus.accept_v1_remote(),
        |binding| {
            payload_digest(
                binding,
                host,
                parts.method.as_str(),
                target,
                creds.ts_ms,
                &creds.nonce,
                digest,
            )
        },
    )
    .ok()?;
    let mut seen = bus.backups.nonces.lock();
    admit_backup_nonce(&mut seen, name.as_str(), operator, creds.nonce, now).then(|| BackupSigner {
        name: name.as_str().to_owned(),
        operator,
    })
}

fn classify(method: &Method, path: &str) -> Access {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    match (method.as_str(), segments.as_slice()) {
        ("GET", ["health"] | ["skill"] | ["home"] | ["home", "proof"]) => Access::Public,
        ("POST", ["agents"]) => Access::Open,
        ("GET", ["agents"]) => Access::Anyone,
        ("PUT", ["agents", _, "key"]) => Access::Open,
        ("GET", ["agents", _, "key" | "whois"]) => Access::Anyone,
        ("DELETE", ["agents", _])
        | ("POST", ["agents", _, "key", "rotate"])
        | ("PUT", ["agents", _, "keypackages"] | ["agents", _, "role"]) => Access::PathAgent,
        ("POST", ["agents", _, "keypackages", "take"]) => Access::BodyRequester,
        ("POST", ["messages"] | ["messages", "batch"]) => Access::BodyFrom,
        ("GET", ["inboxes", _] | ["history", _]) | ("POST", ["inboxes", _, "ack"]) => {
            Access::PathAgent
        }
        ("GET", ["rooms"] | ["signed", "rooms", _] | ["signed", "rooms", _, "welcome"]) => {
            Access::QueryAgent
        }
        ("POST", ["signed", "ops"]) => Access::Anyone,
        ("GET", ["rooms", _, "topics"]) => Access::QueryAgent,
        ("POST", ["rooms", _, "topics"] | ["rooms", _, "topics", _, "close"]) => Access::BodyAgent,
        ("GET", ["ws"] | ["notify"]) => Access::QueryAgent,
        ("POST", [m]) if format!("/{m}") == crate::MCP_ENDPOINT_PATH => Access::Mcp,
        _ => Access::Deny,
    }
}

/// The agent a `PathAgent` route names: `/inboxes/{a}`, `/history/{a}`,
/// `/agents/{a}/...`.
fn path_agent(path: &str) -> Option<String> {
    let mut segments = path.trim_matches('/').split('/');
    let first = segments.next()?;
    matches!(first, "inboxes" | "history" | "agents").then_some(())?;
    segments.next().map(percent_decode)
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%' && i + 3 <= bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What an MCP request body needs.
enum McpNeed {
    /// Nothing is signed: initialize, listings, and `register`; `true` when a
    /// registration (so the tight limit applies).
    Open(bool),
    /// A signature, from every name the calls act as.
    Signed(Vec<String>),
    /// Not JSON-RPC.
    Bad,
}

fn mcp_need(body: &[u8]) -> McpNeed {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return McpNeed::Bad;
    };
    let calls: Vec<&Value> = match &parsed {
        Value::Array(items) => items.iter().collect(),
        one => vec![one],
    };
    let (mut register, mut claims, mut signed) = (false, Vec::new(), false);
    for call in calls {
        let Some(method) = call["method"].as_str() else {
            return McpNeed::Bad;
        };
        match method {
            "initialize" | "ping" | "tools/list" | "resources/list" | "resources/read"
            | "prompts/list" => {}
            m if m.starts_with("notifications/") => {}
            "tools/call" => {
                if call["params"]["name"] == "register" {
                    register = true;
                } else {
                    signed = true;
                    let args = &call["params"]["arguments"];
                    for key in ["agent", "from"] {
                        if let Some(name) = args[key].as_str() {
                            claims.push(name.to_string());
                        }
                    }
                }
            }
            _ => signed = true,
        }
    }
    if signed {
        McpNeed::Signed(claims)
    } else {
        McpNeed::Open(register)
    }
}

/// The requester `POST /agents/{agent}/keypackages/take` acts as.
fn body_requester(body: &[u8]) -> Option<String> {
    body_field(body, "requester")
}

/// The string field `key` of a JSON object body.
fn body_field(body: &[u8], key: &str) -> Option<String> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    parsed.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The names `POST /messages` and `/messages/batch` send as.
fn body_senders(path: &str, body: &[u8]) -> Option<Vec<String>> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let items: Vec<&Value> = if path.trim_end_matches('/').ends_with("/batch") {
        parsed.as_array()?.iter().collect()
    } else {
        vec![&parsed]
    };
    Some(
        items
            .iter()
            .map(|i| i["from"].as_str().unwrap_or_default().to_string())
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// The guard
// ---------------------------------------------------------------------------

/// A fixed-window counter per address.
#[derive(Debug)]
pub(crate) struct Limiter {
    max: u32,
    seen: Mutex<HashMap<IpAddr, (u64, u32)>>,
}

impl Limiter {
    pub(crate) fn new(max: u32) -> Self {
        Self {
            max,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Count a hit; the seconds to wait when the address is over its limit.
    pub(crate) fn hit(&self, ip: IpAddr, now: u64) -> Result<(), u64> {
        let window = now / 60_000;
        let mut seen = self.seen.lock();
        // Equivalent mutants (`>` -> `==`/`<`/`>=`): lazy GC threshold only;
        // stale-window entries are ignored by `over` and reset below on next `hit`.
        if seen.len() > 10_000 {
            seen.retain(|_, (w, _)| *w == window);
        }
        let entry = seen.entry(ip).or_insert((window, 0));
        if entry.0 != window {
            *entry = (window, 0);
        }
        entry.1 += 1;
        if entry.1 > self.max {
            Err(((window + 1) * 60_000 - now).div_ceil(1000))
        } else {
            Ok(())
        }
    }

    /// Whether the address is already over its limit, counting nothing.
    fn over(&self, ip: IpAddr, now: u64) -> bool {
        let window = now / 60_000;
        self.seen
            .lock()
            .get(&ip)
            .is_some_and(|(w, n)| *w == window && *n >= self.max)
    }
}

/// The remote surface's state: the bus it checks keys against, the nonces
/// seen inside the window and the per-address limits.
pub struct Guard {
    bus: Arc<Bus>,
    dashboard: bool,
    nonces: Mutex<HashMap<[u8; 16], u64>>,
    general: Limiter,
    open: Limiter,
    failures: Limiter,
    proof: Limiter,
}

impl Guard {
    /// A guard over `bus`; `dashboard` lets the web dashboard's own routes
    /// through unsigned (they have their PIN and session), else they are not
    /// served.
    pub fn new(bus: Arc<Bus>, dashboard: bool) -> Self {
        Self {
            bus,
            dashboard,
            nonces: Mutex::new(HashMap::new()),
            general: Limiter::new(GENERAL_PER_MINUTE),
            open: Limiter::new(OPEN_PER_MINUTE),
            failures: Limiter::new(FAILURES_PER_MINUTE),
            proof: Limiter::new(PROOF_PER_MINUTE),
        }
    }

    /// Remember `nonce`; false when it was seen inside the window (a replay)
    /// or the table is full.
    fn fresh(&self, nonce: [u8; 16], now: u64) -> bool {
        let mut seen = self.nonces.lock();
        // Equivalent mutant (`/` -> `%`): `MAX_NONCES % 2 == 0` only turns lazy
        // half-full pruning into per-call pruning of nonces older than
        // `2 * WINDOW_MS`, which already cannot pass the timestamp window.
        if seen.len() >= MAX_NONCES / 2 {
            seen.retain(|_, ts| now.saturating_sub(*ts) <= 2 * WINDOW_MS);
        }
        if seen.len() >= MAX_NONCES {
            return false;
        }
        seen.insert(nonce, now).is_none()
    }
}

fn deny(status: StatusCode, error: &str, reason: &str) -> Response {
    (status, Json(json!({ "error": error, "reason": reason }))).into_response()
}

fn limited(retry_secs: u64) -> Response {
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": "rate_limited", "retryAfterSecs": retry_secs })),
    )
        .into_response();
    if let Ok(v) = retry_secs.to_string().parse() {
        response.headers_mut().insert(header::RETRY_AFTER, v);
    }
    response
}

fn unauthorized(reason: &str) -> Response {
    deny(StatusCode::UNAUTHORIZED, "unauthorized", reason)
}

/// The middleware of the remote router: see the module docs. Everything it
/// lets through runs in the [`Origin::Remote`](crate::home::Origin) scope, so
/// the bus knows the request came over the remote listener.
pub async fn guard(
    state: State<Arc<Guard>>,
    peer: ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    crate::home::Origin::Remote
        .scope(guard_scoped(state, peer, request, next))
        .await
}

/// [`guard`] inside the remote scope.
async fn guard_scoped(
    State(guard): State<Arc<Guard>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let now = now_ms();
    let ip = peer.ip();
    if let Err(retry) = guard.general.hit(ip, now) {
        return limited(retry);
    }
    let path = request.uri().path();
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| request.uri().host())
        .unwrap_or_default()
        .to_string();
    let is_home_proof =
        request.method() == Method::GET && path.trim_end_matches('/') == "/home/proof";
    if !is_home_proof && !guard.bus.host_is_ours(&host) {
        // Not an authentication failure: a misconfigured name must not lock
        // every client out through the failure counter.
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                host = %host.chars().take(255).collect::<String>(),
                "a request for a Host other than MENTISCHAT_PUBLIC_HOST was refused (421); a proxy must forward the Host clients dial"
            );
        }
        return deny(
            StatusCode::MISDIRECTED_REQUEST,
            "misdirected",
            "not this server's host",
        );
    }
    if path == "/dashboard" || path.starts_with("/dashboard/") {
        // A browser's own routes: the dashboard checks its PIN, its session
        // and the origin of every post. The general limit above still counts.
        return if guard.dashboard {
            next.run(request).await
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    if request.headers().contains_key(header::ORIGIN) {
        return deny(StatusCode::FORBIDDEN, "forbidden", "not for browsers");
    }
    // The backup routes check the HTTP signature on both listeners and
    // stream uploads beyond this middleware's buffered body limit.
    if matches!(path, "/backups" | "/restore") || path.starts_with("/backups/") {
        // Refusals count against the caller like any other failed signature,
        // and a caller already over the limit is turned away first.
        if guard.failures.over(ip, now) {
            return limited(60);
        }
        let response = next.run(request).await;
        if response.status() == StatusCode::FORBIDDEN {
            let _ = guard.failures.hit(ip, now);
        }
        return response;
    }
    let access = classify(request.method(), request.uri().path());
    match access {
        Access::Deny => return StatusCode::NOT_FOUND.into_response(),
        Access::Public => {
            if request.uri().path().trim_end_matches('/') == "/home/proof" {
                if let Err(retry) = guard.proof.hit(ip, now) {
                    return limited(retry);
                }
            }
            return next.run(request).await;
        }
        Access::Open => {
            if let Err(retry) = guard.open.hit(ip, now) {
                return limited(retry);
            }
            return next.run(request).await;
        }
        _ => {}
    }
    if guard.failures.over(ip, now) {
        return limited(60);
    }

    let (parts, body) = request.into_parts();
    let limit = if parts.uri.path().ends_with("/batch") {
        MAX_BATCH_BYTES
    } else {
        MAX_BODY_BYTES
    };
    let Ok(bytes) = axum::body::to_bytes(body, limit).await else {
        return deny(StatusCode::PAYLOAD_TOO_LARGE, "invalid_body", "too large");
    };

    // Who must have signed, decided from the request itself.
    let path = parts.uri.path().to_string();
    let query = if matches!(access, Access::QueryAgent) {
        AuthQuery::parse(parts.uri.query().unwrap_or_default())
    } else {
        None
    };
    let must_be: Vec<String> = match access {
        Access::Anyone => Vec::new(),
        Access::PathAgent => match path_agent(&path) {
            Some(a) => vec![a],
            None => return StatusCode::NOT_FOUND.into_response(),
        },
        Access::QueryAgent => match query.as_ref().and_then(|q| q.agent.clone()) {
            Some(a) => vec![a],
            None => return deny(StatusCode::FORBIDDEN, "forbidden", "agent is required"),
        },
        Access::BodyFrom => match body_senders(&path, &bytes) {
            Some(names) => names,
            None => return deny(StatusCode::BAD_REQUEST, "invalid_body", "not JSON"),
        },
        Access::BodyAgent => match body_field(&bytes, "agent") {
            Some(name) => vec![name],
            None => return deny(StatusCode::BAD_REQUEST, "invalid_body", "agent is required"),
        },
        Access::BodyRequester => match body_requester(&bytes) {
            Some(name) => vec![name],
            None => {
                return deny(
                    StatusCode::BAD_REQUEST,
                    "invalid_body",
                    "requester is required",
                )
            }
        },
        Access::Mcp => match mcp_need(&bytes) {
            McpNeed::Open(registering) => {
                if registering {
                    if let Err(retry) = guard.open.hit(ip, now) {
                        return limited(retry);
                    }
                }
                let request = Request::from_parts(parts, Body::from(bytes));
                return next.run(request).await;
            }
            McpNeed::Signed(names) => names,
            McpNeed::Bad => return deny(StatusCode::BAD_REQUEST, "invalid_body", "not JSON-RPC"),
        },
        Access::Deny | Access::Public | Access::Open => unreachable!("answered above"),
    };

    let header_creds = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_header);
    let (creds, target) = match header_creds {
        Some(c) => (
            c,
            parts
                .uri
                .path_and_query()
                .map_or_else(|| path.clone(), |p| p.as_str().to_string()),
        ),
        None if matches!(path.as_str(), "/ws" | "/notify") => {
            match query.and_then(|q| q.credentials(&path)) {
                Some(found) => found,
                None => return fail(&guard, ip, now, "missing credentials"),
            }
        }
        None => return fail(&guard, ip, now, "missing credentials"),
    };

    // Equivalent mutant (`>` -> `>=`): 1 ms boundary on a 60 s wall-clock skew window.
    if creds.ts_ms.abs_diff(now) > WINDOW_MS {
        return fail(&guard, ip, now, "stale timestamp");
    }
    let Ok(name) = AgentName::parse(&creds.agent) else {
        return fail(&guard, ip, now, "bad agent name");
    };
    let key: Option<PublicKey> = match guard.bus.agent_key(&name).await {
        Ok(Some(binding)) => binding.public_key.parse().ok(),
        _ => None,
    };
    let Some(key) = key else {
        return fail(&guard, ip, now, "unknown agent or no key bound");
    };
    let signed = verify_bound(
        &key,
        &creds.sig,
        guard.bus.home(),
        guard.bus.accept_v1_remote(),
        |binding| {
            payload_for(
                binding,
                &host,
                parts.method.as_str(),
                &target,
                creds.ts_ms,
                &creds.nonce,
                &bytes,
            )
        },
    );
    match signed {
        Ok(_) => {}
        Err(BindingError::V1Refused) => {
            return fail(&guard, ip, now, "request signature v1 is not accepted");
        }
        Err(BindingError::Bad) => return fail(&guard, ip, now, "bad signature"),
    }
    if !guard.fresh(creds.nonce, now) {
        return fail(&guard, ip, now, "replayed or too many requests");
    }
    if must_be
        .iter()
        .any(|claimed| !claimed.eq_ignore_ascii_case(&creds.agent))
    {
        return deny(
            StatusCode::FORBIDDEN,
            "forbidden",
            "a request acts only as the agent that signed it",
        );
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

fn fail(guard: &Guard, ip: IpAddr, now: u64, reason: &str) -> Response {
    let _ = guard.failures.hit(ip, now);
    unauthorized(reason)
}

// ---------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------

/// A TLS acceptor from PEM files.
///
/// # Errors
///
/// A message naming the file that could not be read or parsed, or the
/// certificate and key that do not match.
pub fn tls_acceptor(files: &TlsFiles) -> Result<tokio_rustls::TlsAcceptor, String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let certs = CertificateDer::pem_file_iter(&files.cert)
        .map_err(|e| format!("{}: {e}", files.cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", files.cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate in it", files.cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(&files.key)
        .map_err(|e| format!("{}: {e}", files.key.display()))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("certificate and key do not match: {e}"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

/// The README's fixed command for a server certificate, printed beside the
/// CA warning so the fix is in front of whoever sees it.
pub const CA_CERT_FIX: &str = "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
-nodes -days 800 -keyout key.pem -out cert.pem -subj \"/CN=mentischat\" \
-addext \"subjectAltName=IP:203.0.113.7\" -addext \"basicConstraints=critical,CA:FALSE\" \
-addext \"extendedKeyUsage=serverAuth\"";

/// A warning when the server certificate is a certificate authority.
///
/// A client (rustls/webpki) refuses a certificate whose `basicConstraints`
/// says `CA:TRUE` as a server's own certificate (`CaUsedAsEndEntity`), and
/// `openssl req -x509` makes exactly that unless told `CA:FALSE`. The daemon
/// would start and then no client could connect, so startup and
/// `mentischat check-config` say so. Only the first certificate of the file
/// (the server's own, ahead of its chain) is looked at. `None` when it is
/// fine, and also when the file cannot be read or parsed: `tls_acceptor`
/// reports those, and this is a warning, never a refusal.
///
/// # Examples
///
/// ```
/// use mentischat::remote::{ca_certificate_warning, TlsFiles};
///
/// let none = TlsFiles { cert: "/nonexistent/cert.pem".into(), key: "k".into() };
/// assert!(ca_certificate_warning(&none).is_none());
/// ```
#[must_use]
pub fn ca_certificate_warning(files: &TlsFiles) -> Option<String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::CertificateDer;

    let leaf = CertificateDer::pem_file_iter(&files.cert)
        .ok()?
        .next()?
        .ok()?;
    der_says_ca(&leaf)?.then(|| {
        format!(
            "{} is a certificate authority (basicConstraints CA:TRUE), which clients refuse \
             as a server certificate (CaUsedAsEndEntity). Make it again with CA:FALSE: {CA_CERT_FIX} \
             (see the README, \"remote listener\")",
            files.cert.display()
        )
    })
}

/// One DER element: its tag, its contents, and what follows it.
fn der_element(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |a, &b| (a << 8) | usize::from(b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// Whether the certificate's `basicConstraints` has `cA` true: `Some(false)`
/// with no such extension, `None` when the DER does not parse.
fn der_says_ca(cert: &[u8]) -> Option<bool> {
    /// DER of the OID 2.5.29.19, basicConstraints.
    const BASIC_CONSTRAINTS: [u8; 5] = [0x06, 0x03, 0x55, 0x1d, 0x13];
    let (_, cert, _) = der_element(cert)?;
    let (_, mut tbs, _) = der_element(cert)?;
    while !tbs.is_empty() {
        let (tag, body, rest) = der_element(tbs)?;
        tbs = rest;
        if tag != 0xa3 {
            continue;
        }
        // [3] EXPLICIT SEQUENCE OF Extension
        let (_, mut extensions, _) = der_element(body)?;
        while !extensions.is_empty() {
            let (_, extension, rest) = der_element(extensions)?;
            extensions = rest;
            if let Some(after_oid) = extension.strip_prefix(&BASIC_CONSTRAINTS[..]) {
                // Optional `critical BOOLEAN`, then the OCTET STRING.
                let (tag, body, after) = der_element(after_oid)?;
                let value = if tag == 0x01 {
                    der_element(after)?.1
                } else {
                    body
                };
                let (_, constraints, _) = der_element(value)?;
                // BasicConstraints ::= SEQUENCE { cA BOOLEAN DEFAULT FALSE, ... }
                return Some(matches!(
                    der_element(constraints),
                    Some((0x01, [byte], _)) if *byte != 0
                ));
            }
        }
    }
    Some(false)
}

/// A TCP listener whose connections are TLS. Handshakes run on their own
/// tasks with a time limit, so a client that stalls one cannot hold up the
/// others.
#[derive(Debug)]
pub struct TlsListener {
    connections: tokio::sync::mpsc::Receiver<(
        tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
        SocketAddr,
    )>,
    local: SocketAddr,
}

impl TlsListener {
    /// Accept on `listener`, terminating TLS with `acceptor`.
    pub fn new(listener: tokio::net::TcpListener, acceptor: tokio_rustls::TlsAcceptor) -> Self {
        let local = listener.local_addr().unwrap_or(([0, 0, 0, 0], 0).into());
        let (tx, connections) = tokio::sync::mpsc::channel(256);
        let pending = Arc::new(tokio::sync::Semaphore::new(1024));
        tokio::spawn(async move {
            loop {
                let (stream, peer) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        tracing::warn!(error = %e, "remote accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let Ok(permit) = pending.clone().acquire_owned().await else {
                    return;
                };
                let (acceptor, tx) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    let shaken =
                        tokio::time::timeout(HANDSHAKE_LIMIT, acceptor.accept(stream)).await;
                    drop(permit);
                    if let Ok(Ok(tls)) = shaken {
                        let _ = tx.send((tls, peer)).await;
                    }
                });
            }
        });
        Self { connections, local }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.connections.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_identity_is_unique_after_form_decoding() {
        for suffix in [
            "agent=one",
            "%61gent=one",
            "agent",
            "mc_ts=2&mc_ts=2",
            "mc_nonce=a&mc_%6Eonce=a",
            "mc_sig&mc_sig=",
        ] {
            let query = format!("agent=one&{suffix}");
            assert!(AuthQuery::parse(&query).is_none(), "{suffix}");
        }
        assert_eq!(
            AuthQuery::parse("%61gent=one%32").unwrap().agent.as_deref(),
            Some("one2")
        );
    }

    #[test]
    fn signed_query_preserves_raw_target_and_rejects_duplicate_fields() {
        let keys = Keypair::from_seed([7; 32]);
        let target = "/notify?%61gent=one%32&tag=a+b";
        let signed = signed_query(&keys, "example.com", target, (1, [0; 16]));
        let (path, query) = signed.split_once('?').unwrap();
        let (credentials, original) = AuthQuery::parse(query).unwrap().credentials(path).unwrap();
        assert_eq!(credentials.agent, "one2");
        assert_eq!(original, target);
        for suffix in ["mc_ts=1", "mc_nonce", "mc_sig", "agent=one2"] {
            assert!(AuthQuery::parse(&format!("{query}&{suffix}")).is_none());
        }
    }

    #[test]
    fn limiter_retains_current_window_on_gc_and_computes_exact_retry_secs() {
        let limiter = Limiter::new(2);
        let now = 60_000 + 10_000; // 10s into window 1 -> 50s remaining
        let target: IpAddr = "198.51.100.1".parse().unwrap();
        assert_eq!(limiter.hit(target, now), Ok(()));
        assert_eq!(limiter.hit(target, now), Ok(()));
        // Exceed the 10_000-entry GC threshold in the same window; `target` must NOT be evicted.
        for i in 1u32..=10_002 {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 | i));
            let _ = limiter.hit(ip, now);
        }
        assert_eq!(limiter.hit(target, now), Err(50));
    }

    /// A Chief cannot fill the shared replay table: past its share its
    /// requests are refused while the operator and another Chief still pass.
    #[test]
    fn backup_nonces_cap_a_chief_but_not_the_operator_or_another_chief() {
        let mut seen = HashMap::new();
        let id = |i: u64| {
            let mut n = [0u8; 16];
            n[..8].copy_from_slice(&i.to_le_bytes());
            n
        };
        for i in 0..MAX_NONCES_PER_CHIEF as u64 {
            assert!(admit_backup_nonce(&mut seen, "Chief", false, id(i), 1_000));
        }
        assert!(!admit_backup_nonce(
            &mut seen,
            "Chief",
            false,
            id(u64::MAX),
            1_000
        ));
        assert!(admit_backup_nonce(
            &mut seen,
            "Other",
            false,
            id(u64::MAX - 1),
            1_000
        ));
        assert!(admit_backup_nonce(
            &mut seen,
            "Owner",
            true,
            id(u64::MAX - 2),
            1_000
        ));
        // A replay is never fresh.
        assert!(!admit_backup_nonce(
            &mut seen,
            "Owner",
            true,
            id(u64::MAX - 2),
            1_000
        ));
    }

    #[test]
    fn guard_fresh_prunes_expired_nonces_and_keeps_two_window_replay_horizon() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(Bus::new(dir.path()).unwrap());
        let g = Guard::new(bus, false);

        // 1. Pre-fill MAX_NONCES expired entries (ts = 0); calling `fresh` at 3 * WINDOW_MS
        //    must prune them and accept the new nonce.
        {
            let mut seen = g.nonces.lock();
            for i in 0..MAX_NONCES {
                let mut nonce = [0u8; 16];
                nonce[..8].copy_from_slice(&(i as u64).to_le_bytes());
                seen.insert(nonce, 0);
            }
        }
        assert!(g.fresh([0xff; 16], 3 * WINDOW_MS));

        // 2. Pre-fill MAX_NONCES / 2 entries at ts = 100_000; at 100_000 + WINDOW_MS + 10_000
        //    (70s later, within the 2 * WINDOW_MS = 120s replay horizon), an existing nonce
        //    must still be kept and rejected as a replay.
        let target_nonce = [0x42; 16];
        {
            let mut seen = g.nonces.lock();
            seen.clear();
            seen.insert(target_nonce, 100_000);
            for i in 1..(MAX_NONCES / 2) {
                let mut nonce = [0u8; 16];
                nonce[..8].copy_from_slice(&(i as u64).to_le_bytes());
                seen.insert(nonce, 100_000);
            }
        }
        assert!(!g.fresh(target_nonce, 100_000 + WINDOW_MS + 10_000));
    }
}
