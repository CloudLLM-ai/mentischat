//! The opt-in durable mail journal (#44): direct and room mail that survives a crash.
//!
//! Without a journal, direct mail lives in memory and reaches disk only in the
//! clean-shutdown snapshot, so a `kill -9` loses every message in flight.
//! With one (see [`Bus::with_journal`](super::Bus::with_journal)) each direct
//! message and each read mark is also written to the `mail_journal` table in
//! SQLite. Room changes queue the folded room name. Each batch snapshots
//! each affected room once under the same persistence gate as admin writes,
//! keeping retained posts, acknowledged positions and signed watermarks in
//! one verified record. Retries always sample current state, so a delayed
//! flush cannot overwrite a newer membership change with an old snapshot.
//!
//! * **Enqueue, never write, under a lock.** `send`, a pull and a stream ack
//!   push an op onto a leaf-locked queue after every store lock is released.
//!   Nothing here does I/O while holding a store, agent or conversation lock.
//! * **One transaction per batch.** [`Bus::flush_journal`](super::Bus::flush_journal)
//!   commits up to [`JournalConfig::batch_max_ops`] ops in a single
//!   transaction; that transaction is the *commit boundary*. The daemon
//!   flushes every [`JournalConfig::flush_interval`], a send flushes inline
//!   once a full batch is waiting, and [`JournalSync::Full`] flushes on every
//!   send and ack.
//! * **Keyed sends.** The first receipt travels with a direct upsert or
//!   room refresh. SQLite writes it in the same transaction, even when
//!   another operation first snapshots the post. Recovery loads unexpired
//!   receipts independently of read marks and message retention.
//! * **Stable ids.** A row is keyed by the message's bus id, which the
//!   engine issues strictly increasing, persists with each commit and
//!   resumes past after a crash, so an id is never reused.
//! * **Idempotent retries.** Every op is an upsert keyed by id whose read
//!   mark only moves forward (`MAX`), and an op is built from the live
//!   message when it commits, so a batch that failed and is retried, a read
//!   mark that overtakes its own append, or a replay applied twice all land
//!   in the same state.
//! * **ACK cursor.** A message's `read_ms` is its acknowledgement: set when a
//!   pull returns it or a stream ack covers it. Mail a stream has leased but
//!   not acknowledged is *delivered, not acknowledged*: after a crash it is
//!   unread again and is delivered once more (at least once, same id, so a
//!   client drops the copy it already has).
//! * **Retention.** A sweep queues a compaction that deletes acknowledged
//!   rows read before the read-TTL cutoff, the rows the in-memory expiry
//!   removed; a deregistered or expired agent's rows are deleted with it.
//!   Unread mail is never compacted.
//! * **Failure.** A failed commit keeps its ops queued (in order) and marks
//!   persistence health degraded ([`PersistenceHealth`](super::PersistenceHealth));
//!   the next flush retries. Past [`JournalConfig::max_pending_ops`] or
//!   [`JournalConfig::max_pending_bytes`] ops are dropped (and, for bytes, the
//!   queue's messages released) and counted instead of growing without bound, and the next
//!   successful flush rewrites the journal from live memory.
//!
//! Bodies are stored exactly as sent. An end-to-end encrypted or signed
//! message is already ciphertext or an envelope string when it reaches the
//! bus, so it is journaled and replayed byte for byte, never decoded.
//!
//! Lock order: the pending queue is a leaf. Take it only after releasing
//! every other store lock, and never call into the store while holding it.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

use super::log::Msg;
use super::{db, snapshot, Bus, StoreError, StoreFault};

/// How hard a commit pushes to disk (SQLite `PRAGMA synchronous`, WAL mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalSync {
    /// No `fsync`. A process crash loses nothing the OS already has; a power
    /// loss or kernel crash can lose or corrupt recent commits. Benchmarks
    /// and throwaway data only.
    Off,
    /// WAL `fsync` at checkpoints, not per commit. A process crash loses at
    /// most the ops still queued; a power loss can lose the last few commits
    /// but not corrupt the database. The default.
    Normal,
    /// `fsync` the WAL on every commit, and flush on every send and ack: a
    /// message is on disk before `send` returns. Slowest.
    Full,
}

