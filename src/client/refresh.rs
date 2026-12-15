//! When to bring a secure room up to date (#40).
//!
//! A refresh of one room is several HTTP calls (rollback check, history fetch,
//! admin lookup, prune, key update). Doing it for every secure room on every
//! inbox pull costs `rooms x calls` even when nothing happened. A
//! [`RefreshPlan`] picks the rooms worth the calls:
//!
//! * a room with a **hint** (a wake-up stub on the stream, or mail in an HTTP
//!   page) is refreshed on this pull, always;
//! * a room whose last refresh **failed** is retried on the next pull, then
//!   after a growing backoff, until it succeeds, so a failed refresh is never
//!   forgotten;
//! * every room is **reconciled** once per interval and again after a stream
//!   reconnect, to catch what no hint announced (a dropped hint, a change made
//!   while offline, pruning and key updates that are due by time). At most
//!   [`RefreshPlan::max_background`] such rooms run per pull, oldest first, so
//!   one pull's latency stays bounded at 100 rooms.
//!
//! The plan only decides; it never touches a room. It takes `now` as an
//! argument so it is deterministic to test. Within one room the caller still
//! runs sync before prune before key update, so MLS epoch ordering is
//! unchanged.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often an idle room is reconciled when nothing announced a change.
pub const RECONCILE_EVERY: Duration = Duration::from_secs(60);

/// Rooms reconciled in the background (not hinted, not retried) per pull.
pub const MAX_BACKGROUND_PER_PULL: usize = 8;

/// First wait before a failed refresh is retried; doubles per failure.
pub const RETRY_BASE: Duration = Duration::from_secs(1);

/// The longest wait between retries of a failing room.
pub const RETRY_CAP: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct RoomState {
    /// A hint arrived, or a refresh failed, and no refresh has succeeded since.
    dirty: bool,
    /// When the room last refreshed successfully; `None` when never, or after
    /// a reconnect (the room is then overdue).
    last_ok: Option<Instant>,
    /// Consecutive failures since the last success.
    fails: u32,
    /// Do not retry before this, unless a new hint arrives.
    retry_at: Option<Instant>,
}

/// Which secure rooms to refresh on a pull. See the [module](self) docs.
#[derive(Debug)]
pub struct RefreshPlan {
    rooms: HashMap<String, RoomState>,
    /// Reconcile an idle room this often.
    pub reconcile_every: Duration,
    /// Background reconciles allowed per pull.
    pub max_background: usize,
}

impl Default for RefreshPlan {
    fn default() -> Self {
        Self::new(RECONCILE_EVERY, MAX_BACKGROUND_PER_PULL)
    }
}

impl RefreshPlan {
    /// A plan reconciling idle rooms every `reconcile_every`, at most
    /// `max_background` per pull.
    pub fn new(reconcile_every: Duration, max_background: usize) -> Self {
        Self {
            rooms: HashMap::new(),
            reconcile_every,
            max_background,
        }
    }

    /// Mail or a wake-up stub arrived for `room` (any case): refresh it on
    /// the next [`due`](Self::due), even inside a retry backoff, since there
    /// is new information.
    pub fn hint(&mut self, room: &str) {
        let state = self.rooms.entry(room.to_ascii_lowercase()).or_default();
        state.dirty = true;
        state.retry_at = None;
    }

    /// Every room in `known` may have mail no hint announced (the daemon
    /// dropped some from a full room, so its stubs never arrived): refresh
    /// them all on the next [`due`](Self::due).
    pub fn hint_all(&mut self, known: &[String]) {
        for room in known {
            self.hint(room);
        }
    }

    /// The stream (re)connected: events may have been missed, so every room
    /// becomes overdue for a reconcile.
    pub fn reconnected(&mut self) {
        for state in self.rooms.values_mut() {
            state.last_ok = None;
        }
    }

    /// The rooms to refresh now, out of `known` (the client's secure rooms),
    /// in the order to refresh them: hinted and retried rooms first, then up
    /// to `max_background` overdue rooms, never-refreshed first, then oldest.
    /// A room not in `known` is forgotten.
    pub fn due(&mut self, known: &[String], now: Instant) -> Vec<String> {
        self.rooms.retain(|room, _| known.iter().any(|k| k == room));
        let mut urgent = Vec::new();
        let mut overdue: Vec<(Option<Instant>, &String)> = Vec::new();
        for room in known {
            let state = self.rooms.entry(room.clone()).or_default();
            let backing_off = state.retry_at.is_some_and(|t| now < t);
            if backing_off {
                continue;
            }
            if state.dirty {
                urgent.push(room.clone());
            } else if state
                .last_ok
                .is_none_or(|t| now.saturating_duration_since(t) >= self.reconcile_every)
            {
                overdue.push((state.last_ok, room));
            }
        }
        overdue.sort();
        urgent.extend(
            overdue
                .into_iter()
                .take(self.max_background)
                .map(|(_, room)| room.clone()),
        );
        urgent
    }

    /// Record how refreshing `room` went. Success clears the hint and the
    /// failure count; failure keeps the room dirty and sets the next retry.
    pub fn done(&mut self, room: &str, ok: bool, now: Instant) {
        let state = self.rooms.entry(room.to_ascii_lowercase()).or_default();
        if ok {
            *state = RoomState {
                last_ok: Some(now),
                ..RoomState::default()
            };
            return;
        }
        state.dirty = true;
        state.fails = state.fails.saturating_add(1);
        // The first failure retries on the next pull (a rejoin or re-add
        // often completes between two pulls, with no hint to announce it);
        // only a room that keeps failing backs off.
        let wait = match state.fails {
            0 | 1 => Duration::ZERO,
            n => RETRY_BASE
                .saturating_mul(1u32 << (n - 2).min(16))
                .min(RETRY_CAP),
        };
        state.retry_at = Some(now + wait);
    }
}
