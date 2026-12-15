//! The gateway's state as `/health`, the dashboard and the terminal view
//! read it: the JSON and the one-line summary of each state, and the detail a
//! retry carries.

use std::time::{Duration, SystemTime};

use mentischat::gateway_link::{GatewayState, RetryReason, MAX_DETAIL_CHARS};
use serde_json::json;

fn in_secs(now: SystemTime, secs: u64) -> SystemTime {
    now + Duration::from_secs(secs)
}

#[test]
fn each_state_has_a_json_and_a_summary() {
    let now = SystemTime::now();
    let addr = "127.0.0.1:9482".parse().unwrap();
    for (state, json, line) in [
        (GatewayState::Off, json!({"state": "off"}), "off"),
        (
            GatewayState::Starting,
            json!({"state": "starting"}),
            "starting",
        ),
        (
            GatewayState::Serving { addr },
            json!({"state": "serving", "addr": "127.0.0.1:9482"}),
            "serving 127.0.0.1:9482",
        ),
        (
            GatewayState::Stopped,
            json!({"state": "stopped"}),
            "stopped",
        ),
        (
            GatewayState::retrying(
                RetryReason::BindFailed,
                "bind 127.0.0.1:9482: Address already in use",
                in_secs(now, 20),
            ),
            json!({
                "state": "retrying",
                "reason": "could not start listening",
                "detail": "bind 127.0.0.1:9482: Address already in use",
                "retryInSecs": 20,
            }),
            "retrying in 20s: bind 127.0.0.1:9482: Address already in use",
        ),
    ] {
        assert_eq!(state.to_json(now), json);
        assert_eq!(state.summary(now), line);
    }
}

#[test]
fn a_retry_without_a_detail_shows_its_reason() {
    let now = SystemTime::now();
    let state = GatewayState::retrying(RetryReason::TimedOut, "", in_secs(now, 3));
    assert_eq!(state.summary(now), "retrying in 3s: the start timed out");
    assert_eq!(state.to_json(now)["reason"], "the start timed out");
    assert_eq!(state.to_json(now)["detail"], "");
}

#[test]
fn a_retry_past_its_time_reports_zero_seconds() {
    let now = SystemTime::now();
    let state = GatewayState::retrying(RetryReason::Ended, "x", now - Duration::from_secs(5));
    assert_eq!(state.to_json(now)["retryInSecs"], 0);
    assert_eq!(state.summary(now), "retrying in 0s: x");
}

#[test]
fn a_detail_is_one_line_of_at_most_the_cap() {
    let now = SystemTime::now();
    let long = format!("a\nb\tc{}", "é".repeat(MAX_DETAIL_CHARS * 2));
    let GatewayState::Retrying { detail, .. } =
        GatewayState::retrying(RetryReason::Ended, &long, now)
    else {
        unreachable!()
    };
    assert_eq!(detail.chars().count(), MAX_DETAIL_CHARS);
    assert!(detail.starts_with("a b c"), "{detail}");
    assert!(!detail.chars().any(char::is_control));
}
