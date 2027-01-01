//! The mailbox: roster, caps, read marking, blocking pulls, history, held
//! names, and expiry of read mail and idle agents.
//!
//! Everything lives in memory in one `State`, split so that independent
//! conversations never wait on each other: a roster `RwLock` (read-locked on
//! the hot path), one `Mutex` per agent for its unread queue, one per
//! conversation log, a small one for the order mail was read in, and atomics
//! for the global counts. Each operation is a few short synchronous critical
//! sections (no I/O, no `.await`), taken in the order `state.rs` documents,
//! and responses are built after every lock is released.
//!
//! Mail between two agents is a conversation log of `Arc`'d messages; each
//! recipient keeps a queue of its unread ones, so pulling, and the caps
//! on unread mail, never scan anything. A blocking pull waits on its agent's
//! [`tokio::sync::Notify`] rather than on a lock: it enables the wake
//! first, checks the inbox, then waits, so a send that lands in between
//! cannot be missed.
//!
//! Names compare without regard to ASCII case: the roster, held names and
//! conversations are keyed by [`AgentName::folded`]. Responses use the
//! spelling the roster stores.
//!
//! The library bus keeps everything in memory. The daemon attaches a SQLite
//! [`Store`] (see [`Bus::with_store`]) unless it runs with
//! `MENTISCHAT_PERSIST=0`: rooms and agents are saved as they change and
//! [`Bus::close`] saves the whole mailbox, which the next start restores. A
//! legacy `snapshot.json` is read once, kept until the store holds its state,
//! and then deleted. [`Bus::with_journal`] adds an opt-in SQLite journal of
//! direct and room mail and acknowledged positions; see the `journal`
//! module's commit, dedup, ACK and retention rules.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::errors::TakenReason;
use crate::names::{AgentName, RoomName};
use crate::signed::{deregister_payload_for, reclaim_payload_for};

mod clock;
mod convos;
mod db;
mod delivery;
mod gate;
mod health;
mod home;
mod journal;
mod keyring;
mod lease;
mod live;
mod log;
mod model;
mod notify;
mod operator;
mod ownership;
mod park;
#[cfg(test)]
mod read_gate;
mod retry;
pub(crate) use retry::Destination;
mod role;
mod rooms;
mod sharded;
mod signed;
mod signed_persist;
mod snapshot;
mod state;
mod stream;
mod system;
mod topics;
mod traffic;

pub use clock::{now_rfc3339, rfc3339};
pub use db::{
    remove_store_files, AgentStatRow, AuditEvent, LatencySummary, RoomStatRow, StatsBucket,
    StatsReport, StatsTotals, StatsWindow, Store, StoreError, STORE_FILE,
};
pub use health::{PersistenceHealth, PersistenceStatus, StoreFault};
pub use journal::{
    JournalConfig, JournalHealth, JournalMode, JournalStats, JournalSync, ParseJournalSyncError,
};
pub(crate) use keyring::roles_are_bound as registry_roles_are_bound;
pub use keyring::{KeyRegistryLoad, KEY_REGISTRY_FILE};
pub use lease::{LeaseTiming, SessionId, LEASE_GRACE_MS, TAKEOVER_COOLDOWN_MS};
pub use live::{LiveAgent, LiveGuard, LiveMessage, LiveRoom, LiveView, LIVE_TAP_CAPACITY};
pub use model::OperatorSelf;
pub use model::{
    parse_duration, AgentOverview, AgentRole, DiscardOutcome, HistoryPage, InboxPage, KeyProof,
    Message, Overview, ParseAgentRoleError, Presence, Reach, RegisterOutcome, Registration,
    Retention, RosterEntry, RosterListing, SendReceipt, Stats, SweepOutcome, WaitingMail,
    WakeEvidence, MAX_BATCH, MAX_BODY_BYTES, MAX_DESCRIPTION_BYTES, MAX_METADATA_BYTES,
    MAX_PENDING_PER_AGENT, MAX_RETURN_BYTES, MAX_ROSTER, MAX_TOTAL_MESSAGES, MAX_WAITERS_PER_AGENT,
    MAX_WAIT_MS,
};
pub use model::{
    LeaveOutcome, RoomEntry, RoomInfo, RoomListing, DEFAULT_ROOM_CAPACITY, MAX_RETAINED_BYTES,
    MAX_ROOMS, MESSAGE_OVERHEAD_BYTES,
};
pub use model::{PullLease, ACTIVE_WINDOW, MAX_PULL_LEASE_MS};
pub use model::{ACK_NOT_COMMITTED, MAX_DIGEST_NAMES, MAX_NOTIFY_PER_AGENT};
pub use model::{
    MAX_LIMITED_PAGE_BYTES, MAX_OVERVIEW_AGENTS, MAX_PAGE, MAX_ROOMS_PER_AGENT, MAX_ROOM_MEMBERS,
    MAX_STREAM_BYTES, MAX_STREAM_IN_FLIGHT,
};
pub use notify::{MailDigest, NotifySession};
pub use operator::{
    AgentRemoval, Disconnected, OperatorAgent, OperatorGap, OperatorMember, OperatorRoom,
    OperatorRoomMessage, OperatorRoomRef, OperatorView, PRE_0_6_BACKUP,
};
pub use role::RoleOutcome;
pub use signed::{
    Ban, KeyBinding, KeyPackageOffer, KeyPackageStock, Role, SignedMember, SignedOutcome,
    SignedRequest, SignedRoomInfo, Unseated, MAX_BANS, MAX_KEY_PACKAGES, MAX_KEY_PACKAGE_BYTES,
    MAX_WELCOME_BYTES, PUBLIC_JOINS_PER_KEY, PUBLIC_JOINS_PER_MINUTE, PUBLIC_SENDS_PER_MINUTE,
    RATE_WINDOW_MS, TAKES_PER_MINUTE, TAKES_PER_REQUESTER,
};
pub use signed_persist::{
    verify_signed_record, verify_signed_record_in, verify_signed_record_with, RecordSummary,
};
pub use snapshot::{remove_snapshot, SnapshotError};
pub use stream::{AckReport, Push, PushFrame, StreamSession};
pub use system::{ParseSystemRoomError, SystemRoom};
pub use topics::{TopicChange, TopicClosed, TopicList};
pub use traffic::{
    Activity, ActivityKind, TrafficLog, ACTIVITY_CAPACITY, ACTIVITY_WATCH_MS, PREVIEW_CHARS,
};

use clock::{rfc3339_ms, unix_ms, Clock};
use delivery::{history_page, history_rows};
use log::{json_len, Msg};
use ownership::{ownership, Ownership};
use park::{ParkGuard, Signal};
use state::{
    Agent, AgentMeta, Key, NameFate, Page, PullAck, Pulled, RemoveFail, RemoveGuard, State,
};

type MailErr = crate::errors::MailboxError;

/// What one pass over a pull's inbox found.
enum Pull {
    /// A page of mail, or an empty page because the deadline passed.
    Ready(Taken),
    /// The agent left and came back under a new entry: wait on its signal
    /// instead.
    Retarget(Arc<Signal>),
    /// Nothing yet: wait, counted as parked until the guard drops.
    Park(ParkGuard),
}

/// Mail taken for a pull, still `Arc`'d: the wire strings are built after
/// the lock is released.
struct Taken {
    agent: Arc<str>,
    messages: Vec<Arc<Msg>>,
    remaining: usize,
    skipped: u64,
    /// The acknowledgement could not be committed (journal `sync=full`).
    uncommitted: bool,
    /// Set when this was a leased pull that returned mail.
    lease: Option<model::PullLease>,
}

impl Taken {
    /// True when the pull has something to report, mail or lost messages.
    fn delivers(&self) -> bool {
        !self.messages.is_empty() || self.skipped > 0
    }

    fn into_page(self) -> InboxPage {
        InboxPage {
            agent: self.agent.to_string(),
            lease: self.lease,
            messages: self.messages.iter().map(|m| m.to_wire()).collect(),
            remaining: self.remaining as i64,
            skipped: self.skipped,
            warnings: if self.uncommitted {
                vec![model::ACK_NOT_COMMITTED.to_string()]
            } else {
                Vec::new()
            },
        }
    }

    fn empty(agent: Arc<str>) -> Self {
        Self {
            agent,
            messages: Vec::new(),
            remaining: 0,
            skipped: 0,
            uncommitted: false,
            lease: None,
        }
    }
}

/// What a read mark ([`Bus::mark_room_read`], [`Bus::read_direct_mail`])
/// reports about its durability, like the `warnings` of an inbox page.
///
/// The mark is applied in memory either way. Under the journal's `sync=full`
/// mode the caller is promised the mark is on disk, and
/// [`is_durable`](Self::is_durable) is `false` when the commit was refused:
/// the mark stays queued and a crash before a later flush brings the mail
/// back as unread. Asking again with the same mark retries that commit.
///
/// # Examples
///
/// ```rust
/// use mentischat::bus::ReadMark;
///
/// assert!(ReadMark::default().is_durable());
/// assert!(ReadMark::default().warnings().is_empty());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadMark {
    uncommitted: bool,
}

impl ReadMark {
    /// A mark whose commit `refused` or not.
    pub(crate) fn new(refused: bool) -> Self {
        Self {
            uncommitted: refused,
        }
    }

    /// `false` when the journal refused to commit the mark (`sync=full`).
    pub fn is_durable(&self) -> bool {
        !self.uncommitted
    }

    /// The warnings to show the caller: [`ACK_NOT_COMMITTED`] when the commit
    /// was refused, none otherwise.
    pub fn warnings(&self) -> Vec<String> {
        if self.uncommitted {
            vec![model::ACK_NOT_COMMITTED.to_string()]
        } else {
            Vec::new()
        }
    }
}

/// How a pull hands mail out: marks it read, or leases it until acknowledged.
#[derive(Debug, Clone, Copy)]
enum Delivery {
    /// Read when handed out (the default).
    Read,
    /// Leased for this many milliseconds.
    Lease(u32),
}

impl Delivery {
    fn lease_ms(self) -> Option<u32> {
        match self {
            Self::Read => None,
            Self::Lease(ms) => Some(ms),
        }
    }
}

/// Shared mailbox handle; wrap in [`std::sync::Arc`] to share across HTTP/MCP layers.
pub struct Bus {
    pub(crate) backups: crate::backup::api::Manager,
    state: State,
    retention: RwLock<Retention>,
    retention_changed: Notify,
    /// Where [`close`](Self::close) writes its snapshot and [`new`](Self::new)
    /// looks for one.
    data_dir: PathBuf,
    /// Where the engine reads the time; the system clock unless
    /// [`with_clock`](Self::with_clock) replaced it.
    clock: Clock,
    /// Whether messages sent and read are logged, and with how much of a body.
    traffic: traffic::Traffic,
    /// Optional SQLite durable store for crash-safe rooms and statistics.
    store: Option<db::Store>,
    /// Low-overhead hot-path telemetry buffer flushed to [`store`](Self::store).
    telemetry: db::Telemetry,
    /// Required SQLite writes that failed and await reconciliation.
    persist_health: health::PersistTracker,
    /// The opt-in durable mail journal, see [`journal`]; `None` unless
    /// [`with_journal`](Self::with_journal) enabled it.
    journal: Option<journal::Journal>,
    /// Held shared by a send (direct or room, plain or signed), a signed room
    /// operation, a pull and a stream ack from before it checks `closed` until
    /// its message is filed and journaled; [`close`](Self::close) waits for
    /// all of them after setting `closed`, so every send that was accepted is
    /// in the snapshot and journal close writes, and no later one is.
    send_gate: gate::Gate,
    /// Whether the state came from a clean-shutdown snapshot (SQLite or
    /// legacy file), which is then the authority for mail over the journal.
    restored_from_snapshot: bool,
    /// Whether the state came from `snapshot.json`, which is deleted only
    /// once a store holds it (or a later close rewrites it).
    legacy_snapshot: bool,
    /// Where names that join the roster are announced, see
    /// [`announce_joins`](Self::announce_joins).
    joined: std::sync::OnceLock<tokio::sync::mpsc::Sender<AgentName>>,
    /// Counts of welcomes sent and skipped, see [`welcome_stats`](Self::welcome_stats).
    welcome: crate::welcome::WelcomeStats,
    /// What a staged start (see [`with_staged_store`](Self::with_staged_store))
    /// still has to consume once the daemon is ready.
    startup: parking_lot::Mutex<Startup>,
    /// This daemon's identity and its v1 policy, see [`home`].
    home: home::HomePolicy,
}

/// The consuming steps of a staged start that [`Bus::commit_startup`] has not
/// run yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Startup {
    /// Nothing is pending (an unstaged start, or the commit already ran).
    Done,
    /// Journal on: the journal rewrite, which also deletes the clean-stop
    /// snapshot, is pending.
    ReplaceJournal,
    /// Journal off: deleting the clean-stop snapshot and the journal rows is
    /// pending.
    JournalOff,
    /// Consumed inside the open transaction; only its commit is pending.
    CommitOuter,
}

/// How many times a deregistration re-makes its keyless-or-proven decision
/// because the registration's key changed under it, before giving up.
const MAX_DEREGISTER_DECISIONS: usize = 8;

