//! Correctness checks shared by the room benchmarks, outside the timed work.

use mentischat::bus::Bus;
use mentischat::names::AgentName;

/// Account for every post, including evictions reported by bounded rooms.
/// A broken cursor must fail the benchmark instead of spinning indefinitely.
pub async fn check_backlog(bus: &Bus, reader: &AgentName, expected: u64) {
    let mut total = 0u64;
    loop {
        let page = bus.check_inbox(reader, 0).await.expect("drain");
        let count = page.messages.len() as u64 + page.skipped;
        total += count;
        if page.remaining == 0 {
            assert_eq!(total, expected, "wrong backlog for {reader:?}");
            return;
        }
        assert!(
            count > 0 && total < expected,
            "invalid backlog for {reader:?}"
        );
    }
}
