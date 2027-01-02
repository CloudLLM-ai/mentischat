//! Operator and test overrides for the waits the daemon makes in real time.
//!
//! A few daemon waits are long on purpose in production (a session that took
//! a stream keeps it for five seconds, a clean stop retries a refused save for
//! eight) and make the test suite wait just as long, because a test that starts
//! the daemon as a process can only change it through its environment. Each
//! override here is an environment variable holding a number of milliseconds.
//!
//! The variables are for tests and for the rare operator who needs a different
//! wait; they are not in the dashboard's settings list. A value that is not a
//! whole number, or is outside the variable's range (zero and absurdly large
//! values included), is ignored with a warning in the daemon's log and the
//! default is used, so a typo can never make the daemon wait zero seconds or
//! for a day.
//!
//! | Variable | Default | Range (ms) | Wait |
//! |---|---|---|---|
//! | [`TAKEOVER_COOLDOWN_VAR`] | 5000 | 1 to 600000 | [`LeaseTiming::takeover_cooldown_ms`](crate::bus::LeaseTiming::takeover_cooldown_ms) |
//! | [`SHUTDOWN_SAVE_RETRY_VAR`] | 8000 | 200 to 600000 | how long a clean stop retries a refused save |
//!
//! # Examples
//!
//! ```
//! use mentischat::timing::{millis_from, TAKEOVER_COOLDOWN_VAR};
//!
//! let lookup = |var: &str| (var == TAKEOVER_COOLDOWN_VAR).then(|| "250".to_string());
//! let got = millis_from(&lookup, TAKEOVER_COOLDOWN_VAR, 5_000, 1..=600_000);
//! assert_eq!((got.millis, got.warning), (250, None));
//!
//! // Zero is refused: the default stays, with a warning.
//! let zero = |_: &str| Some("0".to_string());
//! let got = millis_from(&zero, TAKEOVER_COOLDOWN_VAR, 5_000, 1..=600_000);
//! assert_eq!(got.millis, 5_000);
//! assert!(got.warning.unwrap().contains(TAKEOVER_COOLDOWN_VAR));
//! ```

use std::ops::RangeInclusive;
use std::time::Duration;

/// Environment variable: milliseconds a session that took a live `/ws` stream
/// keeps it against another session's takeover. Default
/// [`DEFAULT_TAKEOVER_COOLDOWN_MS`].
pub const TAKEOVER_COOLDOWN_VAR: &str = "MENTISCHAT_TAKEOVER_COOLDOWN_MS";

/// Environment variable: milliseconds a clean stop keeps retrying a snapshot
/// save the database refuses. Default [`DEFAULT_SHUTDOWN_SAVE_RETRY_MS`].
pub const SHUTDOWN_SAVE_RETRY_VAR: &str = "MENTISCHAT_SHUTDOWN_SAVE_RETRY_MS";

/// Default for [`TAKEOVER_COOLDOWN_VAR`]: the production cooldown
/// ([`crate::bus::TAKEOVER_COOLDOWN_MS`]).
pub const DEFAULT_TAKEOVER_COOLDOWN_MS: u64 = crate::bus::TAKEOVER_COOLDOWN_MS;

/// Default for [`SHUTDOWN_SAVE_RETRY_VAR`]: inside the time a supervisor gives
/// the daemon to stop.
pub const DEFAULT_SHUTDOWN_SAVE_RETRY_MS: u64 = 8_000;

/// How long the requests still open once the mailbox is closed and saved have
/// to finish before a stopping daemon ends them. Another stop signal ends them
/// at once. It is fixed: the service files' stop timeouts must outlast it
/// together with the gateway's shutdown and [`DEFAULT_SHUTDOWN_SAVE_RETRY_MS`].
pub const REQUEST_DRAIN: Duration = Duration::from_secs(10);

/// Accepted values of [`TAKEOVER_COOLDOWN_VAR`], in milliseconds.
pub const TAKEOVER_COOLDOWN_RANGE: RangeInclusive<u64> = 1..=600_000;

/// Accepted values of [`SHUTDOWN_SAVE_RETRY_VAR`], in milliseconds. The floor
/// is one retry step, so a stop always tries the save at least once more.
pub const SHUTDOWN_SAVE_RETRY_RANGE: RangeInclusive<u64> = 200..=600_000;

/// A wait read from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overridden {
    /// The wait to use, in milliseconds: the variable's value, or the default
    /// when it is unset, or refused.
    pub millis: u64,
    /// Why the variable was refused, naming it, when it was set and refused.
    pub warning: Option<String>,
}

impl Overridden {
    /// The wait as a [`Duration`].
    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.millis)
    }
}

/// Read `var` through `lookup` as milliseconds within `range`, falling back to
/// `default` with a warning when it is not a whole number or is out of range.
/// An unset or blank variable is the default without a warning.
///
/// # Examples
///
/// ```
/// use mentischat::timing::millis_from;
///
/// let unset = |_: &str| None;
/// assert_eq!(millis_from(&unset, "X", 8_000, 200..=600_000).millis, 8_000);
///
/// let huge = |_: &str| Some("99999999".to_string());
/// let got = millis_from(&huge, "X", 8_000, 200..=600_000);
/// assert_eq!(got.millis, 8_000);
/// assert!(got.warning.is_some());
/// ```
pub fn millis_from(
    lookup: &impl Fn(&str) -> Option<String>,
    var: &str,
    default: u64,
    range: RangeInclusive<u64>,
) -> Overridden {
    let Some(raw) = lookup(var).filter(|v| !v.trim().is_empty()) else {
        return Overridden {
            millis: default,
            warning: None,
        };
    };
    match raw.trim().parse::<u64>() {
        Ok(n) if range.contains(&n) => Overridden {
            millis: n,
            warning: None,
        },
        _ => Overridden {
            millis: default,
            warning: Some(format!(
                "{var} must be a whole number of milliseconds from {} to {}, not {raw:?}; using {default}",
                range.start(),
                range.end()
            )),
        },
    }
}

/// The daemon's two overridable waits, read once at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonTiming {
    /// See [`TAKEOVER_COOLDOWN_VAR`].
    pub takeover_cooldown: Overridden,
    /// See [`SHUTDOWN_SAVE_RETRY_VAR`].
    pub shutdown_save_retry: Overridden,
}

impl DaemonTiming {
    /// Read both variables through `lookup`.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::timing::DaemonTiming;
    ///
    /// let t = DaemonTiming::from_env(|_| None);
    /// assert_eq!(t.takeover_cooldown.millis, 5_000);
    /// assert_eq!(t.shutdown_save_retry.millis, 8_000);
    /// ```
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            takeover_cooldown: millis_from(
                &lookup,
                TAKEOVER_COOLDOWN_VAR,
                DEFAULT_TAKEOVER_COOLDOWN_MS,
                TAKEOVER_COOLDOWN_RANGE,
            ),
            shutdown_save_retry: millis_from(
                &lookup,
                SHUTDOWN_SAVE_RETRY_VAR,
                DEFAULT_SHUTDOWN_SAVE_RETRY_MS,
                SHUTDOWN_SAVE_RETRY_RANGE,
            ),
        }
    }

    /// The warnings for every variable that was refused.
    pub fn warnings(&self) -> impl Iterator<Item = &str> {
        [&self.takeover_cooldown, &self.shutdown_save_retry]
            .into_iter()
            .filter_map(|o| o.warning.as_deref())
    }
}
