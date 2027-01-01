//! Runtime configuration registry for all daemon `MENTISCHAT_*` environment
//! variables.
//!
//! Both the terminal view and the web dashboard read and update configuration
//! through [`RuntimeConfig`], keeping one source of truth for variable names,
//! defaults, validation, live application, and restart staging.
//!
//! Variables fall into two modes ([`ApplyMode`]):
//!
//! - [`ApplyMode::Live`]: applied immediately to the running daemon without a
//!   restart (`MENTISCHAT_OBSERVE`, `MENTISCHAT_READ_TTL`,
//!   `MENTISCHAT_AGENT_TTL`, `MENTISCHAT_NAME_HOLD`, `MENTISCHAT_PERSIST`).
//! - [`ApplyMode::Restart`]: staged for the next process start; modifying one
//!   marks [`RuntimeConfig::needs_restart`] until the daemon restarts or the
//!   value is returned to its boot setting.
//!
//! Secret values (`MENTISCHAT_DASHBOARD_PIN`) are never exposed in plaintext
//! through [`EnvEntry`] snapshots, `Debug` output, or log lines.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::bus::{parse_duration, Bus, Retention, TrafficLog};
use crate::dashboard::pin::{MAX_PIN_CHARS, MIN_PIN_CHARS};
use crate::dashboard::DashboardConfig;
use crate::gateway_link::GatewayLink;
use crate::names::AgentName;
use crate::remote::remote_config;
use crate::{listen_addr, BIND_ADDR};

/// Masked display string shown whenever a secret variable is set.
pub const REDACTED_DISPLAY: &str = "••••••••";

/// Whether changing an environment variable takes effect immediately or only
/// after the daemon restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyMode {
    /// Applied immediately to the running daemon.
    Live,
    /// Staged in memory until the daemon restarts.
    Restart,
}

/// Error returned when parsing an [`ApplyMode`] from a string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseApplyModeError(pub String);

impl fmt::Display for ParseApplyModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown apply mode {:?} (expected 'live' or 'restart')",
            self.0
        )
    }
}

impl std::error::Error for ParseApplyModeError {}

impl fmt::Display for ApplyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live => f.write_str("live"),
            Self::Restart => f.write_str("restart"),
        }
    }
}

impl FromStr for ApplyMode {
    type Err = ParseApplyModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "live" => Ok(Self::Live),
            "restart" => Ok(Self::Restart),
            other => Err(ParseApplyModeError(other.to_owned())),
        }
    }
}

/// Input shape of an environment variable, used by UI controls to pick an
/// editor or toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    /// `"0"`, `"1"`, or unset (default).
    Bool,
    /// Traffic logging mode: unset (default), `"0"`, or `"1"`.
    Observe,
    /// Positive duration: whole seconds or `<n>s`/`m`/`h`/`d`.
    Duration,
    /// TCP port `0..=65535`.
    Port,
    /// `HOST:PORT` socket address.
    SocketAddr,
    /// Filesystem path.
    Path,
    /// Valid MentisChat agent name.
    AgentName,
    /// Free text.
    Text,
    /// Sensitive value masked in UI and logs.
    Secret,
}

/// Error returned when parsing a [`ValueKind`] from a string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseValueKindError(pub String);

impl fmt::Display for ParseValueKindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown value kind {:?}", self.0)
    }
}

impl std::error::Error for ParseValueKindError {}

impl fmt::Display for ValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bool => "bool",
            Self::Observe => "observe",
            Self::Duration => "duration",
            Self::Port => "port",
            Self::SocketAddr => "socket_addr",
            Self::Path => "path",
            Self::AgentName => "agent_name",
            Self::Text => "text",
            Self::Secret => "secret",
        })
    }
}

impl FromStr for ValueKind {
    type Err = ParseValueKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "bool" => Ok(Self::Bool),
            "observe" => Ok(Self::Observe),
            "duration" => Ok(Self::Duration),
            "port" => Ok(Self::Port),
            "socket_addr" => Ok(Self::SocketAddr),
            "path" => Ok(Self::Path),
            "agent_name" => Ok(Self::AgentName),
            "text" => Ok(Self::Text),
            "secret" => Ok(Self::Secret),
            other => Err(ParseValueKindError(other.to_owned())),
        }
    }
}

