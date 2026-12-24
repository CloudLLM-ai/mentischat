//! Parked `check_inbox` pulls: one [`Signal`] per agent, a [`Notify`] senders
//! poke and a count of the pulls waiting on it.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::{watch, Notify};

use super::model::{Presence, WakeEvidence};

/// The rooms an agent may have unread or skipped mail in, so a pull looks at
/// those instead of every room the agent is in.
///
/// Invariant: a member with unread or skipped room messages is in `rooms`, or
/// `all` is set, or a pull holding the taken set is about to put it back. The
/// room adds its name when a member goes from nothing waiting to something
/// (under the room's lock), and a pull puts back each room it leaves
/// something in. Names may repeat or go stale; a pull tolerates both. `all`
/// starts set so mail restored from a snapshot is found by the first pull.
#[derive(Debug)]
pub(super) struct Hot {
    /// Look at every room the agent is in.
    pub all: bool,
    /// Names (as the room was created) of rooms to look at.
    pub rooms: Vec<Arc<str>>,
}

impl Default for Hot {
    fn default() -> Self {
        Self {
            all: true,
            rooms: Vec::new(),
        }
    }
}

/// What a send wakes. Lives as long as its agent is on the roster; a pull
/// holds an [`Arc`] to it so it can wait without holding the bus lock.
#[derive(Debug)]
pub(super) struct Signal {
    /// Woken with `notify_one` per send (the oldest parked pull only) and
    /// with `notify_waiters` when the agent leaves or the bus closes. A pull
    /// creates and enables its `Notified` before it checks the inbox, so a
    /// send that lands in between is never missed; a `notify_one` with no
    /// one waiting is kept as a permit for the next pull.
    pub notify: Notify,
    /// Pulls parked right now. Raised under the bus lock (so the cap holds)
    /// and lowered by [`ParkGuard`] from wherever the pull ends.
    parked: AtomicUsize,
    /// See [`Hot`]. A leaf lock: nothing is locked while it is held.
    hot: Mutex<Hot>,
    /// Notify sockets open right now (see [`WatchGuard`]). Raised and
    /// lowered only by a [`WatchGuard`].
    watchers: AtomicUsize,
    /// Streams open right now: the subset of `parked` that never times out.
    /// A new stream takes over the one before it, which then ends, so more
    /// than one only lasts the moment the old one notices.
    streams: AtomicUsize,
    /// Streams opened while another was still open: two sessions using one
    /// name. Only ever raised.
    takeovers: AtomicU64,
    /// A counter bumped once per event a notify socket should look at: mail
    /// landed for the agent, or the agent left or the bus closed. A socket
    /// keeps its own receiver, so any number of sockets each see every bump
    /// (or the latest, when several land between two looks), and none takes
    /// a wake away from a parked pull, which has its own [`Notify`].
    mail: watch::Sender<u64>,
    /// Bumped when the operator disconnects the agent: every notify socket
    /// open at that moment ends (see [`Signal::disconnect_sockets`]).
    kick: watch::Sender<u64>,
}

impl Default for Signal {
    fn default() -> Self {
        Self {
            notify: Notify::new(),
            parked: AtomicUsize::new(0),
            hot: Mutex::new(Hot::default()),
            watchers: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            takeovers: AtomicU64::new(0),
            mail: watch::channel(0).0,
            kick: watch::channel(0).0,
        }
    }
}

impl Signal {
    /// Note that `room` has something waiting for this agent.
    pub(super) fn mark_room(&self, room: &Arc<str>) {
        let mut hot = self.hot.lock();
        if !hot.rooms.iter().any(|r| Arc::ptr_eq(r, room)) {
            hot.rooms.push(room.clone());
        }
    }

    /// Take the set of rooms to look at, leaving it empty.
    pub(super) fn take_hot(&self) -> Hot {
        std::mem::replace(
            &mut *self.hot.lock(),
            Hot {
                all: false,
                rooms: Vec::new(),
            },
        )
    }

    /// Pulls parked right now.
    pub(super) fn parked(&self) -> usize {
        self.parked.load(Relaxed)
    }

    /// Notify sockets open right now.
    pub(super) fn watching(&self) -> usize {
        self.watchers.load(Relaxed)
    }

    /// Streams open right now.
    pub(super) fn streams(&self) -> usize {
        self.streams.load(Relaxed)
    }

    /// What is attending to this agent's mail right now, as one value.
    pub(super) fn presence(&self) -> Presence {
        let streams = self.streams();
        let watchers = self.watching();
        let pulls = self.parked().saturating_sub(streams);
        let wake = if watchers > 0 {
            WakeEvidence::Watcher
        } else if pulls > 0 {
            WakeEvidence::Pull
        } else if streams > 0 {
            WakeEvidence::Stream
        } else {
            WakeEvidence::None
        };
        Presence {
            wake,
            listening: streams + watchers + pulls > 0,
            streams,
            watchers,
            pulls,
            takeovers: self.takeovers.load(Relaxed),
        }
    }

