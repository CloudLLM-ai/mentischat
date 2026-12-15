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
//! for a slot while holding the table lock; [`NameTable::remove`] is called
//! after the caller has let go of the table lock, with the entry's slot
//! already set to [`Slot::Retired`].

// A bound name stays in the table, with its stream open, until the gateway
// stops or the name is deregistered: the table holds at most `--max-names`
// entries, and a restart is covered by binding a held name on first use.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::Mutex as SlotMutex;

use crate::client::handler::Bound;

/// What an [`Entry`] holds.
pub(super) enum Slot {
    /// Not bound yet: whoever locks the entry binds it.
    Vacant,
    /// Bound: this proxy state signs for the name.
    Bound(Box<Bound>),
    /// Taken out of the table (deregistered or refused). A caller that finds
    /// this looks the name up again.
    Retired,
}

/// One name's place in the table.
pub(super) struct Entry {
    /// The name as it was first asked for.
    pub(super) name: String,
    /// The proxy state, behind the guard described in the module docs.
    pub(super) slot: SlotMutex<Slot>,
    /// Serializes calls to the name across a deferred acknowledgement: a
    /// `check_inbox` that pulled mail keeps it until the live request has
    /// taken the answer and the ack is confirmed, so the next call (a
    /// `history`, say) sees the mail as read. Taken before the slot, released
    /// after it, and never held while a `check_inbox` waits for mail.
    pub(super) gate: Arc<SlotMutex<()>>,
}

/// The bound names, by lower-case name.
pub(super) struct NameTable {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
}

impl NameTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The entry for `name`, if there is one.
    pub(super) fn get(&self, name: &str) -> Option<Arc<Entry>> {
        self.entries.lock().get(&name.to_ascii_lowercase()).cloned()
    }

    /// The entry for `name`, making a vacant one when there is none.
    pub(super) fn get_or_insert(&self, name: &str) -> Arc<Entry> {
        let key = name.to_ascii_lowercase();
        self.entries
            .lock()
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Entry {
                    name: name.to_string(),
                    slot: SlotMutex::new(Slot::Vacant),
                    gate: Arc::new(SlotMutex::new(())),
                })
            })
            .clone()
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
    /// sorted. An entry whose slot is locked counts as bound, so a name that
    /// is being bound at this moment can appear in the list.
    pub(super) fn bound_names(&self) -> Vec<String> {
        let entries: Vec<Arc<Entry>> = self.entries.lock().values().cloned().collect();
        let mut names: Vec<String> = entries
            .iter()
            .filter(|e| {
                e.slot
                    .try_lock()
                    .map_or(true, |s| matches!(*s, Slot::Bound(_)))
            })
            .map(|e| e.name.clone())
            .collect();
        names.sort_by_key(|n| n.to_ascii_lowercase());
        names
    }
}