/// Every daemon `MENTISCHAT_*` environment variable.
///
/// Ordered with [`ApplyMode::Live`] variables first, followed by
/// [`ApplyMode::Restart`] variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EnvKey {
    /// Traffic logging verbosity (`0`, `1`, or unset).
    #[serde(rename = "MENTISCHAT_OBSERVE")]
    Observe,
    /// How long read mail is retained (`24h` default).
    #[serde(rename = "MENTISCHAT_READ_TTL")]
    ReadTtl,
    /// How long idle agents stay on the roster (`24h` default).
    #[serde(rename = "MENTISCHAT_AGENT_TTL")]
    AgentTtl,
    /// How long a released name is held (`10m` default).
    #[serde(rename = "MENTISCHAT_NAME_HOLD")]
    NameHold,
    /// Persist rooms, agents, retained mail and statistics across restarts
    /// (`0` or `1`).
    ///
    /// On by default: state lives in `mentischat.db` (SQLite) in the data
    /// directory and survives a restart. `0` runs ephemeral: nothing is
    /// written to disk, a database left by an earlier persisted run is
    /// deleted at startup, and mail and agents are cleared at shutdown. The
    /// startup choice comes from the boot value; changing it while running
    /// only decides whether shutdown keeps or wipes the state.
    #[serde(rename = "MENTISCHAT_PERSIST")]
    Persist,
    /// Loopback listen port (`9480` default).
    #[serde(rename = "MENTISCHAT_LISTEN_PORT")]
    ListenPort,
    /// Data directory (`~/.cloudllm/mentischat` default).
    #[serde(rename = "MENTISCHAT_DIR")]
    Dir,
    /// Local Unix socket for agents on this machine (see [`crate::local`]):
    /// unset for `mentischat-<port>.sock` in the data directory, `0` or `off`
    /// for none, else its path.
    #[serde(rename = "MENTISCHAT_SOCKET")]
    Socket,
    /// Shared ring size in MiB (see [`crate::ring`]), `0` for none; 64 by
    /// default.
    #[serde(rename = "MENTISCHAT_RING_MB")]
    RingMb,
    /// Plain log mode instead of interactive terminal view (`0` or `1`).
    #[serde(rename = "MENTISCHAT_PLAIN")]
    Plain,
    /// Accept unsigned sends and rooms (`0` or `1`, local dev only).
    #[serde(rename = "MENTISCHAT_UNSIGNED")]
    Unsigned,
    /// Dashboard operator agent name (`Operator` default).
    #[serde(rename = "MENTISCHAT_OPERATOR")]
    Operator,
    /// Fixed dashboard PIN (6 to 128 characters).
    #[serde(rename = "MENTISCHAT_DASHBOARD_PIN")]
    DashboardPin,
    /// Remote listener bind address (`HOST:PORT`).
    #[serde(rename = "MENTISCHAT_REMOTE_ADDR")]
    RemoteAddr,
    /// Remote listener TLS certificate PEM path.
    #[serde(rename = "MENTISCHAT_TLS_CERT")]
    TlsCert,
    /// Remote listener TLS private key PEM path.
    #[serde(rename = "MENTISCHAT_TLS_KEY")]
    TlsKey,
    /// Serve remote listener without TLS behind a TLS proxy (`0` or `1`).
    #[serde(rename = "MENTISCHAT_REMOTE_PLAINTEXT")]
    RemotePlaintext,
    /// Also serve the web dashboard on the remote listener (`0` or `1`).
    #[serde(rename = "MENTISCHAT_REMOTE_DASHBOARD")]
    RemoteDashboard,
    /// Accept v1 signed payloads over the remote listener (`0` or `1`, default `1`).
    #[serde(rename = "MENTISCHAT_ACCEPT_V1_REMOTE")]
    AcceptV1Remote,
    /// The `host[:port]` clients dial the remote listener at.
    #[serde(rename = "MENTISCHAT_PUBLIC_HOST")]
    PublicHost,
    /// Durable direct-mail journal so mail survives a crash (`0` or `1`).
    #[serde(rename = "MENTISCHAT_JOURNAL")]
    Journal,
    /// Journal ops per commit (a positive number, default 256).
    #[serde(rename = "MENTISCHAT_JOURNAL_BATCH")]
    JournalBatch,
    /// Journal flush interval in milliseconds (default 50).
    #[serde(rename = "MENTISCHAT_JOURNAL_FLUSH_MS")]
    JournalFlushMs,
    /// Journal commit durability: `off`, `normal` (default) or `full`.
    #[serde(rename = "MENTISCHAT_JOURNAL_SYNC")]
    JournalSync,
    /// HTTP gateway bind address (`HOST:PORT`, loopback only).
    #[serde(rename = "MENTISCHAT_GATEWAY_ADDR")]
    GatewayAddr,
    /// Cloudflare Access team name that guards the HTTP gateway.
    #[serde(rename = "MENTISCHAT_ACCESS_TEAM")]
    AccessTeam,
    /// AUD tag of the Cloudflare Access app that guards the HTTP gateway.
    #[serde(rename = "MENTISCHAT_ACCESS_AUD")]
    AccessAud,
}

/// Error returned when parsing an [`EnvKey`] from a string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseEnvKeyError(pub String);

impl fmt::Display for ParseEnvKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown environment variable {:?}", self.0)
    }
}

impl std::error::Error for ParseEnvKeyError {}