impl Bus {
    /// An empty mailbox with the default [`Retention`], restored from the
    /// snapshot under `data_dir` if a clean stop left one. Nothing is
    /// written to `data_dir` until [`close`](Self::close).
    ///
    /// # Errors
    ///
    /// [`SnapshotError`] when a snapshot exists but cannot be read; it is
    /// left in place.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let bus = mentischat::bus::Bus::new(std::path::Path::new("/tmp/mentischat_demo"))?;
    /// bus.register(&mentischat::names::AgentName::parse("Vega")?).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(data_dir: &Path) -> Result<Self, SnapshotError> {
        Self::with_retention(data_dir, Retention::default())
    }

    /// Like [`new`](Self::new), expiring read mail and idle agents and
    /// holding released names per `retention`.
    pub fn with_retention(data_dir: &Path, retention: Retention) -> Result<Self, SnapshotError> {
        let restored = snapshot::restore(data_dir)?;
        let legacy_snapshot = restored.is_some();
        Ok(Self::build(
            data_dir,
            retention,
            restored.unwrap_or_else(State::new),
            legacy_snapshot,
        ))
    }

    /// [`with_retention`](Self::with_retention) that reads nothing from
    /// `data_dir`: the bus starts empty and the legacy `snapshot.json`, if
    /// there is one, is neither parsed nor removed. An ephemeral run uses it
    /// so a refused start destroys nothing; the files it replaces are wiped
    /// by the caller once the start has succeeded.
    pub fn with_empty_state(data_dir: &Path, retention: Retention) -> Self {
        Self::build(data_dir, retention, State::new(), false)
    }

    fn build(data_dir: &Path, retention: Retention, state: State, legacy_snapshot: bool) -> Self {
        Self {
            state,
            legacy_snapshot,
            retention: RwLock::new(retention),
            retention_changed: Notify::new(),
            backups: crate::backup::api::Manager::new(data_dir),
            data_dir: data_dir.to_path_buf(),
            clock: Clock::System,
            traffic: traffic::Traffic::default(),
            store: None,
            telemetry: db::Telemetry::default(),
            persist_health: health::PersistTracker::default(),
            journal: None,
            send_gate: gate::Gate::default(),
            restored_from_snapshot: false,
            joined: std::sync::OnceLock::new(),
            welcome: crate::welcome::WelcomeStats::default(),
            startup: parking_lot::Mutex::new(Startup::Done),
            home: home::HomePolicy::default(),
        }
    }

    /// How many welcomes the operator sent and how many names got none
    /// (rate limited, or the queue was full), shown by `GET /health`.
    pub fn welcome_stats(&self) -> &crate::welcome::WelcomeStats {
        &self.welcome
    }

    /// The names that join the roster from now on, in order; a name that only
    /// refreshes its registration is not one. At most `capacity` wait to be
    /// taken, and a registration never waits for the reader: past that its
    /// name is not announced. There is one reader: `None` after the first call.
    pub fn announce_joins(
        &self,
        capacity: usize,
    ) -> Option<tokio::sync::mpsc::Receiver<AgentName>> {
        let (tx, rx) = tokio::sync::mpsc::channel(capacity);
        self.joined.set(tx).ok().map(|()| rx)
    }

    /// Attach a SQLite durable store at `path` (typically
    /// `{data_dir}/mentischat.db`) in WAL mode.
    ///
    /// Restores rooms, agents, signed journals and retained mail from SQLite
    /// when nothing was already restored from a legacy `snapshot.json`, or
    /// migrates a restored legacy snapshot into SQLite. Subsequent room and
    /// agent structural changes persist immediately for crash durability, and
    /// traffic statistics flush in batches.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the database cannot be opened, initialized or read.
    pub fn with_store(mut self, path: &Path) -> Result<Self, StoreError> {
        self.preflight_legacy_snapshot()?;
        let store = db::Store::open(path)?;
        self.attach_store(store, true, false)?;
        Ok(self)
    }

    /// The daemon's way to attach the store: everything is opened, validated
    /// and read, but nothing that cannot be undone is done. The clean-stop
    /// snapshot (and with it the unread direct mail), the mail journal rows
    /// and the start counter are left exactly as they were until
    /// [`commit_startup`](Self::commit_startup), which the daemon calls once
    /// it is ready to serve. A later refusal (an incompatible setting, a
    /// listener that cannot be bound, a full roster) therefore loses nothing,
    /// and the next start finds the original. `journal` is the mail journal's
    /// configuration, or `None` to run with the journal off.
    ///
    /// A bus dropped before the commit has changed nothing in the store but
    /// additive records (rooms and keys the start itself had to write).
    ///
    /// # Errors
    ///
    /// [`StoreError`] as for [`with_store`](Self::with_store).
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let dir = std::env::temp_dir().join("mentischat_staged_doc");
    /// std::fs::create_dir_all(&dir)?;
    /// let bus = mentischat::bus::Bus::new(&dir)?
    ///     .with_staged_store(&dir.join("mentischat.db"), None)?;
    /// // ... bind listeners, claim names: a refusal here consumes nothing ...
    /// bus.commit_startup()?;
    /// # std::fs::remove_dir_all(&dir)?;
    /// # Ok(())
    /// # }
    /// # tokio::runtime::Runtime::new().unwrap().block_on(example()).unwrap();
    /// ```
    pub fn with_staged_store(
        mut self,
        path: &Path,
        journal: Option<JournalConfig>,
    ) -> Result<Self, StoreError> {
        self.preflight_legacy_snapshot()?;
        let store = db::Store::open_staged(path)?;
        self.attach_store(store, false, true)?;
        match journal {
            Some(config) => {
                self = self.with_journal_staged(config)?;
                *self.startup.lock() = Startup::ReplaceJournal;
            }
            None => *self.startup.lock() = Startup::JournalOff,
        }
        Ok(self)
    }

    /// Run the consuming steps a staged start held back: count the start,
    /// then rewrite the journal from memory (journal on) or delete the
    /// clean-stop snapshot and the journal rows (journal off), in one
    /// transaction. Call it when the daemon is ready; calling it again, or on
    /// a bus that was not staged, does nothing.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when SQLite fails; nothing was consumed then and the
    /// call may be repeated.
    pub fn commit_startup(&self) -> Result<(), StoreError> {
        let mut pending = self.startup.lock();
        if let Some(store) = &self.store {
            let now = self.now_ms();
            match *pending {
                Startup::ReplaceJournal => {
                    // One savepoint each: the consumption and the start
                    // counters succeed together or not at all.
                    store.replace_journal(
                        &snapshot::direct_mail(&self.state),
                        &[],
                        now,
                        self.state.next_id.0.load(Ordering::Relaxed),
                        Some(now),
                    )?;
                    *pending = Startup::CommitOuter;
                }
                Startup::JournalOff => {
                    store.consume_for_journal_off(now)?;
                    *pending = Startup::CommitOuter;
                }
                Startup::CommitOuter | Startup::Done => {}
            }
            // The readiness point: everything the start wrote commits here,
            // or none of it does.
            store.commit_outer()?;
        }
        *pending = Startup::Done;
        // Past the readiness point: the registry is written (compacted), and
        // a legacy file whose content now lives in the store goes. Neither
        // can undo the start, and both are safe to repeat.
        if let Some(ring) = &self.state.keyring {
            if let Err(e) = ring.commit_staged() {
                tracing::warn!(error = %e, "could not write the key registry; bindings stay in memory");
            }
        }
        if self.legacy_snapshot && self.store.is_some() {
            snapshot::remove_snapshot(&self.data_dir).map_err(|e| {
                StoreError::AfterCommit(format!(
                    "the imported {} was not removed ({e}); it is imported again, harmlessly, at the next start",
                    "snapshot.json"
                ))
            })?;
        }
        Ok(())
    }

    /// [`with_store`](Self::with_store) followed by
    /// [`with_journal`](Self::with_journal), without the window between them:
    /// a clean-shutdown snapshot is kept in SQLite until the journal rewrite
    /// that replaces it commits, and is deleted in that same transaction. If
    /// the rewrite fails (or the process dies first) the snapshot, and the
    /// unread mail in it, is still there for the next start. The daemon uses
    /// this; `with_store` then `with_journal` consumes the snapshot row at
    /// the first call.
    ///
    /// # Errors
    ///
    /// [`StoreError`] as for the two calls.
    pub fn with_journaled_store(
        mut self,
        path: &Path,
        config: JournalConfig,
    ) -> Result<Self, StoreError> {
        self.preflight_legacy_snapshot()?;
        let store = db::Store::open(path)?;
        self.attach_store(store, false, false)?;
        self.with_journal(config)
    }

    /// Mark the journal off for a store-backed run: the `mail_journal` rows
    /// an earlier run left are deleted, because with the journal off nothing
    /// keeps them current (a crash leaves read mail looking unread), and a
    /// later start with the journal on would replay them as live mail. A
    /// no-op without a store.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when SQLite fails.
    pub fn with_journal_off(self) -> Result<Self, StoreError> {
        if let Some(store) = &self.store {
            store.clear_journal()?;
        }
        Ok(self)
    }

    /// Attach an in-memory SQLite store (for tests and ephemeral telemetry).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when SQLite initialization fails.
    pub fn with_memory_store(mut self) -> Result<Self, StoreError> {
        let store = db::Store::open_in_memory()?;
        self.attach_store(store, true, false)?;
        Ok(self)
    }

    /// The ephemeral run's counterpart of [`with_staged_store`](Self::with_staged_store):
    /// an in-memory store, and a legacy `snapshot.json` left in place until
    /// [`commit_startup`](Self::commit_startup).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when SQLite initialization fails.
    pub fn with_staged_memory_store(mut self) -> Result<Self, StoreError> {
        let store = db::Store::open_in_memory()?;
        self.attach_store(store, true, true)?;
        Ok(self)
    }

    /// `consume_snapshot` false keeps the clean-shutdown snapshot row until
    /// [`with_journal`](Self::with_journal) replaces it.
    ///
    /// Refuse a legacy `snapshot.json` that holds an obsolete unsigned grant,
    /// before the store is opened, copied or changed.
    fn preflight_legacy_snapshot(&self) -> Result<(), StoreError> {
        if !self.legacy_snapshot {
            return Ok(());
        }
        match std::fs::read(snapshot::path(&self.data_dir)) {
            Ok(bytes) => db::refuse_development_grants_in_snapshot(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    /// Take over `restored` as the state, keeping the builder settings
    /// (key registry, signature policy, limits, operator and its keys) that
    /// were applied to the state it replaces.
    fn adopt_restored(&mut self, restored: State) {
        let keyring = self.state.keyring.take();
        let require_signatures = self.state.require_signatures;
        let room_capacity = self.state.room_capacity;
        let byte_budget = self.state.byte_budget;
        let operator = self.state.operator.get().cloned();
        let known_keys = self.state.operator_keys.read().clone();
        self.state = restored;
        {
            let mut keys = self.state.operator_keys.write();
            for key in known_keys {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        if let Some(operator) = operator {
            let _ = self.state.operator.set(operator);
        }
        self.state.keyring = keyring;
        self.state.require_signatures = require_signatures;
        self.state.room_capacity = room_capacity;
        self.state.byte_budget = byte_budget;
    }

    /// The legacy file was replayed before any store was attached, with only
    /// its own list of operator keys. Keys the store already holds (a room's
    /// `adopt` may be signed by one of them) are merged first and the file is
    /// replayed again, so a room is not quarantined for a key that is
    /// known. A no-op when the store adds nothing.
    fn replay_legacy_with_stored_keys(&mut self, store: &db::Store) -> Result<(), StoreError> {
        let stored = store.load_operator_keys()?;
        let known = self.state.operator_keys.read().clone();
        let new_keys = stored
            .iter()
            .any(|hex| hex.parse().is_ok_and(|key| !known.contains(&key)));
        if !new_keys {
            return Ok(());
        }
        let bytes = std::fs::read(snapshot::path(&self.data_dir))?;
        let mut parsed = snapshot::parse(&bytes)
            .map_err(|e| StoreError::Corrupt(format!("the legacy snapshot: {e}")))?;
        for hex in stored {
            if !parsed.operator_keys.contains(&hex) {
                parsed.operator_keys.push(hex);
            }
        }
        self.adopt_restored(snapshot::rebuild(parsed, &self.known_homes()));
        Ok(())
    }

    /// Write every room the replay could not verify to the store's
    /// quarantine, whole.
    fn quarantine_failed_rooms(&self, store: &db::Store, now: u64) -> Result<(), StoreError> {
        for (rec, why) in std::mem::take(&mut *self.state.quarantine.lock()) {
            store.quarantine_room(&rec, &why, now)?;
        }
        // Rooms a file snapshot kept aside for being unsavable move to the
        // store, with their reserved names, before the file goes.
        for rec in self.state.set_aside.lock().iter() {
            let name = rec.get("name").and_then(|n| n.as_str()).unwrap_or("");
            store.quarantine_raw(
                name,
                "the room's journal outgrew its cap: it can no longer be saved, so it is set aside whole",
                &rec.to_string(),
                now,
            )?;
            store.reserve_room_name(Key::fold(name).as_str())?;
        }
        self.state.set_aside.lock().clear();
        Ok(())
    }

    /// Write the rooms the restore changed (see `State::restore_dirty`).
    fn save_restored_rooms(&self, store: &db::Store, now: u64) -> Result<(), StoreError> {
        for key in std::mem::take(&mut *self.state.restore_dirty.lock()) {
            let Some(room) = self.state.rooms.get(&key) else {
                continue;
            };
            let encrypted = room.inner.lock().signed.as_ref().is_some_and(|s| s.secure);
            if let Some(rec) = snapshot::room_rec(&room) {
                store.upsert_room(&rec, encrypted, now)?;
            }
        }
        Ok(())
    }

    /// `staged` also leaves the start counter and every other consuming step to
    /// [`commit_startup`](Self::commit_startup).
    fn attach_store(
        &mut self,
        store: db::Store,
        consume_snapshot: bool,
        staged: bool,
    ) -> Result<(), StoreError> {
        let now = self.now_ms();
        if !staged {
            let _ = store.record_daemon_start(now)?;
        }
        // A legacy file's failures are set aside before any state is
        // replaced, whether or not anything in it survived the replay: a file
        // with no surviving entity must not be the end of its rooms.
        if self.legacy_snapshot {
            self.replay_legacy_with_stored_keys(&store)?;
            self.quarantine_failed_rooms(&store, now)?;
        }
        let has_legacy_state = self.state.roster.len() > 0 || self.state.rooms.len() > 0;
        // Read before `restore_state`, which consumes the snapshot row.
        self.restored_from_snapshot = has_legacy_state || store.has_clean_snapshot()?;
        if has_legacy_state {
            // Set aside, durably, before the sync below replaces the live
            // tables and before the file is removed: what the replay could
            // not verify must not exist only in the file about to go.
            self.quarantine_failed_rooms(&store, now)?;
            store.sync_live_entities(&self.state, now)?;
        } else if let Some(restored) =
            store.restore_state(consume_snapshot, now, &self.known_homes())?
        {
            self.adopt_restored(restored);
            // The system rooms' members follow the roles that came back from
            // disk; the rooms this changes are saved with the restore's own.
            let seated = self.state.sync_system_rooms();
            self.state.restore_dirty.lock().extend(seated);
            // Rooms that failed verification are set aside whole before
            // anything can save over them.
            self.quarantine_failed_rooms(&store, now)?;
            // Rooms the restore trimmed are saved as trimmed, in the start's
            // own transaction.
            self.save_restored_rooms(&store, now)?;
        }
        if self.legacy_snapshot {
            // Write the whole legacy state (unread mail included) into the
            // store before the file goes: a crash after this keeps it all.
            let (captured, unsaved) = snapshot::capture_checked(&self.state);
            db::refuse_unsaved(&unsaved)?;
            store.save_full_snapshot(&captured, &self.uncommitted_receipts(), now)?;
            if !staged {
                snapshot::remove_snapshot(&self.data_dir)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e)))?;
                self.legacy_snapshot = false;
            }
            if consume_snapshot {
                // The import is the live tables now (agents, rooms) and the
                // file is gone. Leaving the snapshot row would let a crash
                // before the next clean stop restore this old state over
                // everything created since. A crash before this line keeps
                // the row, which is the whole import and still right: nothing
                // has been served yet. With the journal on the row stays
                // until `replace_journal` commits, which deletes it.
                store.clear_snapshot()?;
            }
        }
        {
            // Keys saved in the store but not in the restored state (the
            // state came from a legacy file, or was built before the store),
            // and the other way round: the union is made durable here, before
            // the daemon serves anything, so no crash leaves rooms that need
            // a key the store does not hold.
            let stored = store.load_operator_keys()?;
            let mut keys = self.state.operator_keys.write();
            for hex in &stored {
                if let Ok(key) = hex.parse() {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
            let missing: Vec<String> = keys
                .iter()
                .map(|k| k.to_hex())
                .filter(|hex| !stored.contains(hex))
                .collect();
            if !missing.is_empty() {
                let mut all = stored;
                all.extend(missing);
                store.save_operator_keys(&all)?;
            }
        }
        // Names set aside for being unsavable stay reserved across restarts:
        // loaded before anything is served.
        self.state
            .quarantined_names
            .lock()
            .extend(store.reserved_room_names()?);
        // The operator set before the store attached must be known to every
        // room the restore brought in (a restored room starts without one).
        self.install_operator_in_rooms();
        self.store = Some(store);
        self.telemetry
            .record_event("daemon_started", None, None, None, now);
        Ok(())
    }

    /// Flush accumulated in-memory telemetry deltas into SQLite (a no-op when
    /// no store is attached or nothing is pending).
    pub fn flush_stats(&self) {
        if let Some(store) = &self.store {
            let next_id = self.state.next_id.0.load(Ordering::Relaxed);
            if let Err(e) = store.flush_telemetry(&self.telemetry, next_id) {
                self.persist_health.telemetry_failed();
                tracing::warn!(error = %e, "could not flush telemetry to sqlite");
            }
        }
    }

    /// One round of the daemon's periodic store upkeep: flush telemetry, then
    /// [`reconcile_persistence`](Self::reconcile_persistence) when a write
    /// has failed, so health recovers on its own once the store does. Blocks
    /// on SQLite: call it from a blocking context. Returns the health
    /// afterwards.
    pub fn maintain_store(&self) -> PersistenceHealth {
        self.flush_stats();
        if self.persist_health.snapshot().status == PersistenceStatus::Healthy {
            return self.persist_health.snapshot();
        }
        self.reconcile_persistence()
    }

    /// Prune expired statistics buckets and old audit events from SQLite.
    pub fn prune_stats(&self) {
        if let Some(store) = &self.store {
            if let Err(e) = store.prune_old_stats(self.now_ms()) {
                self.persist_health.telemetry_failed();
                tracing::warn!(error = %e, "could not prune old sqlite stats");
            }
        }
    }

    /// Flush pending sends and read the dashboard's latest 87,600 UTC hour slots.
    /// Blocks on SQLite. Without a store, the history is empty and transient.
    /// A failed flush or query returns a store error instead of reporting zero traffic.
    pub(crate) fn stats_history(&self) -> Result<StatsHistory, StoreError> {
        let now_ms = self.now_ms();
        let hours = if let Some(store) = &self.store {
            let next_id = self.state.next_id.0.load(Ordering::Relaxed);
            store
                .flush_pending(&self.telemetry, next_id)
                .and_then(|()| store.stats_hours(now_ms))
                .inspect_err(|_| self.persist_health.telemetry_failed())?
        } else {
            Vec::new()
        };
        Ok(StatsHistory {
            persistent: self.store.is_some(),
            first_ms: hours.first().map(|row| row[0]),
            now_ms,
            hours,
        })
    }

    /// Query statistics for `window` (`1h`, `24h`, `7d`, `all`), flushing any
    /// pending in-memory deltas first when SQLite is attached.
    pub fn stats_report(&self, window: StatsWindow) -> StatsReport {
        let now = self.now_ms();
        if let Some(store) = &self.store {
            let next_id = self.state.next_id.0.load(Ordering::Relaxed);
            match store.stats_report(&self.telemetry, window, now, next_id) {
                Ok(report) => return report,
                Err(e) => {
                    self.persist_health.telemetry_failed();
                    tracing::warn!(error = %e, "sqlite stats query failed; falling back to memory");
                }
            }
        }
        self.telemetry.snapshot_in_memory(window, now)
    }

    /// Where the store stands on required writes: `Degraded` while a failed
    /// agent or room write has not been stored since. Optional telemetry
    /// failures are counted separately and never degrade it. Class and counts
    /// only; no names, paths or SQLite messages.
    pub fn persistence_health(&self) -> PersistenceHealth {
        self.persist_health.snapshot()
    }

    /// False while the latest state of `agent` or `room` is applied in
    /// memory but not stored (a required write failed and no later write or
    /// reconcile has stored it). True when both are stored, or no store is
    /// attached. Callers of a mutation use it to tell their client the change
    /// may not survive a restart; a class only, never a name or a path.
    pub fn is_persisted(&self, agent: Option<&AgentName>, room: Option<&RoomName>) -> bool {
        let dirty = self.persist_health.dirty_keys();
        let hit = |entity: String| dirty.contains(&entity);
        !(agent.is_some_and(|a| hit(health::agent_entity(&a.folded())))
            || room.is_some_and(|r| hit(health::room_entity(&r.folded()))))
    }

    /// Write again every entity whose last write failed, from its current
    /// live state (a removed one deletes its row), and report the health
    /// afterwards. Still `Degraded` when the store keeps failing; call it
    /// again later. A no-op without a store.
    pub fn reconcile_persistence(&self) -> PersistenceHealth {
        for entity in self.persist_health.dirty_keys() {
            if let Some(key) = entity.strip_prefix(health::AGENT_PREFIX) {
                self.persist_agent_by_key(key);
            } else if let Some(key) = entity.strip_prefix(health::ROOM_PREFIX) {
                self.persist_room_by_key(key);
            } else if entity == journal::JOURNAL_ENTITY {
                let _ = self.flush_journal();
            }
        }
        self.persist_health.snapshot()
    }

    /// Make every following SQLite write fail as `fault` would, or stop
    /// doing so with `None`. For tests that exercise write failures; a no-op
    /// without a store.
    pub fn inject_store_fault(&self, fault: Option<StoreFault>) {
        if let Some(store) = &self.store {
            store.inject_fault(fault);
        }
    }

    /// Run `hook` once at the start of the next SQLite write, before any
    /// injected fault applies. For tests that need to act between a send
    /// becoming visible and its commit; a no-op without a store.
    #[doc(hidden)]
    pub fn inject_before_store_write(&self, hook: Box<dyn FnOnce() + Send>) {
        if let Some(store) = &self.store {
            store.inject_before_write(Some(hook));
        }
    }

    pub(super) fn persist_agent_by_key(&self, folded: &str) {
        let _ = self.try_persist_agent_by_key(folded);
    }

    /// Store the live state of one agent. A failure is logged, counted and
    /// leaves the agent dirty until a later write or reconcile stores it.
    pub(super) fn try_persist_agent_by_key(&self, folded: &str) -> Result<(), StoreFault> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let _ordered = store.persist_gate();
        let now = self.now_ms();
        let written = match self.state.roster.get(folded) {
            Some(agent) => store.upsert_agent(&snapshot::agent_rec(&agent), now),
            None => store.delete_agent(folded),
        };
        self.settle(&health::agent_entity(folded), written, "agent")
    }

    /// Record the outcome of one required write.
    fn settle(
        &self,
        entity: &str,
        written: Result<(), StoreError>,
        what: &'static str,
    ) -> Result<(), StoreFault> {
        match written {
            Ok(()) => {
                self.persist_health.mark_stored(entity);
                Ok(())
            }
            Err(e) => {
                let fault = match &e {
                    StoreError::Sqlite(s) => StoreFault::classify(s),
                    _ => StoreFault::Write,
                };
                self.persist_health.mark_failed(entity.to_string(), fault);
                tracing::warn!(what, fault = %fault, error = %e, "sqlite write failed");
                Err(fault)
            }
        }
    }

    pub(super) fn persist_room_by_key(&self, folded: &str) {
        let _ = self.try_persist_room_by_key(folded);
    }

    /// Store the live state of one room; see
    /// [`try_persist_agent_by_key`](Self::try_persist_agent_by_key).
    pub(super) fn try_persist_room_by_key(&self, folded: &str) -> Result<(), StoreFault> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let _ordered = store.persist_gate();
        let now = self.now_ms();
        let written = match self.state.rooms.get(folded) {
            Some(room) => {
                let encrypted = room.inner.lock().signed.as_ref().is_some_and(|s| s.secure);
                match snapshot::room_rec(&room) {
                    Some(rec) => store.upsert_room(&rec, encrypted, now),
                    None => {
                        // Retired: the room is gone, so is its row. A signed
                        // journal past its cap is never saved incompletely,
                        // and never costs the row it already has: the last
                        // saved version stays rather than the room being lost.
                        if room.inner.lock().retired {
                            store.delete_room(folded)
                        } else {
                            // The stored row is stale (it can still hold a
                            // member who left, and would give the seat back
                            // after a restart) and nothing more can be saved
                            // for this room: it is set aside whole, with
                            // everything accepted so far, and taken out of
                            // the live set. A failure to do that is the
                            // write's error, not a success.
                            self.quarantine_overflowed(store, &room, now)
                        }
                    }
                }
            }
            None => store.delete_room(folded),
        };
        self.settle(&health::room_entity(folded), written, "room")
    }

    /// Set a live room that can no longer be saved aside in the quarantine,
    /// whole (its journal as it is and every message accepted so far, next to
    /// the stale stored row it replaces), in one transaction, and only then
    /// take it out of the live set: it accepts nothing more, so the rest of
    /// the state saves normally and nothing accepted is lost to the
    /// quarantine's copy. Call under the persist gate.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the quarantine write fails; the room stays live
    /// and the caller must not replace the durable state.
    fn quarantine_overflowed(
        &self,
        store: &db::Store,
        room: &Arc<rooms::Room>,
        now: u64,
    ) -> Result<(), StoreError> {
        let rec = snapshot::room_rec_unchecked(room);
        let json =
            serde_json::to_string(&rec).map_err(|e| StoreError::Io(std::io::Error::other(e)))?;
        store.quarantine_stored_room(
            Key::fold(&room.name).as_str(),
            Some((rec.name.as_str(), json.as_str())),
            "the room's journal outgrew its cap: it can no longer be saved, so it is set aside whole",
            now,
        )?;
        tracing::error!(room = %room.name, "a room's journal outgrew its cap: it was set aside in the quarantine and closed to new messages");
        self.state.retire_unsavable(room);
        Ok(())
    }

    /// Keep name-to-key bindings in the on-disk registry at `path`
    /// (see [`KEY_REGISTRY_FILE`] for the daemon's), so identities outlive
    /// the in-memory mailbox.
    ///
    /// With a registry attached, a name bound to a key
    /// ([`register_key`](Self::register_key)) stays reserved for that key
    /// across idle expiry, the end of its hold, crashes and restarts: a
    /// `register` of it fails `name_taken` with reason `bound` (and the key),
    /// and only a `reclaim` proven by the key takes it, binding the key to
    /// the new registration at once. A deregister signed by the key releases
    /// the binding. Counters the key signs for its name are recorded too, so
    /// a proof cannot be replayed after a restart. Mail, rooms and the roster
    /// stay in memory.
    ///
    /// Every change is appended and `fsync`ed; a write that fails is logged
    /// to stderr and the change still applies in memory for this run.
    ///
    /// # Errors
    ///
    /// The registry cannot be created, read or compacted.
    pub fn with_key_registry(mut self, path: &Path) -> std::io::Result<(Self, KeyRegistryLoad)> {
        let (ring, load) = keyring::KeyRing::open(path, self.known_homes())?;
        self.state.keyring = Some(ring);
        Ok((self, load))
    }

    /// [`with_key_registry`](Self::with_key_registry) that writes nothing yet:
    /// the registry is read, bindings made before [`commit_startup`](Self::commit_startup)
    /// stay in memory, and the commit compacts and creates the file. The
    /// daemon uses it so a refused start leaves the registry as it was.
    ///
    /// # Errors
    ///
    /// The registry cannot be read.
    pub fn with_staged_key_registry(
        mut self,
        path: &Path,
    ) -> std::io::Result<(Self, KeyRegistryLoad)> {
        let (ring, load) = keyring::KeyRing::open_staged(path, self.known_homes())?;
        self.state.keyring = Some(ring);
        Ok((self, load))
    }

    /// Keep the last `capacity` messages of each room instead of
    /// [`DEFAULT_ROOM_CAPACITY`]; at least 1.
    pub fn with_room_capacity(mut self, capacity: usize) -> Self {
        self.state.room_capacity = capacity.max(1);
        self
    }

    /// Use `timing` for the inbox lease instead of [`LEASE_GRACE_MS`] and
    /// [`TAKEOVER_COOLDOWN_MS`]: how long a lease outlives its stream, and how
    /// long a session that took a live stream keeps it against another
    /// session's takeover (zero: any session takes it at once, as before
    /// sessions existed). See [`SessionId`].
    pub fn with_lease_timing(mut self, timing: LeaseTiming) -> Self {
        self.state.lease_timing = timing;
        self
    }

    /// Space the frames of one `/notify` socket at least `cooldown` apart
    /// instead of [`crate::notify::COOLDOWN`] (three seconds). For a test that
    /// would otherwise wait the production time; a zero cooldown leaves only
    /// the settle window ([`crate::notify::SETTLE`]) between frames.
    pub fn with_notify_cooldown(mut self, cooldown: std::time::Duration) -> Self {
        self.state.notify_cooldown = cooldown;
        self
    }

    /// The least time between two frames on one `/notify` socket, as set by
    /// [`Bus::with_notify_cooldown`].
    pub fn notify_cooldown(&self) -> std::time::Duration {
        self.state.notify_cooldown
    }

    /// Hold at most `bytes` of message bodies instead of
    /// [`MAX_RETAINED_BYTES`].
    pub fn with_byte_budget(mut self, bytes: usize) -> Self {
        self.state.byte_budget = bytes;
        self
    }

    /// Read the time from `now_ms` (milliseconds since the Unix epoch)
    /// instead of the system clock: for tests and fuzzing, so mail ages,
    /// names are held and agents go idle by moving a counter rather than by
    /// sleeping. Every timestamp the bus stamps and every expiry
    /// [`sweep`](Self::sweep) computes comes from it. Waits and deadlines of
    /// a blocking pull still run on real time.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::{atomic::{AtomicU64, Ordering}, Arc};
    /// # let dir = std::env::temp_dir().join("mentischat_with_clock_doc");
    /// let now = Arc::new(AtomicU64::new(1_000));
    /// let tick = now.clone();
    /// let bus = mentischat::bus::Bus::new(&dir)
    ///     .unwrap()
    ///     .with_clock(move || tick.load(Ordering::Relaxed));
    /// now.store(2_000, Ordering::Relaxed);
    /// # drop(bus);
    /// ```
    pub fn with_clock(mut self, now_ms: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.clock = Clock::Custom(Arc::new(now_ms));
        self
    }

    /// Log traffic: [`TrafficLog::Off`] unless changed here.
    ///
    /// With [`TrafficLog::Metadata`] every send writes an `info` line naming
    /// the sender, the recipient or room, the message id and the body's size,
    /// and every read (a `check_inbox` that takes a message, or a stream
    /// acknowledgement) writes one naming the reader. Writing them changes
    /// nothing in the mailbox. [`TrafficLog::WithPreviews`] adds the start of
    /// each unsigned body to its sent line, so give it only to a log the
    /// operator alone sees.
    pub fn with_traffic_log(self, traffic: TrafficLog) -> Self {
        self.traffic.set_log_mode(traffic);
        self
    }

    /// Current traffic log verbosity.
    pub fn traffic_log(&self) -> TrafficLog {
        self.traffic.log_mode()
    }

    /// Update the traffic log verbosity without restarting the daemon.
    pub fn set_traffic_log(&self, traffic: TrafficLog) {
        self.traffic.set_log_mode(traffic);
    }

    /// The recent activity (messages sent and read) after sequence number
    /// `after`, oldest first, at most `limit`, and the newest sequence number.
    /// Each sent event carries the start of the text unless the message is
    /// end-to-end encrypted. The feed keeps the last [`ACTIVITY_CAPACITY`]
    /// events, whatever the traffic log is set to, in memory only; reading it
    /// changes nothing in the mailbox.
    ///
    /// The feed records only while someone watches it: for
    /// [`ACTIVITY_WATCH_MS`] after a call to this or to
    /// [`watch_activity`](Self::watch_activity). Otherwise sends and reads pay
    /// one atomic load for it, nothing more.
    pub fn activity(&self, after: u64, limit: usize) -> (Vec<Activity>, u64) {
        self.traffic.feed.since(after, limit, self.now_ms())
    }

    /// The whole message with id `id`, if the activity feed still holds an
    /// event of it (the feed keeps the last [`ACTIVITY_CAPACITY`] events, and
    /// only those recorded while someone watched it).
    ///
    /// The [`Message`] is the stored one: its `body` is exactly as sent, a
    /// signed envelope included, and may be end-to-end encrypted ciphertext;
    /// the caller decides what of it to show. Looking changes nothing in the
    /// mailbox and does not keep the feed recording.
    ///
    /// # Examples
    ///
    /// ```
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// use mentischat::bus::Bus;
    /// use mentischat::names::AgentName;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let bus = Bus::new(dir.path()).unwrap();
    /// let (vega, orion) = (AgentName::parse("Vega").unwrap(), AgentName::parse("Orion").unwrap());
    /// bus.register(&vega).await.unwrap();
    /// bus.register(&orion).await.unwrap();
    /// bus.watch_activity();
    /// let sent = bus.send(&vega, &orion, "one\ntwo".into()).await.unwrap();
    /// let id: u64 = sent.id.parse().unwrap();
    /// assert_eq!(bus.activity_message(id).unwrap().body, "one\ntwo");
    /// assert!(bus.activity_message(id + 1000).is_none());
    /// # });
    /// ```
    pub fn activity_message(&self, id: u64) -> Option<Message> {
        self.traffic.feed.message(id).map(|msg| msg.to_wire())
    }

    /// Start (or keep) the activity feed recording for [`ACTIVITY_WATCH_MS`],
    /// without reading it.
    pub fn watch_activity(&self) {
        self.traffic.feed.watch(self.now_ms());
    }

    /// Require a signature on every send and every room operation: plain
    /// direct sends fail `signature_required` (with `to`), and plain
    /// `create_room`, `join_room`, `invite` and room sends fail
    /// `signature_required` (with `room`). Signed direct messages go through
    /// [`send_signed`](Self::send_signed), room operations through
    /// [`signed_op`](Self::signed_op). Reading (`check_inbox`, `history`,
    /// streams) and leaving are unchanged. The daemon turns this on; a library
    /// bus is permissive unless asked.
    pub fn with_signatures_required(mut self) -> Self {
        self.state.require_signatures = true;
        self
    }

    /// Whether [`with_signatures_required`](Self::with_signatures_required) is on.
    pub fn signatures_required(&self) -> bool {
        self.state.require_signatures
    }

    /// Milliseconds since the Unix epoch by this bus's clock.
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// How long read mail and idle agents are kept, and released names held.
    pub fn retention(&self) -> Retention {
        *self.retention.read()
    }

    /// Update the retention settings live and wake any task waiting on
    /// [`retention_changed`](Self::retention_changed).
    pub fn set_retention(&self, retention: Retention) {
        *self.retention.write() = retention;
        self.retention_changed.notify_waiters();
    }

    /// Returns a future that resolves when [`set_retention`](Self::set_retention)
    /// updates the retention schedule. Register and `enable()` it before
    /// reading [`retention`](Self::retention) so no update can be missed.
    pub fn retention_changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.retention_changed.notified()
    }

    /// The state, failing `shutting_down` once the bus has been closed.
    fn open(&self) -> Result<&State, MailErr> {
        if self.state.closed.load(Ordering::Relaxed) {
            Err(MailErr::ShuttingDown)
        } else {
            // Before the first request: the roster and the rooms agree with
            // the key registry (a crash can stop a rotation half-way).
            if !self.state.reconciled.swap(true, Ordering::AcqRel) {
                self.reconcile_and_store();
            }
            Ok(&self.state)
        }
    }

    /// Claim `name` with default options. See
    /// [`register_with`](Self::register_with).
    pub async fn register(&self, name: &AgentName) -> Result<RegisterOutcome, MailErr> {
        self.register_with(name, Registration::default()).await
    }

    /// Claim `name` on the roster.
    ///
    /// A free name is created. A name another agent has registered, or one
    /// held after it left the roster, fails `name_taken` with free
    /// suggestions unless `opts.reclaim` is set and the caller shows it owns
    /// the name:
    ///
    /// - A registered name is taken back only when its registration has a
    ///   key bound and `opts.proof` is signed by that key. Its `last_seen`,
    ///   provider and description are refreshed and it keeps its mail. A
    ///   registered name with no key is never taken back.
    /// - A held name is created again with its previous registration's
    ///   history. If that registration had a key bound, `opts.proof` must be
    ///   signed by it; if not, no proof is needed. A signed return with
    ///   the appointed key restores its role and system room membership.
    ///   With a key registry this also works after the hold expires.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed; `name_taken`; `numbered_name`
    /// when a name that is neither registered nor held is numbered
    /// ([`AgentName::is_numbered`]); `invalid_signature` or `stale_counter`
    /// for a reclaim proof that does not verify or reuses a counter;
    /// `roster_full` when a new name would exceed [`MAX_ROSTER`];
    /// `invalid_description`; `operator_only` for a Chief of Staff appointment;
    /// `chief_required` for `role: lead` unless a reclaim proves a name that
    /// already holds the Leader role. A reclaim cannot change an existing
    /// role or assign one to the operator (`role_protected`). Use a signed
    /// [Self::set_role] to step down.
    pub async fn register_with(
        &self,
        name: &AgentName,
        opts: Registration,
    ) -> Result<RegisterOutcome, MailErr> {
        if opts.role == Some(AgentRole::ChiefOfStaff) {
            return Err(MailErr::OperatorOnly);
        }
        let description = opts.description.map(validate_description).transpose()?;
        // `provider` is the model's vendor, inferred when not given; a harness
        // sent as `provider` by an older client is read as the harness.
        let resolved =
            crate::provider::resolve(opts.provider, opts.model_name.as_deref(), opts.harness_name);
        let provider = resolved.provider.map(|p| p.as_str().to_string());
        let model_name = opts.model_name.map(validate_metadata).transpose()?;
        let model_version = opts.model_version.map(validate_metadata).transpose()?;
        let harness_name = resolved.harness_name.map(validate_metadata).transpose()?;
        let harness_version = opts.harness_version.map(validate_metadata).transpose()?;
        let meta = AgentMeta {
            provider,
            description,
            model_name,
            model_version,
            harness_name,
            harness_version,
            role: opts.role.unwrap_or_default(),
        };
        let role_given = opts.role;
        // Keep an accepted appointment or reclaim in the final snapshot.
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        #[cfg(test)]
        if role_given.is_some() {
            read_gate::checkpoint();
        }
        let now = self.now_ms();
        let key = name.folded();
        // Membership changes are serialized by `holds`.
        let mut holds = state.holds.lock();
        if let Some(agent) = state.roster.get(&key) {
            if opts.reclaim {
                let bound = {
                    let st = agent.inner.lock();
                    st.key.map(|k| (k, st.key_counter))
                };
                let owned = ownership(self, name, bound, opts.proof, reclaim_payload_for)?;
                if let Ownership::Proven(counter) = owned {
                    if role_given.is_some() && self.is_operator(name) {
                        return Err(MailErr::RoleProtected);
                    }
                    // The reclaim proof covers the name and counter only.
                    // Leave role changes to the signed role endpoint.
                    let current = agent.inner.lock().role;
                    if role_given == Some(AgentRole::Lead) && current == AgentRole::Member {
                        return Err(MailErr::ChiefRequired);
                    }
                    if role_given.is_some_and(|requested| requested != current) {
                        return Err(MailErr::RoleProtected);
                    }
                    let mut outcome = refresh_agent(&agent, counter, now, meta)?;
                    if let Some(ring) = &state.keyring {
                        persist(ring.raise_counter(&key, counter));
                    }
                    drop(holds);
                    if role_given.is_some() {
                        self.save_role(&key, &mut outcome.warnings);
                    } else {
                        self.persist_agent_by_key(&key);
                    }
                    self.telemetry.record_agent_meta(
                        &outcome.agent,
                        outcome.provider.as_deref(),
                        outcome.description.as_deref(),
                        now,
                    );
                    outcome.warnings.extend(self.sync_system_agent(name));
                    return Ok(outcome);
                }
            }
            let stored = agent.name.to_string();
            return Err(state.name_taken(&holds, stored, TakenReason::Registered, now));
        }
        let hold = holds.get(&key).filter(|h| h.until_ms > now).cloned();
        let registry = state.keyring.as_ref();
        let ring = registry.and_then(|r| r.get(&key));
        let held = hold.as_ref().and_then(|h| h.key);
        // A released appointment does not reserve the name. Consult it only
        // for a signed return, never for a fresh registration.
        let released = registry
            .filter(|_| opts.reclaim && opts.proof.is_some())
            .and_then(|r| r.released(&key));
        let mut binding = ring.or(held).or(released);
        let wants_lead = role_given == Some(AgentRole::Lead);
        if wants_lead
            && (binding.and_then(|b| b.role) != Some(AgentRole::Lead)
                || !opts.reclaim
                || opts.proof.is_none())
        {
            return Err(MailErr::ChiefRequired);
        }
        let key_counter = if let Some(bound) = binding {
            let proof = opts.reclaim.then_some(opts.proof).flatten();
            match ownership(
                self,
                name,
                Some((bound.key, bound.counter)),
                proof,
                reclaim_payload_for,
            ) {
                Ok(Ownership::Proven(counter)) => counter,
                Err(MailErr::InvalidSignature) if wants_lead => return Err(MailErr::ChiefRequired),
                Err(MailErr::InvalidSignature) if ring.is_none() && held.is_none() => {
                    // An unrelated key may take a free name as a new Member.
                    binding = None;
                    0
                }
                Err(e) => return Err(e),
                _ => {
                    let reason = match (&hold, ring) {
                        (Some(h), None) => TakenReason::Held {
                            until: rfc3339_ms(h.until_ms),
                        },
                        _ => TakenReason::Bound {
                            public_key: bound.key.to_hex(),
                        },
                    };
                    return Err(state.name_taken(&holds, name.to_string(), reason, now));
                }
            }
        } else {
            if let Some(h) = &hold {
                if !opts.reclaim {
                    return Err(state.name_taken(
                        &holds,
                        name.to_string(),
                        TakenReason::Held {
                            until: rfc3339_ms(h.until_ms),
                        },
                        now,
                    ));
                }
            }
            0
        };
        let role = binding.and_then(|b| b.role).unwrap_or_default();
        if role_given.is_some_and(|requested| requested != role) {
            return Err(MailErr::RoleProtected);
        }
        if name.is_numbered() {
            return Err(MailErr::NumberedName {
                agent: name.to_string(),
                suggestions: state.free_suggestions(&holds, now),
            });
        }
        let agents = state.roster.len();
        if agents >= MAX_ROSTER as usize {
            return Err(MailErr::RosterFull {
                agents: agents as i64,
            });
        }
        let registered_ms = hold.map_or(now, |h| h.registered_ms);
        let non_empty = |v: Option<String>| v.filter(|s| !s.is_empty());
        let meta = AgentMeta {
            provider: meta.provider,
            description: non_empty(meta.description),
            model_name: non_empty(meta.model_name),
            model_version: non_empty(meta.model_version),
            harness_name: non_empty(meta.harness_name),
            harness_version: non_empty(meta.harness_version),
            role,
        };
        let gen = state.next_gen.fetch_add(1, Ordering::Relaxed);
        // A name the key registry holds keeps the spelling it was bound with;
        // any other new name is stored capitalised.
        let spelling = registry
            .and_then(|r| r.spelling(&key))
            .unwrap_or_else(|| name.capitalised());
        // An ordinary released name retains its existing unbound semantics.
        let binding = binding.filter(|_| ring.is_some() || role != AgentRole::Member);
        if let (Some(r), Some(bound)) = (registry, binding) {
            if ring.is_none() {
                let unavailable = |_| MailErr::StorageUnavailable {
                    fault: StoreFault::Write,
                };
                if !r
                    .bind(&spelling, bound.key, bound.proof)
                    .map_err(unavailable)?
                {
                    return Err(MailErr::InvalidSignature);
                }
                r.set_role(&key, bound.key, role).map_err(unavailable)?;
            }
            persist(r.raise_counter(&key, key_counter));
        }
        let agent = Agent::new(spelling.into(), gen, meta, registered_ms, now);
        {
            let mut st = agent.inner.lock();
            // A proven reclaim used `key_counter`; the next one must go above it.
            st.key_counter = key_counter;
            // A name reclaimed from the registry comes back bound to its key.
            if let Some(bound) = binding {
                st.key = Some(bound.key);
                st.key_proof = Some(bound.proof);
            }
        }

        let mut outcome = register_outcome(&agent, true);
        let joined = agent.name.clone();
        state.add_agent(key.clone(), Arc::new(agent));
        holds.remove(&key);
        drop(holds);
        if role_given.is_some() {
            self.save_role(&key, &mut outcome.warnings);
        } else {
            self.persist_agent_by_key(&key);
        }
        self.telemetry.record_agent_meta(
            &outcome.agent,
            outcome.provider.as_deref(),
            outcome.description.as_deref(),
            now,
        );
        self.telemetry.record_event(
            "agent_registered",
            Some(&outcome.agent),
            None,
            outcome.provider.as_deref(),
            now,
        );
        outcome.warnings.extend(self.sync_system_agent(name));
        if let Some(tx) = self.joined.get() {
            if let Ok(joined) = AgentName::parse(&joined) {
                if tx.try_send(joined).is_err() && !tx.is_closed() {
                    self.welcome.record_queue_full();
                }
            }
        }
        Ok(outcome)
    }

    /// Make every write to the key registry fail (`true`) or succeed again
    /// (`false`), to test how callers handle a registry that cannot be
    /// written. Does nothing without a key registry. Only built with the
    /// non-default `test-faults` feature, which only the test suite enables.
    #[cfg(feature = "test-faults")]
    #[doc(hidden)]
    pub fn inject_key_registry_fault(&self, on: bool) {
        if let Some(ring) = &self.state.keyring {
            ring.inject_fault(on);
        }
    }

    /// Leave the roster without a proof. See
    /// [`deregister_with`](Self::deregister_with): a name whose registration
    /// bound a key fails `proof_required`.
    pub async fn deregister(&self, name: &AgentName) -> Result<DiscardOutcome, MailErr> {
        self.deregister_with(name, None).await
    }

    /// Leave the roster, deleting the mail addressed to this name (read or
    /// not) and waking its parked pulls (they fail `unregistered`). Messages
    /// it sent stay with their recipients. The name is then held for
    /// [`Retention::name_hold`].
    ///
    /// A name whose registration bound a key leaves only with `proof`, a
    /// signature by that key over [`deregister_payload`](crate::signed::deregister_payload) at a counter above
    /// every one the key has used; the hold then keeps that counter. A
    /// keyless name needs no proof and ignores one.
    ///
    /// # Errors
    ///
    /// `unregistered` when the name is not on the roster (or its
    /// registration was replaced while the call ran); `proof_required` for a
    /// key-bound name without a proof; `invalid_signature` or
    /// `stale_counter` for a proof that does not verify or reuses a counter;
    /// `key_conflict` when the registration's key changed under the call on
    /// every one of the `MAX_DEREGISTER_DECISIONS` attempts (a key being
    /// bound or rotated again and again: nothing was changed, and the call
    /// can simply be repeated); `storage_unavailable` when the key registry
    /// cannot write the release (nothing changed, counter included);
    /// `shutting_down`.
    pub async fn deregister_with(
        &self,
        name: &AgentName,
        proof: Option<KeyProof>,
    ) -> Result<DiscardOutcome, MailErr> {
        let state = self.open()?;
        let key = name.folded();
        // The decision (keyless, or proven by the bound key) is re-made when
        // the registration's key changed before the removal could commit it:
        // the removal checks it under `holds`.
        for _ in 0..MAX_DEREGISTER_DECISIONS {
            let agent = state
                .roster
                .get(&key)
                .ok_or_else(|| state.unregistered(name.as_str()))?;
            let (bound_key, bound) = {
                let st = agent.inner.lock();
                (st.key, st.key.map(|k| (k, st.key_counter)))
            };
            let (fate, guard) = match ownership(self, name, bound, proof, deregister_payload_for)? {
                Ownership::Keyless => (
                    NameFate::Hold,
                    RemoveGuard {
                        key: Some(None),
                        counter: None,
                    },
                ),
                Ownership::Unproven => {
                    return Err(MailErr::ProofRequired {
                        agent: agent.name.to_string(),
                    })
                }
                // A signed deregister is the one thing that frees a bound
                // name: the removal releases the key under the same lock and
                // spends the counter there, only once the release succeeded.
                Ownership::Proven(counter) => (
                    NameFate::HoldReleased,
                    RemoveGuard {
                        key: Some(bound_key),
                        counter: Some(counter),
                    },
                ),
            };
            let until_ms = self.now_ms() + self.retention().name_hold.as_millis() as u64;
            #[cfg(test)]
            if let Some(hook) = state::DEREG_HOOK.with(|h| h.borrow_mut().take()) {
                hook();
            }
            // Only the registration that was checked: one that replaced it
            // since has not been proven.
            let removed =
                state.remove_agent_as(&key, Some(agent.gen), until_ms, fate, guard, || {
                    self.journal_forget_to(&key)
                });
            return match removed {
                Ok(Some((agent, discarded, room_keys))) => {
                    let agent_name = agent.name.to_string();
                    self.store_removal(&key, &room_keys);
                    self.telemetry.record_event(
                        "agent_deregistered",
                        Some(&agent_name),
                        None,
                        None,
                        self.now_ms(),
                    );
                    Ok(DiscardOutcome {
                        agent: agent_name,
                        discarded,
                    })
                }
                Ok(None) => Err(state.unregistered(name.as_str())),
                Err(RemoveFail::Changed) => continue,
                Err(RemoveFail::Stale(last)) => Err(MailErr::StaleCounter {
                    room: String::new(),
                    last,
                }),
                Err(RemoveFail::Io(e)) => {
                    // The registry could not release the binding: nothing
                    // changed (the counter included), so the same signed
                    // request can be repeated.
                    tracing::error!(error = %e, "the key registry cannot release the binding; the deregistration is refused");
                    Err(MailErr::StorageUnavailable {
                        fault: StoreFault::Write,
                    })
                }
            };
        }
        Err(MailErr::KeyConflict {
            agent: name.to_string(),
        })
    }

    /// Bring the store and the journal up to date after the agent `key` left
    /// the roster and the rooms in `room_keys`.
    ///
    /// The journal's cleanup for the old registration is not here: it runs
    /// inside the removal, before the name can be registered again.
    fn store_removal(&self, key: &str, room_keys: &[String]) {
        self.persist_agent_by_key(key);
        for room in room_keys {
            self.persist_room_by_key(room);
        }
    }

    /// Current roster sorted by name ascending, with each agent's provider,
    /// description and unread count, plus free names to suggest. Read-only:
    /// does not touch `last_seen`.
    pub async fn list_agents(&self) -> Result<RosterListing, MailErr> {
        self.list_agents_page(None, MAX_PAGE).await
    }

    /// One page of [`list_agents`](Self::list_agents): up to `limit` (at most
    /// [`MAX_PAGE`], at least 1) agents after `after`, which is the `next` of
    /// the previous page. Costs O(limit), however large the roster, and
    /// `next` is present when more follow.
    pub async fn list_agents_page(
        &self,
        after: Option<&AgentName>,
        limit: usize,
    ) -> Result<RosterListing, MailErr> {
        let state = self.open()?;
        let after = after.map(AgentName::folded);
        let (page, more) = state.agents_page(after.as_deref(), limit.clamp(1, MAX_PAGE));
        let now = self.now_ms();
        let rows: Vec<_> = page.iter().map(|a| roster_row(state, a, now)).collect();
        let next = more.then(|| rows.last().map(|r| r.name.clone())).flatten();
        let suggestions = state.free_suggestions(&state.holds.lock(), self.now_ms());
        let agents = rows
            .into_iter()
            .map(|row| RosterEntry {
                name: row.name,
                provider: row.provider,
                description: row.description,
                model_name: row.model_name,
                model_version: row.model_version,
                harness_name: row.harness_name,
                harness_version: row.harness_version,
                role: row.role.listed(),
                last_seen: rfc3339_ms(row.last_seen_ms),
                queued: row.queued,
                presence: row.presence,
            })
            .collect();
        Ok(RosterListing {
            agents,
            next,
            suggestions,
        })
    }

    /// The messages waiting for `name`: the ones its unread count counts,
    /// the newest `limit` of them (at least 1), oldest first, with how many
    /// wait in all. For the operator, who sees what an agent has not read yet.
    ///
    /// Read-only: nothing is marked read, leased or delivered, and
    /// `last_seen` does not move.
    ///
    /// # Errors
    ///
    /// `unregistered` when `name` is not on the roster; `shutting_down` once
    /// the bus is closed.
    ///
    /// # Examples
    ///
    /// ```
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// use mentischat::bus::Bus;
    /// use mentischat::names::AgentName;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let bus = Bus::new(dir.path()).unwrap();
    /// let (vega, orion) = (AgentName::parse("Vega").unwrap(), AgentName::parse("Orion").unwrap());
    /// bus.register(&vega).await.unwrap();
    /// bus.register(&orion).await.unwrap();
    /// bus.send(&vega, &orion, "first".into()).await.unwrap();
    /// bus.send(&vega, &orion, "second".into()).await.unwrap();
    ///
    /// let waiting = bus.waiting(&orion, 1).await.unwrap();
    /// assert_eq!(waiting.total, 2);
    /// assert_eq!(waiting.messages.len(), 1);
    /// assert_eq!(waiting.messages[0].body, "second");
    /// // Still unread: looking did not read it.
    /// assert_eq!(bus.waiting(&orion, 10).await.unwrap().total, 2);
    /// # });
    /// ```
    pub async fn waiting(&self, name: &AgentName, limit: usize) -> Result<WaitingMail, MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let mut msgs: Vec<Arc<log::Msg>> = {
            let st = agent.inner.lock();
            let mut msgs: Vec<_> = st.unread.iter().cloned().collect();
            msgs.extend(st.waiting_leases(&agent).into_iter().map(|l| l.msg.clone()));
            state.room_waiting(&agent, &st.rooms, &mut msgs);
            msgs
        };
        msgs.sort_unstable_by_key(|m| m.id);
        msgs.dedup_by_key(|m| m.id);
        let total = msgs.len();
        let skip = total.saturating_sub(limit.max(1));
        Ok(WaitingMail {
            agent: agent.name.to_string(),
            messages: msgs[skip..].iter().map(|m| m.to_wire()).collect(),
            total,
        })
    }

    /// The first [`MAX_OVERVIEW_AGENTS`] agents of the roster, with each
    /// agent's provider, description, unread count and last-seen age, plus the number of messages sent since the daemon
    /// started, for the operator terminal view.
    ///
    /// Shares its rows with [`list_agents`](Self::list_agents); this shape
    /// trades the wire timestamp for an age the view can print.
    ///
    /// Read-only: does not deliver anything or touch `last_seen`.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub async fn overview(&self) -> Result<Overview, MailErr> {
        let now = self.now_ms();
        let state = self.open()?;
        let you = self.operator_self(state);
        let agents = state
            .agents_page(None, MAX_OVERVIEW_AGENTS)
            .0
            .iter()
            .filter(|a| !operator::is_you(&you, &a.name))
            .map(|a| roster_row(state, a, now))
            .map(|row| AgentOverview {
                name: row.name,
                provider: row.provider,
                description: row.description,
                model_name: row.model_name,
                model_version: row.model_version,
                harness_name: row.harness_name,
                harness_version: row.harness_version,
                role: row.role.listed(),
                seen_secs_ago: (now / 1000).saturating_sub(row.last_seen_ms / 1000) as i64,
                queued: row.queued,
                last_read_secs_ago: (row.last_read_ms != 0)
                    .then(|| (now / 1000).saturating_sub(row.last_read_ms / 1000) as i64),
                presence: row.presence,
            })
            .collect();
        Ok(Overview {
            agents,
            agents_total: state
                .roster
                .len()
                .saturating_sub(usize::from(you.is_some())),
            messages_sent: state.messages_sent(),
            you,
        })
    }

    /// Queue `body` for registered `to`. Validates body size/content and both
    /// roster entries (`from` first). At [`MAX_TOTAL_MESSAGES`] messages the
    /// oldest read message is deleted to make room. Refreshes the sender's
    /// `last_seen`, wakes the oldest parked pull only, and counts toward
    /// [`Overview::messages_sent`].
    pub async fn send(
        &self,
        from: &AgentName,
        to: &AgentName,
        body: String,
    ) -> Result<SendReceipt, MailErr> {
        self.send_inner(from, to, body, None)
    }

    fn send_inner(
        &self,
        from: &AgentName,
        to: &AgentName,
        body: String,
        retry: Option<&retry::Attempt>,
    ) -> Result<SendReceipt, MailErr> {
        let body_json_len = validate_body(&body)?;
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        if state.require_signatures {
            return Err(MailErr::UnsignedSend { to: to.to_string() });
        }
        let body = body.into_boxed_str();
        let (msg, heard) = state.send(
            from.as_str(),
            to.as_str(),
            body,
            body_json_len,
            self.now_ms(),
            retry,
        )?;
        self.durable_or_retract(state, &msg, retry)?;
        self.traffic.sent(&msg, traffic::Body::Plain);
        self.telemetry
            .record_direct_send(&msg.from, msg.body.len(), msg.created_ms);
        Ok(SendReceipt::new(&msg, Reach::Direct(heard)))
    }

    /// Send `body` from `from` to `to` signed: `signature` is the key bound to
    /// `from` over [`direct_payload`](crate::signed::direct_payload) at
    /// `counter`, strictly above every counter `from` has signed a direct
    /// message with. The recipient receives the body as an
    /// [`Envelope`](crate::signed::Envelope) it can check with
    /// [`Envelope::verify_direct`](crate::signed::Envelope::verify_direct)
    /// against the sender's key. Otherwise as [`send`](Self::send).
    ///
    /// # Errors
    ///
    /// As [`send`](Self::send), plus `key_required` (the sender has no key),
    /// `invalid_signature` and `stale_counter` (with the last counter used).
    pub async fn send_signed(
        &self,
        from: &AgentName,
        to: &AgentName,
        body: String,
        counter: u64,
        signature: &crate::signed::Signature,
    ) -> Result<SendReceipt, MailErr> {
        self.send_signed_inner(from, to, body, counter, signature, None)
    }

    fn send_signed_inner(
        &self,
        from: &AgentName,
        to: &AgentName,
        body: String,
        counter: u64,
        signature: &crate::signed::Signature,
        retry: Option<&retry::Attempt>,
    ) -> Result<SendReceipt, MailErr> {
        validate_body(&body)?;
        let _gate = self.send_gate.enter();
        let (state, sender) = self.active(from)?;
        let key = sender
            .inner
            .lock()
            .key
            .ok_or_else(|| MailErr::KeyRequired {
                agent: sender.name.to_string(),
            })?;
        self.verify_request(from.as_str(), &key, signature, |b| {
            crate::signed::direct_payload_for(b, from.as_str(), to.as_str(), counter, &body)
        })?;
        {
            let mut st = sender.inner.lock();
            if counter <= st.direct_counter {
                return Err(MailErr::StaleCounter {
                    room: String::new(),
                    last: st.direct_counter,
                });
            }
            st.direct_counter = counter;
        }
        let envelope = crate::signed::Envelope::encode(counter, &key, signature, &body);
        let body_json_len = log::json_len(&envelope);
        let sent = state.send(
            from.as_str(),
            to.as_str(),
            envelope.into_boxed_str(),
            body_json_len,
            self.now_ms(),
            retry,
        );
        let (msg, heard) = match sent {
            Ok(sent) => sent,
            Err(e) => {
                // Not delivered: the counter may be used again.
                let mut st = sender.inner.lock();
                if st.direct_counter == counter {
                    st.direct_counter = counter.saturating_sub(1);
                }
                return Err(e);
            }
        };
        if let Err(e) = self.durable_or_retract(state, &msg, retry) {
            let mut st = sender.inner.lock();
            if st.direct_counter == counter {
                st.direct_counter = counter.saturating_sub(1);
            }
            return Err(e);
        }
        self.traffic.sent(&msg, traffic::Body::Signed);
        self.telemetry
            .record_direct_send(&msg.from, body.len(), msg.created_ms);
        Ok(SendReceipt::new(&msg, Reach::Direct(heard)))
    }

    /// Queue the journal op for a message just filed. Under
    /// [`JournalSync::Full`] the send is promised to be on disk: a failed
    /// commit takes the message back and fails the send `storage_unavailable`.
    /// If the recipient's stream already leased it, it cannot be taken back:
    /// the commit is tried once more and, if that fails too, the send still
    /// fails (the message stays delivered, its op stays queued, and a keyed
    /// retry finishes the commit before reporting success, see
    /// [`retry`]). Other sync levels never fail here.
    fn durable_or_retract(
        &self,
        state: &State,
        msg: &Arc<Msg>,
        retry: Option<&retry::Attempt>,
    ) -> Result<(), MailErr> {
        let Err(fault) = self.journal_sent(msg) else {
            return Ok(());
        };
        if state.retract(msg) {
            return Err(MailErr::StorageUnavailable { fault });
        }
        // Already leased or pulled, so it stays delivered and its op stays
        // queued. Try the commit once more; never report success for mail
        // that is not on disk (a crash would lose an accepted message).
        match (self.flush_journal(), retry) {
            (Ok(_), _) => Ok(()),
            (Err(fault), retry) => {
                retry.inspect(|r| r.keep_delivered());
                Err(MailErr::StorageUnavailable { fault })
            }
        }
    }

    /// Pull (and optionally block for) the next batch of unread mail for
    /// `name`. Returned messages are marked read: `check_inbox` hands each
    /// one out once, and [`history`](Self::history) shows it again until
    /// [`Retention::read_ttl`] after it was read.
    ///
    /// Parks only when the inbox is empty and `wait_ms > 0`; timeout is an
    /// empty success. Dropping the returned future (the client went away)
    /// frees its parked slot and never swallows a wake meant for another
    /// pull of the same name.
    ///
    /// Fails [`crate::errors::MailboxError::TooManyWaiters`] when
    /// [`MAX_WAITERS_PER_AGENT`] pulls are already parked for this name.
    pub async fn check_inbox(&self, name: &AgentName, wait_ms: u32) -> Result<InboxPage, MailErr> {
        self.check_inbox_limit(name, wait_ms, None).await
    }

    /// [`check_inbox`](Self::check_inbox) with a page size: `Some(n)` returns
    /// up to `n` messages (1 to [`MAX_PAGE`]) within
    /// [`MAX_LIMITED_PAGE_BYTES`], the first always included; `None` is the
    /// usual page of [`MAX_BATCH`] messages within [`MAX_RETURN_BYTES`].
    pub async fn check_inbox_limit(
        &self,
        name: &AgentName,
        wait_ms: u32,
        limit: Option<usize>,
    ) -> Result<InboxPage, MailErr> {
        self.check_inbox_as(name, wait_ms, limit, None).await
    }

    /// [`check_inbox_limit`](Self::check_inbox_limit) for the session `who`
    /// (`None`: no session named, as every caller before sessions existed).
    /// While another session holds the agent's inbox lease (see
    /// [`SessionId`]) the pull reads nothing, and a pull parked when another
    /// session takes the lease fails as soon as it wakes.
    ///
    /// # Errors
    ///
    /// As [`check_inbox`](Self::check_inbox), and `inbox_leased` when another
    /// session holds the lease.
    pub async fn check_inbox_as(
        &self,
        name: &AgentName,
        wait_ms: u32,
        limit: Option<usize>,
        who: Option<&SessionId>,
    ) -> Result<InboxPage, MailErr> {
        self.check_inbox_with(name, wait_ms, limit, who, Delivery::Read)
            .await
    }

    /// [`check_inbox_as`](Self::check_inbox_as) that *leases* the page
    /// instead of marking it read, for a caller that must not lose mail when
    /// the reply never arrives (an HTTP client on a flaky link).
    ///
    /// The mail stays unread: it counts in the roster's `queued` (a room post
    /// only during the membership it was leased under: leaving, the room's
    /// deletion and a rejoin end it for good), shows in `history` as the
    /// recipient's unread mail and is not journaled as read.
    /// The page carries a [`PullLease`] naming the id to acknowledge with
    /// [`ack_pull`](Self::ack_pull) and how long the lease lasts (`lease_ms`,
    /// 1 to [`MAX_PULL_LEASE_MS`]). Until then at most one page is out: a
    /// repeated leased pull returns the same page again and renews the lease,
    /// and a default pull sees nothing of it. When the lease lapses without an
    /// acknowledgement the mail is unread again, in order, and a parked pull
    /// or stream is woken for it; it is then delivered again with the same
    /// ids, so a client drops what it already has.
    ///
    /// An empty result carries no lease.
    ///
    /// # Errors
    ///
    /// As [`check_inbox_as`](Self::check_inbox_as); `invalid_lease` when
    /// `lease_ms` is 0 or above [`MAX_PULL_LEASE_MS`].
    pub async fn check_inbox_leased(
        &self,
        name: &AgentName,
        wait_ms: u32,
        limit: Option<usize>,
        who: Option<&SessionId>,
        lease_ms: u32,
    ) -> Result<InboxPage, MailErr> {
        if lease_ms == 0 || lease_ms > MAX_PULL_LEASE_MS {
            return Err(MailErr::InvalidLease);
        }
        self.check_inbox_with(name, wait_ms, limit, who, Delivery::Lease(lease_ms))
            .await
    }

    /// Acknowledge the page a leased pull handed out: every message it
    /// leased with an id up to `up_to` is marked read now (and journaled as
    /// read), and the lease ends. Mail a stream holds is not touched. Safe to
    /// repeat: a second acknowledgement of the same id acknowledges nothing
    /// (`acked` 0), as does one that arrives after the lease lapsed, in which
    /// case the mail is unread again and will come back.
    ///
    /// `who` is the session of the pull, fenced by the inbox lease like a
    /// pull (see [`SessionId`]).
    ///
    /// # Errors
    ///
    /// `shutting_down`; `unregistered`; `inbox_leased` when another session
    /// holds the agent's inbox lease.
    pub fn ack_pull(
        &self,
        name: &AgentName,
        who: Option<&SessionId>,
        up_to: u64,
    ) -> Result<AckReport, MailErr> {
        self.ack_pull_page(name, who, up_to, None)
    }

    /// [`ack_pull`](Self::ack_pull) bound to one page: `page` is the
    /// [`PullLease::page`] the pull reported. Only that page is settled, so a
    /// repeated or late acknowledgement cannot settle a different page that
    /// was leased after the first expired or finished (its ids may be lower
    /// than `up_to`). `None` settles any pull-leased mail up to `up_to`.
    ///
    /// # Errors
    ///
    /// As [`ack_pull`](Self::ack_pull).
    pub fn ack_pull_page(
        &self,
        name: &AgentName,
        who: Option<&SessionId>,
        up_to: u64,
        page: Option<u64>,
    ) -> Result<AckReport, MailErr> {
        // Held so close sees this ack in its snapshot (see `Bus::close`).
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let now = self.now_ms();
        let acked = match state.pull_ack(&agent, who, up_to, page, now) {
            PullAck::Gone => return Err(state.unregistered(name.as_str())),
            PullAck::Leased(retry_after_ms) => {
                return Err(lease::leased(&agent.name, retry_after_ms))
            }
            PullAck::Acked(acked) => acked,
        };
        let uncommitted = self.journal_read(&acked).is_err();
        self.traffic.read(&agent.name, &acked, now);
        Ok(AckReport {
            acked: acked.len(),
            uncommitted,
        })
    }

    async fn check_inbox_with(
        &self,
        name: &AgentName,
        wait_ms: u32,
        limit: Option<usize>,
        who: Option<&SessionId>,
        delivery: Delivery,
    ) -> Result<InboxPage, MailErr> {
        let page = Page::limited(limit);
        let (taken, mut signal) = self.pull_now(name, who, page, delivery)?;
        if wait_ms == 0 || taken.delivers() {
            return Ok(taken.into_page());
        }
        // Park until mail arrives or the deadline passes. A wake can find
        // nothing to deliver (another pull under the same name took it, or a
        // cancelled pull handed its wake on); that pull parks again for the
        // time left instead of returning empty early.
        let deadline = Instant::now() + Duration::from_millis(u64::from(wait_ms));
        let mut disconnects = signal.disconnects();
        loop {
            let retarget = {
                // Enabled before the inbox is checked: a send between the
                // check and the wait wakes this, so it is never missed.
                let notified = signal.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                #[cfg(test)]
                park::hook_at(self, park::Point::Armed);
                // The operator disconnected this agent: end the wait with
                // what is there now (usually nothing). Checked after the
                // wake is armed, so a disconnect in between is not missed.
                if signal.disconnects() != disconnects {
                    return self
                        .pull_now(name, who, page, delivery)
                        .map(|(taken, _)| taken.into_page());
                }
                // Test seam: runs with the wake armed and the disconnect check
                // done, exactly where a disconnect or a re-registration lands
                // in the window before the pull parks.
                #[cfg(test)]
                park::hook_at(self, park::Point::BeforeWait);
                match self.pull_wait(name, &signal, deadline, who, page, delivery)? {
                    Pull::Ready(taken) => return Ok(taken.into_page()),
                    Pull::Retarget(fresh) => Some(fresh),
                    Pull::Park(_slot) => {
                        // Woken or timed out, the next pass takes whatever
                        // arrived and decides whether the deadline passed.
                        // A named session also wakes every third of the
                        // lease grace to renew its lease (the next pass
                        // pulls), so a park longer than the grace does not
                        // let another session take the lease and drain the
                        // mail this pull is waiting for.
                        let _ =
                            tokio::time::timeout_at(self.park_until(deadline, who), notified).await;
                        None
                    }
                }
            };
            if let Some(fresh) = retarget {
                // A new signal counts its own disconnects from zero.
                disconnects = fresh.disconnects();
                signal = fresh;
            }
        }
    }

    /// When a parked pull by `who` should next wake: `deadline`, or sooner
    /// (a third of the lease grace) for a named session so its lease is
    /// renewed while it waits. Anonymous pulls and a zero grace never renew.
    fn park_until(&self, deadline: Instant, who: Option<&SessionId>) -> Instant {
        let grace = self.state.lease_timing.grace_ms;
        match who {
            Some(_) if grace > 0 => {
                deadline.min(Instant::now() + Duration::from_millis((grace / 3).max(10)))
            }
            _ => deadline,
        }
    }

    /// Take `name`'s next batch of unread mail now (an empty one when there
    /// is none), and hand back the agent's signal for a pull that goes on to
    /// wait.
    fn pull_now(
        &self,
        name: &AgentName,
        who: Option<&SessionId>,
        page: Page,
        delivery: Delivery,
    ) -> Result<(Taken, Arc<Signal>), MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let taken = self.take(state, &agent, name, who, page, delivery)?;
        Ok((
            taken.unwrap_or_else(|| Taken::empty(agent.name.clone())),
            agent.signal.clone(),
        ))
    }

    /// Stamp `agent` as seen and take its next batch, if any, logging each
    /// message taken as read; `unregistered` when it left in the meantime.
    fn take(
        &self,
        state: &State,
        agent: &Arc<Agent>,
        name: &AgentName,
        who: Option<&SessionId>,
        page: Page,
        delivery: Delivery,
    ) -> Result<Option<Taken>, MailErr> {
        // Held so close sees this pull's read marks in its snapshot.
        let _gate = self.send_gate.enter();
        match state.pull(agent, who, self.now_ms(), page, delivery.lease_ms()) {
            Pulled::Gone => Err(state.unregistered(name.as_str())),
            Pulled::Leased(retry_after_ms) => Err(lease::leased(&agent.name, retry_after_ms)),
            Pulled::Nothing => Ok(None),
            Pulled::Batch(batch) if delivery.lease_ms().is_some() => {
                let now = self.now_ms();
                Ok(Some(self.leased_batch(agent, batch, delivery, now)))
            }
            Pulled::Batch(batch) => Ok(Some({
                let uncommitted = self.record_read(agent, &batch.messages, self.now_ms());
                Taken {
                    agent: agent.name.clone(),
                    messages: batch.messages,
                    remaining: batch.remaining,
                    skipped: batch.skipped,
                    uncommitted,
                    lease: None,
                }
            })),
        }
    }

    /// A leased pull's batch as the page to hand out: nothing is read or
    /// journaled yet, and the lease timer is armed.
    fn leased_batch(
        &self,
        agent: &Arc<Agent>,
        batch: state::Batch,
        delivery: Delivery,
        now: u64,
    ) -> Taken {
        let ms = delivery.lease_ms().unwrap_or_default();
        let ack = batch.messages.iter().map(|m| m.id).max().unwrap_or(0);
        self.telemetry.record_deliveries(
            &agent.name,
            batch
                .messages
                .iter()
                .map(|m| (m.room.as_deref(), m.created_ms)),
            false,
            now,
        );
        self.arm_lease_timer(agent.clone(), ms);
        Taken {
            agent: agent.name.clone(),
            messages: batch.messages,
            remaining: batch.remaining,
            skipped: batch.skipped,
            uncommitted: false,
            lease: Some(model::PullLease {
                ack: ack.to_string(),
                page: batch.page.to_string(),
                expires_in_ms: u64::from(ms),
            }),
        }
    }

    /// Make sure one task is armed to give a leased pull's mail back and wake
    /// the agent once its lease lapses without an acknowledgement or renewal.
    /// The pulls and streams that come later also hand lapsed leases back when
    /// they look, so this only matters for waking someone already waiting.
    ///
    /// At most one task exists per agent however often leases are renewed: it
    /// sleeps until the earliest pull lease is due, looks again (a renewal
    /// moved it, or nothing is left) and ends when no pull lease remains.
    fn arm_lease_timer(&self, agent: Arc<Agent>, ms: u32) {
        {
            let mut st = agent.inner.lock();
            if st.lease_timer {
                return;
            }
            st.lease_timer = true;
        }
        let clock = self.clock.clone();
        tokio::spawn(async move {
            let mut wait = u64::from(ms);
            loop {
                tokio::time::sleep(Duration::from_millis(wait + 2)).await;
                let (returned, next) = {
                    let mut st = agent.inner.lock();
                    let now = clock.now_ms();
                    let returned = !st.removed && stream::expire_pull_leases(&agent, &mut st, now);
                    let next = st
                        .leased
                        .iter()
                        .filter_map(|l| l.expires_ms)
                        .min()
                        .filter(|_| !st.removed);
                    if next.is_none() {
                        st.lease_timer = false;
                    }
                    (returned, next.map(|at| at.saturating_sub(now)))
                };
                if returned {
                    agent.signal.notify.notify_one();
                    agent.signal.ring();
                }
                match next {
                    Some(left) => wait = left,
                    None => return,
                }
            }
        });
    }

    /// One pass of a waiting pull: take mail if there is any, else say the
    /// deadline passed, else count the pull as parked.
    ///
    /// Fails `unregistered` when the agent has left, `shutting_down` once the
    /// bus is closed, and `too_many_waiters` when [`MAX_WAITERS_PER_AGENT`]
    /// pulls are parked already.
    fn pull_wait(
        &self,
        name: &AgentName,
        signal: &Arc<Signal>,
        deadline: Instant,
        who: Option<&SessionId>,
        page: Page,
        delivery: Delivery,
    ) -> Result<Pull, MailErr> {
        let state = self.open()?;
        // The agent was waiting all along; taking also records when the pull
        // ended.
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        if !Arc::ptr_eq(&agent.signal, signal) {
            return Ok(Pull::Retarget(agent.signal.clone()));
        }
        // Counted as parked before the inbox is looked at, so a send that
        // lands in between wakes this pull (see `ParkGuard::try_new`).
        let slot = ParkGuard::try_new(signal.clone(), MAX_WAITERS_PER_AGENT);
        if let Some(taken) = self.take(state, &agent, name, who, page, delivery)? {
            return Ok(Pull::Ready(taken));
        }
        if Instant::now() >= deadline {
            return Ok(Pull::Ready(Taken::empty(agent.name.clone())));
        }
        match slot {
            Ok(slot) => Ok(Pull::Park(slot)),
            Err(waiting) => Err(MailErr::TooManyWaiters {
                agent: agent.name.to_string(),
                waiting,
            }),
        }
    }

    /// One page of `name`'s history since it registered: messages it sent
    /// (read or not, with `readAt` when the recipient has read them) and
    /// messages it has read. Unread incoming mail is left to
    /// [`check_inbox`](Self::check_inbox). `with` keeps only mail exchanged
    /// with that agent; `before` (a previous page's `next`) continues with
    /// older messages.
    ///
    /// Up to [`MAX_BATCH`] messages within [`MAX_RETURN_BYTES`] of message
    /// JSON, the newest that fit, returned oldest first. Refreshes
    /// `last_seen`; changes nothing else.
    ///
    /// # Errors
    ///
    /// `unregistered` when `name` is not on the roster; `shutting_down`.
    pub async fn history(
        &self,
        name: &AgentName,
        with: Option<&AgentName>,
        before: Option<i64>,
    ) -> Result<HistoryPage, MailErr> {
        let (state, agent) = self.active(name)?;
        let with = with.map(AgentName::folded);
        let (rows, next) = history_rows(state, &agent, with.as_deref(), before);
        Ok(history_page(&agent.name, &rows, next))
    }

    /// Create the room `room` with `agent` as its first member. A private
    /// room is invite-only and left out of other agents' `list_rooms`; that
    /// is etiquette between cooperating local agents, not a security
    /// boundary, since any local process can claim any name.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_exists`; `rooms_full` at [`MAX_ROOMS`];
    /// `invalid_description`; `shutting_down`.
    pub async fn create_room(
        &self,
        agent: &AgentName,
        room: &RoomName,
        private: bool,
        description: Option<String>,
    ) -> Result<RoomInfo, MailErr> {
        let description = description
            .map(validate_description)
            .transpose()?
            .filter(|d| !d.is_empty());
        let (state, agent) = self.active(agent)?;
        let info = state.create_room(&agent, room, private, description)?;
        if let Err(fault) = self.try_persist_room_by_key(&room.folded()) {
            // Required write failed: undo the create so memory matches the
            // store and a retry does not hit `room_exists`. The room stays
            // dirty (health `Degraded`) until a write of it succeeds: the
            // retry, or a reconcile that deletes the row. If another agent
            // already joined, the room is kept and reconciled as it is.
            let _ = state.leave_room(&agent, room);
            return Err(MailErr::StorageUnavailable { fault });
        }
        self.telemetry
            .record_room_created(&info.room, info.private, &agent.name, self.now_ms());
        Ok(info)
    }

    /// Join `room`: a public room takes anyone, a private one only an agent
    /// that was invited. Joining a room you are in changes nothing. New
    /// members start at the head of the room: `check_inbox` brings what is
    /// sent from now on, and `history` with `room` shows what the room still
    /// holds.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found` (also for a private room the agent was
    /// not invited to); `shutting_down`.
    pub async fn join_room(&self, agent: &AgentName, room: &RoomName) -> Result<RoomInfo, MailErr> {
        let (state, agent) = self.active(agent)?;
        let info = state.join_room(&agent, room)?;
        self.persist_room_by_key(&room.folded());
        self.telemetry.record_room_membership(
            &info.room,
            "join",
            Some(&agent.name),
            None,
            self.now_ms(),
        );
        Ok(info)
    }

    /// Let `invitee` join `room`, which only a member may do. The invitee
    /// then joins with [`join_room`](Self::join_room); the invitation is the
    /// only way into a private room.
    ///
    /// # Errors
    ///
    /// `unregistered` (for `agent` or `invitee`); `room_not_found`;
    /// `not_a_member`; `shutting_down`.
    pub async fn invite(
        &self,
        agent: &AgentName,
        room: &RoomName,
        invitee: &AgentName,
    ) -> Result<RoomInfo, MailErr> {
        let (state, agent) = self.active(agent)?;
        let invitee = state.agent(invitee.as_str(), Key::fold(invitee.as_str()).as_str())?;
        let info = state.invite(&agent, room, &invitee)?;
        self.persist_room_by_key(&room.folded());
        self.telemetry.record_room_membership(
            &info.room,
            "invite",
            Some(&agent.name),
            Some(&invitee.name),
            self.now_ms(),
        );
        Ok(info)
    }

    /// Leave `room`; the room is deleted with its last member.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found`; `not_a_member`; `shutting_down`.
    pub async fn leave_room(
        &self,
        agent: &AgentName,
        room: &RoomName,
    ) -> Result<LeaveOutcome, MailErr> {
        let (state, agent) = self.active(agent)?;
        let deleted = state.leave_room(&agent, room)?;
        self.persist_room_by_key(&room.folded());
        if deleted {
            self.telemetry
                .record_room_deleted(room.as_str(), Some(&agent.name), self.now_ms());
        } else {
            self.telemetry.record_room_membership(
                room.as_str(),
                "leave",
                Some(&agent.name),
                None,
                self.now_ms(),
            );
        }
        Ok(LeaveOutcome {
            room: room.to_string(),
            deleted,
        })
    }

    /// The rooms `agent` can see: every public room, and the private ones it
    /// is in or was invited to, sorted by name.
    pub async fn list_rooms(&self, agent: &AgentName) -> Result<RoomListing, MailErr> {
        self.list_rooms_page(agent, None, MAX_PAGE).await
    }

    /// One page of [`list_rooms`](Self::list_rooms): up to `limit` (at most
    /// [`MAX_PAGE`], at least 1) rooms after `after`, the `next` of the
    /// previous page.
    pub async fn list_rooms_page(
        &self,
        agent: &AgentName,
        after: Option<&RoomName>,
        limit: usize,
    ) -> Result<RoomListing, MailErr> {
        let (state, agent) = self.active(agent)?;
        let after = after.map(RoomName::folded);
        let (rooms, more) = state.list_rooms(&agent, after.as_deref(), limit.clamp(1, MAX_PAGE));
        let next = more.then(|| rooms.last().map(|r| r.room.clone())).flatten();
        Ok(RoomListing { rooms, next })
    }

    /// Send `body` to every other member of `room`, which `from` must be in.
    /// Validates the body like [`send`](Self::send). A room keeps its last
    /// messages ([`DEFAULT_ROOM_CAPACITY`]); a member that falls further
    /// behind than that is told how many it missed (`skipped`).
    ///
    /// # Errors
    ///
    /// `invalid_body`; `unregistered`; `room_not_found`; `not_a_member`;
    /// `shutting_down`. With full journal sync, `storage_unavailable` means
    /// the post may be visible in memory but its commit failed.
    pub async fn send_room(
        &self,
        from: &AgentName,
        room: &RoomName,
        body: String,
    ) -> Result<SendReceipt, MailErr> {
        self.send_room_inner(from, room, body, None)
    }

    /// Send each of `bodies`, in order, from `from` to `room`, as if by
    /// [`send_room`](Self::send_room) one after another, but with the
    /// per-send work done once for the lot: one roster lookup, one clock read,
    /// one critical section and round of wake-ups in the room, one telemetry
    /// update and one journal entry. This is what `POST /messages/batch` and
    /// the WebSocket `batch` frame use for a run of plain sends to one room.
    ///
    /// One result per body, in order: a body that fails validation fails on
    /// its own and the rest are still sent. `notifiedMembers` is counted once,
    /// after the last message of the run.
    ///
    /// # Errors
    ///
    /// Per body: `invalid_body`; and, for every body that passed validation,
    /// `unregistered`; `room_not_found`; `not_a_member`; `shutting_down`; or
    /// with full journal sync `storage_unavailable` (the posts may be visible
    /// in memory but their commit failed).
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use mentischat::bus::Bus;
    /// use mentischat::names::{AgentName, RoomName};
    ///
    /// let dir = tempfile::tempdir()?;
    /// let bus = Bus::new(dir.path())?;
    /// let (a, b) = (AgentName::parse("Alpha")?, AgentName::parse("Beta")?);
    /// let room = RoomName::parse("lobby")?;
    /// bus.register(&a).await?;
    /// bus.register(&b).await?;
    /// bus.create_room(&a, &room, false, None).await?;
    /// let sent = bus
    ///     .send_room_run(&a, &room, vec!["one".into(), " ".into(), "three".into()])
    ///     .await;
    /// assert!(sent[0].is_ok());
    /// assert!(sent[1].is_err()); // a blank body fails alone
    /// assert!(sent[2].is_ok());
    /// # Ok(()) }
    /// ```
    pub async fn send_room_run(
        &self,
        from: &AgentName,
        room: &RoomName,
        bodies: Vec<String>,
    ) -> Vec<Result<SendReceipt, MailErr>> {
        let count = bodies.len();
        let fail_all = |e: MailErr| (0..count).map(|_| Err(e.clone())).collect::<Vec<_>>();
        // Validated with no lock held; a body that fails keeps its error.
        let mut slots: Vec<Option<MailErr>> = Vec::with_capacity(count);
        let mut items = Vec::with_capacity(count);
        for body in bodies {
            match validate_body(&body) {
                Ok(body_json_len) => {
                    slots.push(None);
                    items.push(rooms::RoomSend {
                        body: body.into_boxed_str(),
                        body_json_len,
                        gate: signed::SendGate::Unsigned,
                        retry: None,
                    });
                }
                Err(e) => slots.push(Some(e)),
            }
        }
        if items.is_empty() {
            return slots.into_iter().flatten().map(Err).collect();
        }
        let _gate = self.send_gate.enter();
        let (state, sender) = match self.active(from) {
            Ok(found) => found,
            Err(e) => return merge_run(slots, fail_all(e)),
        };
        let now_ms = self.now_ms();
        let (outcomes, heard) = match state.send_room_many(&sender, room, items, now_ms) {
            Ok(sent) => sent,
            Err(e) => return merge_run(slots, fail_all(e)),
        };
        let private = state.rooms.get(&room.folded()).is_some_and(|r| r.private);
        let created_at = clock::rfc3339_ms(now_ms);
        let (mut sent, mut bytes) = (0u64, 0usize);
        let receipts: Vec<Result<SendReceipt, MailErr>> = outcomes
            .into_iter()
            .map(|outcome| {
                outcome.map(|msg| {
                    self.traffic.sent(&msg, traffic::Body::Plain);
                    sent += 1;
                    bytes += msg.body.len();
                    SendReceipt::with_created_at(&msg, Reach::Room(heard), created_at.clone())
                })
            })
            .collect();
        self.telemetry
            .record_room_sends(&sender.name, room.as_str(), private, sent, bytes, now_ms);
        if sent > 0 {
            if let Err(e) = self.journal_room(room, None) {
                return merge_run(
                    slots,
                    receipts
                        .into_iter()
                        .map(|r| r.and(Err(e.clone())))
                        .collect(),
                );
            }
        }
        merge_run(slots, receipts)
    }

    fn send_room_inner(
        &self,
        from: &AgentName,
        room: &RoomName,
        body: String,
        retry: Option<&retry::Attempt>,
    ) -> Result<SendReceipt, MailErr> {
        let body_json_len = validate_body(&body)?;
        let _gate = self.send_gate.enter();
        let (state, sender) = self.active(from)?;
        let (msg, heard) = state.send_room(
            &sender,
            room,
            rooms::RoomSend {
                body: body.into_boxed_str(),
                body_json_len,
                gate: signed::SendGate::Unsigned,
                retry,
            },
            self.now_ms(),
        )?;
        self.traffic.sent(&msg, traffic::Body::Plain);
        let private = state.rooms.get(&room.folded()).is_some_and(|r| r.private);
        self.telemetry.record_room_sends(
            &msg.from,
            room.as_str(),
            private,
            1,
            msg.body.len(),
            msg.created_ms,
        );
        self.journal_room(room, msg.retry.upgrade())?;
        Ok(SendReceipt::new(&msg, Reach::Room(heard)))
    }

    /// One page of what `room` still holds, for a member: the newest
    /// messages (older than `before`, a previous page's `next`), up to
    /// [`MAX_BATCH`] within [`MAX_RETURN_BYTES`], oldest first. Reads
    /// everything in the room, including what the agent has not taken with
    /// `check_inbox`; changes nothing but `last_seen`.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found`; `not_a_member`; `shutting_down`.
    pub async fn room_history(
        &self,
        agent: &AgentName,
        room: &RoomName,
        before: Option<i64>,
    ) -> Result<HistoryPage, MailErr> {
        self.room_history_with_signing(agent, room, before)
            .map(|(page, _)| page)
    }

    /// Mark `room` read for its member `agent` up to message `up_to`, the
    /// newest one it was shown. Nothing is handed out: later posts and direct
    /// mail stay unread, and an id at or behind what was read changes nothing.
    ///
    /// Under the journal's `sync=full` the reply says whether the mark was
    /// committed ([`ReadMark`]); a mark that changes nothing still retries a
    /// commit an earlier call left pending, so asking again after a warning
    /// is how a caller gets it saved.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found`; `not_a_member`; `shutting_down`.
    pub fn mark_room_read(
        &self,
        agent: &AgentName,
        room: &RoomName,
        up_to: u64,
    ) -> Result<ReadMark, MailErr> {
        // Entered before `closed` is looked at (as every writer does), and
        // held to the end: either close waits for this mark and has it in
        // its snapshot, or the mark sees the bus closed and changes nothing.
        let _gate = self.send_gate.enter();
        let (state, agent) = self.active(agent)?;
        #[cfg(test)]
        read_gate::checkpoint();
        let found =
            state
                .rooms
                .get(room.folded().as_str())
                .ok_or_else(|| MailErr::RoomNotFound {
                    room: room.to_string(),
                })?;
        // The agent's lock is held across the mark and the settling of the
        // leases it covers (agent before room, as everywhere), so no stream
        // end or lapse can hand one back in between. The journal is written
        // after it is released.
        let _commit = self.mark_commit_gate(&agent);
        let mut held = agent.inner.lock();
        let Some(mark) = found.mark_read(&agent, up_to) else {
            drop(held);
            return Err(rooms::not_in_room(
                &found,
                &found.inner.lock(),
                &agent,
                room,
            ));
        };
        held.settle_marked(&found, mark.member_gen, mark.through);
        drop(held);
        let committed = if mark.moved {
            #[cfg(test)]
            read_gate::journal_checkpoint("before enqueue");
            self.journal_position(room)
        } else {
            self.journal_retry_pending()
        };
        Ok(ReadMark::new(committed.is_err()))
    }

    /// Mark all of `agent`'s waiting direct mail read, leaving its room posts
    /// unread: what a view that shows only direct mail has shown. The reply
    /// says whether the marks were committed ([`ReadMark`]); a call with
    /// nothing to read still retries a commit an earlier one left pending.
    ///
    /// # Errors
    ///
    /// `unregistered`; `inbox_leased` while a session holds the name's inbox;
    /// `shutting_down`.
    pub async fn read_direct_mail(&self, agent: &AgentName) -> Result<ReadMark, MailErr> {
        // Whether any page's commit was refused: the one thing that carries
        // from a page to the next.
        let mut uncommitted = false;
        loop {
            // Held so close sees these read marks in its snapshot. Entered
            // and checked afresh for every page: a close that lands between
            // two pages stops the rest instead of reading past its snapshot.
            let _gate = self.send_gate.enter();
            let state = self.open()?;
            #[cfg(test)]
            read_gate::checkpoint();
            let found = state.agent(agent.as_str(), Key::fold(agent.as_str()).as_str())?;
            let _commit = self.mark_commit_gate(&found);
            let now = self.now_ms();
            match state.pull_direct(&found, now, Page::limited(None)) {
                Pulled::Gone => return Err(state.unregistered(agent.as_str())),
                Pulled::Leased(retry_after_ms) => {
                    return Err(lease::leased(&found.name, retry_after_ms))
                }
                Pulled::Nothing => {
                    let pending = self.journal_retry_pending().is_err();
                    return Ok(ReadMark::new(uncommitted || pending));
                }
                Pulled::Batch(batch) => {
                    #[cfg(test)]
                    read_gate::journal_checkpoint("before enqueue");
                    uncommitted |= self.record_read(&found, &batch.messages, now);
                    if batch.remaining == 0 {
                        return Ok(ReadMark::new(uncommitted));
                    }
                }
            }
        }
    }

    /// Journal, log and count `messages` as read by `agent`. `true` when the
    /// journal commit failed, so a crash now would deliver them again.
    fn record_read(&self, agent: &Agent, messages: &[Arc<Msg>], now: u64) -> bool {
        let uncommitted = self.journal_read(messages).is_err();
        self.traffic.read(&agent.name, messages, now);
        self.telemetry.record_deliveries(
            &agent.name,
            messages.iter().map(|m| (m.room.as_deref(), m.created_ms)),
            false,
            now,
        );
        uncommitted
    }

    /// Read the signing policy and page from the same room incarnation.
    pub(crate) fn room_history_with_signing(
        &self,
        agent: &AgentName,
        room: &RoomName,
        before: Option<i64>,
    ) -> Result<(HistoryPage, bool), MailErr> {
        let (state, agent) = self.active(agent)?;
        state.room_history(&agent, room, before)
    }

    /// The open state and the agent `name`, refreshed as seen now:
    /// `unregistered` when it is not on the roster.
    fn active(&self, name: &AgentName) -> Result<(&State, Arc<Agent>), MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        {
            let mut st = agent.inner.lock();
            if st.removed {
                drop(st);
                return Err(state.unregistered(name.as_str()));
            }
            st.last_seen_ms = self.now_ms();
        }
        Ok((state, agent))
    }

    /// Delete mail read longer than [`Retention::read_ttl`] ago, and agents
    /// with no activity within [`Retention::agent_ttl`] (with the mail
    /// addressed to them), as of now. Unread mail is never expired. The
    /// daemon runs this on a timer; see [`sweep_at`](Self::sweep_at).
    pub async fn sweep(&self) -> Result<SweepOutcome, MailErr> {
        self.sweep_at(UNIX_EPOCH + Duration::from_millis(self.now_ms()))
            .await
    }

    /// [`sweep`](Self::sweep) as of `now` (injectable for tests).
    ///
    /// An agent with a pull parked, a stream or a notify socket open right now
    /// is never dropped, however old its `last_seen`, and neither is a
    /// [resident](Self::keep_resident) one. A dropped agent's name is held for
    /// [`Retention::name_hold`] from `now`, and holds that ended by `now`
    /// are forgotten.
    pub async fn sweep_at(&self, now: SystemTime) -> Result<SweepOutcome, MailErr> {
        let state = self.open()?;
        let now_ms = unix_ms(now);
        let retention = self.retention();
        let cutoff = |ttl: Duration| now_ms.saturating_sub(ttl.as_millis() as u64);
        let expired_read = state.expire_read(cutoff(retention.read_ttl));
        self.journal_compact(cutoff(retention.read_ttl));
        let idle_since = cutoff(retention.agent_ttl);
        let residents = state.residents.read().clone();
        let mut stale: Vec<String> = state
            .roster
            .entries()
            .into_iter()
            .filter(|(key, a)| {
                !residents.contains(key)
                    && a.signal.parked() == 0
                    && a.signal.watching() == 0
                    && a.inner.lock().last_seen_ms < idle_since
            })
            .map(|(key, _)| key)
            .collect();
        stale.sort_unstable();
        state.holds.lock().retain(|_, h| h.until_ms > now_ms);
        let until_ms = now_ms + retention.name_hold.as_millis() as u64;
        let mut out = SweepOutcome {
            expired_read,
            ..SweepOutcome::default()
        };
        for key in stale {
            if let Some((agent, discarded, room_keys)) =
                state.remove_agent(&key, None, until_ms, || self.journal_forget_to(&key))
            {
                out.discarded += discarded;
                out.dropped_agents.push(agent.name.to_string());
                self.store_removal(&key, &room_keys);
            }
        }
        if !out.is_empty() {
            state.compact_convos();
        }
        // A pruned invitation is journaled in the room; the saved copy is
        // stale until it is written, and nothing else may write it soon.
        for key in state.prune_invites() {
            self.persist_room_by_key(&key);
        }
        Ok(out)
    }

    /// Roster size and unread and read message counts, for `/health`. Does
    /// not deliver anything or touch `last_seen`.
    pub async fn stats(&self) -> Result<Stats, MailErr> {
        let state = self.open()?;
        let unread = state.unread.0.load(Ordering::Relaxed);
        Ok(Stats {
            agents: state.roster.len() as i64,
            unread: unread as i64,
            read: state.total.0.load(Ordering::Relaxed).saturating_sub(unread) as i64,
        })
    }

    /// Delete every agent, message and held name. The daemon runs this at
    /// startup, which also clears whatever a persisted run left. Parked pulls
    /// fail `unregistered`. Returns `(messages, agents)` removed.
    pub async fn clear(&self) -> Result<(i64, i64), MailErr> {
        let cleared = self.clear_memory().await?;
        let _ = snapshot::remove_snapshot(&self.data_dir);
        Ok(cleared)
    }

    /// [`clear`](Self::clear) without deleting `snapshot.json`: what an
    /// ephemeral start does before it is sure to start (the daemon removes the
    /// file after the readiness commit).
    pub async fn clear_memory(&self) -> Result<(i64, i64), MailErr> {
        let cleared = self.open()?.clear();
        if let Some(journal) = &self.journal {
            journal.discard_pending();
        }
        if let Some(store) = &self.store {
            if let Err(e) = store.clear_runtime_state() {
                tracing::warn!(error = %e, "could not clear sqlite runtime state");
            }
        }
        Ok(cleared)
    }

    /// Keyed-send receipts no journal commit has stored yet, across every
    /// agent. The snapshot writes them so they outlive a failed final flush.
    fn uncommitted_receipts(&self) -> Vec<Arc<retry::Record>> {
        self.state
            .roster
            .values_where(|_| true)
            .iter()
            .filter_map(|agent| agent.receipts.try_lock().ok())
            .flat_map(|cache| {
                cache
                    .iter()
                    .filter(|r| r.committed.get().is_none())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Close the bus, wake waiters and discard the runtime mailbox. With
    /// SQLite attached, retain telemetry and retry its final write for the
    /// ordinary database wait. See [`Self::shutdown_with_retry`].
    pub async fn shutdown(&self) -> Result<(), MailErr> {
        self.shutdown_with_retry(db::DEFAULT_BUSY_TIMEOUT).await
    }

    /// Like [`Self::shutdown`], with a budget for retrying final telemetry.
    /// A zero budget still makes one attempt. The daemon uses its configured
    /// shutdown budget here even when mailbox persistence is disabled.
    ///
    /// # Errors
    ///
    /// Currently always returns success for compatibility. SQLite cleanup
    /// failures are logged separately from any unsaved telemetry.
    pub async fn shutdown_with_retry(&self, retry_for: Duration) -> Result<(), MailErr> {
        self.state.closed.store(true, Ordering::Relaxed);
        self.send_gate.wait_for_all();
        self.state.release_all_streams();
        self.state.clear();
        if let Some(store) = &self.store {
            let started = Instant::now();
            store.set_busy_timeout(SAVE_RETRY_EVERY.min(retry_for));
            let flush = store.flush_pending(&self.telemetry, 1);
            store.set_busy_timeout(db::DEFAULT_BUSY_TIMEOUT);
            if let Err(e) = store.clear_runtime_state() {
                tracing::warn!(error = %e, "could not clear sqlite runtime state on shutdown");
            }
            self.retry_telemetry(store, flush, started, retry_for).await;
        }
        Ok(())
    }

    // Give the mailbox its save or wipe attempt before spending any
    // remaining time on optional telemetry. The snapshot saves next_id,
    // so retries need only write counts restored by the failed flush.
    async fn retry_telemetry(
        &self,
        store: &Store,
        mut flush: Result<(), StoreError>,
        started: Instant,
        retry_for: Duration,
    ) {
        while let Err(error) = flush {
            self.persist_health.telemetry_failed();
            let remaining = retry_for.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                tracing::warn!(%error, "pending telemetry was not saved at shutdown");
                break;
            }
            store.set_busy_timeout(SAVE_RETRY_EVERY.min(remaining));
            flush = store.flush_pending(&self.telemetry, 1);
            if flush.is_err() {
                tokio::time::sleep(
                    SAVE_RETRY_EVERY.min(retry_for.saturating_sub(started.elapsed())),
                )
                .await;
            }
        }
    }

    /// Mark the bus closed like [`shutdown`](Self::shutdown) but keep the
    /// roster, rooms and mail: when a SQLite [`Store`] is attached, write the
    /// full snapshot atomically and flush telemetry; otherwise write
    /// `{data_dir}/snapshot.json`.
    ///
    /// A save that fails because the database is locked is retried for up to
    /// five seconds (the connection's ordinary wait), so a lock held for a
    /// moment by another process does not cost the unread mail; a failure
    /// after that is logged, not returned (use
    /// [`close_checked`](Self::close_checked) to see it).
    pub async fn close(&self) {
        let _ = self.close_checked(db::DEFAULT_BUSY_TIMEOUT).await;
    }

    /// [`close`](Self::close) that retries a failed snapshot save for up to
    /// `retry_for` (every [`SAVE_RETRY_EVERY`], each attempt waiting at most
    /// that long for a locked database) and reports a save that never
    /// worked. The daemon uses it so a stop that could not save its unread
    /// mail does not look like a clean one. Failed telemetry is retried
    /// within the same budget and reported separately via the log and
    /// [`Self::persistence_health`].
    ///
    /// # Errors
    ///
    /// [`CloseError`] when the snapshot could not be written and unread mail
    /// exists that no other durable copy holds (direct mail the journal
    /// committed counts as held), or when a live room that can no longer be
    /// saved could not be set aside in the quarantine within `retry_for`
    /// (`unsaved_rooms`; the previous durable state is then kept, whatever
    /// mail there is). The bus is closed either way.
    pub async fn close_checked(&self, retry_for: Duration) -> Result<(), CloseError> {
        self.state.closed.store(true, Ordering::Relaxed);
        // Wait for the sends that passed their `closed` check; later ones
        // see it set. The guard is dropped at once: nothing new can start.
        self.send_gate.wait_for_all();
        self.state.wake_all();
        // Leases go back before the snapshot is taken, so what streams had in
        // flight is in it as unread mail.
        self.state.release_all_streams();
        let (mut snapshot, unsaved_rooms) = snapshot::capture_checked(&self.state);
        let started = Instant::now();
        // Bound the wait per quarantined room, restoring the ordinary
        // timeout for the journal before the final flush and snapshot.
        let short_wait = self.store.as_ref().filter(|_| !unsaved_rooms.is_empty());
        if let Some(store) = short_wait {
            store.set_busy_timeout(SAVE_RETRY_EVERY);
        }
        // Rooms that can no longer be saved are set aside whole and taken out
        // of the live set, so the rest of the state is saved as usual. A
        // write that fails is retried within the shutdown budget; a room
        // that never gets set aside fails the stop, whatever mail there is.
        let mut stuck = unsaved_rooms;
        while !stuck.is_empty() {
            stuck = self.set_aside_rooms(stuck, || started.elapsed() >= retry_for);
            if stuck.is_empty() || started.elapsed() >= retry_for {
                break;
            }
            tokio::time::sleep(SAVE_RETRY_EVERY).await;
        }
        if let Some(store) = short_wait {
            store.set_busy_timeout(db::DEFAULT_BUSY_TIMEOUT);
        }
        if !stuck.is_empty() || self.store.is_some() || !self.state.set_aside.lock().is_empty() {
            let (again, more) = snapshot::capture_checked(&self.state);
            snapshot = again;
            stuck.extend(more);
            stuck.sort_unstable();
            stuck.dedup();
        }
        // Queued ops are already in the snapshot; committing them keeps the
        // journal and the snapshot agreeing if the snapshot write fails.
        let journaled = self.journal.is_some() && self.flush_journal().is_ok();
        let pending = self.store.as_ref().map(|store| {
            store.set_busy_timeout(
                SAVE_RETRY_EVERY.min(retry_for.saturating_sub(started.elapsed())),
            );
            (
                store,
                store.flush_pending(&self.telemetry, snapshot.next_id),
            )
        });
        if !stuck.is_empty() {
            if let Some((store, flush)) = pending {
                self.retry_telemetry(store, flush, started, retry_for).await;
            }
            // A live room that cannot be serialized must not be left out of a
            // replacement of the durable state, nor swapped for an older copy
            // that may still hold a member who left: keep what is durable.
            tracing::error!(
                rooms = ?stuck,
                "rooms that cannot be saved: the shutdown snapshot was not written, the previous durable state is kept"
            );
            let unsaved_unread = if journaled {
                0
            } else {
                snapshot.unread_direct()
            };
            return Err(CloseError {
                unsaved_unread,
                unsaved_rooms: stuck.len(),
            });
        }
        let Some((store, flush)) = pending else {
            let saved = loop {
                match snapshot::save(&self.data_dir, &snapshot) {
                    Ok(()) => break true,
                    Err(e) if started.elapsed() >= retry_for => {
                        tracing::error!(error = %e, "could not write the mailbox snapshot");
                        break false;
                    }
                    Err(_) => tokio::time::sleep(SAVE_RETRY_EVERY).await,
                }
            };
            let unsaved_unread = snapshot.unread_direct();
            if saved || unsaved_unread == 0 {
                return Ok(());
            }
            tracing::error!(unsaved_unread, "unread messages were not saved at shutdown");
            return Err(CloseError {
                unsaved_unread,
                unsaved_rooms: 0,
            });
        };
        let receipts = self.uncommitted_receipts();
        store.set_busy_timeout(SAVE_RETRY_EVERY);
        let saved = loop {
            match store.save_full_snapshot(&snapshot, &receipts, self.now_ms()) {
                Ok(()) => break true,
                Err(e) if started.elapsed() >= retry_for => {
                    tracing::error!(error = %e, "could not write the sqlite mailbox snapshot");
                    break false;
                }
                Err(_) => tokio::time::sleep(SAVE_RETRY_EVERY).await,
            }
        };
        self.retry_telemetry(store, flush, started, retry_for).await;
        let unsaved_unread = if journaled {
            0
        } else {
            snapshot.unread_direct()
        };
        if saved || unsaved_unread == 0 {
            return Ok(());
        }
        tracing::error!(unsaved_unread, "unread messages were not saved at shutdown");
        Err(CloseError {
            unsaved_unread,
            unsaved_rooms: 0,
        })
    }

    /// One attempt to set each of the named live rooms aside (see
    /// [`quarantine_overflowed`](Self::quarantine_overflowed)); the names of
    /// those that could not be. Without a store the record goes into the
    /// file snapshot's own list, which cannot fail.
    ///
    /// The first room is always attempted; the rest are left (and reported)
    /// once `out_of_time` says the shutdown budget is spent, so a locked
    /// database cannot stretch a stop by one wait per room.
    fn set_aside_rooms(&self, names: Vec<String>, out_of_time: impl Fn() -> bool) -> Vec<String> {
        let now = self.now_ms();
        let mut first = true;
        names
            .into_iter()
            .filter(|name| {
                if !std::mem::take(&mut first) && out_of_time() && self.store.is_some() {
                    return true;
                }
                let folded = Key::fold(name);
                let Some(room) = self.state.rooms.get(folded.as_str()) else {
                    return false;
                };
                let Some(store) = &self.store else {
                    let rec = snapshot::room_rec_unchecked(&room);
                    if let Ok(json) = serde_json::to_value(&rec) {
                        self.state.set_aside.lock().push(json);
                    }
                    self.state.retire_unsavable(&room);
                    return false;
                };
                let _ordered = store.persist_gate();
                let done = self.quarantine_overflowed(store, &room, now);
                let failed = done.is_err();
                let _ = self.settle(&health::room_entity(folded.as_str()), done, "room");
                failed
            })
            .collect()
    }
}

/// How long a shutdown waits between attempts to save the snapshot, and how
/// long one attempt waits for a locked database.
pub const SAVE_RETRY_EVERY: Duration = Duration::from_millis(200);

/// A clean stop could not write its snapshot and unread mail was lost with
/// it, or a room that can no longer be saved could not be set aside in the
/// quarantine (see [`Bus::close_checked`]). Counts only: no name, body or path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseError {
    /// Unread direct messages held only in memory when the stop failed.
    pub unsaved_unread: usize,
    /// Live rooms that could not be set aside (see the daemon's quarantine)
    /// and so kept the whole replacement of the durable state from being
    /// written. Zero when the stop failed for another reason.
    pub unsaved_rooms: usize,
}

