//! The HTTP gateway's lifecycle as the rest of the daemon sees it.
//!
//! A supervisor owns the gateway (see `client::gateway::supervisor`) and
//! publishes what it is doing as a [`GatewayState`]; `/health`, the dashboard
//! and the terminal view read it. Whether the gateway should be serving
//! (wanted) is a second value, set at start and by the operator's switch. Both
//! travel on `tokio::sync::watch` channels held by one [`GatewayLink`]: the
//! readers want the latest value, never every change, and neither side holds
//! a lock across an await.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use tokio::sync::watch;

use crate::{ACCESS_AUD_VAR, ACCESS_TEAM_VAR, GATEWAY_ADDR_VAR};

/// The longest detail a retry carries, in characters.
pub const MAX_DETAIL_CHARS: usize = 200;

/// Why the gateway is waiting to start again: a closed set, with the error's
/// own text beside it in [`GatewayState::Retrying`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryReason {
    /// Its address could not be bound or its listener could not be built.
    BindFailed,
    /// Starting it took longer than the start's time limit.
    TimedOut,
    /// It stopped serving without being told to.
    Ended,
    /// Its task panicked.
    Panicked,
}

impl RetryReason {
    /// The reason as one phrase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BindFailed => "could not start listening",
            Self::TimedOut => "the start timed out",
            Self::Ended => "stopped serving",
            Self::Panicked => "task panicked",
        }
    }
}

/// What the gateway is doing now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayState {
    /// Not configured: there is no gateway to start or stop.
    Off,
    /// Binding its address.
    Starting,
    /// Serving on `addr`.
    Serving {
        /// The address it listens on.
        addr: SocketAddr,
    },
    /// Not serving; trying again at `next_at`. Build it with
    /// [`GatewayState::retrying`].
    Retrying {
        /// Why it is not serving.
        reason: RetryReason,
        /// The error's text (the address that is in use, say), at most
        /// [`MAX_DETAIL_CHARS`] characters on one line; empty when there is
        /// none. It comes from bind and serve errors, which name an address
        /// or an OS error and carry no token or header value.
        detail: String,
        /// When the next attempt starts.
        next_at: SystemTime,
    },
    /// Switched off by the operator, or by the daemon stopping.
    Stopped,
}

impl GatewayState {
    /// A retry at `next_at`, with `detail` cut to [`MAX_DETAIL_CHARS`]
    /// characters and its control characters (line breaks included) made
    /// spaces.
    pub fn retrying(reason: RetryReason, detail: &str, next_at: SystemTime) -> Self {
        let detail = detail
            .chars()
            .take(MAX_DETAIL_CHARS)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        Self::Retrying {
            reason,
            detail,
            next_at,
        }
    }

    /// The state as the JSON object `/health` and the dashboard carry. A
    /// retry reports the whole seconds left at `now`, and its detail.
    pub fn to_json(&self, now: SystemTime) -> Value {
        match self {
            Self::Off => json!({ "state": "off" }),
            Self::Starting => json!({ "state": "starting" }),
            Self::Serving { addr } => json!({ "state": "serving", "addr": addr.to_string() }),
            Self::Retrying {
                reason,
                detail,
                next_at,
            } => json!({
                "state": "retrying",
                "reason": reason.as_str(),
                "detail": detail,
                "retryInSecs": next_at.duration_since(now).unwrap_or(Duration::ZERO).as_secs(),
            }),
            Self::Stopped => json!({ "state": "stopped" }),
        }
    }

    /// The state as one line for the terminal view: a retry shows its detail,
    /// or its reason when it has none.
    pub fn summary(&self, now: SystemTime) -> String {
        match self {
            Self::Off => "off".to_string(),
            Self::Starting => "starting".to_string(),
            Self::Serving { addr } => format!("serving {addr}"),
            Self::Retrying {
                reason,
                detail,
                next_at,
            } => {
                let secs = next_at
                    .duration_since(now)
                    .unwrap_or(Duration::ZERO)
                    .as_secs();
                let why = if detail.is_empty() {
                    reason.as_str()
                } else {
                    detail
                };
                format!("retrying in {secs}s: {why}")
            }
            Self::Stopped => "stopped".to_string(),
        }
    }
}