impl EnvKey {
    /// Every daemon environment variable in display order (live first, then
    /// restart-required).
    pub const ALL: &'static [Self] = &[
        Self::Observe,
        Self::ReadTtl,
        Self::AgentTtl,
        Self::NameHold,
        Self::Persist,
        Self::ListenPort,
        Self::Dir,
        Self::Plain,
        Self::Unsigned,
        Self::Operator,
        Self::DashboardPin,
        Self::RemoteAddr,
        Self::TlsCert,
        Self::TlsKey,
        Self::RemotePlaintext,
        Self::RemoteDashboard,
        Self::AcceptV1Remote,
        Self::PublicHost,
        Self::Journal,
        Self::JournalBatch,
        Self::JournalFlushMs,
        Self::JournalSync,
        Self::GatewayAddr,
        Self::AccessTeam,
        Self::AccessAud,
        Self::Socket,
        Self::RingMb,
    ];

    /// The exact environment variable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "MENTISCHAT_OBSERVE",
            Self::ReadTtl => "MENTISCHAT_READ_TTL",
            Self::AgentTtl => "MENTISCHAT_AGENT_TTL",
            Self::NameHold => "MENTISCHAT_NAME_HOLD",
            Self::Persist => "MENTISCHAT_PERSIST",
            Self::ListenPort => "MENTISCHAT_LISTEN_PORT",
            Self::Dir => "MENTISCHAT_DIR",
            Self::Socket => crate::local::SOCKET_VAR,
            Self::RingMb => crate::local::RING_VAR,
            Self::Plain => "MENTISCHAT_PLAIN",
            Self::Unsigned => "MENTISCHAT_UNSIGNED",
            Self::Operator => "MENTISCHAT_OPERATOR",
            Self::DashboardPin => "MENTISCHAT_DASHBOARD_PIN",
            Self::RemoteAddr => "MENTISCHAT_REMOTE_ADDR",
            Self::TlsCert => "MENTISCHAT_TLS_CERT",
            Self::TlsKey => "MENTISCHAT_TLS_KEY",
            Self::RemotePlaintext => "MENTISCHAT_REMOTE_PLAINTEXT",
            Self::RemoteDashboard => "MENTISCHAT_REMOTE_DASHBOARD",
            Self::AcceptV1Remote => "MENTISCHAT_ACCEPT_V1_REMOTE",
            Self::PublicHost => "MENTISCHAT_PUBLIC_HOST",
            Self::Journal => "MENTISCHAT_JOURNAL",
            Self::JournalBatch => "MENTISCHAT_JOURNAL_BATCH",
            Self::JournalFlushMs => "MENTISCHAT_JOURNAL_FLUSH_MS",
            Self::JournalSync => "MENTISCHAT_JOURNAL_SYNC",
            Self::GatewayAddr => crate::GATEWAY_ADDR_VAR,
            Self::AccessTeam => crate::ACCESS_TEAM_VAR,
            Self::AccessAud => crate::ACCESS_AUD_VAR,
        }
    }

    /// Whether updating this variable takes effect live or requires a restart.
    pub const fn apply_mode(self) -> ApplyMode {
        match self {
            Self::Observe | Self::ReadTtl | Self::AgentTtl | Self::NameHold | Self::Persist => {
                ApplyMode::Live
            }
            Self::ListenPort
            | Self::Dir
            | Self::Socket
            | Self::RingMb
            | Self::Plain
            | Self::Unsigned
            | Self::Operator
            | Self::DashboardPin
            | Self::RemoteAddr
            | Self::TlsCert
            | Self::TlsKey
            | Self::RemotePlaintext
            | Self::RemoteDashboard
            | Self::AcceptV1Remote
            | Self::PublicHost
            | Self::Journal
            | Self::JournalBatch
            | Self::JournalFlushMs
            | Self::JournalSync
            | Self::GatewayAddr
            | Self::AccessTeam
            | Self::AccessAud => ApplyMode::Restart,
        }
    }

    /// Expected input format for editors and validation.
    pub const fn value_kind(self) -> ValueKind {
        match self {
            Self::Observe => ValueKind::Observe,
            Self::ReadTtl | Self::AgentTtl | Self::NameHold => ValueKind::Duration,
            Self::Persist
            | Self::Plain
            | Self::Unsigned
            | Self::RemotePlaintext
            | Self::RemoteDashboard
            | Self::AcceptV1Remote
            | Self::Journal => ValueKind::Bool,
            Self::ListenPort => ValueKind::Port,
            Self::Dir | Self::TlsCert | Self::TlsKey => ValueKind::Path,
            // A path, or `0`/`off`, which a path editor would refuse.
            Self::Socket => ValueKind::Text,
            Self::Operator => ValueKind::AgentName,
            Self::DashboardPin => ValueKind::Secret,
            Self::RemoteAddr | Self::GatewayAddr => ValueKind::SocketAddr,
            Self::AccessTeam
            | Self::AccessAud
            | Self::JournalBatch
            | Self::JournalFlushMs
            | Self::JournalSync
            | Self::PublicHost
            | Self::RingMb => ValueKind::Text,
        }
    }

    /// Human-readable default value shown when the variable is unset.
    pub const fn default_display(self) -> &'static str {
        match self {
            Self::Observe => "auto (1 TUI / 0 plain)",
            Self::ReadTtl => "24h",
            Self::AgentTtl => "24h",
            Self::NameHold => "10m",
            Self::Persist => "1",
            Self::ListenPort => "9480",
            Self::Dir => "~/.cloudllm/mentischat",
            Self::Socket => "<dir>/mentischat-<port>.sock",
            Self::RingMb => "64",
            Self::Plain => "0 (TUI on TTY)",
            Self::Unsigned => "0",
            Self::Operator => crate::dashboard::operator::DEFAULT_OPERATOR,
            Self::DashboardPin => "(setup on dashboard)",
            Self::RemoteAddr => "(off)",
            Self::TlsCert => "(unset)",
            Self::TlsKey => "(unset)",
            Self::RemotePlaintext => "0",
            Self::RemoteDashboard => "0",
            Self::AcceptV1Remote => "1",
            Self::PublicHost => "(any Host)",
            Self::Journal => "0",
            Self::JournalBatch => "256",
            Self::JournalFlushMs => "50",
            Self::JournalSync => "normal",
            Self::GatewayAddr => "(off)",
            Self::AccessTeam | Self::AccessAud => "(unset)",
        }
    }

    /// Concise operator-facing explanation of the variable.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Observe => {
                "Traffic log verbosity: unset=auto, 0=metadata/off, 1=previews/metadata"
            }
            Self::ReadTtl => "Delete read mail after this duration (seconds or s/m/h/d)",
            Self::AgentTtl => "Drop idle agents after this duration (seconds or s/m/h/d)",
            Self::NameHold => "Hold a released name before others can claim it (s/m/h/d)",
            Self::Persist => {
                "Persist rooms, mail and stats in mentischat.db across restarts (1) or wipe (0)"
            }
            Self::ListenPort => "Loopback TCP port on 127.0.0.1 (0 picks a free port)",
            Self::Dir => "Directory for mentischat.db, keys.jsonl, operator.key, dashboard.pin",
            Self::Socket => "Unix socket local agents prefer over TCP (0 or off for none)",
            Self::RingMb => "Shared ring local agents read pushed messages from, in MiB (0 for none)",
            Self::Plain => "Use plain log output (1) instead of interactive terminal view (0)",
            Self::Unsigned => "Accept unsigned local writes and rooms (1, dev only)",
            Self::Operator => "Agent name used by the web dashboard to sign room actions",
            Self::DashboardPin => "Fixed dashboard PIN (6 to 128 characters)",
            Self::RemoteAddr => "Second listener HOST:PORT for signed remote agents",
            Self::TlsCert => "PEM certificate chain for the remote listener",
            Self::TlsKey => "PEM private key for the remote listener",
            Self::RemotePlaintext => "Serve remote listener without TLS behind a proxy (0/1)",
            Self::RemoteDashboard => "Serve the web dashboard on the remote listener (0/1)",
            Self::AcceptV1Remote => "Accept v1 signed payloads over the remote listener (1, until agents upgrade; 0 requires v2)",
            Self::PublicHost => "HOST[:PORT] clients dial the remote listener at; requests for another Host are refused",
            Self::Journal => "Journal direct mail so it survives a crash (1; needs persistence)",
            Self::JournalBatch => "Journal ops per commit (a positive number)",
            Self::JournalFlushMs => "Journal flush interval in milliseconds",
            Self::JournalSync => "Journal commit durability: off, normal or full (full fsyncs every send)",
            Self::GatewayAddr => "HTTP gateway HOST:PORT for keyless apps (loopback only; needs both Access settings)",
            Self::AccessTeam => "Cloudflare Access team name that guards the HTTP gateway",
            Self::AccessAud => "AUD tag of the Cloudflare Access app that guards the HTTP gateway",
        }
    }

    /// True when the variable carries a credential that must never be echoed.
    pub const fn is_secret(self) -> bool {
        matches!(self, Self::DashboardPin)
    }
}

impl fmt::Display for EnvKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EnvKey {
    type Err = ParseEnvKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| ParseEnvKeyError(s.to_owned()))
    }
}

/// Errors produced when validating or applying runtime configuration changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The caller named a variable outside [`EnvKey::ALL`].
    UnknownKey(String),
    /// A single variable failed syntax or range validation.
    InvalidValue {
        /// The variable whose value was rejected.
        key: EnvKey,
        /// Operator-facing reason.
        message: String,
    },
    /// Cross-variable validation failed before restarting the daemon.
    InvalidRestartConfig(String),
    /// No restart hook is attached (for example in an embedded router).
    RestartUnavailable,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey(k) => write!(f, "unknown configuration variable '{k}'"),
            Self::InvalidValue { key, message } => write!(f, "{key}: {message}"),
            Self::InvalidRestartConfig(msg) => f.write_str(msg),
            Self::RestartUnavailable => {
                f.write_str("restart is only available when running the mentischat daemon")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Wire and UI snapshot of a single environment variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvEntry {
    /// Exact `MENTISCHAT_*` name.
    pub key: String,
    /// Whether edits take effect live or require a restart.
    pub apply_mode: ApplyMode,
    /// Input control hint.
    pub value_kind: ValueKind,
    /// Current raw value (`None` when unset; masked when [`secret`](Self::secret)).
    pub current: Option<String>,
    /// True when the variable is explicitly set (non-empty).
    pub is_set: bool,
    /// Human-readable default used when unset.
    pub default: String,
    /// Effective display value (the current value, masked secret, or default).
    pub effective: String,
    /// Short operator-facing description.
    pub description: String,
    /// True when this is a restart-required variable whose staged value differs
    /// from the value at process boot.
    pub pending_restart: bool,
    /// True when the value is sensitive and masked.
    pub secret: bool,
}

/// Result returned when a daemon restart is accepted and scheduled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartPlan {
    /// Always `true` once accepted.
    pub restarting: bool,
    /// Dashboard URL the browser should reconnect to after restart, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_url: Option<String>,
    /// Variables whose changes triggered the restart.
    pub pending_keys: Vec<String>,
}