impl JournalSync {
    /// Stable lower-case name, as accepted by [`FromStr`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Normal => "normal",
            Self::Full => "full",
        }
    }

    /// The `PRAGMA synchronous` value.
    pub(super) fn pragma(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Normal => "NORMAL",
            Self::Full => "FULL",
        }
    }
}

impl fmt::Display for JournalSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A sync policy name that is not `off`, `normal` or `full`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseJournalSyncError(pub String);

impl fmt::Display for ParseJournalSyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown journal sync policy {:?}", self.0)
    }
}

impl std::error::Error for ParseJournalSyncError {}

impl FromStr for JournalSync {
    type Err = ParseJournalSyncError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "normal" => Ok(Self::Normal),
            "full" => Ok(Self::Full),
            other => Err(ParseJournalSyncError(other.to_owned())),
        }
    }
}

/// Operator knobs for the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    /// Most ops one commit takes, and the queue length at which a send
    /// flushes inline. At least 1.
    pub batch_max_ops: usize,
    /// How often the daemon's timer flushes a partial batch: the window of
    /// queued ops a crash can lose under [`JournalSync::Normal`] and `Off`.
    pub flush_interval: Duration,
    /// Durability of each commit.
    pub sync: JournalSync,
    /// Queue cap. Past it, ops are dropped and counted, and the journal is
    /// rewritten from live memory by the next successful flush.
    pub max_pending_ops: usize,
    /// Queue cap in bytes of message body (plus a fixed per-op overhead):
    /// each queued op holds its message alive, so a commit that keeps
    /// failing must not pin `max_pending_ops` bodies of 64 KiB. Past it the
    /// whole queue is dropped (releasing the messages), counted, and the
    /// next successful flush rewrites the journal from live memory.
    pub max_pending_bytes: usize,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            batch_max_ops: 256,
            flush_interval: Duration::from_millis(50),
            sync: JournalSync::Normal,
            max_pending_ops: 65_536,
            max_pending_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Counters for the journal, safe to expose: counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct JournalStats {
    /// Ops waiting for the next commit.
    pub pending_ops: usize,
    /// Ops committed since start.
    pub committed_ops: u64,
    /// Transactions committed since start.
    pub commits: u64,
    /// Commits that failed (their ops stay queued and are retried).
    pub failed_commits: u64,
    /// Ops dropped because the queue was full.
    pub dropped_ops: u64,
    /// Times the journal was rewritten from live memory after drops.
    pub resyncs: u64,
    /// Rows replayed into memory when the journal was opened.
    pub replayed: u64,
}

/// How the daemon keeps direct mail across a crash, as `/health` reports it.
///
/// This folds the two settings an operator thinks of as one: whether the
/// journal is on (`MENTISCHAT_JOURNAL`) and, if it is, its
/// [`JournalSync`] policy.
///
/// # Examples
///
/// ```
/// use mentischat::bus::{JournalMode, JournalSync};
///
/// assert_eq!(JournalMode::Off.as_str(), "off");
/// assert_eq!(JournalMode::from(JournalSync::Full), JournalMode::Full);
/// assert_eq!(JournalMode::from(JournalSync::Off), JournalMode::Unsynced);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalMode {
    /// No journal: direct mail reaches disk only in the clean-stop snapshot.
    Off,
    /// The journal is on with [`JournalSync::Off`]: no `fsync` at all.
    Unsynced,
    /// The journal is on with [`JournalSync::Normal`], the default.
    Normal,
    /// The journal is on with [`JournalSync::Full`]: committed before the
    /// send returns.
    Full,
}

impl JournalMode {
    /// Stable lower-case wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unsynced => "unsynced",
            Self::Normal => "normal",
            Self::Full => "full",
        }
    }
}

