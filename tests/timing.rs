//! The daemon's overridable real-time waits: their production defaults, the
//! bounds that refuse zero and absurd values, and the daemon refusing a bad
//! value with a warning in its log instead of failing or waiting zero.

mod common;

use std::time::Duration;

use common::process::{command, Running};
use mentischat::bus::{LeaseTiming, TAKEOVER_COOLDOWN_MS};
use mentischat::client::gateway::supervisor::DRAIN_TIMEOUT;
use mentischat::timing::{
    millis_from, DaemonTiming, SHUTDOWN_SAVE_RETRY_RANGE, SHUTDOWN_SAVE_RETRY_VAR,
    TAKEOVER_COOLDOWN_RANGE, TAKEOVER_COOLDOWN_VAR,
};

fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |var| {
        pairs
            .iter()
            .find(|(k, _)| *k == var)
            .map(|(_, v)| (*v).to_string())
    }
}

/// Production behaviour is the default: five seconds to keep a taken stream,
/// eight to retry a refused save, three between notify frames, and a gateway
/// drain longer than the longest wait.
#[test]
fn test_production_defaults_are_unchanged() {
    let timing = DaemonTiming::from_env(|_| None);
    assert_eq!(timing.takeover_cooldown.millis, 5_000);
    assert_eq!(timing.shutdown_save_retry.millis, 8_000);
    assert_eq!(timing.warnings().count(), 0);
    assert_eq!(TAKEOVER_COOLDOWN_MS, 5_000);
    assert_eq!(LeaseTiming::default().takeover_cooldown_ms, 5_000);
    assert_eq!(mentischat::notify::COOLDOWN, Duration::from_secs(3));
    assert_eq!(DRAIN_TIMEOUT, Duration::from_secs(12));
    assert_eq!(
        timing.shutdown_save_retry.duration(),
        Duration::from_secs(8)
    );
}

/// A value inside the range is used as it is, whitespace trimmed.
#[test]
fn test_values_inside_the_range_are_used() {
    let got = millis_from(
        &env(&[(TAKEOVER_COOLDOWN_VAR, " 750 ")]),
        TAKEOVER_COOLDOWN_VAR,
        5_000,
        TAKEOVER_COOLDOWN_RANGE,
    );
    assert_eq!((got.millis, got.warning), (750, None));
    for edge in ["1", "600000"] {
        let got = millis_from(
            &|_: &str| Some(edge.to_string()),
            TAKEOVER_COOLDOWN_VAR,
            5_000,
            TAKEOVER_COOLDOWN_RANGE,
        );
        assert_eq!(got.millis.to_string(), edge);
    }
}

/// Zero, absurd, negative and non-numeric values fall back to the default and
/// say which variable was refused; a blank value is unset.
#[test]
fn test_bad_values_fall_back_to_the_default_with_a_warning() {
    for (var, default, range) in [
        (TAKEOVER_COOLDOWN_VAR, 5_000, TAKEOVER_COOLDOWN_RANGE),
        (SHUTDOWN_SAVE_RETRY_VAR, 8_000, SHUTDOWN_SAVE_RETRY_RANGE),
    ] {
        for bad in ["0", "-5", "abc", "1.5", "600001", "99999999999999999999999"] {
            let got = millis_from(
                &|_: &str| Some(bad.to_string()),
                var,
                default,
                range.clone(),
            );
            assert_eq!(got.millis, default, "{var}={bad}");
            let warning = got
                .warning
                .unwrap_or_else(|| panic!("{var}={bad}: no warning"));
            assert!(warning.contains(var) && warning.contains(bad), "{warning}");
        }
        let blank = millis_from(&|_: &str| Some("  ".into()), var, default, range);
        assert_eq!((blank.millis, blank.warning), (default, None));
    }
    // The save retry never goes below one retry step (200 ms).
    let low = millis_from(
        &|_: &str| Some("199".into()),
        SHUTDOWN_SAVE_RETRY_VAR,
        8_000,
        SHUTDOWN_SAVE_RETRY_RANGE,
    );
    assert_eq!(low.millis, 8_000);
}

/// A daemon given a refused value still starts, warns in its log, and exits
/// cleanly.
#[test]
fn test_the_daemon_warns_about_a_refused_wait_and_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = command(dir.path());
    cmd.env(TAKEOVER_COOLDOWN_VAR, "0")
        .env(SHUTDOWN_SAVE_RETRY_VAR, "soon");
    let daemon = Running::start(cmd);
    let (status, log) = daemon.terminate_with_log();
    assert_eq!(status.code(), Some(0), "{log:?}");
    for var in [TAKEOVER_COOLDOWN_VAR, SHUTDOWN_SAVE_RETRY_VAR] {
        assert!(log.iter().any(|l| l.contains(var)), "{var}: {log:?}");
    }
}