/// What the log shows of traffic, from `MENTISCHAT_OBSERVE` (`0`, `1` or
/// unset).
///
/// The live view shows traffic with previews unless it is `0`, which keeps it
/// to names, ids and sizes. Plain logs carry traffic only when it is `1`, and
/// never previews.
///
/// # Errors
///
/// Returns an operator-facing message when `observe` is neither `None`, `"0"`,
/// nor `"1"`.
pub fn traffic_log(use_view: bool, observe: Option<&str>) -> Result<TrafficLog, String> {
    let observe = match observe {
        None | Some("") => None,
        Some("0") => Some(false),
        Some("1") => Some(true),
        Some(other) => {
            return Err(format!(
                "MENTISCHAT_OBSERVE must be 0 or 1, not {:?}",
                other.chars().take(32).collect::<String>()
            ))
        }
    };
    Ok(match (use_view, observe) {
        (true, None | Some(true)) => TrafficLog::WithPreviews,
        (true, Some(false)) | (false, Some(true)) => TrafficLog::Metadata,
        (false, None | Some(false)) => TrafficLog::Off,
    })
}

/// Whether `MENTISCHAT_PLAIN` asks for plain log output rather than the
/// terminal view.
///
/// Unset, empty, and `"0"` keep the terminal view; `"1"` (or any other
/// non-empty value) forces plain mode.
pub fn plain_mode_enabled(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None | Some("") | Some("0") => false,
        Some(_) => true,
    }
}

/// `MENTISCHAT_UNSIGNED`: `1` accepts unsigned writes, unset or `0` does not;
/// anything else is refused. One check for startup, `check-config` and the
/// dashboard's restart: the daemon never starts on a value they accepted and
/// it refused.
///
/// # Errors
///
/// A message naming the variable (the value is cut to 32 characters).
pub fn unsigned_flag<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<bool, String> {
    match lookup("MENTISCHAT_UNSIGNED").as_deref() {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(format!(
            "MENTISCHAT_UNSIGNED must be 0 or 1, not {:?}",
            other.chars().take(32).collect::<String>()
        )),
    }
}

/// Whether the remote listener accepts v1 signed payloads:
/// `MENTISCHAT_ACCEPT_V1_REMOTE` (`0` or `1`), on when unset.
///
/// # Errors
///
/// A message naming the variable (the value is cut to 32 characters).
///
/// # Examples
///
/// ```
/// use mentischat::config::accept_v1_remote_flag;
///
/// assert_eq!(accept_v1_remote_flag(|_| None), Ok(true));
/// assert_eq!(accept_v1_remote_flag(|_| Some("0".into())), Ok(false));
/// assert!(accept_v1_remote_flag(|_| Some("yes".into())).is_err());
/// ```
pub fn accept_v1_remote_flag<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<bool, String> {
    match lookup("MENTISCHAT_ACCEPT_V1_REMOTE").as_deref() {
        None | Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(other) => Err(format!(
            "MENTISCHAT_ACCEPT_V1_REMOTE must be 0 or 1, not {:?}",
            other.chars().take(32).collect::<String>()
        )),
    }
}

/// Why a remote listener without `MENTISCHAT_PUBLIC_HOST` is refused.
pub const PUBLIC_HOST_REQUIRED: &str = "MENTISCHAT_REMOTE_ADDR needs MENTISCHAT_PUBLIC_HOST, the host:port clients dial (for example chat.example.com:9481, or chat.example.com behind a proxy on 443); MENTISCHAT_PUBLIC_HOST=* waives the check";

/// The authority the remote listener answers for: `MENTISCHAT_PUBLIC_HOST`
/// (`HOST` or `HOST:PORT`, no scheme or path), lowercased; `*` waives the
/// check (`Some("*")`); `None` when unset. A remote listener refuses to start
/// without it (see [`PUBLIC_HOST_REQUIRED`]).
///
/// # Errors
///
/// A message naming the variable (the value is cut to 32 characters).
///
/// # Examples
///
/// ```
/// use mentischat::config::public_host;
///
/// assert_eq!(public_host(|_| None), Ok(None));
/// assert_eq!(
///     public_host(|_| Some("Chat.Example.com:9481".into())),
///     Ok(Some("chat.example.com:9481".into()))
/// );
/// assert_eq!(public_host(|_| Some("*".into())), Ok(Some("*".into())));
/// assert!(public_host(|_| Some("https://chat.example.com".into())).is_err());
/// ```
pub fn public_host<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<Option<String>, String> {
    let Some(value) = lookup("MENTISCHAT_PUBLIC_HOST").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let ok = value.len() <= 253
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'*')
        });
    if ok {
        Ok(Some(value.to_ascii_lowercase()))
    } else {
        Err(format!(
            "MENTISCHAT_PUBLIC_HOST must be HOST or HOST:PORT, not {:?}",
            value.chars().take(32).collect::<String>()
        ))
    }
}