impl fmt::Display for CloseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "shutdown could not save the mailbox: {} unread message(s) lost, {} room(s) not set aside",
            self.unsaved_unread, self.unsaved_rooms
        )
    }
}

impl std::error::Error for CloseError {}

/// Check a message body and return its JSON-escaped length: at most
/// [`MAX_BODY_BYTES`] and not blank. Shared by direct and room sends and by
/// snapshot restore, so a restored message obeys what a sent one does.
/// Log a key-registry write that failed. The change already applies in
/// memory; only its survival across a restart is lost.
pub(super) fn persist(result: std::io::Result<()>) {
    if let Err(e) = result {
        eprintln!("mentischat: key registry write failed: {e}");
    }
}

/// One result per body of a run: the validation failure of a body that had
/// one, else the next of `sent` (which has one entry per body that passed).
fn merge_run(
    slots: Vec<Option<MailErr>>,
    sent: Vec<Result<SendReceipt, MailErr>>,
) -> Vec<Result<SendReceipt, MailErr>> {
    let mut sent = sent.into_iter();
    slots
        .into_iter()
        .map(|slot| match slot {
            Some(e) => Err(e),
            None => sent.next().expect("one result per validated body"),
        })
        .collect()
}

fn validate_body(body: &str) -> Result<usize, MailErr> {
    if body.len() > MAX_BODY_BYTES || body.trim().is_empty() {
        return Err(MailErr::InvalidBody);
    }
    Ok(json_len(body))
}