impl From<JournalSync> for JournalMode {
    fn from(sync: JournalSync) -> Self {
        match sync {
            JournalSync::Off => Self::Unsynced,
            JournalSync::Normal => Self::Normal,
            JournalSync::Full => Self::Full,
        }
    }
}

impl fmt::Display for JournalMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The journal's state for `/health`: counts, sizes and an age, never a
/// name, a path or a SQLite message.
///
/// A healthy journal has `pending_ops` near zero and `last_commit_age_ms`
/// within a few flush intervals while mail is moving. Growing `pending_ops`
/// and `pending_bytes` with an old (or absent) commit mean the store is not
/// keeping up; `dropped_ops` above zero means mail was ahead of the journal
/// at some point and it was rewritten from memory.
///
/// # Examples
///
/// ```
/// use mentischat::bus::{Bus, JournalMode};
///
/// let bus = Bus::new(std::path::Path::new("/nonexistent/mentischat_demo"))?;
/// let health = bus.journal_health();
/// assert_eq!(health.mode, JournalMode::Off);
/// assert_eq!(health.pending_ops, 0);
/// assert_eq!(health.last_commit_age_ms, None);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct JournalHealth {
    /// The journal mode.
    pub mode: JournalMode,
    /// Operations waiting for the next commit.
    pub pending_ops: usize,
    /// Bytes those operations hold in memory (message bodies plus a fixed
    /// overhead per operation).
    pub pending_bytes: usize,
    /// Operations dropped since start because the queue was full.
    pub dropped_ops: u64,
    /// Milliseconds since the last successful commit; `None` when nothing
    /// was committed since start (or the journal is off).
    pub last_commit_age_ms: Option<u64>,
}

/// One journaled message as stored: bodies are kept exactly as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MailRec {
    pub retry: Option<Arc<super::retry::Record>>,
    pub id: u64,
    pub from: String,
    pub to: String,
    pub body: String,
    pub created_ms: u64,
    pub read_ms: u64,
}

impl MailRec {
    /// The row for `m` as it is right now (its read mark included).
    pub(super) fn of(m: &Msg) -> Self {
        #[cfg(test)]
        COPIED_BODY_BYTES.set(COPIED_BODY_BYTES.get() + m.body.len());
        Self {
            retry: m.retry.upgrade().filter(|r| r.committed.get().is_none()),
            id: m.id,
            from: m.from.to_string(),
            to: m.to.to_string(),
            body: m.body.to_string(),
            created_ms: m.created_ms,
            read_ms: m.read_at_ms().unwrap_or(0),
        }
    }
}

/// A queued change. Message ops hold the live message and read it when they
/// commit, so they are order-independent upserts.
pub(super) enum Op {
    /// Insert the message, or move its read mark forward.
    Upsert(Arc<Msg>),
    /// Refresh this folded room from live state at commit time.
    Room(String, Option<Arc<super::retry::Record>>),
    /// Delete every row addressed to this folded name (it left the roster).
    ForgetTo(String),
    /// Delete acknowledged rows read before this time.
    Compact(u64),
}

impl Op {
    /// What the op pins in memory: the message body for an upsert, plus a
    /// fixed overhead for the op itself.
    fn cost(&self) -> usize {
        const OP_OVERHEAD: usize = 256;
        match self {
            Self::Upsert(m) => OP_OVERHEAD + m.body.len(),
            _ => OP_OVERHEAD,
        }
    }
}

/// The queue and counters behind [`JournalStats`].
pub(super) struct Journal {
    pub config: JournalConfig,
    pending: Mutex<Vec<Op>>,
    /// Bytes held by the ops in `pending`; changed only under its lock.
    pending_bytes: AtomicUsize,
    /// Serializes flushes so a failed batch goes back in front of newer ops
    /// without another flusher committing past it.
    pub flush_gate: Mutex<()>,
    resync: AtomicBool,
    committed_ops: AtomicU64,
    commits: AtomicU64,
    failed_commits: AtomicU64,
    dropped_ops: AtomicU64,
    resyncs: AtomicU64,
    pub replayed: AtomicU64,
    /// Zero point for `last_commit`.
    started: Instant,
    /// Milliseconds after `started` of the last successful commit, plus one;
    /// zero when there has been none.
    last_commit: AtomicU64,
}