/// The journal settings: `None` unless `MENTISCHAT_JOURNAL=1`.
/// `MENTISCHAT_JOURNAL_BATCH` (ops per commit), `MENTISCHAT_JOURNAL_FLUSH_MS`
/// and `MENTISCHAT_JOURNAL_SYNC` (`off`, `normal`, `full`) override the
/// defaults. The three are checked even while the journal is off, so a typo
/// surfaces before it is switched on.
///
/// # Errors
///
/// A message naming the variable (the value is cut to 32 characters).
pub fn journal_config<F: Fn(&str) -> Option<String>>(
    lookup: F,
) -> Result<Option<crate::bus::JournalConfig>, String> {
    use crate::bus::{JournalConfig, JournalSync};
    let cut = |raw: &str| raw.chars().take(32).collect::<String>();
    let mut config = JournalConfig::default();
    if let Some(raw) = lookup("MENTISCHAT_JOURNAL_BATCH") {
        config.batch_max_ops = raw
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                format!(
                    "MENTISCHAT_JOURNAL_BATCH must be a positive number, got {:?}",
                    cut(&raw)
                )
            })?;
    }
    if let Some(raw) = lookup("MENTISCHAT_JOURNAL_FLUSH_MS") {
        let ms = raw.parse::<u64>().map_err(|_| {
            format!(
                "MENTISCHAT_JOURNAL_FLUSH_MS must be a number of milliseconds, got {:?}",
                cut(&raw)
            )
        })?;
        config.flush_interval = std::time::Duration::from_millis(ms);
    }
    if let Some(raw) = lookup("MENTISCHAT_JOURNAL_SYNC") {
        config.sync = raw.parse::<JournalSync>().map_err(|_| {
            format!(
                "MENTISCHAT_JOURNAL_SYNC must be off, normal or full, got {:?}",
                cut(&raw)
            )
        })?;
    }
    match lookup("MENTISCHAT_JOURNAL").as_deref() {
        Some("1") => Ok(Some(config)),
        None | Some("0") | Some("") => Ok(None),
        Some(other) => Err(format!(
            "MENTISCHAT_JOURNAL must be 0 or 1, not {:?}",
            cut(other)
        )),
    }
}

fn validate_single(key: EnvKey, value: Option<&str>) -> Result<Option<String>, ConfigError> {
    let normalized = value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let Some(val) = normalized else {
        return Ok(None);
    };

    if val.chars().any(char::is_control) {
        return Err(ConfigError::InvalidValue {
            key,
            message: "value must not contain control characters".into(),
        });
    }

    match key {
        EnvKey::Observe => match val.as_str() {
            "0" | "1" => Ok(Some(val)),
            _ => Err(ConfigError::InvalidValue {
                key,
                message: "must be 0, 1, or empty (auto)".into(),
            }),
        },
        EnvKey::ReadTtl | EnvKey::AgentTtl | EnvKey::NameHold => {
            parse_duration(&val).map_err(|message| ConfigError::InvalidValue { key, message })?;
            Ok(Some(val))
        }
        EnvKey::JournalBatch => {
            val.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| ConfigError::InvalidValue {
                    key,
                    message: "must be a positive number".into(),
                })?;
            Ok(Some(val))
        }
        EnvKey::JournalFlushMs => {
            val.parse::<u64>().map_err(|_| ConfigError::InvalidValue {
                key,
                message: "must be a number of milliseconds".into(),
            })?;
            Ok(Some(val))
        }
        EnvKey::JournalSync => {
            val.parse::<crate::bus::JournalSync>()
                .map_err(|_| ConfigError::InvalidValue {
                    key,
                    message: "must be off, normal or full".into(),
                })?;
            Ok(Some(val))
        }
        EnvKey::PublicHost => {
            public_host(|_| Some(val.clone())).map_err(|_| ConfigError::InvalidValue {
                key,
                message: "must be HOST or HOST:PORT".into(),
            })?;
            Ok(Some(val))
        }
        EnvKey::Persist
        | EnvKey::Plain
        | EnvKey::Unsigned
        | EnvKey::RemotePlaintext
        | EnvKey::RemoteDashboard
        | EnvKey::AcceptV1Remote
        | EnvKey::Journal => match val.as_str() {
            "0" | "1" => Ok(Some(val)),
            _ => Err(ConfigError::InvalidValue {
                key,
                message: "must be 0 or 1".into(),
            }),
        },
        EnvKey::ListenPort => {
            val.parse::<u16>().map_err(|_| ConfigError::InvalidValue {
                key,
                message: "must be a port number from 0 to 65535".into(),
            })?;
            Ok(Some(val))
        }
        EnvKey::Dir | EnvKey::TlsCert | EnvKey::TlsKey | EnvKey::AccessTeam | EnvKey::AccessAud => {
            Ok(Some(val))
        }
        EnvKey::Socket => {
            if !matches!(val.trim(), "0" | "off") && !crate::local::fits(std::path::Path::new(&val))
            {
                return Err(ConfigError::InvalidValue {
                    key,
                    message: format!(
                        "must be 0, off or a path of at most {} bytes",
                        crate::local::MAX_SOCKET_PATH
                    ),
                });
            }
            Ok(Some(val))
        }
        EnvKey::RingMb => {
            crate::local::ring_capacity(|_| Some(val.clone())).map_err(|_| {
                ConfigError::InvalidValue {
                    key,
                    message: format!(
                        "must be a whole number of MiB from 0 (off) to {}",
                        crate::local::MAX_RING_MB
                    ),
                }
            })?;
            Ok(Some(val))
        }
        EnvKey::Operator => {
            AgentName::parse(&val).map_err(|_| ConfigError::InvalidValue {
                key,
                message: "must be a valid agent name".into(),
            })?;
            Ok(Some(val))
        }
        EnvKey::DashboardPin => {
            let count = val.chars().count();
            if !(MIN_PIN_CHARS..=MAX_PIN_CHARS).contains(&count) {
                return Err(ConfigError::InvalidValue {
                    key,
                    message: format!("must be {MIN_PIN_CHARS} to {MAX_PIN_CHARS} characters"),
                });
            }
            Ok(Some(val))
        }
        EnvKey::RemoteAddr => {
            val.parse::<SocketAddr>()
                .map_err(|_| ConfigError::InvalidValue {
                    key,
                    message: "must be HOST:PORT (for example 0.0.0.0:9481)".into(),
                })?;
            Ok(Some(val))
        }
        EnvKey::GatewayAddr => {
            val.parse::<SocketAddr>()
                .map_err(|_| ConfigError::InvalidValue {
                    key,
                    message: "must be HOST:PORT (for example 127.0.0.1:9482)".into(),
                })?;
            Ok(Some(val))
        }
    }
}

struct ConfigInner {
    boot: BTreeMap<EnvKey, Option<String>>,
    current: BTreeMap<EnvKey, Option<String>>,
    bus: Option<Arc<Bus>>,
    quit: Option<Arc<Notify>>,
    bound_addr: Option<SocketAddr>,
    /// Settings this process was told the operator cleared before an earlier
    /// restart (see [`RuntimeConfig::inherit_cleared`]).
    inherited_cleared: Vec<EnvKey>,
}