    /// Note that a stream is opening while `streams()` says another is open.
    pub(super) fn note_takeover(&self) {
        if self.streams() > 0 {
            self.takeovers.fetch_add(1, Relaxed);
        }
    }

    /// True when something is attending to this agent's mail right now: a
    /// parked pull, a stream (which counts as parked) or a notify socket.
    /// This is what a send reports as `notified`.
    pub(super) fn listening(&self) -> bool {
        self.parked() > 0 || self.watching() > 0
    }

    /// Tell the notify sockets something happened (mail landed, the agent
    /// left, the bus closed). A no-op, and no lock taken, when none is open.
    pub(super) fn ring(&self) {
        if self.watching() > 0 {
            self.mail.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// End every notify socket open on this agent: each sees its
    /// [`subscribe_kick`](Self::subscribe_kick) receiver change and closes.
    pub(super) fn disconnect_sockets(&self) {
        self.kick.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// How many times the operator has disconnected this agent: a parked pull
    /// that sees it change since it began ends early.
    pub(super) fn disconnects(&self) -> u64 {
        *self.kick.borrow()
    }

    /// A receiver that resolves when [`disconnect_sockets`](Self::disconnect_sockets)
    /// is called after this point, for a new notify socket.
    pub(super) fn subscribe_kick(&self) -> watch::Receiver<u64> {
        self.kick.subscribe()
    }

    /// A receiver that has already seen everything rung so far, for a new
    /// notify socket.
    pub(super) fn subscribe(&self) -> watch::Receiver<u64> {
        self.mail.subscribe()
    }
}

/// One open notify socket. Dropping it, however the socket ends, frees its
/// slot toward `MAX_NOTIFY_PER_AGENT` and stops it counting as attending to
/// the agent's mail (for the idle sweep and for `notified` receipts).
#[derive(Debug)]
pub(super) struct WatchGuard {
    signal: Arc<Signal>,
}

impl WatchGuard {
    /// Count a notify socket on `signal`, unless `max` are open already (then
    /// the number that were). Unlike a pull's slot, a refused socket never
    /// counts, not even for an instant, so a flood of refused sockets cannot
    /// make sends report `notified` or hold the sweep off.
    pub(super) fn try_new(signal: Arc<Signal>, max: usize) -> Result<Self, usize> {
        // A compare-exchange loop, not `fetch_add` and undo: see above.
        let mut open = signal.watchers.load(Relaxed);
        loop {
            if open >= max {
                return Err(open);
            }
            match signal
                .watchers
                .compare_exchange_weak(open, open + 1, Relaxed, Relaxed)
            {
                Ok(_) => return Ok(Self { signal }),
                Err(now) => open = now,
            }
        }
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.signal.watchers.fetch_sub(1, Relaxed);
    }
}

/// One parked pull. Dropping it, however the pull ends (woken, timed out,
/// or its client went away and the future was dropped), frees its slot
/// toward `MAX_WAITERS_PER_AGENT` and stops it counting as parked.
///
/// A pull dropped after a send had woken it does not swallow that wake:
/// `Notify` hands a `notify_one` that reached a dropped `Notified` to the
/// next waiter, or keeps it as a permit when there is none.
#[derive(Debug)]
pub(super) struct ParkGuard {
    signal: Arc<Signal>,
    /// Whether this guard is a stream, which is also counted in `streams`.
    stream: bool,
}

impl ParkGuard {
    /// Count a long-lived waiter (a stream) as parked on `signal`, with no
    /// cap: it holds one slot for as long as the guard lives, so sends wake it
    /// and the sweep leaves its agent alone.
    pub(super) fn held(signal: Arc<Signal>) -> Self {
        signal.parked.fetch_add(1, Relaxed);
        signal.streams.fetch_add(1, Relaxed);
        Self {
            signal,
            stream: true,
        }
    }

    /// Count a pull as parked on `signal`, unless `max` are parked already
    /// (then the number that were).
    ///
    /// A pull takes its slot *before* it looks at the inbox: a send that
    /// lands in between then sees the pull as parked and wakes it, instead
    /// of skipping the wake because nobody was counted yet.
    pub(super) fn try_new(signal: Arc<Signal>, max: usize) -> Result<Self, usize> {
        let before = signal.parked.fetch_add(1, Relaxed);
        let guard = Self {
            signal,
            stream: false,
        };
        if before >= max {
            return Err(before);
        }
        Ok(guard)
    }
}

impl Drop for ParkGuard {
    fn drop(&mut self) {
        self.signal.parked.fetch_sub(1, Relaxed);
        if self.stream {
            self.signal.streams.fetch_sub(1, Relaxed);
        }
    }
}
