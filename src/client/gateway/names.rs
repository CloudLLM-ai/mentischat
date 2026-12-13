//! The gateway's table of bound names.
//!
//! Names belong to the gateway, not to an MCP session: a provider may open a
//! new session at any point in a conversation, and Claude carries on a
//! conversation with no `initialize` at all. Each name that has been
//! registered (or taken back, see the gateway module) has an [`Entry`] here
//! with the proxy state that signs for it.
//!
//! # Locking
//!
//! The table's own lock is a `parking_lot` mutex held only to look an entry
//! up, insert one or remove one; it is never held across an `.await`. Each
//! entry has one `tokio::sync::Mutex` around its [`Slot`], and that guard is
//! held across the whole call made as the name, binding included. That is
//! the one guard held across an `.await`, deliberately: it makes calls to one
//! name run one at a time, so two callers acting as the same agent cannot
//! interleave a `check_inbox` and its acknowledgement, or bind the same key
//! folder twice. Calls to different names run at the same time.
//!
//! Lock order: the table lock, released, then an entry's slot. No task waits
//! for a slot while holding the table lock: [`NameTable::sweep`] holds the
//! table lock and only `try_lock`s a slot, and [`NameTable::remove`] is
//! called after the caller has let go of the slot.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Mutex as SlotMutex;

use crate::client::handler::Bound;

/// What an [`Entry`] holds.
pub(super) enum Slot {
    /// Not bound yet: whoever locks the entry binds it.
    Vacant,
    /// Bound: this proxy state signs for the name.
    Bound(Box<Bound>),
    /// Taken out of the table (idle, deregistered or refused). A caller that
    /// finds this looks the name up again.
    Retired,
}

/// One name's place in the table.
pub(super) struct Entry {
    /// The name as it was first asked for.
    pub(super) name: String,
    /// Milliseconds since the table was made at the entry's last use.
    last_used: AtomicU64,
    /// The proxy state, behind the guard described in the module docs.
    pub(super) slot: SlotMutex<Slot>,
}

/// The bound names, by lower-case name.
pub(super) struct NameTable {
    started: Instant,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
}

impl NameTable {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The entry for `name`, if there is one.
    pub(super) fn get(&self, name: &str) -> Option<Arc<Entry>> {
        self.entries.lock().get(&name.to_ascii_lowercase()).cloned()
    }

    /// The entry for `name`, making a vacant one when there is none.
    pub(super) fn get_or_insert(&self, name: &str) -> Arc<Entry> {
        let key = name.to_ascii_lowercase();
        let now = self.now_ms();
        self.entries
            .lock()
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Entry {
                    name: name.to_string(),
                    last_used: AtomicU64::new(now),
                    slot: SlotMutex::new(Slot::Vacant),
                })
            })
            .clone()
    }

    /// Record a use of `entry`, which pushes back its idle expiry.
    pub(super) fn touch(&self, entry: &Entry) {
        entry.last_used.store(self.now_ms(), Ordering::Relaxed);
    }

    /// Take `entry` out of the table if it is still the one there. The
    /// caller has already set its slot to [`Slot::Retired`].
    pub(super) fn remove(&self, entry: &Arc<Entry>) {
        let key = entry.name.to_ascii_lowercase();
        let mut entries = self.entries.lock();
        if entries.get(&key).is_some_and(|e| Arc::ptr_eq(e, entry)) {
            entries.remove(&key);
        }
    }

    /// The names of the bound entries, in the spelling they were bound with,
    /// sorted.
    pub(super) fn bound_names(&self) -> Vec<String> {
        let entries: Vec<Arc<Entry>> = self.entries.lock().values().cloned().collect();
        let mut names: Vec<String> = entries
            .iter()
            .filter(|e| e.slot.try_lock().map_or(true, |s| matches!(*s, Slot::Bound(_))))
            .map(|e| e.name.clone())
            .collect();
        names.sort_by_key(|n| n.to_ascii_lowercase());
        names
    }

    /// Drop every entry idle for at least `idle` that no call is using: its
    /// stream closes and its key folder's lock is released. The name stays
    /// registered at the daemon; the next call as it takes it back. Returns
    /// how many entries went.
    pub(super) fn sweep(&self, idle: Duration) -> usize {
        let limit = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        let now = self.now_ms();
        let mut entries = self.entries.lock();
        let before = entries.len();
        entries.retain(|_, entry| {
            if now.saturating_sub(entry.last_used.load(Ordering::Relaxed)) < limit {
                return true;
            }
            // In use (the slot is locked) means not idle.
            match entry.slot.try_lock() {
                Ok(mut slot) => {
                    *slot = Slot::Retired;
                    false
                }
                Err(_) => true,
            }
        });
        before - entries.len()
    }
}