/// Shared, thread-safe view and controller for all daemon `MENTISCHAT_*`
/// environment variables.
///
/// # Examples
///
/// ```
/// use mentischat::config::{ApplyMode, EnvKey, RuntimeConfig};
///
/// let cfg = RuntimeConfig::from_env(|k| (k == "MENTISCHAT_READ_TTL").then(|| "1h".into()), false);
/// assert!(!cfg.needs_restart());
/// let entry = cfg.set(EnvKey::ListenPort, Some("9490".into())).unwrap();
/// assert_eq!(entry.apply_mode, ApplyMode::Restart);
/// assert!(entry.pending_restart);
/// assert!(cfg.needs_restart());
/// ```
pub struct RuntimeConfig {
    pub(crate) restore: parking_lot::Mutex<Option<crate::backup::StagedRestore>>,
    pub(crate) dashboard_auth: std::sync::OnceLock<Arc<crate::dashboard::Auth>>,
    /// The World's lots, shared by both dashboard listeners.
    pub(crate) world_lots: Arc<parking_lot::Mutex<crate::dashboard::lots::Lots>>,
    home: Option<String>,
    apply: parking_lot::Mutex<()>,
    inner: RwLock<ConfigInner>,
    use_view: bool,
    persist: Arc<AtomicBool>,
    restart_requested: Arc<AtomicBool>,
    gateway: Arc<GatewayLink>,
}

impl fmt::Debug for RuntimeConfig {
    /// Never prints secret variable values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeConfig")
            .field("use_view", &self.use_view)
            .field("persist", &self.persist())
            .field("needs_restart", &self.needs_restart())
            .field("restart_requested", &self.restart_requested())
            .finish()
    }
}

impl RuntimeConfig {
    /// Take the verified files once, after a successful graceful shutdown.
    /// Install them only after the runtime and all store handles have closed.
    pub fn take_restore(&self) -> Option<crate::backup::StagedRestore> {
        self.restore.lock().take()
    }

    /// Capture the boot environment via `var` (usually `|k| std::env::var(k).ok()`).
    pub fn from_env(var: impl Fn(&str) -> Option<String>, use_view: bool) -> Self {
        let mut boot = BTreeMap::new();
        for &key in EnvKey::ALL {
            let raw = var(key.as_str()).filter(|v| !v.trim().is_empty());
            let normalized = match (key, raw) {
                (EnvKey::Plain, Some(v)) => {
                    if plain_mode_enabled(Some(&v)) {
                        Some("1".to_string())
                    } else {
                        None
                    }
                }
                (_, Some(v)) => Some(v.trim().to_string()),
                (_, None) => None,
            };
            boot.insert(key, normalized);
        }
        let persist = boot
            .get(&EnvKey::Persist)
            .and_then(|v| v.as_deref())
            .is_none_or(|v| v != "0");
        Self {
            dashboard_auth: Default::default(),
            world_lots: Default::default(),
            home: var("HOME"),
            apply: parking_lot::Mutex::new(()),
            inner: RwLock::new(ConfigInner {
                current: boot.clone(),
                boot,
                bus: None,
                quit: None,
                bound_addr: None,
                inherited_cleared: Vec::new(),
            }),
            use_view,
            persist: Arc::new(AtomicBool::new(persist)),
            restore: parking_lot::Mutex::new(None),
            restart_requested: Arc::new(AtomicBool::new(false)),
            gateway: GatewayLink::new(),
        }
    }

    /// The HTTP gateway's state and on/off switch, shared with the supervisor
    /// that runs it.
    pub fn gateway(&self) -> &Arc<GatewayLink> {
        &self.gateway
    }

    /// Attach the live [`Bus`] so updates to [`ApplyMode::Live`] variables
    /// take effect immediately.
    pub fn attach_bus(&self, bus: Arc<Bus>) {
        self.inner.write().bus = Some(bus);
    }

    /// Attach the daemon's shutdown notifier and currently bound loopback
    /// address so restarts can be requested from the TUI or web dashboard.
    pub fn attach_daemon(&self, quit: Arc<Notify>, bound_addr: SocketAddr) {
        let mut inner = self.inner.write();
        inner.quit = Some(quit);
        inner.bound_addr = Some(bound_addr);
    }

    /// Whether a daemon restart hook is wired up.
    pub fn can_restart(&self) -> bool {
        self.inner.read().quit.is_some()
    }

    /// Current value of `MENTISCHAT_PERSIST` (live-updated).
    pub fn persist(&self) -> bool {
        self.persist.load(Ordering::Relaxed)
    }

    /// Shared handle to the live `MENTISCHAT_PERSIST` flag for shutdown.
    pub fn persist_flag(&self) -> Arc<AtomicBool> {
        self.persist.clone()
    }

    /// True once a restart has been validated and requested.
    pub fn restart_requested(&self) -> bool {
        self.restart_requested.load(Ordering::SeqCst)
    }

    /// Current loopback dashboard URL, when the bound address is known.
    pub fn dashboard_url(&self) -> Option<String> {
        self.inner
            .read()
            .bound_addr
            .map(|addr| format!("http://{addr}/dashboard"))
    }

    /// Snapshot of all daemon environment variables in display order.
    pub fn entries(&self) -> Vec<EnvEntry> {
        let inner = self.inner.read();
        EnvKey::ALL
            .iter()
            .map(|&key| Self::entry_from(&inner, key))
            .collect()
    }

    /// Snapshot of one environment variable.
    pub fn entry(&self, key: EnvKey) -> EnvEntry {
        let inner = self.inner.read();
        Self::entry_from(&inner, key)
    }

    fn entry_from(inner: &ConfigInner, key: EnvKey) -> EnvEntry {
        let raw = inner.current.get(&key).and_then(|v| v.as_ref());
        let boot = inner.boot.get(&key).and_then(|v| v.as_ref());
        let is_set = raw.is_some();
        let current = match (key.is_secret(), raw) {
            (true, Some(_)) => Some(REDACTED_DISPLAY.to_string()),
            (true, None) => None,
            (false, Some(v)) => Some(v.clone()),
            (false, None) => None,
        };
        let effective = match &current {
            Some(v) => v.clone(),
            None => key.default_display().to_string(),
        };
        let pending_restart = key.apply_mode() == ApplyMode::Restart && raw != boot;
        EnvEntry {
            key: key.as_str().to_string(),
            apply_mode: key.apply_mode(),
            value_kind: key.value_kind(),
            current,
            is_set,
            default: key.default_display().to_string(),
            effective,
            description: key.description().to_string(),
            pending_restart,
            secret: key.is_secret(),
        }
    }

    /// True when at least one [`ApplyMode::Restart`] variable differs from its
    /// boot value.
    pub fn needs_restart(&self) -> bool {
        let inner = self.inner.read();
        EnvKey::ALL.iter().any(|&key| {
            key.apply_mode() == ApplyMode::Restart
                && inner.current.get(&key) != inner.boot.get(&key)
        })
    }

