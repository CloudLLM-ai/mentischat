//! Which secure rooms a pull refreshes (#40): idle pulls do no work, hints and
//! failures are never lost, reconnects and the periodic sweep reconcile what no
//! hint announced, and one pull's work stays bounded at 100 rooms.
//! Deterministic: every call takes the clock as an argument.
#![cfg(feature = "e2e")]

use std::time::{Duration, Instant};

use mentischat::client::refresh::{RefreshPlan, RETRY_BASE};

fn rooms(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("room{i:03}")).collect()
}

/// Run every due refresh as a success until nothing is due.
fn settle(plan: &mut RefreshPlan, known: &[String], now: Instant) {
    loop {
        let due = plan.due(known, now);
        if due.is_empty() {
            return;
        }
        for room in due {
            plan.done(&room, true, now);
        }
    }
}

/// An idle pull at 1, 10 and 100 rooms makes no refresh calls once settled.
#[test]
fn an_idle_pull_refreshes_nothing_at_any_room_count() {
    for n in [1, 10, 100] {
        let (mut plan, known, t0) = (RefreshPlan::default(), rooms(n), Instant::now());
        settle(&mut plan, &known, t0);
        let soon = t0 + Duration::from_secs(5);
        assert!(plan.due(&known, soon).is_empty(), "{n} rooms");
    }
}

/// One active room costs one refresh whatever the room count.
#[test]
fn a_hint_refreshes_only_its_room() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(100), Instant::now());
    settle(&mut plan, &known, t0);
    plan.hint("ROOM042");
    assert_eq!(plan.due(&known, t0), vec!["room042".to_string()]);
    plan.done("room042", true, t0);
    assert!(plan.due(&known, t0).is_empty());
}

/// A failed refresh is retried on the next pull (a rejoin completes between
/// pulls with no hint), then after a backoff that a new hint skips; it is never
/// forgotten.
#[test]
fn a_failed_refresh_is_retried_next_pull_then_after_backoff_and_a_hint_skips_it() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(3), Instant::now());
    settle(&mut plan, &known, t0);
    plan.hint("room001");
    assert_eq!(plan.due(&known, t0), vec!["room001".to_string()]);
    plan.done("room001", false, t0);
    assert_eq!(
        plan.due(&known, t0),
        vec!["room001".to_string()],
        "next pull"
    );
    plan.done("room001", false, t0);
    assert!(plan.due(&known, t0).is_empty(), "inside the backoff");
    assert_eq!(
        plan.due(&known, t0 + RETRY_BASE),
        vec!["room001".to_string()]
    );
    plan.done("room001", false, t0 + RETRY_BASE);
    assert!(plan.due(&known, t0 + RETRY_BASE).is_empty(), "doubled");
    plan.hint("room001");
    assert_eq!(plan.due(&known, t0 + RETRY_BASE).len(), 1, "hint wins");
    plan.done("room001", true, t0 + RETRY_BASE);
    assert!(plan.due(&known, t0 + RETRY_BASE * 10).is_empty());
}

/// A dropped hint is caught by the periodic sweep, once per interval.
#[test]
fn the_periodic_sweep_catches_what_no_hint_announced() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(4), Instant::now());
    settle(&mut plan, &known, t0);
    let later = t0 + plan.reconcile_every;
    assert_eq!(plan.due(&known, later).len(), 4);
    for room in &known {
        plan.done(room, true, later);
    }
    assert!(plan.due(&known, later + Duration::from_secs(1)).is_empty());
}

/// After a reconnect every room is reconciled, but at most
/// `max_background` per pull, oldest first, so tail latency is bounded.
#[test]
fn a_reconnect_reconciles_every_room_in_bounded_steps() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(100), Instant::now());
    settle(&mut plan, &known, t0);
    plan.reconnected();
    let mut seen = std::collections::HashSet::new();
    let mut pulls = 0;
    loop {
        let due = plan.due(&known, t0);
        if due.is_empty() {
            break;
        }
        assert!(due.len() <= plan.max_background, "bounded per pull");
        pulls += 1;
        for room in due {
            assert!(seen.insert(room.clone()), "{room} twice");
            plan.done(&room, true, t0);
        }
    }
    assert_eq!(seen.len(), 100);
    assert_eq!(pulls, 100usize.div_ceil(plan.max_background));
}

/// Hinted rooms are never starved by the background cap.
#[test]
fn hinted_rooms_run_ahead_of_the_background_sweep() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(100), Instant::now());
    plan.hint("room099");
    let due = plan.due(&known, t0);
    assert_eq!(due[0], "room099");
    assert_eq!(due.len(), 1 + plan.max_background);
}

/// Mail the daemon dropped from a full room (a `skipped` count) may have
/// carried secure-room stubs no hint announced: every known room is refreshed.
#[test]
fn skipped_mail_hints_every_known_room() {
    let (mut plan, known, t0) = (RefreshPlan::default(), rooms(20), Instant::now());
    settle(&mut plan, &known, t0);
    let soon = t0 + Duration::from_secs(5);
    assert!(plan.due(&known, soon).is_empty());
    plan.hint_all(&known);
    assert_eq!(plan.due(&known, soon).len(), known.len());
}

/// A room the client no longer has is forgotten.
#[test]
fn a_departed_room_is_forgotten() {
    let (mut plan, t0) = (RefreshPlan::default(), Instant::now());
    plan.hint("gone");
    assert!(plan
        .due(&["kept".to_string()], t0)
        .contains(&"kept".to_string()));
    assert!(!plan
        .due(&["kept".to_string()], t0)
        .contains(&"gone".to_string()));
}