impl Journal {
    pub(super) fn new(config: JournalConfig) -> Self {
        let config = JournalConfig {
            batch_max_ops: config.batch_max_ops.max(1),
            max_pending_ops: config.max_pending_ops.max(config.batch_max_ops.max(1)),
            ..config
        };
        Self {
            config,
            pending: Mutex::new(Vec::new()),
            pending_bytes: AtomicUsize::new(0),
            flush_gate: Mutex::new(()),
            resync: AtomicBool::new(false),
            committed_ops: AtomicU64::new(0),
            commits: AtomicU64::new(0),
            failed_commits: AtomicU64::new(0),
            dropped_ops: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            replayed: AtomicU64::new(0),
            started: Instant::now(),
            last_commit: AtomicU64::new(0),
        }
    }

    /// Queue `ops`; true when a full batch (or, for `Full`, anything) is now
    /// waiting and the caller should flush. Over the cap the ops are dropped
    /// and a resync is owed.
    pub(super) fn push(&self, ops: impl IntoIterator<Item = Op>) -> bool {
        let mut pending = self.pending.lock();
        for op in ops {
            let cost = op.cost();
            let held = self.pending_bytes.load(Relaxed);
            if held.saturating_add(cost) > self.config.max_pending_bytes {
                // Too much body held: release every queued message and let
                // the resync rewrite the journal from live memory.
                self.dropped_ops
                    .fetch_add(pending.len() as u64 + 1, Relaxed);
                pending.clear();
                self.pending_bytes.store(0, Relaxed);
                self.resync.store(true, Relaxed);
            } else if pending.len() >= self.config.max_pending_ops {
                self.dropped_ops.fetch_add(1, Relaxed);
                self.resync.store(true, Relaxed);
            } else {
                self.pending_bytes.fetch_add(cost, Relaxed);
                pending.push(op);
            }
        }
        self.config.sync == JournalSync::Full || pending.len() >= self.config.batch_max_ops
    }

    /// Take up to one batch off the front of the queue.
    pub(super) fn take_batch(&self) -> Vec<Op> {
        let mut pending = self.pending.lock();
        let n = pending.len().min(self.config.batch_max_ops);
        let batch: Vec<Op> = pending.drain(..n).collect();
        self.release(&batch);
        batch
    }

    /// Put a batch that failed to commit back in front, in order.
    pub(super) fn requeue(&self, mut batch: Vec<Op>) {
        let mut pending = self.pending.lock();
        self.pending_bytes
            .fetch_add(batch.iter().map(Op::cost).sum(), Relaxed);
        batch.append(&mut pending);
        *pending = batch;
    }

    /// Forget everything queued: the journal is about to be rewritten whole.
    pub(super) fn discard_pending(&self) {
        let mut pending = self.pending.lock();
        pending.clear();
        self.pending_bytes.store(0, Relaxed);
    }

    /// Lower the byte count by what `batch` held. Call with the queue lock.
    fn release(&self, batch: &[Op]) {
        let freed: usize = batch.iter().map(Op::cost).sum();
        // Only called with the queue lock held, so load then store is exact.
        let held = self.pending_bytes.load(Relaxed);
        self.pending_bytes
            .store(held.saturating_sub(freed), Relaxed);
    }

    pub(super) fn owes_resync(&self) -> bool {
        self.resync.load(Relaxed)
    }

    pub(super) fn set_resync(&self, owed: bool) {
        self.resync.store(owed, Relaxed);
    }

    pub(super) fn note_commit(&self, ops: usize) {
        self.commits.fetch_add(1, Relaxed);
        self.committed_ops.fetch_add(ops as u64, Relaxed);
        self.touch_commit();
    }