/// Trims a register description and enforces [`MAX_DESCRIPTION_BYTES`] and
/// no control characters; `""` stays `""` (it clears the stored one).
fn validate_description(raw: String) -> Result<String, MailErr> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_DESCRIPTION_BYTES || trimmed.chars().any(char::is_control) {
        return Err(MailErr::InvalidDescription);
    }
    Ok(trimmed.to_string())
}

fn validate_metadata(raw: String) -> Result<String, MailErr> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_METADATA_BYTES || trimmed.chars().any(char::is_control) {
        return Err(MailErr::InvalidBody);
    }
    Ok(trimmed.to_string())
}

/// The outcome of registering `agent`, as stored.
fn register_outcome(agent: &Agent, created: bool) -> RegisterOutcome {
    let st = agent.inner.lock();
    RegisterOutcome {
        warnings: Vec::new(),
        agent: agent.name.to_string(),
        created,
        last_seen: rfc3339_ms(st.last_seen_ms),
        provider: st.provider.clone(),
        description: st.description.clone(),
        model_name: st.model_name.clone(),
        model_version: st.model_version.clone(),
        harness_name: st.harness_name.clone(),
        harness_version: st.harness_version.clone(),
        role: st.role.listed(),
    }
}

/// Refresh a registered agent for a reclaim proven at `counter`: its
/// `last_seen`, and its provider, description and model/harness metadata when
/// given (`None` keeps the stored value; an empty string clears it). The
/// counter is checked again under the agent's lock, as a KeyPackage publish
/// may have raised the key's counter since the proof was checked.
///
/// # Errors
///
/// `stale_counter` when `counter` is no longer above the key's counter.
fn refresh_agent(
    agent: &Agent,
    counter: u64,
    now: u64,
    meta: AgentMeta,
) -> Result<RegisterOutcome, MailErr> {
    {
        let mut st = agent.inner.lock();
        if counter <= st.key_counter {
            return Err(MailErr::StaleCounter {
                room: String::new(),
                last: st.key_counter,
            });
        }
        st.key_counter = counter;
        st.last_seen_ms = now;
        if meta.provider.is_some() {
            st.provider = meta.provider;
        }
        if let Some(description) = meta.description {
            st.description = Some(description).filter(|d| !d.is_empty());
        }
        if let Some(v) = meta.model_name {
            st.model_name = Some(v).filter(|s| !s.is_empty());
        }
        if let Some(v) = meta.model_version {
            st.model_version = Some(v).filter(|s| !s.is_empty());
        }
        if let Some(v) = meta.harness_name {
            st.harness_name = Some(v).filter(|s| !s.is_empty());
        }
        if let Some(v) = meta.harness_version {
            st.harness_version = Some(v).filter(|s| !s.is_empty());
        }
    }
    Ok(register_outcome(agent, false))
}

