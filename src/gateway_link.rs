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

/// Why the gateway is waiting to start again. A closed set: the detail of the
/// failure goes to the log, never to a status anyone can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryReason {
    /// Its address could not be bound or its listener could not be built.
    BindFailed,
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
    /// Not serving; trying again at `next_at`.
    Retrying {
        /// Why it is not serving.
        reason: RetryReason,
        /// When the next attempt starts.
        next_at: SystemTime,
    },
    /// Switched off by the operator, or by the daemon stopping.
    Stopped,
}

impl GatewayState {
    /// The state as the JSON object `/health` and the dashboard carry. A
    /// retry reports the whole seconds left at `now`.
    pub fn to_json(&self, now: SystemTime) -> Value {
        match self {
            Self::Off => json!({ "state": "off" }),
            Self::Starting => json!({ "state": "starting" }),
            Self::Serving { addr } => json!({ "state": "serving", "addr": addr.to_string() }),
            Self::Retrying { reason, next_at } => json!({
                "state": "retrying",
                "reason": reason.as_str(),
                "retryInSecs": next_at.duration_since(now).unwrap_or(Duration::ZERO).as_secs(),
            }),
            Self::Stopped => json!({ "state": "stopped" }),
        }
    }

    /// The state as one line for the terminal view.
    pub fn summary(&self, now: SystemTime) -> String {
        match self {
            Self::Off => "off".to_string(),
            Self::Starting => "starting".to_string(),
            Self::Serving { addr } => format!("serving {addr}"),
            Self::Retrying { reason, next_at } => {
                let secs = next_at
                    .duration_since(now)
                    .unwrap_or(Duration::ZERO)
                    .as_secs();
                format!("retrying in {secs}s: {}", reason.as_str())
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
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => write!(
                f,
                "the gateway is not configured: set {GATEWAY_ADDR_VAR}, {ACCESS_TEAM_VAR} and {ACCESS_AUD_VAR} and restart the daemon"
            ),
        }
    }
}

impl std::error::Error for SwitchError {}

/// The gateway's published state and its wanted on/off, shared by the
/// supervisor, which publishes the first and follows the second, and by
/// everything that shows or switches it.
#[derive(Debug)]
pub struct GatewayLink {
    state: watch::Sender<GatewayState>,
    wanted: watch::Sender<bool>,
}

impl GatewayLink {
    /// A link for a daemon with no gateway: [`GatewayState::Off`], not wanted.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: watch::Sender::new(GatewayState::Off),
            wanted: watch::Sender::new(false),
        })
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
        *self.wanted.borrow()
    }

    /// Follow the wanted value: the receiver is told only of a change.
    pub fn watch_wanted(&self) -> watch::Receiver<bool> {
        self.wanted.subscribe()
    }

    /// Switch the gateway on or off at run time. Setting the value it has is
    /// not a change and wakes nobody.
    ///
    /// # Errors
    ///
    /// [`SwitchError::NotConfigured`] when the daemon has no gateway.
    pub fn set_wanted(&self, on: bool) -> Result<(), SwitchError> {
        if matches!(*self.state.borrow(), GatewayState::Off) {
            return Err(SwitchError::NotConfigured);
        }
        self.wanted.send_if_modified(|wanted| {
            let changed = *wanted != on;
            *wanted = on;
            changed
        });
        Ok(())
    }

    /// Start wanting the gateway: called once by the supervisor, which then
    /// publishes [`GatewayState::Starting`].
    #[cfg(feature = "e2e")]
    pub(crate) fn configure(&self) {
        self.wanted.send_replace(true);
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