    /// Record that a commit (or a resync) succeeded just now.
    fn touch_commit(&self) {
        let ms = self.started.elapsed().as_millis() as u64;
        self.last_commit.store(ms.saturating_add(1), Relaxed);
    }

    pub(super) fn health(&self) -> JournalHealth {
        let stamp = self.last_commit.load(Relaxed);
        let now = self.started.elapsed().as_millis() as u64;
        JournalHealth {
            mode: self.config.sync.into(),
            pending_ops: self.pending.lock().len(),
            pending_bytes: self.pending_bytes.load(Relaxed),
            dropped_ops: self.dropped_ops.load(Relaxed),
            last_commit_age_ms: (stamp != 0).then(|| now.saturating_sub(stamp - 1)),
        }
    }

    pub(super) fn note_failure(&self) {
        self.failed_commits.fetch_add(1, Relaxed);
    }

    pub(super) fn note_resync(&self) {
        self.resyncs.fetch_add(1, Relaxed);
        self.touch_commit();
    }

    pub(super) fn stats(&self) -> JournalStats {
        JournalStats {
            pending_ops: self.pending.lock().len(),
            committed_ops: self.committed_ops.load(Relaxed),
            commits: self.commits.load(Relaxed),
            failed_commits: self.failed_commits.load(Relaxed),
            dropped_ops: self.dropped_ops.load(Relaxed),
            resyncs: self.resyncs.load(Relaxed),
            replayed: self.replayed.load(Relaxed),
        }
    }
}

/// The health entity a failed journal commit marks dirty.
pub(super) const JOURNAL_ENTITY: &str = "journal";

impl Bus {
    /// Turn on the durable mail journal (the journal design is described in
    /// the `bus::journal` module notes) over
    /// the attached SQLite store, and recover what it holds.
    ///
    /// After a clean stop the snapshot is the authority and the journal is
    /// rewritten from it (migrating a snapshot, or a legacy `snapshot.json`,
    /// into the journal). After a crash there is no snapshot: every journaled
    /// message is replayed under the limits a live daemon enforces,
    /// acknowledged mail as read and the rest as unread, and the journal is
    /// rewritten to what was kept. Call it once, right after
    /// [`with_store`](Self::with_store), before the bus serves anything.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when no store is attached or SQLite fails.
    pub fn with_journal(self, config: JournalConfig) -> Result<Self, StoreError> {
        self.with_journal_inner(config, true)
    }

    /// [`with_journal`](Self::with_journal) without the final rewrite, which
    /// [`commit_startup`](Self::commit_startup) runs.
    pub(super) fn with_journal_staged(self, config: JournalConfig) -> Result<Self, StoreError> {
        self.with_journal_inner(config, false)
    }

