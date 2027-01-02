//! The service managers' stop timeouts leave room for the longest clean stop:
//! the gateway's shutdown, the retried save and the time open requests get.
//! A shorter one would kill the daemon while it is still stopping.
#![cfg(feature = "e2e")]

use mentischat::client::gateway::supervisor::SHUTDOWN_TIMEOUT;
use mentischat::timing::{DEFAULT_SHUTDOWN_SAVE_RETRY_MS, REQUEST_DRAIN};
use std::time::Duration;

/// The whole number that follows `marker` in `text`.
fn number_after(text: &str, marker: &str) -> u64 {
    let rest = text.split(marker).nth(1).expect(marker).trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().expect(marker)
}

/// Both shipped service files outlast every wait of a clean stop together.
#[test]
fn the_service_files_outlast_the_longest_clean_stop() {
    let longest =
        SHUTDOWN_TIMEOUT + Duration::from_millis(DEFAULT_SHUTDOWN_SAVE_RETRY_MS) + REQUEST_DRAIN;
    let unit = include_str!("../systemd/mentischat.service");
    let plist = include_str!("../launchd/com.mentischat.plist");
    let plist: String = plist.split_whitespace().collect();
    for (file, seconds) in [
        ("systemd", number_after(unit, "\nTimeoutStopSec=")),
        (
            "launchd",
            number_after(&plist, "<key>ExitTimeOut</key><integer>"),
        ),
    ] {
        assert!(
            Duration::from_secs(seconds) > longest,
            "{file} kills the daemon after {seconds} s, but a clean stop may take {longest:?}"
        );
    }
}