/// Why the gateway cannot be switched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchError {
    /// No gateway is configured.
    NotConfigured,
    /// Daemon shutdown has begun and the gateway cannot restart.
    ShuttingDown,
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ShuttingDown => f.write_str("the gateway is shutting down"),
            Self::NotConfigured => write!(
                f,
                "the gateway is not configured: set {GATEWAY_ADDR_VAR}, {ACCESS_TEAM_VAR} and {ACCESS_AUD_VAR} and restart the daemon"
            ),
        }
    }
}

impl std::error::Error for SwitchError {}

/// A daemon stop must win over concurrent operator switches. Keep all three
/// choices on the same watch channel so a switch cannot race a separate flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wanted {
    On,
    Off,
    Shutdown,
}

/// The gateway's published state and its wanted on/off, shared by the
/// supervisor, which publishes the first and follows the second, and by
/// everything that shows or switches it.
#[derive(Debug)]
pub struct GatewayLink {
    state: watch::Sender<GatewayState>,
    wanted: watch::Sender<Wanted>,
}

impl GatewayLink {
    /// A link for a daemon with no gateway: [`GatewayState::Off`], not wanted.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: watch::Sender::new(GatewayState::Off),
            wanted: watch::Sender::new(Wanted::Off),
        })
    }

    /// The state as [`GatewayState::to_json`] writes it, with `wanted` beside
    /// it: what is asked for, apart from what the gateway is doing. The two
    /// differ while a switch is taking effect.
    pub fn to_json(&self, now: SystemTime) -> Value {
        let mut value = self.state().to_json(now);
        value["wanted"] = json!(self.wanted());
        value
    }

    /// The state now.
    pub fn state(&self) -> GatewayState {
        self.state.borrow().clone()
    }

    /// Follow the state: the receiver sees the latest value after each change.
    pub fn subscribe(&self) -> watch::Receiver<GatewayState> {
        self.state.subscribe()
    }

    /// Whether the gateway is wanted serving now.
    pub fn wanted(&self) -> bool {
        *self.wanted.borrow() == Wanted::On
    }

    /// Follow the wanted value: the receiver is told only of a change.
    #[cfg(feature = "e2e")]
    pub(crate) fn watch_wanted(&self) -> watch::Receiver<Wanted> {
        self.wanted.subscribe()
    }

    /// Switch the gateway on or off at run time. Setting the value it has is
    /// not a change and wakes nobody.
    ///
    /// # Errors
    ///
    /// [`SwitchError::NotConfigured`] when the daemon has no gateway.
    /// [`SwitchError::ShuttingDown`] once daemon shutdown begins.
    pub fn set_wanted(&self, on: bool) -> Result<(), SwitchError> {
        if matches!(*self.state.borrow(), GatewayState::Off) {
            return Err(SwitchError::NotConfigured);
        }
        let next = if on { Wanted::On } else { Wanted::Off };
        let mut result = Ok(());
        self.wanted.send_if_modified(|wanted| {
            if *wanted == Wanted::Shutdown {
                result = Err(SwitchError::ShuttingDown);
                return false;
            }
            let changed = *wanted != next;
            *wanted = next;
            changed
        });
        result
    }

    /// Permanently close the operator switch for this supervisor.
    #[cfg(feature = "e2e")]
    pub(crate) fn begin_shutdown(&self) {
        self.wanted.send_replace(Wanted::Shutdown);
    }

    /// Start wanting the gateway: called once by the supervisor, which then
    /// publishes [`GatewayState::Starting`].
    #[cfg(feature = "e2e")]
    pub(crate) fn configure(&self) {
        self.wanted.send_replace(Wanted::On);
        self.state.send_replace(GatewayState::Starting);
    }

    /// Publish `state`; true when it differs from the one published before.
    pub fn publish(&self, state: GatewayState) -> bool {
        self.state.send_if_modified(|current| {
            let changed = *current != state;
            if changed {
                *current = state;
            }
            changed
        })
    }
}