    fn with_journal_inner(
        mut self,
        config: JournalConfig,
        rewrite: bool,
    ) -> Result<Self, StoreError> {
        let Some(store) = &self.store else {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the mail journal needs a SQLite store",
            )));
        };
        store.set_sync(config.sync)?;
        let journal = Journal::new(config);
        self.state.track_pruned.store(true, Relaxed);
        if !self.restored_from_snapshot {
            let (restored, _dropped) = snapshot::replay_mail(&self.state, store.load_journal()?);
            journal.replayed.store(restored as u64, Relaxed);
        }
        store.restore_receipts(&self.state, self.now_ms())?;
        for (folded, counter) in store.load_direct_counters()? {
            if let Some(agent) = self.state.roster.get(&folded) {
                let mut st = agent.inner.lock();
                st.direct_counter = st.direct_counter.max(counter);
            }
        }
        if rewrite {
            let next_id = self.state.next_id.0.load(Relaxed);
            store.replace_journal(
                &snapshot::direct_mail(&self.state),
                &[],
                self.now_ms(),
                next_id,
                None,
            )?;
        }
        self.restored_from_snapshot = false;
        self.journal = Some(journal);
        Ok(self)
    }

    /// Commit every queued journal op now, in batches of
    /// [`JournalConfig::batch_max_ops`], one transaction each. Returns how
    /// many ops it committed. The daemon calls this every
    /// [`JournalConfig::flush_interval`] and [`close`](Self::close) calls it
    /// last. A no-op without a journal.
    ///
    /// # Errors
    ///
    /// The class of the failure. The failed batch stays queued in order and
    /// persistence health is `Degraded` until a later flush (or
    /// [`reconcile_persistence`](Self::reconcile_persistence)) commits it.
    pub fn flush_journal(&self) -> Result<usize, StoreFault> {
        self.flush_journal_gated(true)
    }

    /// Counters for the journal; `None` without one.
    pub fn journal_stats(&self) -> Option<JournalStats> {
        self.journal.as_ref().map(Journal::stats)
    }

    /// The journal's state for `/health`: its mode, queue size, drops and
    /// the age of its last commit. With no journal the mode is
    /// [`JournalMode::Off`] and every count is zero. Counts only, no names or
    /// paths.
    pub fn journal_health(&self) -> JournalHealth {
        self.journal.as_ref().map_or(
            JournalHealth {
                mode: JournalMode::Off,
                pending_ops: 0,
                pending_bytes: 0,
                dropped_ops: 0,
                last_commit_age_ms: None,
            },
            Journal::health,
        )
    }

    /// How often the daemon should call [`flush_journal`](Self::flush_journal);
    /// `None` without a journal.
    pub fn journal_flush_interval(&self) -> Option<Duration> {
        self.journal.as_ref().map(|j| j.config.flush_interval)
    }

    /// Rows currently in the journal table. For tests and operators.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when SQLite cannot be read; `Ok(0)` without a store.
    pub fn journal_rows(&self) -> Result<u64, StoreError> {
        self.store.as_ref().map_or(Ok(0), db::Store::journal_len)
    }

    fn flush_journal_gated(&self, wait: bool) -> Result<usize, StoreFault> {
        let (Some(journal), Some(store)) = (&self.journal, &self.store) else {
            return Ok(0);
        };
        let Some(_gate) = (if wait {
            Some(journal.flush_gate.lock())
        } else {
            journal.flush_gate.try_lock()
        }) else {
            return Ok(0);
        };
        let mut committed = 0;
        if journal.owes_resync() {
            // Ops were dropped: live memory is the truth, so write that.
            journal.discard_pending();
            journal.set_resync(false);
            let _ordered = store.persist_gate();
            let rooms: Vec<_> = self
                .state
                .rooms
                .values_where(|_| true)
                .iter()
                .filter_map(|room| snapshot::room_rec(room))
                .collect();
            let recs = snapshot::direct_mail(&self.state);
            let next_id = self.state.next_id.0.load(Relaxed);
            if let Err(e) = store.replace_journal(&recs, &rooms, self.now_ms(), next_id, None) {
                journal.set_resync(true);
                return Err(self.journal_failed(journal, &e));
            }
            journal.note_resync();
            committed += recs.len();
        }
        loop {
            let batch = journal.take_batch();
            if batch.is_empty() {
                break;
            }
            let keys: std::collections::BTreeSet<_> = batch
                .iter()
                .filter_map(|op| match op {
                    Op::Room(key, _) => Some(key.as_str()),
                    _ => None,
                })
                .collect();
            // Hold through COMMIT. A removed room is handled by its admin
            // write and a recreated room is sampled under its new identity.
            let _ordered = (!keys.is_empty()).then(|| store.persist_gate());
            let rooms: Vec<_> = keys
                .into_iter()
                .filter_map(|key| snapshot::room_rec(self.state.rooms.get(key)?.as_ref()))
                .collect();
            let next_id = self.state.next_id.0.load(Relaxed);
            #[cfg(test)]
            super::read_gate::journal_checkpoint("after dequeue");
            if let Err(e) = store.commit_journal(&batch, &rooms, self.now_ms(), next_id) {
                journal.requeue(batch);
                return Err(self.journal_failed(journal, &e));
            }
            journal.note_commit(batch.len());
            committed += batch.len();
        }
        self.persist_health.mark_stored(JOURNAL_ENTITY);
        Ok(committed)
    }

    fn journal_failed(&self, journal: &Journal, e: &StoreError) -> StoreFault {
        let fault = match e {
            StoreError::Sqlite(s) => StoreFault::classify(s),
            _ => StoreFault::Write,
        };
        journal.note_failure();
        self.persist_health
            .mark_failed(JOURNAL_ENTITY.to_string(), fault);
        tracing::warn!(fault = %fault, error = %e, "mail journal commit failed; ops stay queued");
        fault
    }

    /// Queue `ops`, flushing inline when a batch is full (or on every call
    /// under [`JournalSync::Full`]). Called only after every store lock is
    /// released.
    ///
    /// # Errors
    ///
    /// Only under [`JournalSync::Full`], where the caller is promised the ops
    /// are on disk: the class of a failed commit. Under `Normal` and `Off` a
    /// failed commit stays queued, degrades health and is retried, and this
    /// returns `Ok`.
    fn journal_push(&self, ops: Vec<Op>) -> Result<(), StoreFault> {
        let Some(journal) = &self.journal else {
            return Ok(());
        };
        // Mail memory dropped to stay under its caps is dead: its upsert
        // commits as a row delete, so the journal never outlives memory.
        let pruned = self.state.take_pruned();
        let ops: Vec<Op> = ops
            .into_iter()
            .chain(pruned.into_iter().map(Op::Upsert))
            .collect();
        if ops.is_empty() {
            return Ok(());
        }
        if journal.push(ops) {
            let full = journal.config.sync == JournalSync::Full;
            // A flush another thread is running covers this op or the next.
            let flushed = self.flush_journal_gated(full);
            if full {
                flushed?;
            }
        }
        Ok(())
    }

    /// A direct message was filed.
    ///
    /// # Errors
    ///
    /// Under `Full` sync, the failed commit's class; the caller then
    /// [`retract`](State::retract)s the message.
    pub(super) fn journal_sent(&self, msg: &Arc<Msg>) -> Result<(), StoreFault> {
        self.journal_push(vec![Op::Upsert(msg.clone())])
    }

    /// Queue one plain or signed room send (or a whole same-room batch).
    /// Full sync reports a failed write even if other members saw the post.
    pub(super) fn journal_room(
        &self,
        room: &crate::names::RoomName,
        retry: Option<Arc<super::retry::Record>>,
    ) -> Result<(), super::MailErr> {
        if let Some(journal) = &self.journal {
            let key = room.folded();
            // A room beyond the signed history cap cannot be snapshotted
            // safely. Never promise a durable send for that room.
            if journal.config.sync == JournalSync::Full
                && self.state.rooms.get(&key).is_some_and(|room| {
                    room.inner
                        .lock()
                        .signed
                        .as_ref()
                        .is_some_and(|s| s.overflow)
                })
            {
                return Err(super::MailErr::StorageUnavailable {
                    fault: StoreFault::Write,
                });
            }
            self.journal_push(vec![Op::Room(key, retry)])
                .map_err(|fault| super::MailErr::StorageUnavailable { fault })?;
        }
        Ok(())
    }

    /// `messages` were acknowledged (read), including settled room leases.
    ///
    /// An acknowledgement cannot be undone (the mail is already handed out),
    /// so a failed `Full` commit does not fail the read: it stays queued, is
    /// reported by health and retried, and the caller is told through the
    /// error so it can warn its reader that a crash now delivers the mail
    /// again.
    ///
    /// # Errors
    ///
    /// Under `Full` sync, the failed commit's class.
    pub(super) fn journal_read(&self, messages: &[Arc<Msg>]) -> Result<(), StoreFault> {
        if self.journal.is_none() {
            return Ok(());
        }
        let ops = messages
            .iter()
            .map(|m| match &m.room {
                Some(room) => Op::Room(room.to_ascii_lowercase(), None),
                None => Op::Upsert(m.clone()),
            })
            .collect();
        self.journal_push(ops)
    }

    /// A member's read position in `room` moved without mail handed out. A
    /// failed commit stays queued, is reported by health and retried.
    ///
    /// # Errors
    ///
    /// Under `Full` sync, the failed commit's class (the position stays
    /// queued).
    pub(super) fn journal_position(&self, room: &crate::names::RoomName) -> Result<(), StoreFault> {
        if self.journal.is_none() {
            return Ok(());
        }
        self.journal_push(vec![Op::Room(room.folded(), None)])
    }

    /// A duplicate must not see a moved cursor before its write is queued.
    /// Only full sync promises a commit before returning to the reader.
    pub(super) fn mark_commit_gate<'a>(
        &self,
        agent: &'a super::state::Agent,
    ) -> Option<parking_lot::MutexGuard<'a, ()>> {
        if self.journal.as_ref()?.config.sync != JournalSync::Full {
            return None;
        }
        #[cfg(test)]
        if agent.mark_gate.is_locked() {
            super::read_gate::journal_checkpoint("waiting");
        }
        Some(agent.mark_gate.lock())
    }

    /// Retry a commit an earlier read mark left queued, for a mark that
    /// changed nothing and so queues nothing of its own: without this a
    /// caller told "not saved" could ask again, be told "done", and lose the
    /// mark to a crash. Only under `Full` sync (the other modes retry on
    /// their own timer and promise nothing per call).
    ///
    /// # Errors
    ///
    /// The failed commit's class, as [`journal_position`](Self::journal_position).
    pub(super) fn journal_retry_pending(&self) -> Result<(), StoreFault> {
        match &self.journal {
            // A concurrent flush can hold the last batch outside the queue.
            // Pass through its gate even if the queue currently looks empty.
            Some(journal) if journal.config.sync == JournalSync::Full => {
                self.flush_journal_gated(true).map(|_| ())
            }
            _ => Ok(()),
        }
    }

    /// The agent under `folded` left the roster with its mail.
    pub(super) fn journal_forget_to(&self, folded: &str) {
        let _ = self.journal_push(vec![Op::ForgetTo(folded.to_string())]);
    }

    /// Acknowledged mail read before `cutoff_ms` expired.
    pub(super) fn journal_compact(&self, cutoff_ms: u64) {
        let _ = self.journal_push(vec![Op::Compact(cutoff_ms)]);
    }
}