    /// Names of all restart-required variables whose staged value differs from
    /// boot.
    pub fn pending_restart_keys(&self) -> Vec<EnvKey> {
        let inner = self.inner.read();
        EnvKey::ALL
            .iter()
            .copied()
            .filter(|&key| {
                key.apply_mode() == ApplyMode::Restart
                    && inner.current.get(&key) != inner.boot.get(&key)
            })
            .collect()
    }

    /// Update a variable by string name (empty or `None` resets to default).
    ///
    /// # Errors
    ///
    /// [`ConfigError::UnknownKey`] or [`ConfigError::InvalidValue`].
    pub fn set_by_name(&self, name: &str, value: Option<String>) -> Result<EnvEntry, ConfigError> {
        let key: EnvKey = name
            .parse()
            .map_err(|_| ConfigError::UnknownKey(name.to_string()))?;
        self.set(key, value)
    }

    /// Validate and apply (or stage) a new value for `key`. Passing `None` or
    /// an empty string reverts `key` to its default. Concurrent writes reach
    /// the bus in the same order as the configuration changes.
    ///
    /// # Errors
    ///
    /// [`ConfigError::InvalidValue`] when the value does not satisfy `key`'s
    /// format or range.
    pub fn set(&self, key: EnvKey, value: Option<String>) -> Result<EnvEntry, ConfigError> {
        let validated = validate_single(key, value.as_deref())?;

        // Keep writers ordered through application, without holding the
        // configuration lock while calling the bus.
        let apply = self.apply.lock();
        let (entry, live_action) = {
            let mut inner = self.inner.write();
            inner.current.insert(key, validated.clone());
            let bus = inner.bus.clone();
            let action = match key {
                EnvKey::Observe => {
                    let mode = traffic_log(self.use_view, validated.as_deref())
                        .map_err(|message| ConfigError::InvalidValue { key, message })?;
                    LiveAction::Traffic(bus, mode)
                }
                EnvKey::ReadTtl | EnvKey::AgentTtl | EnvKey::NameHold => {
                    let retention = Retention::from_settings(|name| {
                        name.parse::<EnvKey>()
                            .ok()
                            .and_then(|k| inner.current.get(&k).cloned().flatten())
                    })
                    .map_err(|message| ConfigError::InvalidValue { key, message })?;
                    LiveAction::Retention(bus, retention)
                }
                EnvKey::Persist => {
                    let on = validated.as_deref().is_none_or(|v| v != "0");
                    self.persist.store(on, Ordering::Relaxed);
                    LiveAction::None
                }
                _ => LiveAction::None,
            };
            let entry = Self::entry_from(&inner, key);
            (entry, action)
        };

        // Apply bus updates after releasing the config lock.
        #[cfg(test)]
        if let Some(hook) = BEFORE_APPLY_HOOK.with(|h| h.borrow_mut().take()) {
            hook();
        }
        match live_action {
            LiveAction::Traffic(Some(bus), mode) => bus.set_traffic_log(mode),
            LiveAction::Retention(Some(bus), retention) => bus.set_retention(retention),
            _ => {}
        }

        drop(apply);
        let logged_value = if key.is_secret() {
            if entry.is_set {
                REDACTED_DISPLAY
            } else {
                "(unset)"
            }
        } else {
            entry.effective.as_str()
        };
        tracing::info!(
            var = key.as_str(),
            value = logged_value,
            mode = %key.apply_mode(),
            pending_restart = entry.pending_restart,
            "updated configuration"
        );
        Ok(entry)
    }