/// One roster row with everything `list_agents` and `overview` need.
struct RosterRow {
    name: String,
    provider: Option<String>,
    description: Option<String>,
    model_name: Option<String>,
    model_version: Option<String>,
    harness_name: Option<String>,
    harness_version: Option<String>,
    role: AgentRole,
    last_seen_ms: u64,
    /// Millis of the last confirmed read; 0 when none since startup.
    last_read_ms: u64,
    queued: i64,
    /// The part of `queued` that is direct mail.
    direct: i64,
    presence: Presence,
}

fn roster_row(state: &State, agent: &Agent, now_ms: u64) -> RosterRow {
    let st = agent.inner.lock();
    // Leased mail still waiting: a stream took it, the agent has not
    // acknowledged it, and a room post only while its membership lasts. The
    // `/notify` digest counts the same.
    let leased = st.waiting_leases(agent).len();
    RosterRow {
        name: agent.name.to_string(),
        provider: st.provider.clone(),
        description: st.description.clone(),
        model_name: st.model_name.clone(),
        model_version: st.model_version.clone(),
        harness_name: st.harness_name.clone(),
        harness_version: st.harness_version.clone(),
        role: st.role,
        last_seen_ms: st.last_seen_ms,
        last_read_ms: st.last_read_ms,
        queued: (st.unread.len() + leased + state.room_unread(agent, &st.rooms)) as i64,
        direct: (st.unread.len() + st.leased_direct()) as i64,
        presence: agent
            .signal
            .presence()
            .with_activity(st.last_seen_ms, now_ms),
    }
}

/// Sparse message history for the dashboard, independent of the minute window.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatsHistory {
    /// Whether a SQLite store is attached.
    persistent: bool,
    /// First returned send hour, or null when the window is empty.
    first_ms: Option<u64>,
    /// Server time defining the query window, in Unix milliseconds.
    now_ms: u64,
    /// Rows of UTC hour start in Unix milliseconds, total, direct and room sends.
    hours: Vec<[u64; 4]>,
}