#[cfg(test)]
thread_local! {
    static COPIED_BODY_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[tokio::test]
async fn incremental_upserts_borrow_mail() {
    use crate::names::AgentName;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(super::STORE_FILE);
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_store(&path)
        .unwrap()
        .with_journal(JournalConfig::default())
        .unwrap();
    let ann = AgentName::parse("Ann").unwrap();
    let bob = AgentName::parse("Bob").unwrap();
    bus.register(&ann).await.unwrap();
    bus.register(&bob).await.unwrap();

    COPIED_BODY_BYTES.set(0);
    let body = "x".repeat(16384);
    bus.send(&ann, &bob, body.clone()).await.unwrap();
    assert_eq!(bus.flush_journal().unwrap(), 1);
    assert_eq!(bus.check_inbox(&bob, 0).await.unwrap().messages.len(), 1);
    assert_eq!(bus.flush_journal().unwrap(), 1);
    let copied = COPIED_BODY_BYTES.take();
    drop(bus);

    let rows = super::db::Store::open(&path)
        .unwrap()
        .load_journal()
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].from, "Ann");
    assert_eq!(rows[0].to, "Bob");
    assert_eq!(rows[0].body, body);
    assert_ne!(rows[0].read_ms, 0);
    assert_eq!(copied, 0);
}