    /// Validate that the full staged environment is coherent and will not fail
    /// on startup after a restart.
    ///
    /// # Errors
    ///
    /// [`ConfigError::InvalidRestartConfig`] when a combination of settings
    /// would be refused at boot (for example `MENTISCHAT_REMOTE_ADDR` without
    /// TLS or `MENTISCHAT_REMOTE_PLAINTEXT=1`, remote dashboard without a
    /// saved or fixed PIN of 6 to 128 characters, or `MENTISCHAT_GATEWAY_ADDR` without both Access
    /// settings).
    ///
    /// The staged settings are exactly what the restarted daemon will see:
    /// `restart_env_overrides` sets or removes every [`EnvKey`], and a removed
    /// one is dropped again after the daemon reloads `.env` (see
    /// `MENTISCHAT_CLEARED_KEYS` in the binary), so a cleared key is validated
    /// as unset. A key added to `.env` since boot (and not set in this
    /// process) is not seen here: the restarted daemon will load it, and its
    /// own startup checks refuse it if it is invalid.
    pub fn validate_for_restart(&self) -> Result<(), ConfigError> {
        let snapshot: BTreeMap<EnvKey, Option<String>> = self.inner.read().current.clone();
        let lookup = |name: &str| {
            if name == "HOME" {
                return self.home.clone();
            }
            name.parse::<EnvKey>()
                .ok()
                .and_then(|k| snapshot.get(&k).cloned().flatten())
        };

        listen_addr(lookup).map_err(|e| ConfigError::InvalidRestartConfig(e.to_string()))?;
        Retention::from_settings(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        let remote =
            remote_config(lookup).map_err(|e| ConfigError::InvalidRestartConfig(e.to_string()))?;
        let unsigned = unsigned_flag(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        accept_v1_remote_flag(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        let public = public_host(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        if remote.is_some() && public.is_none() {
            return Err(ConfigError::InvalidRestartConfig(
                PUBLIC_HOST_REQUIRED.into(),
            ));
        }
        journal_config(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        crate::local::check_settings(lookup).map_err(ConfigError::InvalidRestartConfig)?;
        if remote.is_some() && unsigned {
            return Err(ConfigError::InvalidRestartConfig(
                "MENTISCHAT_REMOTE_ADDR needs signatures: drop MENTISCHAT_UNSIGNED=1".into(),
            ));
        }
        #[cfg(feature = "e2e")]
        crate::client::gateway::GatewayConfig::from_env(lookup)
            .map_err(|e| ConfigError::InvalidRestartConfig(e.to_string()))?;
        #[cfg(not(feature = "e2e"))]
        if lookup(crate::GATEWAY_ADDR_VAR).is_some() {
            return Err(ConfigError::InvalidRestartConfig(
                crate::GATEWAY_NEEDS_CLIENT.into(),
            ));
        }
        DashboardConfig::from_env(lookup)
            .operator_name()
            .map_err(|_| {
                ConfigError::InvalidRestartConfig(
                    "MENTISCHAT_OPERATOR is not a valid agent name".into(),
                )
            })?;
        Ok(())
    }

    /// Validate staged settings, mark restart requested, and return the
    /// [`RestartPlan`] (including the post-restart dashboard URL).
    ///
    /// If `trigger_now` is `true`, the daemon shutdown notifier fires
    /// immediately; web handlers pass `false` so they can flush their HTTP
    /// response first and then call [`trigger_shutdown`](Self::trigger_shutdown).
    ///
    /// # Errors
    ///
    /// [`ConfigError::RestartUnavailable`] when no daemon shutdown hook is
    /// attached, or [`ConfigError::InvalidRestartConfig`] when staged values
    /// would fail to boot.
    pub fn request_restart(&self, trigger_now: bool) -> Result<RestartPlan, ConfigError> {
        self.validate_for_restart()?;
        let (quit, bound_addr, next_port, pending_keys) = {
            let inner = self.inner.read();
            let quit = inner.quit.clone().ok_or(ConfigError::RestartUnavailable)?;
            let port = inner
                .current
                .get(&EnvKey::ListenPort)
                .and_then(|v| v.as_deref())
                .and_then(|v| v.parse::<u16>().ok());
            let pending = EnvKey::ALL
                .iter()
                .copied()
                .filter(|&k| {
                    k.apply_mode() == ApplyMode::Restart
                        && inner.current.get(&k) != inner.boot.get(&k)
                })
                .map(|k| k.as_str().to_string())
                .collect();
            (quit, inner.bound_addr, port, pending)
        };

        let next_url = match next_port {
            Some(0) => None,
            Some(port) => Some(format!("http://{}:{port}/dashboard", BIND_ADDR.ip())),
            None => Some(format!("http://{BIND_ADDR}/dashboard")),
        };
        let _ = bound_addr;

        self.restart_requested.store(true, Ordering::SeqCst);
        tracing::info!(
            pending = ?pending_keys,
            persist = self.persist(),
            "restart requested"
        );
        if trigger_now {
            quit.notify_one();
        }
        Ok(RestartPlan {
            restarting: true,
            next_url,
            pending_keys,
        })
    }

    /// Notify the daemon's graceful shutdown loop (used after flushing an HTTP
    /// restart reply).
    pub fn trigger_shutdown(&self) {
        if let Some(quit) = self.inner.read().quit.clone() {
            quit.notify_one();
        }
    }

    /// Environment overrides to apply to the re-exec'd daemon process.
    ///
    /// `None` means `Command::env_remove(key)`; `Some(v)` means
    /// `Command::env(key, v)`.
    pub fn restart_env_overrides(&self) -> Vec<(&'static str, Option<String>)> {
        let inner = self.inner.read();
        EnvKey::ALL
            .iter()
            .map(|&key| {
                let value = inner.current.get(&key).cloned().flatten();
                let effective = match (key, value) {
                    // `MENTISCHAT_PLAIN=0` should unset the variable so older
                    // `var_os` checks and fresh boots treat it as TUI-enabled.
                    (EnvKey::Plain, Some(v)) if !plain_mode_enabled(Some(&v)) => None,
                    (_, other) => other,
                };
                (key.as_str(), effective)
            })
            .collect()
    }

    /// Record the settings this process was told the operator cleared before
    /// the restart that started it (the binary reads them from
    /// `MENTISCHAT_CLEARED_KEYS` and drops them after loading `.env`, so this
    /// process's boot settings no longer show them). Call it once at startup.
    pub fn inherit_cleared(&self, keys: &[EnvKey]) {
        self.inner.write().inherited_cleared = keys.to_vec();
    }

    /// The settings the operator cleared, for the restarted daemon to drop
    /// after it reloads `.env` (see the binary's `MENTISCHAT_CLEARED_KEYS`):
    /// those that were set when this daemon started and are unset now, and
    /// those it was told were cleared ([`inherit_cleared`](Self::inherit_cleared))
    /// and nobody has set since. Carrying the second kind forward keeps a
    /// cleared key cleared across any number of restarts. A key that was
    /// never set at boot nor inherited is not listed, so one added to `.env`
    /// since still applies on restart.
    pub fn restart_cleared_keys(&self) -> Vec<&'static str> {
        let overrides = self.restart_env_overrides();
        let inner = self.inner.read();
        overrides
            .into_iter()
            .filter(|(key, value)| {
                value.is_none()
                    && *key != "MENTISCHAT_DIR"
                    && key.parse::<EnvKey>().ok().is_some_and(|k| {
                        inner.boot.get(&k).is_some_and(Option::is_some)
                            || inner.inherited_cleared.contains(&k)
                    })
            })
            .map(|(key, _)| key)
            .collect()
    }
}

enum LiveAction {
    None,
    Traffic(Option<Arc<Bus>>, TrafficLog),
    Retention(Option<Arc<Bus>>, Retention),
}

#[cfg(test)]
thread_local! {
    static BEFORE_APPLY_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod live_apply_order_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn test_concurrent_live_sets_apply_in_config_order() {
        for (first, value, second, next) in [
            (EnvKey::ReadTtl, "15m", EnvKey::AgentTtl, "2h"),
            (EnvKey::Observe, "1", EnvKey::Observe, "0"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let bus = Arc::new(Bus::new(dir.path()).unwrap());
            let cfg = Arc::new(RuntimeConfig::from_env(|_| None, false));
            cfg.attach_bus(Arc::clone(&bus));

            let (a_paused_tx, a_paused_rx) = mpsc::channel();
            let (a_go_tx, a_go_rx) = mpsc::channel();
            let cfg_a = Arc::clone(&cfg);
            let a = std::thread::spawn(move || {
                BEFORE_APPLY_HOOK.with(|h| {
                    *h.borrow_mut() = Some(Box::new(move || {
                        let _ = a_paused_tx.send(());
                        let _ = a_go_rx.recv();
                    }));
                });
                cfg_a.set(first, Some(value.into())).unwrap();
            });
            a_paused_rx.recv().unwrap();

            // Config readers must remain unblocked while a live apply is in flight.
            assert_eq!(cfg.entry(first).effective, value);

            let (b_done_tx, b_done_rx) = mpsc::channel();
            let cfg_b = Arc::clone(&cfg);
            let b = std::thread::spawn(move || {
                cfg_b.set(second, Some(next.into())).unwrap();
                let _ = b_done_tx.send(());
            });
            let _ = b_done_rx.recv_timeout(Duration::from_millis(50));
            a_go_tx.send(()).unwrap();
            a.join().unwrap();
            b.join().unwrap();

            assert_eq!(cfg.entry(second).effective, next);
            if second == EnvKey::Observe {
                assert_eq!(bus.traffic_log(), TrafficLog::Off);
            } else {
                assert_eq!(bus.retention().read_ttl, Duration::from_secs(15 * 60));
                assert_eq!(bus.retention().agent_ttl, Duration::from_secs(2 * 60 * 60));
            }
        }
    }
}
