//! SQLite-backed durable store and statistics engine (`{data_dir}/mentischat.db`).
//!
//! Architecture:
//! - The in-memory [`Bus`](super::Bus) stays the hot path for message routing
//!   and WebSocket fan-out (zero SQLite calls on the send/receive critical
//!   section).
//! - Structural state changes (creating/joining/modifying/deleting rooms,
//!   registering/binding/deregistering agents) commit immediately to SQLite
//!   in WAL mode, so chatrooms survive both clean restarts and sudden crashes.
//! - Clean shutdown ([`Bus::close`](super::Bus::close)) writes a full atomic
//!   snapshot (including retained unread/read mail, cursors and holds).
//! - Hot-path traffic telemetry accumulates in an in-memory [`Telemetry`]
//!   buffer and flushes to SQLite in batched transactions (every few seconds,
//!   on stats queries, and on shutdown) for time-series charts, latency
//!   histograms, per-room/per-agent leaderboards and lifecycle audit events.
//!   Flushers take the flush mutex first, then individual telemetry shards
//!   or the connection, never both together. Recorders take only a shard.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::sharded::{thread_index, Fnv, Padded};
use super::snapshot::{self, AgentRec, RoomRec, Snapshot, TopicsRec};
use super::state::State;

/// Default filename inside the daemon's data directory.
pub const STORE_FILE: &str = "mentischat.db";

/// The store's schema version. 3 is the first release with the signed
/// operator `adopt` record: a 0.5 daemon (which reads up to 2) refuses a
/// store at 3 instead of misreading it, and the first open of an older store
/// first copies it (see `backup_before_upgrade`).
const OPERATOR_KEYS_VERSION: i64 = 3;
/// Version 4 retains hourly sends beyond the minute retention window.
/// Older writers would leave gaps in that history.
const SCHEMA_VERSION: i64 = 4;
/// How long a connection waits for a locked database unless a shutdown shortens it.
pub(super) const DEFAULT_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const BUCKET_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * BUCKET_MS;
const STATS_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const MAX_AUDIT_EVENTS: i64 = 5_000;
const MAX_STAT_ROWS: i64 = 10_000;
const MAX_PENDING_EVENTS: usize = 2_048;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agents (
    name_folded  TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    record_json  TEXT NOT NULL,
    updated_ms   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS rooms (
    name_folded  TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    private      INTEGER NOT NULL,
    signed       INTEGER NOT NULL,
    encrypted    INTEGER NOT NULL,
    description  TEXT,
    record_json  TEXT NOT NULL,
    created_ms   INTEGER NOT NULL,
    updated_ms   INTEGER NOT NULL
);

-- A room's topics, written on their own when a topic changes (and with the
-- room's row), so a progress update never rewrites the room's message log.
-- On a crash recovery a row here wins over the topics in the room's record.
CREATE TABLE IF NOT EXISTS room_topics (
    name_folded  TEXT PRIMARY KEY,
    record_json  TEXT NOT NULL,
    updated_ms   INTEGER NOT NULL
);

-- Rooms a restore could not verify, set aside whole so a later save never
-- loses them (see `Store::quarantine_room`).
CREATE TABLE IF NOT EXISTS quarantined_rooms (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT NOT NULL,
    reason       TEXT NOT NULL,
    record_json  TEXT NOT NULL,
    saved_ms     INTEGER NOT NULL
);

-- Names of rooms set aside because their journal outgrew its cap (written in
-- the transaction that archives them): never handed to a new room, so a name
-- cannot fork into a second history.
CREATE TABLE IF NOT EXISTS reserved_room_names (
    name_folded TEXT PRIMARY KEY
);

-- Opt-in durable direct mail (#44), keyed by the bus's stable message id.
-- `read_ms` is the acknowledgement: 0 until the recipient read it.
CREATE TABLE IF NOT EXISTS mail_journal (
    id          INTEGER PRIMARY KEY,
    from_name   TEXT NOT NULL,
    to_name     TEXT NOT NULL,
    to_folded   TEXT NOT NULL,
    body        TEXT NOT NULL,
    created_ms  INTEGER NOT NULL,
    read_ms     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS mail_journal_to ON mail_journal(to_folded);
CREATE INDEX IF NOT EXISTS mail_journal_read ON mail_journal(read_ms) WHERE read_ms != 0;

CREATE TABLE IF NOT EXISTS journal_receipts (
    sender TEXT NOT NULL,
    id INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    receipt TEXT NOT NULL,
    PRIMARY KEY(sender, id)
);

CREATE TABLE IF NOT EXISTS state_snapshot (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    version     INTEGER NOT NULL,
    payload     TEXT NOT NULL,
    saved_ms    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS stats_hours (
    hour_ms     INTEGER PRIMARY KEY,
    msgs_sent   INTEGER NOT NULL,
    direct_sent INTEGER NOT NULL,
    room_sent   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS stats_buckets (
    bucket_ms       INTEGER PRIMARY KEY,
    msgs_sent       INTEGER NOT NULL DEFAULT 0,
    msgs_delivered  INTEGER NOT NULL DEFAULT 0,
    direct_sent     INTEGER NOT NULL DEFAULT 0,
    room_sent       INTEGER NOT NULL DEFAULT 0,
    bytes_sent      INTEGER NOT NULL DEFAULT 0,
    ws_pushes       INTEGER NOT NULL DEFAULT 0,
    ws_connects     INTEGER NOT NULL DEFAULT 0,
    rooms_created   INTEGER NOT NULL DEFAULT 0,
    rooms_deleted   INTEGER NOT NULL DEFAULT 0,
    latency_samples INTEGER NOT NULL DEFAULT 0,
    latency_sum_us  INTEGER NOT NULL DEFAULT 0,
    latency_max_us  INTEGER NOT NULL DEFAULT 0,
    lat_lt_1ms      INTEGER NOT NULL DEFAULT 0,
    lat_1_5ms       INTEGER NOT NULL DEFAULT 0,
    lat_5_25ms      INTEGER NOT NULL DEFAULT 0,
    lat_25_100ms    INTEGER NOT NULL DEFAULT 0,
    lat_100_500ms   INTEGER NOT NULL DEFAULT 0,
    lat_ge_500ms    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS room_stats (
    room_folded     TEXT PRIMARY KEY,
    room_name       TEXT NOT NULL,
    private         INTEGER NOT NULL DEFAULT 0,
    msgs_sent       INTEGER NOT NULL DEFAULT 0,
    msgs_delivered  INTEGER NOT NULL DEFAULT 0,
    bytes_sent      INTEGER NOT NULL DEFAULT 0,
    joins           INTEGER NOT NULL DEFAULT 0,
    invites         INTEGER NOT NULL DEFAULT 0,
    kicks           INTEGER NOT NULL DEFAULT 0,
    bans            INTEGER NOT NULL DEFAULT 0,
    created_ms      INTEGER NOT NULL,
    last_active_ms  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_stats (
    agent_folded    TEXT PRIMARY KEY,
    agent_name      TEXT NOT NULL,
    provider        TEXT,
    description     TEXT,
    msgs_sent       INTEGER NOT NULL DEFAULT 0,
    msgs_received   INTEGER NOT NULL DEFAULT 0,
    direct_sent     INTEGER NOT NULL DEFAULT 0,
    room_sent       INTEGER NOT NULL DEFAULT 0,
    bytes_sent      INTEGER NOT NULL DEFAULT 0,
    ws_connects     INTEGER NOT NULL DEFAULT 0,
    first_seen_ms   INTEGER NOT NULL,
    last_seen_ms    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms       INTEGER NOT NULL,
    kind        TEXT NOT NULL,
    actor       TEXT,
    room        TEXT,
    detail      TEXT
);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts_ms DESC);
";

/// Delete the database at `path` and its `-wal` and `-shm` sidecars, as an
/// ephemeral run does at startup so an earlier persisted run leaves nothing
/// behind. Missing files are fine.
///
/// # Errors
///
/// Any filesystem error other than a missing file.
pub fn remove_store_files(path: &Path) -> io::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        match fs::remove_file(std::path::PathBuf::from(os)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Errors returned when opening or reading the SQLite store.
#[derive(Debug)]
pub enum StoreError {
    /// Filesystem error preparing the data directory or permissions.
    Io(io::Error),
    /// SQLite engine error.
    Sqlite(rusqlite::Error),
    /// Stored snapshot payload could not be parsed.
    Snapshot(snapshot::SnapshotError),
    /// The database was written by a newer release (its `user_version` is
    /// above what this build knows). It is left untouched: opening it could
    /// rewrite tables this build does not understand.
    SchemaTooNew {
        /// The version stored in the file.
        found: i64,
        /// The newest version this build reads.
        supported: i64,
    },
    /// The copy made before an upgrade could not be made or did not verify.
    /// The store was not touched.
    BackupFailed(String),
    /// The database holds rooms written by a pre-release 0.6.0 build that
    /// recorded the operator's authority as unsigned `operator` records.
    /// 0.6.0 does not honor those (anyone able to edit the file could forge
    /// one), and rooms that depend on them would fail verification, so the
    /// store is not opened. It was left as it was.
    DevelopmentGrants {
        /// The rooms that hold such records.
        rooms: Vec<String>,
    },
    /// A stored value the daemon relies on for trust is damaged or missing
    /// (the list of operator keys). Nothing was changed or dropped.
    Corrupt(String),
    /// The start's transaction committed, but a step after it failed (a
    /// leftover legacy file could not be removed, or a durability setting
    /// could not be applied). Nothing was rolled back; the message says what
    /// is left, and a repeat of the start finishes it.
    AfterCommit(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "store io: {e}"),
            Self::Sqlite(e) => write!(f, "sqlite store: {e}"),
            Self::Snapshot(e) => write!(f, "stored snapshot: {e}"),
            Self::SchemaTooNew { found, supported } => write!(
                f,
                "the database was written by a newer mentischat (schema version {found}, \
                 this build reads up to {supported}); it was left untouched. Run the newer \
                 release, or move the file away to start fresh"
            ),
            Self::DevelopmentGrants { rooms } => write!(
                f,
                "this database was written by a pre-release 0.6.0 build that recorded the operator's \
                 authority as unsigned records (rooms: {}); 0.6.0 does not honor those, so it will \
                 not open the database, which was left as it was. To keep those rooms, restore a \
                 copy of the database from before that build, or run that build to retire them; to \
                 start without them, move {} and its -wal and -shm files away",
                rooms.join(", "),
                STORE_FILE
            ),
            Self::Corrupt(what) => write!(
                f,
                "the database is damaged: {what}. It was left as it was; restore a copy or move \
                 the file away to start fresh. Upgrades leave mentischat.db.pre-0.6.0, then .2, \
                 .3 and so on beside it, with keys.jsonl copies of the same numbers: use the pair \
                 the last upgrade's log line names (backup=, registry_backup=), as the highest \
                 number is not always the latest"
            ),
            Self::AfterCommit(what) => write!(
                f,
                "the start was committed, but a later step failed: {what}"
            ),
            Self::BackupFailed(why) => write!(
                f,
                "could not make a verified copy of the existing database before upgrading it \
                 ({why}); the database was left as it was"
            ),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Sqlite(e) => Some(e),
            Self::Snapshot(e) => Some(e),
            Self::SchemaTooNew { .. }
            | Self::BackupFailed(_)
            | Self::Corrupt(_)
            | Self::AfterCommit(_)
            | Self::DevelopmentGrants { .. } => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<snapshot::SnapshotError> for StoreError {
    fn from(e: snapshot::SnapshotError) -> Self {
        Self::Snapshot(e)
    }
}

/// Time range filter for [`Bus::stats_report`](super::Bus::stats_report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsWindow {
    /// Last 60 minutes.
    Hour,
    /// Last 24 hours.
    Day,
    /// Last 7 days.
    Week,
    /// All recorded history.
    All,
}

impl StatsWindow {
    /// Parse a query string value (`"1h"`, `"24h"`, `"7d"`, `"all"`).
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("1h" | "hour") => Self::Hour,
            Some("24h" | "1d" | "day") => Self::Day,
            Some("7d" | "week") => Self::Week,
            _ => Self::All,
        }
    }

    /// Canonical wire label for this window.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "1h",
            Self::Day => "24h",
            Self::Week => "7d",
            Self::All => "all",
        }
    }

    fn cutoff_ms(self, now_ms: u64) -> u64 {
        let span = match self {
            Self::Hour => 60 * 60 * 1000,
            Self::Day => 24 * 60 * 60 * 1000,
            Self::Week => 7 * 24 * 60 * 60 * 1000,
            Self::All => return 0,
        };
        now_ms.saturating_sub(span)
    }
}

/// Aggregated delivery-latency summary derived from histogram buckets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencySummary {
    /// Number of latency samples observed.
    pub samples: u64,
    /// Mean delivery latency in microseconds.
    pub avg_us: u64,
    /// Peak delivery latency in microseconds.
    pub max_us: u64,
    /// Approximate p50 upper-bound bucket in milliseconds.
    pub p50_ms: u64,
    /// Approximate p95 upper-bound bucket in milliseconds.
    pub p95_ms: u64,
    /// Approximate p99 upper-bound bucket in milliseconds.
    pub p99_ms: u64,
    /// Histogram counts: `[<1ms, 1-5ms, 5-25ms, 25-100ms, 100-500ms, >=500ms]`.
    pub buckets: [u64; 6],
}

impl LatencySummary {
    fn from_counts(samples: u64, sum_us: u64, max_us: u64, buckets: [u64; 6]) -> Self {
        let avg_us = sum_us.checked_div(samples).unwrap_or(0);
        let percentile = |pct: u64| -> u64 {
            if samples == 0 {
                return 0;
            }
            let target = samples.saturating_mul(pct).div_ceil(100).max(1);
            let bounds_ms = [1u64, 5, 25, 100, 500, max_us.div_ceil(1000).max(500)];
            let mut acc = 0u64;
            for (count, bound) in buckets.iter().zip(bounds_ms) {
                acc = acc.saturating_add(*count);
                if acc >= target {
                    return bound;
                }
            }
            bounds_ms[5]
        };
        Self {
            samples,
            avg_us,
            max_us,
            p50_ms: percentile(50),
            p95_ms: percentile(95),
            p99_ms: percentile(99),
            buckets,
        }
    }
}

/// Lifetime/window totals returned by [`StatsReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsTotals {
    /// Total messages sent (direct + room).
    pub msgs_sent: u64,
    /// Total message deliveries (reads + stream pushes).
    pub msgs_delivered: u64,
    /// Direct messages sent.
    pub direct_sent: u64,
    /// Room messages sent.
    pub room_sent: u64,
    /// Total payload bytes sent.
    pub bytes_sent: u64,
    /// WebSocket message pushes.
    pub ws_pushes: u64,
    /// WebSocket stream connections opened.
    pub ws_connects: u64,
    /// Rooms created.
    pub rooms_created: u64,
    /// Rooms deleted/retired.
    pub rooms_deleted: u64,
    /// Peak messages per minute observed in the window.
    pub peak_msgs_per_min: u64,
    /// Delivery latency summary.
    pub latency: LatencySummary,
}

/// One 1-minute time-series bucket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsBucket {
    /// Bucket start timestamp in milliseconds since the Unix epoch.
    pub bucket_ms: u64,
    /// Messages sent in this minute.
    pub msgs_sent: u64,
    /// Messages delivered in this minute.
    pub msgs_delivered: u64,
    /// Direct messages sent in this minute.
    pub direct_sent: u64,
    /// Room messages sent in this minute.
    pub room_sent: u64,
    /// Bytes sent in this minute.
    pub bytes_sent: u64,
    /// WebSocket pushes in this minute.
    pub ws_pushes: u64,
    /// WebSocket connects in this minute.
    pub ws_connects: u64,
    /// Average delivery latency in microseconds in this minute.
    pub avg_latency_us: u64,
}

/// Cumulative statistics for one room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomStatRow {
    /// Room name.
    pub room: String,
    /// True if private.
    pub private: bool,
    /// Messages posted to this room.
    pub msgs_sent: u64,
    /// Room messages delivered to members.
    pub msgs_delivered: u64,
    /// Total bytes posted.
    pub bytes_sent: u64,
    /// Member joins recorded.
    pub joins: u64,
    /// Invites issued.
    pub invites: u64,
    /// Kicks performed.
    pub kicks: u64,
    /// Bans performed.
    pub bans: u64,
    /// Creation timestamp (ms).
    pub created_ms: u64,
    /// Most recent activity timestamp (ms).
    pub last_active_ms: u64,
}

/// Cumulative statistics for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatRow {
    /// Agent name.
    pub agent: String,
    /// Provider/harness, if known.
    pub provider: Option<String>,
    /// Agent description, if known.
    pub description: Option<String>,
    /// Total messages sent.
    pub msgs_sent: u64,
    /// Total messages received.
    pub msgs_received: u64,
    /// Direct messages sent.
    pub direct_sent: u64,
    /// Room messages sent.
    pub room_sent: u64,
    /// Total bytes sent.
    pub bytes_sent: u64,
    /// WebSocket connections opened.
    pub ws_connects: u64,
    /// First seen timestamp (ms).
    pub first_seen_ms: u64,
    /// Last seen timestamp (ms).
    pub last_seen_ms: u64,
}

/// One lifecycle audit event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    /// Event id.
    pub id: i64,
    /// Timestamp (ms).
    pub ts_ms: u64,
    /// Event kind (e.g. `room_created`, `room_deleted`, `agent_registered`).
    pub kind: String,
    /// Actor agent name, if any.
    pub actor: Option<String>,
    /// Room name, if any.
    pub room: Option<String>,
    /// Optional human detail.
    pub detail: Option<String>,
}

/// Complete statistics payload returned by `Bus::stats_report` and
/// `GET /dashboard/api/stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsReport {
    /// Requested window (`1h`, `24h`, `7d`, `all`).
    pub window: String,
    /// Whether the SQLite store is attached.
    pub persistent: bool,
    /// Number of daemon starts recorded in the store.
    pub daemon_starts: u64,
    /// Size of the SQLite database file on disk in bytes (0 for in-memory).
    pub db_bytes: u64,
    /// Aggregated totals over `window`.
    pub totals: StatsTotals,
    /// Minute-by-minute time series over `window` (oldest first, capped to 240 points).
    pub timeline: Vec<StatsBucket>,
    /// Top rooms ordered by message volume.
    pub top_rooms: Vec<RoomStatRow>,
    /// Top agents ordered by total activity.
    pub top_agents: Vec<AgentStatRow>,
    /// Most recent lifecycle audit events (newest first).
    pub recent_events: Vec<AuditEvent>,
}

/// In-memory statistics, flushed to SQLite in batches so that routing a
/// message never waits on SQLite I/O.
///
/// Every message is counted when it is sent and again when it is delivered,
/// by whichever thread routes it, so the counts live in per-thread shards
/// (see [`thread_index`]) that a flush merges: two threads meet on a lock only
/// when they share a shard. Names are keyed as written, so counting a name
/// already seen allocates nothing; the merge folds their case. The rare
/// records (lifecycle events, agent metadata, connections, membership) go to
/// one more map that is merged last, which keeps the order of the events and
/// the newest metadata.
pub(super) struct Telemetry {
    shards: Box<[Padded<Mutex<PendingTelemetry>>]>,
    rare: Mutex<PendingTelemetry>,
}

/// Shards in a [`Telemetry`]. More routing threads than this share shards,
/// which costs speed, never a count.
const TELEMETRY_SHARDS: usize = 32;

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            shards: (0..TELEMETRY_SHARDS)
                .map(|_| Padded(Mutex::default()))
                .collect(),
            rare: Mutex::default(),
        }
    }
}

/// Counts not yet flushed. In a shard, rooms and agents are keyed by their
/// name as written; in what [`Telemetry::take`] returns, by the name folded to
/// lowercase, the key of the SQLite rows.
#[derive(Default, Clone)]
struct PendingTelemetry {
    buckets: HashMap<u64, BucketDelta, Fnv>,
    rooms: HashMap<Box<str>, RoomDelta, Fnv>,
    agents: HashMap<Box<str>, AgentDelta, Fnv>,
    events: Vec<EventDelta>,
}

#[derive(Default, Clone)]
struct BucketDelta {
    msgs_sent: u64,
    msgs_delivered: u64,
    direct_sent: u64,
    room_sent: u64,
    bytes_sent: u64,
    ws_pushes: u64,
    ws_connects: u64,
    rooms_created: u64,
    rooms_deleted: u64,
    latency_samples: u64,
    latency_sum_us: u64,
    latency_max_us: u64,
    lat_buckets: [u64; 6],
}

#[derive(Clone)]
struct RoomDelta {
    room_name: String,
    private: bool,
    msgs_sent: u64,
    msgs_delivered: u64,
    bytes_sent: u64,
    joins: u64,
    invites: u64,
    kicks: u64,
    bans: u64,
    first_ms: u64,
    last_ms: u64,
}

#[derive(Clone)]
struct AgentDelta {
    agent_name: String,
    provider: Option<String>,
    description: Option<String>,
    msgs_sent: u64,
    msgs_received: u64,
    direct_sent: u64,
    room_sent: u64,
    bytes_sent: u64,
    ws_connects: u64,
    first_ms: u64,
    last_ms: u64,
}

#[derive(Clone)]
struct EventDelta {
    ts_ms: u64,
    kind: String,
    actor: Option<String>,
    room: Option<String>,
    detail: Option<String>,
}

fn bucket_of(now_ms: u64) -> u64 {
    (now_ms / BUCKET_MS) * BUCKET_MS
}

fn latency_bucket_index(us: u64) -> usize {
    if us < 1_000 {
        0
    } else if us < 5_000 {
        1
    } else if us < 25_000 {
        2
    } else if us < 100_000 {
        3
    } else if us < 500_000 {
        4
    } else {
        5
    }
}

impl Telemetry {
    /// The calling thread's shard, for the per-message records.
    fn hot(&self) -> parking_lot::MutexGuard<'_, PendingTelemetry> {
        self.shards[thread_index() % self.shards.len()].0.lock()
    }

    pub(super) fn record_direct_send(&self, from: &str, bytes: usize, now_ms: u64) {
        let mut p = self.hot();
        let b = p.bucket(now_ms);
        b.msgs_sent += 1;
        b.direct_sent += 1;
        b.bytes_sent += bytes as u64;
        let a = p.agent_mut(from, now_ms);
        a.msgs_sent += 1;
        a.direct_sent += 1;
        a.bytes_sent += bytes as u64;
    }

    /// `count` messages of `bytes` in all, sent by `from` to `room` at
    /// `now_ms`: one batch takes the lock once.
    pub(super) fn record_room_sends(
        &self,
        from: &str,
        room: &str,
        private: bool,
        count: u64,
        bytes: usize,
        now_ms: u64,
    ) {
        if count == 0 {
            return;
        }
        let bytes = bytes as u64;
        let mut p = self.hot();
        let b = p.bucket(now_ms);
        b.msgs_sent += count;
        b.room_sent += count;
        b.bytes_sent += bytes;
        let r = p.room_mut(room, private, now_ms);
        r.private |= private;
        r.msgs_sent += count;
        r.bytes_sent += bytes;
        let a = p.agent_mut(from, now_ms);
        a.msgs_sent += count;
        a.room_sent += count;
        a.bytes_sent += bytes;
    }

    /// Messages handed to `recipient` at `now_ms`, each given as its room
    /// (`None` for direct mail) and creation time: one page or pushed frame
    /// takes the lock once.
    pub(super) fn record_deliveries<'a>(
        &self,
        recipient: &str,
        messages: impl IntoIterator<Item = (Option<&'a str>, u64)>,
        via_ws: bool,
        now_ms: u64,
    ) {
        let mut messages = messages.into_iter().peekable();
        if messages.peek().is_none() {
            return;
        }
        let mut p = self.hot();
        let mut count = 0u64;
        // Rooms, as runs of consecutive messages to one room.
        let mut run: Option<(&str, u64)> = None;
        {
            let b = p.bucket(now_ms);
            let mut rooms = Vec::new();
            for (room, created_ms) in messages {
                count += 1;
                if created_ms > 0 && now_ms >= created_ms {
                    // Clamp huge offline-mail waits out of live delivery
                    // latency (> 60 s represents offline inbox wait, not
                    // transport/processing latency).
                    let delta_ms = now_ms - created_ms;
                    if delta_ms <= 60_000 {
                        let us = delta_ms.saturating_mul(1_000);
                        b.latency_samples += 1;
                        b.latency_sum_us = b.latency_sum_us.saturating_add(us);
                        b.latency_max_us = b.latency_max_us.max(us);
                        b.lat_buckets[latency_bucket_index(us)] += 1;
                    }
                }
                match (room, run.as_mut()) {
                    (Some(room), Some((current, n))) if *current == room => *n += 1,
                    _ => {
                        rooms.extend(run.take());
                        run = room.map(|r| (r, 1));
                    }
                }
            }
            rooms.extend(run.take());
            b.msgs_delivered += count;
            if via_ws {
                b.ws_pushes += count;
            }
            for (room, n) in rooms {
                p.room_mut(room, false, now_ms).msgs_delivered += n;
            }
        }
        p.agent_mut(recipient, now_ms).msgs_received += count;
    }

    pub(super) fn record_ws_connect(&self, agent: &str, now_ms: u64) {
        let mut p = self.rare.lock();
        p.bucket(now_ms).ws_connects += 1;
        p.agent_mut(agent, now_ms).ws_connects += 1;
    }

    pub(super) fn record_agent_meta(
        &self,
        agent: &str,
        provider: Option<&str>,
        description: Option<&str>,
        now_ms: u64,
    ) {
        let mut p = self.rare.lock();
        let a = p.agent_mut(agent, now_ms);
        if let Some(prov) = provider {
            a.provider = Some(prov.to_string());
        }
        if let Some(desc) = description {
            a.description = Some(desc.to_string());
        }
    }

    pub(super) fn record_room_created(&self, room: &str, private: bool, actor: &str, now_ms: u64) {
        let mut p = self.rare.lock();
        p.bucket(now_ms).rooms_created += 1;
        let r = p.room_mut(room, private, now_ms);
        r.private = private;
        p.push_event(
            now_ms,
            "room_created",
            Some(actor),
            Some(room),
            Some(if private { "private" } else { "public" }),
        );
    }

    pub(super) fn record_room_deleted(&self, room: &str, actor: Option<&str>, now_ms: u64) {
        let mut p = self.rare.lock();
        p.bucket(now_ms).rooms_deleted += 1;
        p.push_event(now_ms, "room_deleted", actor, Some(room), None);
    }

    pub(super) fn record_room_membership(
        &self,
        room: &str,
        kind: &str,
        actor: Option<&str>,
        detail: Option<&str>,
        now_ms: u64,
    ) {
        let mut p = self.rare.lock();
        let r = p.room_mut(room, false, now_ms);
        match kind {
            "join" => r.joins += 1,
            "invite" => r.invites += 1,
            "kick" => r.kicks += 1,
            "ban" => r.bans += 1,
            _ => {}
        }
        p.push_event(now_ms, kind, actor, Some(room), detail);
    }

    pub(super) fn record_event(
        &self,
        kind: &str,
        actor: Option<&str>,
        room: Option<&str>,
        detail: Option<&str>,
        now_ms: u64,
    ) {
        let mut p = self.rare.lock();
        p.push_event(now_ms, kind, actor, room, detail);
    }

    /// Everything pending, merged and keyed by folded name, and the shards
    /// emptied. A shard is taken under its own lock only, so a record made
    /// meanwhile lands in this flush or the next, and is never lost.
    fn take(&self) -> PendingTelemetry {
        let mut out = PendingTelemetry::default();
        for shard in self.shards.iter() {
            let taken = std::mem::take(&mut *shard.0.lock());
            out.absorb(taken);
        }
        let rare = std::mem::take(&mut *self.rare.lock());
        out.absorb(rare);
        out
    }

    /// Put back what a failed flush [took](Self::take), ahead of anything
    /// recorded since, so the next flush writes it once and events keep
    /// their order.
    fn restore(&self, taken: PendingTelemetry) {
        let mut rare = self.rare.lock();
        let since = std::mem::replace(&mut *rare, taken);
        rare.absorb(since);
    }

    /// What [`take`](Self::take) would return, leaving it pending.
    fn merged(&self) -> PendingTelemetry {
        let mut out = PendingTelemetry::default();
        for shard in self.shards.iter() {
            let copy = shard.0.lock().clone();
            out.absorb(copy);
        }
        let rare = self.rare.lock().clone();
        out.absorb(rare);
        out
    }

    pub(super) fn has_pending(&self) -> bool {
        self.shards.iter().any(|s| !s.0.lock().is_empty()) || !self.rare.lock().is_empty()
    }

    /// Build a best-effort in-memory [`StatsReport`] when no SQLite store is
    /// attached (e.g. lightweight unit-test buses).
    pub(super) fn snapshot_in_memory(&self, window: StatsWindow, now_ms: u64) -> StatsReport {
        let p = self.merged();
        let cutoff = window.cutoff_ms(now_ms);
        let mut totals = StatsTotals::default();
        let mut lat_samples = 0u64;
        let mut lat_sum = 0u64;
        let mut lat_max = 0u64;
        let mut lat_buckets = [0u64; 6];
        let mut timeline: Vec<StatsBucket> = p
            .buckets
            .iter()
            .filter(|(&ms, _)| ms >= cutoff)
            .map(|(&bucket_ms, d)| {
                totals.msgs_sent += d.msgs_sent;
                totals.msgs_delivered += d.msgs_delivered;
                totals.direct_sent += d.direct_sent;
                totals.room_sent += d.room_sent;
                totals.bytes_sent += d.bytes_sent;
                totals.ws_pushes += d.ws_pushes;
                totals.ws_connects += d.ws_connects;
                totals.rooms_created += d.rooms_created;
                totals.rooms_deleted += d.rooms_deleted;
                totals.peak_msgs_per_min = totals.peak_msgs_per_min.max(d.msgs_sent);
                lat_samples += d.latency_samples;
                lat_sum += d.latency_sum_us;
                lat_max = lat_max.max(d.latency_max_us);
                for i in 0..6 {
                    lat_buckets[i] += d.lat_buckets[i];
                }
                StatsBucket {
                    bucket_ms,
                    msgs_sent: d.msgs_sent,
                    msgs_delivered: d.msgs_delivered,
                    direct_sent: d.direct_sent,
                    room_sent: d.room_sent,
                    bytes_sent: d.bytes_sent,
                    ws_pushes: d.ws_pushes,
                    ws_connects: d.ws_connects,
                    avg_latency_us: d.latency_sum_us.checked_div(d.latency_samples).unwrap_or(0),
                }
            })
            .collect();
        timeline.sort_by_key(|b| b.bucket_ms);
        totals.latency = LatencySummary::from_counts(lat_samples, lat_sum, lat_max, lat_buckets);

        let mut top_rooms: Vec<RoomStatRow> = p
            .rooms
            .values()
            .map(|r| RoomStatRow {
                room: r.room_name.clone(),
                private: r.private,
                msgs_sent: r.msgs_sent,
                msgs_delivered: r.msgs_delivered,
                bytes_sent: r.bytes_sent,
                joins: r.joins,
                invites: r.invites,
                kicks: r.kicks,
                bans: r.bans,
                created_ms: r.first_ms,
                last_active_ms: r.last_ms,
            })
            .collect();
        top_rooms.sort_by(|a, b| b.msgs_sent.cmp(&a.msgs_sent).then(a.room.cmp(&b.room)));

        let mut top_agents: Vec<AgentStatRow> = p
            .agents
            .values()
            .map(|a| AgentStatRow {
                agent: a.agent_name.clone(),
                provider: a.provider.clone(),
                description: a.description.clone(),
                msgs_sent: a.msgs_sent,
                msgs_received: a.msgs_received,
                direct_sent: a.direct_sent,
                room_sent: a.room_sent,
                bytes_sent: a.bytes_sent,
                ws_connects: a.ws_connects,
                first_seen_ms: a.first_ms,
                last_seen_ms: a.last_ms,
            })
            .collect();
        top_agents.sort_by(|a, b| {
            (b.msgs_sent + b.msgs_received)
                .cmp(&(a.msgs_sent + a.msgs_received))
                .then(a.agent.cmp(&b.agent))
        });

        let recent_events: Vec<AuditEvent> = p
            .events
            .iter()
            .rev()
            .take(50)
            .enumerate()
            .map(|(i, e)| AuditEvent {
                id: (p.events.len().saturating_sub(i)) as i64,
                ts_ms: e.ts_ms,
                kind: e.kind.clone(),
                actor: e.actor.clone(),
                room: e.room.clone(),
                detail: e.detail.clone(),
            })
            .collect();

        StatsReport {
            window: window.as_str().to_string(),
            persistent: false,
            daemon_starts: 1,
            db_bytes: 0,
            totals,
            timeline,
            top_rooms,
            top_agents,
            recent_events,
        }
    }
}

impl PendingTelemetry {
    fn is_empty(&self) -> bool {
        self.buckets.is_empty()
            && self.rooms.is_empty()
            && self.agents.is_empty()
            && self.events.is_empty()
    }

    fn bucket(&mut self, now_ms: u64) -> &mut BucketDelta {
        self.buckets.entry(bucket_of(now_ms)).or_default()
    }

    /// The counts of `room` as written, created on first use. Looked up by
    /// `&str`, so a room already counted costs no allocation.
    fn room_mut(&mut self, room: &str, private: bool, now_ms: u64) -> &mut RoomDelta {
        if !self.rooms.contains_key(room) {
            self.rooms
                .insert(room.into(), RoomDelta::new(room, private, now_ms));
        }
        let entry = self.rooms.get_mut(room).expect("inserted above");
        entry.last_ms = entry.last_ms.max(now_ms);
        entry
    }

    /// The counts of `agent` as written, created on first use; as
    /// [`room_mut`](Self::room_mut).
    fn agent_mut(&mut self, agent: &str, now_ms: u64) -> &mut AgentDelta {
        if !self.agents.contains_key(agent) {
            self.agents
                .insert(agent.into(), AgentDelta::new(agent, now_ms));
        }
        let entry = self.agents.get_mut(agent).expect("inserted above");
        entry.last_ms = entry.last_ms.max(now_ms);
        entry
    }

    fn push_event(
        &mut self,
        ts_ms: u64,
        kind: &str,
        actor: Option<&str>,
        room: Option<&str>,
        detail: Option<&str>,
    ) {
        if self.events.len() >= MAX_PENDING_EVENTS {
            self.events.remove(0);
        }
        self.events.push(EventDelta {
            ts_ms,
            kind: kind.to_string(),
            actor: actor.map(str::to_string),
            room: room.map(str::to_string),
            detail: detail.map(str::to_string),
        });
    }

    /// Add `other` to these counts, keyed by folded name. Merged in order, so
    /// a later part's metadata and events come after an earlier one's.
    fn absorb(&mut self, other: PendingTelemetry) {
        for (bucket_ms, delta) in other.buckets {
            self.buckets.entry(bucket_ms).or_default().add(&delta);
        }
        for (name, delta) in other.rooms {
            match self.rooms.entry(name.to_ascii_lowercase().into_boxed_str()) {
                Entry::Occupied(mut e) => e.get_mut().add(delta),
                Entry::Vacant(e) => {
                    e.insert(delta);
                }
            }
        }
        for (name, delta) in other.agents {
            match self
                .agents
                .entry(name.to_ascii_lowercase().into_boxed_str())
            {
                Entry::Occupied(mut e) => e.get_mut().add(delta),
                Entry::Vacant(e) => {
                    e.insert(delta);
                }
            }
        }
        self.events.extend(other.events);
        let excess = self.events.len().saturating_sub(MAX_PENDING_EVENTS);
        self.events.drain(..excess);
    }
}

impl BucketDelta {
    fn add(&mut self, o: &Self) {
        self.msgs_sent += o.msgs_sent;
        self.msgs_delivered += o.msgs_delivered;
        self.direct_sent += o.direct_sent;
        self.room_sent += o.room_sent;
        self.bytes_sent += o.bytes_sent;
        self.ws_pushes += o.ws_pushes;
        self.ws_connects += o.ws_connects;
        self.rooms_created += o.rooms_created;
        self.rooms_deleted += o.rooms_deleted;
        self.latency_samples += o.latency_samples;
        self.latency_sum_us = self.latency_sum_us.saturating_add(o.latency_sum_us);
        self.latency_max_us = self.latency_max_us.max(o.latency_max_us);
        for (mine, theirs) in self.lat_buckets.iter_mut().zip(o.lat_buckets) {
            *mine += theirs;
        }
    }
}

impl RoomDelta {
    fn new(room: &str, private: bool, now_ms: u64) -> Self {
        Self {
            room_name: room.to_string(),
            private,
            msgs_sent: 0,
            msgs_delivered: 0,
            bytes_sent: 0,
            joins: 0,
            invites: 0,
            kicks: 0,
            bans: 0,
            first_ms: now_ms,
            last_ms: now_ms,
        }
    }

    /// Add `o`; the name as last written wins, as the SQLite upsert does.
    fn add(&mut self, o: Self) {
        if o.last_ms >= self.last_ms {
            self.room_name = o.room_name;
        }
        self.private |= o.private;
        self.msgs_sent += o.msgs_sent;
        self.msgs_delivered += o.msgs_delivered;
        self.bytes_sent += o.bytes_sent;
        self.joins += o.joins;
        self.invites += o.invites;
        self.kicks += o.kicks;
        self.bans += o.bans;
        self.first_ms = self.first_ms.min(o.first_ms);
        self.last_ms = self.last_ms.max(o.last_ms);
    }
}

impl AgentDelta {
    fn new(agent: &str, now_ms: u64) -> Self {
        Self {
            agent_name: agent.to_string(),
            provider: None,
            description: None,
            msgs_sent: 0,
            msgs_received: 0,
            direct_sent: 0,
            room_sent: 0,
            bytes_sent: 0,
            ws_connects: 0,
            first_ms: now_ms,
            last_ms: now_ms,
        }
    }

    /// Add `o`; metadata `o` has replaces this one's, as the SQLite upsert
    /// keeps the newest.
    fn add(&mut self, o: Self) {
        if o.last_ms >= self.last_ms {
            self.agent_name = o.agent_name;
        }
        if o.provider.is_some() {
            self.provider = o.provider;
        }
        if o.description.is_some() {
            self.description = o.description;
        }
        self.msgs_sent += o.msgs_sent;
        self.msgs_received += o.msgs_received;
        self.direct_sent += o.direct_sent;
        self.room_sent += o.room_sent;
        self.bytes_sent += o.bytes_sent;
        self.ws_connects += o.ws_connects;
        self.first_ms = self.first_ms.min(o.first_ms);
        self.last_ms = self.last_ms.max(o.last_ms);
    }
}

/// Thread-safe handle to the daemon's SQLite store.
pub struct Store {
    /// The schema version the file had when it was opened (0 for a new one):
    /// below the current version it is a first upgrade, and metadata that an
    /// older release never wrote may be absent.
    opened_version: i64,
    conn: Mutex<Connection>,
    flush: Mutex<()>,
    path: Option<std::path::PathBuf>,
    /// Held while a caller reads live state and writes it here, so two
    /// concurrent changes to one room cannot land out of order and leave the
    /// older state in the store.
    gate: Mutex<()>,
    /// Test hook: while set, every write fails as this class of fault would.
    fault: Mutex<Option<super::health::StoreFault>>,
    /// Test hook: runs once, at the start of the next write, before the
    /// write can fail. Lets a test act in the window between a send being
    /// visible and its commit.
    before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Whether the start's outer transaction is still open (see
    /// [`Store::open_staged`]).
    outer: std::sync::atomic::AtomicBool,
    /// A checkpoint was asked for while the start's transaction was open.
    checkpoint_due: std::sync::atomic::AtomicBool,
    /// A `synchronous` level asked for while the outer transaction was open.
    pending_sync: Mutex<Option<&'static str>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Make every following write fail as `fault` would (`None` clears it).
    pub(super) fn inject_fault(&self, fault: Option<super::health::StoreFault>) {
        *self.fault.lock() = fault;
    }

    /// Run `hook` once at the start of the next write (`None` clears it).
    pub(super) fn inject_before_write(&self, hook: Option<Box<dyn FnOnce() + Send>>) {
        *self.before_write.lock() = hook;
    }

    fn injected(&self) -> Result<(), StoreError> {
        // The fault in force when the write starts decides it; the hook may
        // then change it for the writes that follow.
        let fault = *self.fault.lock();
        let hook = self.before_write.lock().take();
        if let Some(hook) = hook {
            hook();
        }
        match fault {
            Some(f) => Err(StoreError::Sqlite(f.to_sqlite())),
            None => Ok(()),
        }
    }

    /// Take the gate that orders read-then-write persistence of live state.
    pub(super) fn persist_gate(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.gate.lock()
    }

    /// Open or create `{path}` in SQLite WAL mode with `0600` permissions
    /// inside a `0700` parent directory.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] or [`StoreError::Sqlite`] when the directory or
    /// database cannot be opened or initialized.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::open_with(path, false)
    }

    /// [`open`](Self::open) for the daemon's staged start: the schema upgrade
    /// and every later write of the start run in one transaction that stays
    /// open until [`commit_outer`](Self::commit_outer), and that is rolled back
    /// if the store is dropped first, so a refused start changes nothing in the
    /// database. (The verified upgrade copy, and the file and folder modes,
    /// are the only things done before.)
    pub(super) fn open_staged(path: &Path) -> Result<Self, StoreError> {
        Self::open_with(path, true)
    }

    fn open_with(path: &Path, staged: bool) -> Result<Self, StoreError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Before anything can write: not a pragma, not the WAL, not even a
        // permission change.
        refuse_newer_schema(path)?;
        // Read only, before anything is copied or written: a store with
        // unsigned grants from a development build is refused as it is.
        refuse_development_grants(path)?;
        // The very first thing that touches an existing older store: a
        // verified copy of it as it is, before the clean-stop snapshot is
        // consumed, the journal replaced or the schema marked newer.
        if let Some((copy, registry_copy)) = backup_before_upgrade(path)? {
            match registry_copy {
                Some(keys) => tracing::info!(
                    backup = %copy.display(),
                    registry_backup = %keys.display(),
                    "copied the existing database and its key registry before upgrading; to go back restore exactly this pair with the previous release"
                ),
                None => tracing::info!(
                    backup = %copy.display(),
                    "copied the existing database before upgrading (no key registry to copy); to go back restore this file with the previous release"
                ),
            }
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }
        // Pre-create with mode 0600 so the database file is never world- or
        // group-readable even briefly before SQLite initializes it.
        let _ = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let conn = Connection::open(path)?;
        // A newer version can still be only in the WAL (not yet checkpointed
        // into the header the first check read): ask SQLite, a read.
        let found: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let opened_version = found;
        if found > SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        init_connection(&conn, true, opened_version, staged)?;
        restrict_sidecar_perms(path);
        Ok(Self {
            opened_version,
            conn: Mutex::new(conn),
            flush: Mutex::new(()),
            gate: Mutex::new(()),
            fault: Mutex::new(None),
            before_write: Mutex::new(None),
            path: Some(path.to_path_buf()),
            outer: std::sync::atomic::AtomicBool::new(staged),
            pending_sync: Mutex::new(None),
            checkpoint_due: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Open an in-memory SQLite store (for tests and ephemeral benchmarks).
    ///
    /// # Errors
    ///
    /// [`StoreError::Sqlite`] if initialization fails.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        init_connection(&conn, false, 0, false)?;
        Ok(Self {
            opened_version: 0,
            conn: Mutex::new(conn),
            flush: Mutex::new(()),
            gate: Mutex::new(()),
            fault: Mutex::new(None),
            before_write: Mutex::new(None),
            path: None,
            outer: std::sync::atomic::AtomicBool::new(false),
            pending_sync: Mutex::new(None),
            checkpoint_due: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Fold the write-ahead log back into the database and fix the sidecar
    /// modes. A checkpoint cannot run inside the start's transaction, so then
    /// it waits for [`commit_outer`](Self::commit_outer). A failure is logged,
    /// not hidden: the data is committed either way, and the log is folded in
    /// at a later checkpoint.
    fn checkpoint(&self, conn: &Connection, path: &Path) {
        if self.outer.load(std::sync::atomic::Ordering::Acquire) {
            self.checkpoint_due
                .store(true, std::sync::atomic::Ordering::Release);
            return;
        }
        if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
            tracing::warn!(error = %e, "could not checkpoint the write-ahead log");
        }
        restrict_sidecar_perms(path);
    }

    /// Commit the start's outer transaction, if the store was opened staged:
    /// the readiness point. Nothing is changed when it fails, and the call may
    /// be repeated; a store that was not staged does nothing.
    pub(super) fn commit_outer(&self) -> Result<(), StoreError> {
        if !self.outer.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        self.injected()?;
        let conn = self.conn.lock();
        conn.execute_batch("COMMIT")?;
        self.outer
            .store(false, std::sync::atomic::Ordering::Release);
        if self
            .checkpoint_due
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            if let Some(path) = &self.path {
                self.checkpoint(&conn, path);
            }
        }
        if let Some(level) = self.pending_sync.lock().take() {
            conn.pragma_update(None, "synchronous", level)
                .map_err(|e| {
                    StoreError::AfterCommit(format!("the journal's durability setting: {e}"))
                })?;
        }
        Ok(())
    }

    /// Increment and return the recorded daemon start counter.
    pub(super) fn record_daemon_start(&self, now_ms: u64) -> Result<u64, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        let next = daemon_start_tx(&tx, now_ms)?;
        tx.commit()?;
        Ok(next)
    }

    /// The keys that have ever been the operator, from the metadata table.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] when the row is damaged, or missing from a
    /// store that already had one written (every store of the current
    /// version has the row, an empty list at least).
    pub(super) fn load_operator_keys(&self) -> Result<Vec<String>, StoreError> {
        match read_operator_keys(&self.conn.lock())? {
            Some(keys) => Ok(keys),
            None if self.opened_version >= OPERATOR_KEYS_VERSION => Err(StoreError::Corrupt(
                "the list of operator keys is missing".into(),
            )),
            None => Ok(Vec::new()),
        }
    }

    /// Set aside a room that failed verification, whole, so that the next
    /// save (which writes only live rooms) cannot lose it.
    pub(super) fn quarantine_room(
        &self,
        rec: &RoomRec,
        reason: &str,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(rec).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        self.quarantine_raw(&rec.name, reason, &json, now_ms)
    }

    /// Set aside `raw` (a record exactly as it was found, which may not parse
    /// at all) under `name`. Idempotent: the same name and text is kept once,
    /// so a start that is repeated after a refusal does not pile up copies.
    pub(super) fn quarantine_raw(
        &self,
        name: &str,
        reason: &str,
        raw: &str,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "INSERT INTO quarantined_rooms(name, reason, record_json, saved_ms)
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (SELECT 1 FROM quarantined_rooms WHERE name = ?1 AND record_json = ?3)",
            params![name, reason, raw, now_ms as i64],
        )?;
        Ok(())
    }

    /// Move the stored row of the room `name_folded` into the quarantine and
    /// delete it, in one transaction (nothing when there is no row), and set
    /// `live` (the room's name and its whole live record as JSON) aside with
    /// it. For a live room that can no longer be saved: its stored copy is
    /// stale, and the live copy holds what was accepted since.
    pub(super) fn quarantine_stored_room(
        &self,
        name_folded: &str,
        live: Option<(&str, &str)>,
        reason: &str,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute(
            "INSERT OR IGNORE INTO reserved_room_names(name_folded) VALUES (?1)",
            params![name_folded],
        )?;
        if let Some((name, json)) = live {
            tx.execute(
                "INSERT INTO quarantined_rooms(name, reason, record_json, saved_ms)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS (SELECT 1 FROM quarantined_rooms WHERE name = ?1 AND record_json = ?3)",
                params![name, reason, json, now_ms as i64],
            )?;
        }
        let stored: Option<(String, String)> = tx
            .query_row(
                "SELECT name, record_json FROM rooms WHERE name_folded = ?1",
                params![name_folded],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((name, json)) = stored.filter(|_| live.is_none()) {
            tx.execute(
                "INSERT INTO quarantined_rooms(name, reason, record_json, saved_ms)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS (SELECT 1 FROM quarantined_rooms WHERE name = ?1 AND record_json = ?3)",
                params![name, reason, json, now_ms as i64],
            )?;
        }
        tx.execute(
            "DELETE FROM rooms WHERE name_folded = ?1",
            params![name_folded],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reserve `name_folded` (see the `reserved_room_names` table).
    pub(super) fn reserve_room_name(&self, name_folded: &str) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "INSERT OR IGNORE INTO reserved_room_names(name_folded) VALUES (?1)",
            params![name_folded],
        )?;
        Ok(())
    }

    /// Every reserved room name, folded.
    pub(super) fn reserved_room_names(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT name_folded FROM reserved_room_names")?;
        let names = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names)
    }

    /// How many rooms are set aside.
    pub(super) fn quarantined_rooms(&self) -> Result<u64, StoreError> {
        Ok(self
            .conn
            .lock()
            .query_row("SELECT count(*) FROM quarantined_rooms", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }

    /// Record `keys` (hex, oldest first) as every key that has ever been the
    /// operator. Append-only by contract: the caller passes the old list plus
    /// the new key. Durable before it returns.
    pub(super) fn save_operator_keys(&self, keys: &[String]) -> Result<(), StoreError> {
        self.injected()?;
        let json = serde_json::to_string(keys).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        self.conn.lock().execute(
            "INSERT INTO meta(key, value) VALUES('operator_keys', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    /// Upsert one agent row immediately (crash-safe).
    pub(super) fn upsert_agent(&self, rec: &AgentRec, now_ms: u64) -> Result<(), StoreError> {
        self.injected()?;
        let json = serde_json::to_string(rec).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        let folded = rec.name.to_ascii_lowercase();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO agents(name_folded, name, record_json, updated_ms)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(name_folded) DO UPDATE SET
               name = excluded.name,
               record_json = excluded.record_json,
               updated_ms = excluded.updated_ms",
            params![folded, rec.name, json, now_ms as i64],
        )?;
        Ok(())
    }

    /// Delete one agent row immediately.
    pub(super) fn delete_agent(&self, name_folded: &str) -> Result<(), StoreError> {
        self.injected()?;
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM agents WHERE name_folded = ?1",
            params![name_folded],
        )?;
        Ok(())
    }

    /// Upsert one room row immediately (crash-safe; includes full signed
    /// journal, members, roles, invites, bans, description and visibility).
    pub(super) fn upsert_room(
        &self,
        rec: &RoomRec,
        encrypted: bool,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        Self::write_room(&tx, rec, encrypted, now_ms)?;
        tx.commit()?;
        mark_committed(std::slice::from_ref(rec));
        Ok(())
    }

    /// Shared by immediate admin writes and the enclosing journal transaction.
    fn write_room(
        conn: &Connection,
        rec: &RoomRec,
        encrypted: bool,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(rec).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        for record in rec.messages.iter().filter_map(|m| m.retry.as_deref()) {
            receipt_tx(conn, record, now_ms)?;
        }
        let folded = rec.name.to_ascii_lowercase();
        conn.execute(
            "INSERT INTO rooms(name_folded, name, private, signed, encrypted, description, record_json, created_ms, updated_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(name_folded) DO UPDATE SET
               name = excluded.name,
               private = excluded.private,
               signed = excluded.signed,
               encrypted = excluded.encrypted,
               description = excluded.description,
               record_json = excluded.record_json,
               updated_ms = excluded.updated_ms",
            params![
                folded,
                rec.name,
                i64::from(rec.private),
                i64::from(rec.signed.is_some()),
                i64::from(encrypted),
                rec.description,
                json,
                now_ms as i64,
            ],
        )?;
        write_topics(conn, &folded, &rec.topics_rec(), now_ms)
    }

    /// Write one room's topics on their own: what a topic change stores, in
    /// place of the whole room.
    pub(super) fn upsert_topics(
        &self,
        name_folded: &str,
        rec: &TopicsRec,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        self.injected()?;
        let conn = self.conn.lock();
        write_topics(&conn, name_folded, rec, now_ms)
    }

    /// Remove a deleted/retired room from durable storage.
    pub(super) fn delete_room(&self, name_folded: &str) -> Result<(), StoreError> {
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute(
            "DELETE FROM rooms WHERE name_folded = ?1",
            params![name_folded],
        )?;
        tx.execute(
            "DELETE FROM room_topics WHERE name_folded = ?1",
            params![name_folded],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Sync all live agents and rooms currently in `state` into the crash-safe
    /// tables (e.g. after migrating a legacy `snapshot.json`).
    pub(super) fn sync_live_entities(&self, state: &State, now_ms: u64) -> Result<(), StoreError> {
        let (snap, unsaved) = snapshot::capture_checked(state);
        refuse_unsaved(&unsaved)?;
        self.sync_snapshot_entities(&snap, now_ms)
    }

    fn sync_snapshot_entities(&self, snap: &Snapshot, now_ms: u64) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        write_operator_keys(&tx, &snap.operator_keys)?;
        tx.execute("DELETE FROM agents", [])?;
        tx.execute("DELETE FROM rooms", [])?;
        tx.execute("DELETE FROM room_topics", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO agents(name_folded, name, record_json, updated_ms)
                 VALUES(?1, ?2, ?3, ?4)",
            )?;
            for agent in &snap.agents {
                let json = serde_json::to_string(agent)
                    .map_err(|e| StoreError::Io(io::Error::other(e)))?;
                stmt.execute(params![
                    agent.name.to_ascii_lowercase(),
                    agent.name,
                    json,
                    now_ms as i64
                ])?;
            }
        }
        {
            let mut stmt = tx.prepare(
                "INSERT INTO rooms(name_folded, name, private, signed, encrypted, description, record_json, created_ms, updated_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?;
            for room in &snap.rooms {
                let json =
                    serde_json::to_string(room).map_err(|e| StoreError::Io(io::Error::other(e)))?;
                stmt.execute(params![
                    room.name.to_ascii_lowercase(),
                    room.name,
                    i64::from(room.private),
                    i64::from(room.signed.is_some()),
                    i64::from(room_rec_is_encrypted(room)),
                    room.description,
                    json,
                    now_ms as i64,
                ])?;
                let folded = room.name.to_ascii_lowercase();
                write_topics(&tx, &folded, &room.topics_rec(), now_ms)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically save the complete mailbox snapshot on a clean shutdown.
    pub(super) fn save_full_snapshot(
        &self,
        snap: &Snapshot,
        receipts: &[std::sync::Arc<super::retry::Record>],
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let payload =
            serde_json::to_string(snap).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute(
            "INSERT INTO state_snapshot(id, version, payload, saved_ms)
             VALUES(1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
               version = excluded.version,
               payload = excluded.payload,
               saved_ms = excluded.saved_ms",
            params![i64::from(snap.version), payload, now_ms as i64],
        )?;
        upsert_next_id_tx(&tx, snap.next_id)?;
        // Together with the rooms that depend on them: a store never holds a
        // room with an `adopt` and not the key that makes it verify.
        write_operator_keys(&tx, &snap.operator_keys)?;
        tx.execute("DELETE FROM agents", [])?;
        tx.execute("DELETE FROM rooms", [])?;
        tx.execute("DELETE FROM room_topics", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO agents(name_folded, name, record_json, updated_ms)
                 VALUES(?1, ?2, ?3, ?4)",
            )?;
            for agent in &snap.agents {
                let json = serde_json::to_string(agent)
                    .map_err(|e| StoreError::Io(io::Error::other(e)))?;
                stmt.execute(params![
                    agent.name.to_ascii_lowercase(),
                    agent.name,
                    json,
                    now_ms as i64
                ])?;
            }
        }
        {
            let mut stmt = tx.prepare(
                "INSERT INTO rooms(name_folded, name, private, signed, encrypted, description, record_json, created_ms, updated_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?;
            for room in &snap.rooms {
                let json =
                    serde_json::to_string(room).map_err(|e| StoreError::Io(io::Error::other(e)))?;
                stmt.execute(params![
                    room.name.to_ascii_lowercase(),
                    room.name,
                    i64::from(room.private),
                    i64::from(room.signed.is_some()),
                    i64::from(room_rec_is_encrypted(room)),
                    room.description,
                    json,
                    now_ms as i64,
                ])?;
                let folded = room.name.to_ascii_lowercase();
                write_topics(&tx, &folded, &room.topics_rec(), now_ms)?;
            }
        }
        // Keyed-send receipts the journal had not committed ride along, so a
        // restart that trusts this snapshot still answers a retry.
        for record in receipts {
            receipt_tx(&tx, record, now_ms)?;
        }
        tx.commit()?;
        if let Some(path) = &self.path {
            self.checkpoint(&conn, path);
        }
        Ok(())
    }

    /// Restore the mailbox state from SQLite:
    /// 1. If a clean-shutdown `state_snapshot` exists, parse and rebuild it
    ///    (and clear `state_snapshot`, leaving `rooms`/`agents` live).
    /// 2. Otherwise (e.g. after a sudden crash / `SIGKILL`), rebuild every
    ///    durable room and registered agent from the `agents` and `rooms`
    ///    tables through the exact same cryptographic replay pipeline.
    ///
    /// `consume_snapshot` deletes the snapshot row once parsed; the journaled
    /// daemon passes false and lets `replace_journal` delete it atomically.
    pub(super) fn restore_state(
        &self,
        consume_snapshot: bool,
        now_ms: u64,
        homes: &[crate::signed::HomeId],
    ) -> Result<Option<State>, StoreError> {
        let conn = self.conn.lock();
        let stored_next_id: u64 = conn
            .query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);
        let stored_keys = match read_operator_keys(&conn)? {
            Some(keys) => keys,
            None if self.opened_version >= OPERATOR_KEYS_VERSION => {
                return Err(StoreError::Corrupt(
                    "the list of operator keys is missing".into(),
                ))
            }
            None => Vec::new(),
        };
        let snap_row: Option<String> = conn
            .query_row(
                "SELECT payload FROM state_snapshot WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(payload) = snap_row {
            let mut parsed = snapshot::parse(payload.as_bytes())?;
            parsed.next_id = parsed.next_id.max(stored_next_id);
            merge_keys(&mut parsed.operator_keys, &stored_keys);
            if consume_snapshot {
                conn.execute("DELETE FROM state_snapshot WHERE id = 1", [])?;
            }
            return Ok(Some(snapshot::rebuild(parsed, homes)));
        }

        // Crash-recovery path: rebuild from live `agents` and `rooms` tables.
        let mut unreadable: Vec<(String, String, String)> = Vec::new();
        let mut agents = Vec::new();
        {
            let mut stmt =
                conn.prepare("SELECT name, record_json FROM agents ORDER BY name_folded")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (name, raw) = row?;
                match serde_json::from_str::<AgentRec>(&raw) {
                    Ok(rec) => agents.push(rec),
                    Err(e) => unreadable.push((format!("agent:{name}"), e.to_string(), raw)),
                }
            }
        }
        let mut rooms = Vec::new();
        {
            let mut stmt =
                conn.prepare("SELECT name, record_json FROM rooms ORDER BY name_folded")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (name, raw) = row?;
                match serde_json::from_str::<RoomRec>(&raw) {
                    Ok(rec) => rooms.push(rec),
                    Err(e) => unreadable.push((name, e.to_string(), raw)),
                }
            }
        }
        // Topics written on their own after the room's row are newer.
        {
            let mut stmt = conn.prepare("SELECT name_folded, record_json FROM room_topics")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut saved = std::collections::HashMap::new();
            for row in rows {
                let (folded, raw) = row?;
                // An unreadable topics row leaves the room's own topics.
                if let Ok(rec) = serde_json::from_str::<TopicsRec>(&raw) {
                    saved.insert(folded, rec);
                }
            }
            for room in &mut rooms {
                if let Some(rec) = saved.remove(&room.name.to_ascii_lowercase()) {
                    room.set_topics(rec);
                }
            }
        }
        // A row that does not parse is set aside as the raw text it is, before
        // anything can save over the tables: it is not silently skipped.
        drop(conn);
        for (name, why, raw) in &unreadable {
            self.quarantine_raw(name, &format!("unreadable record: {why}"), raw, now_ms)?;
        }
        if agents.is_empty() && rooms.is_empty() {
            return Ok(None);
        }
        let snap = Snapshot {
            version: snapshot::VERSION,
            next_id: stored_next_id,
            messages_sent: 0,
            agents,
            holds: Vec::new(),
            messages: Vec::new(),
            rooms,
            operator_keys: stored_keys,
            set_aside: Vec::new(),
        };
        Ok(Some(snapshot::rebuild(snap, homes)))
    }

    /// Clear transient runtime tables (`state_snapshot`, `agents`, `rooms`)
    /// for ephemeral mode (`MENTISCHAT_PERSIST=0`), preserving historical
    /// statistics tables.
    pub(super) fn clear_runtime_state(&self) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute("DELETE FROM state_snapshot", [])?;
        tx.execute("DELETE FROM agents", [])?;
        tx.execute("DELETE FROM rooms", [])?;
        tx.execute("DELETE FROM room_topics", [])?;
        tx.execute("DELETE FROM mail_journal", [])?;
        tx.commit()?;
        if let Some(path) = &self.path {
            self.checkpoint(&conn, path);
        }
        Ok(())
    }

    /// True when a clean shutdown left a full snapshot, which is then the
    /// authority for the mail it holds.
    pub(super) fn has_clean_snapshot(&self) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row("SELECT 1 FROM state_snapshot WHERE id = 1", [], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Set the journal's commit durability (`PRAGMA synchronous`).
    pub(super) fn set_sync(&self, sync: super::journal::JournalSync) -> Result<(), StoreError> {
        if self.outer.load(std::sync::atomic::Ordering::Acquire) {
            // A pragma cannot change inside the start's transaction: applied
            // when it commits.
            *self.pending_sync.lock() = Some(sync.pragma());
            return Ok(());
        }
        let conn = self.conn.lock();
        conn.pragma_update(None, "synchronous", sync.pragma())?;
        Ok(())
    }

    /// Commit one batch of journal ops in a single transaction (the commit
    /// boundary) and advance the persisted id watermark to `next_id`. Message
    /// ops are read from the live message now: a dead one deletes its row, a
    /// live one inserts it or moves its read mark forward, so retrying a
    /// batch changes nothing.
    pub(super) fn commit_journal(
        &self,
        ops: &[super::journal::Op],
        rooms: &[RoomRec],
        now_ms: u64,
        next_id: u64,
    ) -> Result<(), StoreError> {
        use super::journal::Op;
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        {
            let mut upsert = tx.prepare(UPSERT_MAIL_SQL)?;
            let mut delete = tx.prepare("DELETE FROM mail_journal WHERE id = ?1")?;
            let mut forget = tx.prepare("DELETE FROM mail_journal WHERE to_folded = ?1")?;
            let mut compact =
                tx.prepare("DELETE FROM mail_journal WHERE read_ms != 0 AND read_ms < ?1")?;
            for op in ops {
                match op {
                    Op::Upsert(m) => {
                        if let Some(record) = m.retry.upgrade() {
                            receipt_tx(&tx, &record, now_ms)?;
                        }
                        note_counter_tx(&tx, &m.from, &m.body)?;
                        if m.is_dead() {
                            delete.execute(params![m.id as i64])?;
                        } else {
                            upsert.execute(mail_params(
                                m.id,
                                &m.from,
                                &m.to,
                                &m.body,
                                m.created_ms,
                                m.read_at_ms().unwrap_or(0),
                            ))?;
                        }
                    }
                    Op::ForgetTo(folded) => {
                        tx.execute(
                            "DELETE FROM journal_receipts WHERE sender = ?1",
                            params![folded],
                        )?;
                        tx.execute(
                            "DELETE FROM meta WHERE key = ?1",
                            params![counter_key(folded)],
                        )?;
                        forget.execute(params![folded])?;
                    }
                    Op::Room(_, Some(record)) => receipt_tx(&tx, record, now_ms)?,
                    Op::Room(_, None) => {} // Coalesced into rooms above the transaction.
                    Op::Compact(cutoff) => {
                        tx.execute(
                            "DELETE FROM journal_receipts WHERE created_ms <= ?1",
                            params![now_ms as i64 - super::retry::WINDOW_MS as i64],
                        )?;
                        compact.execute(params![*cutoff as i64])?;
                    }
                }
            }
        }
        for room in rooms {
            Self::write_room(&tx, room, room_rec_is_encrypted(room), now_ms)?;
        }
        upsert_next_id_tx(&tx, next_id)?;
        tx.commit()?;
        mark_committed(rooms);
        for op in ops {
            if let Op::Room(_, Some(record)) = op {
                let _ = record.committed.set(());
            }
        }
        Ok(())
    }

    /// Replace the whole journal with `recs` in one transaction: the clean
    /// snapshot (or live memory after dropped ops) is the authority.
    pub(super) fn replace_journal(
        &self,
        recs: &[super::journal::MailRec],
        rooms: &[RoomRec],
        now_ms: u64,
        next_id: u64,
        counted_start: Option<u64>,
    ) -> Result<(), StoreError> {
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute("DELETE FROM mail_journal", [])?;
        {
            let mut upsert = tx.prepare(UPSERT_MAIL_SQL)?;
            for rec in recs {
                if let Some(record) = &rec.retry {
                    receipt_tx(&tx, record, now_ms)?;
                }
                note_counter_tx(&tx, &rec.from, &rec.body)?;
                upsert.execute(mail_params(
                    rec.id,
                    &rec.from,
                    &rec.to,
                    &rec.body,
                    rec.created_ms,
                    rec.read_ms,
                ))?;
            }
        }
        // The rewrite is now the authority: a clean snapshot (kept until
        // here, see `Bus::with_journaled_store`) goes in the same commit.
        tx.execute("DELETE FROM state_snapshot WHERE id = 1", [])?;
        for room in rooms {
            Self::write_room(&tx, room, room_rec_is_encrypted(room), now_ms)?;
        }
        upsert_next_id_tx(&tx, next_id)?;
        if let Some(started_ms) = counted_start {
            // Readiness: the start is counted in the same commit.
            daemon_start_tx(&tx, started_ms)?;
        }
        tx.commit()?;
        mark_committed(rooms);
        Ok(())
    }

    /// The highest signed direct-message counter journaled per sender
    /// (folded name), which outlives the mail rows themselves.
    pub(super) fn load_direct_counters(&self) -> Result<Vec<(String, u64)>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT key, value FROM meta WHERE key LIKE 'direct_counter:%'")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, value) = row?;
            if let (Some(name), Ok(n)) = (key.strip_prefix("direct_counter:"), value.parse::<u64>())
            {
                out.push((name.to_string(), n));
            }
        }
        Ok(out)
    }

    /// How long one statement waits for a locked database from now on.
    pub(super) fn set_busy_timeout(&self, wait: std::time::Duration) {
        let _ = self.conn.lock().busy_timeout(wait);
    }

    /// Delete the clean-shutdown snapshot row (it was just imported into the
    /// live tables and must not be restored over newer state by a crash).
    pub(super) fn clear_snapshot(&self) -> Result<(), StoreError> {
        self.conn
            .lock()
            .execute("DELETE FROM state_snapshot WHERE id = 1", [])?;
        Ok(())
    }

    /// Delete every journal row (the journal is off for this run).
    pub(super) fn clear_journal(&self) -> Result<(), StoreError> {
        self.conn
            .lock()
            .execute_batch("DELETE FROM mail_journal; DELETE FROM journal_receipts;")?;
        Ok(())
    }

    /// Journal-off start, committed: the clean-stop snapshot (read into memory
    /// at attach) and the journal rows an earlier run left are deleted in one
    /// transaction, so a failure keeps both.
    pub(super) fn consume_for_journal_off(&self, started_ms: u64) -> Result<(), StoreError> {
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        tx.execute_batch(
            "DELETE FROM state_snapshot WHERE id = 1; DELETE FROM mail_journal; \
             DELETE FROM journal_receipts;",
        )?;
        daemon_start_tx(&tx, started_ms)?;
        tx.commit()?;
        Ok(())
    }

    /// Restore only live receipts belonging to the current registration.
    pub(super) fn restore_receipts(
        &self,
        state: &super::State,
        now: u64,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT sender,receipt FROM journal_receipts WHERE created_ms > ?1 ORDER BY sender,id",
        )?;
        let rows = stmt.query_map([now as i64 - super::retry::WINDOW_MS as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (sender, json) = row?;
            let Some(agent) = state.roster.get(&sender) else {
                continue;
            };
            let record: super::retry::Record =
                serde_json::from_str(&json).map_err(|e| StoreError::Io(io::Error::other(e)))?;
            if record.created >= agent.inner.lock().registered_ms {
                // Startup owns the bus exclusively.
                if let Ok(mut cache) = agent.receipts.try_lock() {
                    let _ = record.committed.set(());
                    std::sync::Arc::new(record).remember(&mut cache);
                }
            }
        }
        Ok(())
    }

    /// Every journaled message, oldest id first.
    pub(super) fn load_journal(&self) -> Result<Vec<super::journal::MailRec>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, from_name, to_name, body, created_ms, read_ms
             FROM mail_journal ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(super::journal::MailRec {
                retry: None,
                id: row.get::<_, i64>(0)? as u64,
                from: row.get(1)?,
                to: row.get(2)?,
                body: row.get(3)?,
                created_ms: row.get::<_, i64>(4)? as u64,
                read_ms: row.get::<_, i64>(5)? as u64,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Rows in the journal.
    pub(super) fn journal_len(&self) -> Result<u64, StoreError> {
        let conn = self.conn.lock();
        Ok(
            conn.query_row("SELECT COUNT(*) FROM mail_journal", [], |r| {
                r.get::<_, i64>(0)
            })? as u64,
        )
    }

    /// Flush all pending in-memory telemetry deltas into SQLite in one batched
    /// transaction, also persisting the monotonic `next_id` message watermark.
    pub(super) fn flush_telemetry(
        &self,
        telemetry: &Telemetry,
        next_id: u64,
    ) -> Result<(), StoreError> {
        self.flush_batch(telemetry, next_id, next_id > 1)
    }

    /// History needs the watermark only alongside new counts. Wait even
    /// when the shards look empty, since another flush may own their data.
    pub(super) fn flush_pending(
        &self,
        telemetry: &Telemetry,
        next_id: u64,
    ) -> Result<(), StoreError> {
        self.flush_batch(telemetry, next_id, false)
    }

    fn flush_batch(
        &self,
        telemetry: &Telemetry,
        next_id: u64,
        write_watermark_if_idle: bool,
    ) -> Result<(), StoreError> {
        let _flush = self.flush.lock();
        if !write_watermark_if_idle && !telemetry.has_pending() {
            return Ok(());
        }
        let batch = telemetry.take();
        let written = self.write_telemetry(&batch, next_id);
        if written.is_err() {
            // Nothing was committed: keep the counts for the next flush.
            telemetry.restore(batch);
        }
        written
    }

    /// Write `batch` and the `next_id` watermark in one transaction.
    fn write_telemetry(&self, batch: &PendingTelemetry, next_id: u64) -> Result<(), StoreError> {
        // A fault injected for tests fails where a real write would: after
        // the counts were taken.
        self.injected()?;
        let mut conn = self.conn.lock();
        let tx = conn.savepoint()?;
        if next_id > 1 {
            upsert_next_id_tx(&tx, next_id)?;
        }
        if !batch.buckets.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO stats_buckets(
                    bucket_ms, msgs_sent, msgs_delivered, direct_sent, room_sent,
                    bytes_sent, ws_pushes, ws_connects, rooms_created, rooms_deleted,
                    latency_samples, latency_sum_us, latency_max_us,
                    lat_lt_1ms, lat_1_5ms, lat_5_25ms, lat_25_100ms, lat_100_500ms, lat_ge_500ms
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
                 ON CONFLICT(bucket_ms) DO UPDATE SET
                    msgs_sent = msgs_sent + excluded.msgs_sent,
                    msgs_delivered = msgs_delivered + excluded.msgs_delivered,
                    direct_sent = direct_sent + excluded.direct_sent,
                    room_sent = room_sent + excluded.room_sent,
                    bytes_sent = bytes_sent + excluded.bytes_sent,
                    ws_pushes = ws_pushes + excluded.ws_pushes,
                    ws_connects = ws_connects + excluded.ws_connects,
                    rooms_created = rooms_created + excluded.rooms_created,
                    rooms_deleted = rooms_deleted + excluded.rooms_deleted,
                    latency_samples = latency_samples + excluded.latency_samples,
                    latency_sum_us = latency_sum_us + excluded.latency_sum_us,
                    latency_max_us = MAX(latency_max_us, excluded.latency_max_us),
                    lat_lt_1ms = lat_lt_1ms + excluded.lat_lt_1ms,
                    lat_1_5ms = lat_1_5ms + excluded.lat_1_5ms,
                    lat_5_25ms = lat_5_25ms + excluded.lat_5_25ms,
                    lat_25_100ms = lat_25_100ms + excluded.lat_25_100ms,
                    lat_100_500ms = lat_100_500ms + excluded.lat_100_500ms,
                    lat_ge_500ms = lat_ge_500ms + excluded.lat_ge_500ms",
            )?;
            let mut hourly = tx.prepare(
                "INSERT INTO stats_hours(hour_ms, msgs_sent, direct_sent, room_sent)
                 VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(hour_ms) DO UPDATE SET
                    msgs_sent = msgs_sent + excluded.msgs_sent,
                    direct_sent = direct_sent + excluded.direct_sent,
                    room_sent = room_sent + excluded.room_sent",
            )?;
            for (bucket_ms, d) in &batch.buckets {
                if d.msgs_sent > 0 {
                    hourly.execute(params![
                        (bucket_ms / HOUR_MS * HOUR_MS) as i64,
                        d.msgs_sent as i64,
                        d.direct_sent as i64,
                        d.room_sent as i64
                    ])?;
                }
                stmt.execute(params![
                    *bucket_ms as i64,
                    d.msgs_sent as i64,
                    d.msgs_delivered as i64,
                    d.direct_sent as i64,
                    d.room_sent as i64,
                    d.bytes_sent as i64,
                    d.ws_pushes as i64,
                    d.ws_connects as i64,
                    d.rooms_created as i64,
                    d.rooms_deleted as i64,
                    d.latency_samples as i64,
                    d.latency_sum_us as i64,
                    d.latency_max_us as i64,
                    d.lat_buckets[0] as i64,
                    d.lat_buckets[1] as i64,
                    d.lat_buckets[2] as i64,
                    d.lat_buckets[3] as i64,
                    d.lat_buckets[4] as i64,
                    d.lat_buckets[5] as i64,
                ])?;
            }
        }
        if !batch.rooms.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO room_stats(
                    room_folded, room_name, private, msgs_sent, msgs_delivered,
                    bytes_sent, joins, invites, kicks, bans, created_ms, last_active_ms
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
                 ON CONFLICT(room_folded) DO UPDATE SET
                    room_name = excluded.room_name,
                    private = MAX(private, excluded.private),
                    msgs_sent = msgs_sent + excluded.msgs_sent,
                    msgs_delivered = msgs_delivered + excluded.msgs_delivered,
                    bytes_sent = bytes_sent + excluded.bytes_sent,
                    joins = joins + excluded.joins,
                    invites = invites + excluded.invites,
                    kicks = kicks + excluded.kicks,
                    bans = bans + excluded.bans,
                    last_active_ms = MAX(last_active_ms, excluded.last_active_ms)",
            )?;
            for (folded, r) in &batch.rooms {
                stmt.execute(params![
                    &**folded,
                    r.room_name,
                    i64::from(r.private),
                    r.msgs_sent as i64,
                    r.msgs_delivered as i64,
                    r.bytes_sent as i64,
                    r.joins as i64,
                    r.invites as i64,
                    r.kicks as i64,
                    r.bans as i64,
                    r.first_ms as i64,
                    r.last_ms as i64,
                ])?;
            }
        }
        if !batch.agents.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO agent_stats(
                    agent_folded, agent_name, provider, description,
                    msgs_sent, msgs_received, direct_sent, room_sent,
                    bytes_sent, ws_connects, first_seen_ms, last_seen_ms
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
                 ON CONFLICT(agent_folded) DO UPDATE SET
                    agent_name = excluded.agent_name,
                    provider = COALESCE(excluded.provider, provider),
                    description = COALESCE(excluded.description, description),
                    msgs_sent = msgs_sent + excluded.msgs_sent,
                    msgs_received = msgs_received + excluded.msgs_received,
                    direct_sent = direct_sent + excluded.direct_sent,
                    room_sent = room_sent + excluded.room_sent,
                    bytes_sent = bytes_sent + excluded.bytes_sent,
                    ws_connects = ws_connects + excluded.ws_connects,
                    last_seen_ms = MAX(last_seen_ms, excluded.last_seen_ms)",
            )?;
            for (folded, a) in &batch.agents {
                stmt.execute(params![
                    &**folded,
                    a.agent_name,
                    a.provider,
                    a.description,
                    a.msgs_sent as i64,
                    a.msgs_received as i64,
                    a.direct_sent as i64,
                    a.room_sent as i64,
                    a.bytes_sent as i64,
                    a.ws_connects as i64,
                    a.first_ms as i64,
                    a.last_ms as i64,
                ])?;
            }
        }
        if !batch.events.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO events(ts_ms, kind, actor, room, detail)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
            )?;
            for e in &batch.events {
                stmt.execute(params![e.ts_ms as i64, e.kind, e.actor, e.room, e.detail])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Prune statistics buckets, stale room/agent stat rows older than 30 days
    /// (and excess rows beyond [`MAX_STAT_ROWS`]), and keep the newest
    /// [`MAX_AUDIT_EVENTS`] audit rows.
    pub(super) fn prune_old_stats(&self, now_ms: u64) -> Result<(), StoreError> {
        self.injected()?;
        let cutoff = now_ms.saturating_sub(STATS_RETENTION_MS) as i64;
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM stats_buckets WHERE bucket_ms < ?1",
            params![cutoff],
        )?;
        conn.execute(
            "DELETE FROM room_stats WHERE last_active_ms < ?1",
            params![cutoff],
        )?;
        conn.execute(
            "DELETE FROM room_stats WHERE room_folded NOT IN (
                 SELECT room_folded FROM room_stats ORDER BY last_active_ms DESC LIMIT ?1
             )",
            params![MAX_STAT_ROWS],
        )?;
        conn.execute(
            "DELETE FROM agent_stats WHERE last_seen_ms < ?1",
            params![cutoff],
        )?;
        conn.execute(
            "DELETE FROM agent_stats WHERE agent_folded NOT IN (
                 SELECT agent_folded FROM agent_stats ORDER BY last_seen_ms DESC LIMIT ?1
             )",
            params![MAX_STAT_ROWS],
        )?;
        conn.execute(
            "DELETE FROM events WHERE id NOT IN (SELECT id FROM events ORDER BY id DESC LIMIT ?1)",
            params![MAX_AUDIT_EVENTS],
        )?;
        Ok(())
    }

    /// Return active hours in the last ten 365-day years including this
    /// UTC hour. Bound the indexed range and row count independently so
    /// even malformed timestamps cannot inflate the response.
    pub(super) fn stats_hours(&self, now_ms: u64) -> Result<Vec<[u64; 4]>, StoreError> {
        const HOURS: u64 = 10 * 365 * 24;
        let current = now_ms / HOUR_MS * HOUR_MS;
        let first = current.saturating_sub((HOURS - 1) * HOUR_MS);
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT hour_ms, msgs_sent, direct_sent, room_sent
             FROM stats_hours WHERE hour_ms BETWEEN ?1 AND ?2 AND msgs_sent > 0
             ORDER BY hour_ms DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map([first as i64, current as i64, HOURS as i64], |row| {
            let g = |i: usize| row.get::<_, i64>(i).map(|v| v.max(0) as u64);
            Ok([g(0)?, g(1)?, g(2)?, g(3)?])
        })?;
        let mut hours = rows.collect::<Result<Vec<_>, _>>()?;
        hours.reverse();
        Ok(hours)
    }

    /// Query a complete [`StatsReport`] for `window`, after flushing pending
    /// in-memory telemetry so numbers are live to the millisecond.
    pub(super) fn stats_report(
        &self,
        telemetry: &Telemetry,
        window: StatsWindow,
        now_ms: u64,
        next_id: u64,
    ) -> Result<StatsReport, StoreError> {
        self.flush_telemetry(telemetry, next_id)?;
        let cutoff = window.cutoff_ms(now_ms) as i64;
        let conn = self.conn.lock();

        let daemon_starts: u64 = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'daemon_starts'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);

        let (totals, lat_summary) = {
            let mut stmt = conn.prepare(
                "SELECT
                    COALESCE(SUM(msgs_sent), 0),
                    COALESCE(SUM(msgs_delivered), 0),
                    COALESCE(SUM(direct_sent), 0),
                    COALESCE(SUM(room_sent), 0),
                    COALESCE(SUM(bytes_sent), 0),
                    COALESCE(SUM(ws_pushes), 0),
                    COALESCE(SUM(ws_connects), 0),
                    COALESCE(SUM(rooms_created), 0),
                    COALESCE(SUM(rooms_deleted), 0),
                    COALESCE(MAX(msgs_sent), 0),
                    COALESCE(SUM(latency_samples), 0),
                    COALESCE(SUM(latency_sum_us), 0),
                    COALESCE(MAX(latency_max_us), 0),
                    COALESCE(SUM(lat_lt_1ms), 0),
                    COALESCE(SUM(lat_1_5ms), 0),
                    COALESCE(SUM(lat_5_25ms), 0),
                    COALESCE(SUM(lat_25_100ms), 0),
                    COALESCE(SUM(lat_100_500ms), 0),
                    COALESCE(SUM(lat_ge_500ms), 0)
                 FROM stats_buckets WHERE bucket_ms >= ?1",
            )?;
            stmt.query_row(params![cutoff], |row| {
                let g = |i: usize| row.get::<_, i64>(i).map(|v| v.max(0) as u64);
                let latency = LatencySummary::from_counts(
                    g(10)?,
                    g(11)?,
                    g(12)?,
                    [g(13)?, g(14)?, g(15)?, g(16)?, g(17)?, g(18)?],
                );
                let totals = StatsTotals {
                    msgs_sent: g(0)?,
                    msgs_delivered: g(1)?,
                    direct_sent: g(2)?,
                    room_sent: g(3)?,
                    bytes_sent: g(4)?,
                    ws_pushes: g(5)?,
                    ws_connects: g(6)?,
                    rooms_created: g(7)?,
                    rooms_deleted: g(8)?,
                    peak_msgs_per_min: g(9)?,
                    latency: latency.clone(),
                };
                Ok((totals, latency))
            })?
        };
        let _ = lat_summary;

        let mut timeline = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT bucket_ms, msgs_sent, msgs_delivered, direct_sent, room_sent,
                        bytes_sent, ws_pushes, ws_connects, latency_samples, latency_sum_us
                 FROM (
                     SELECT bucket_ms, msgs_sent, msgs_delivered, direct_sent, room_sent,
                            bytes_sent, ws_pushes, ws_connects, latency_samples, latency_sum_us
                     FROM stats_buckets
                     WHERE bucket_ms >= ?1
                     ORDER BY bucket_ms DESC
                     LIMIT 240
                 ) ORDER BY bucket_ms ASC",
            )?;
            let rows = stmt.query_map(params![cutoff], |row| {
                let g = |i: usize| row.get::<_, i64>(i).map(|v| v.max(0) as u64);
                let samples = g(8)?;
                let sum_us = g(9)?;
                Ok(StatsBucket {
                    bucket_ms: g(0)?,
                    msgs_sent: g(1)?,
                    msgs_delivered: g(2)?,
                    direct_sent: g(3)?,
                    room_sent: g(4)?,
                    bytes_sent: g(5)?,
                    ws_pushes: g(6)?,
                    ws_connects: g(7)?,
                    avg_latency_us: sum_us.checked_div(samples).unwrap_or(0),
                })
            })?;
            for r in rows {
                timeline.push(r?);
            }
        }

        let mut top_rooms = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT room_name, private, msgs_sent, msgs_delivered, bytes_sent,
                        joins, invites, kicks, bans, created_ms, last_active_ms
                 FROM room_stats
                 ORDER BY msgs_sent DESC, last_active_ms DESC
                 LIMIT 25",
            )?;
            let rows = stmt.query_map([], |row| {
                let g = |i: usize| row.get::<_, i64>(i).map(|v| v.max(0) as u64);
                Ok(RoomStatRow {
                    room: row.get(0)?,
                    private: row.get::<_, i64>(1)? != 0,
                    msgs_sent: g(2)?,
                    msgs_delivered: g(3)?,
                    bytes_sent: g(4)?,
                    joins: g(5)?,
                    invites: g(6)?,
                    kicks: g(7)?,
                    bans: g(8)?,
                    created_ms: g(9)?,
                    last_active_ms: g(10)?,
                })
            })?;
            for r in rows {
                top_rooms.push(r?);
            }
        }

        let mut top_agents = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT agent_name, provider, description, msgs_sent, msgs_received,
                        direct_sent, room_sent, bytes_sent, ws_connects, first_seen_ms, last_seen_ms
                 FROM agent_stats
                 ORDER BY (msgs_sent + msgs_received) DESC, last_seen_ms DESC
                 LIMIT 25",
            )?;
            let rows = stmt.query_map([], |row| {
                let g = |i: usize| row.get::<_, i64>(i).map(|v| v.max(0) as u64);
                Ok(AgentStatRow {
                    agent: row.get(0)?,
                    provider: row.get(1)?,
                    description: row.get(2)?,
                    msgs_sent: g(3)?,
                    msgs_received: g(4)?,
                    direct_sent: g(5)?,
                    room_sent: g(6)?,
                    bytes_sent: g(7)?,
                    ws_connects: g(8)?,
                    first_seen_ms: g(9)?,
                    last_seen_ms: g(10)?,
                })
            })?;
            for r in rows {
                top_agents.push(r?);
            }
        }

        let mut recent_events = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, ts_ms, kind, actor, room, detail
                 FROM events
                 ORDER BY id DESC
                 LIMIT 50",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(AuditEvent {
                    id: row.get(0)?,
                    ts_ms: row.get::<_, i64>(1)?.max(0) as u64,
                    kind: row.get(2)?,
                    actor: row.get(3)?,
                    room: row.get(4)?,
                    detail: row.get(5)?,
                })
            })?;
            for r in rows {
                recent_events.push(r?);
            }
        }

        let db_bytes = self
            .path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .map_or(0, |m| m.len());

        Ok(StatsReport {
            window: window.as_str().to_string(),
            persistent: true,
            daemon_starts,
            db_bytes,
            totals,
            timeline,
            top_rooms,
            top_agents,
            recent_events,
        })
    }
}

/// The `user_version` stored in the database header at `path` (bytes 60 to
/// 64, big endian), read without opening SQLite so nothing is written, WAL
/// files included. `None` when the file is absent, empty or not a SQLite
/// database (SQLite will then create or reject it as before).
/// The `operator_keys` metadata row: a JSON array of hex keys. `None` when
/// there is no row.
///
/// # Errors
///
/// [`StoreError::Corrupt`] when the row is not a JSON array of valid public
/// keys: these are trust anchors, so a damaged list is an error, never an
/// empty or shorter one.
fn read_operator_keys(conn: &Connection) -> Result<Option<Vec<String>>, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'operator_keys'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let keys: Vec<String> = serde_json::from_str(&raw)
        .map_err(|_| StoreError::Corrupt("the list of operator keys is not readable".into()))?;
    for key in &keys {
        if key.parse::<crate::signed::PublicKey>().is_err() {
            return Err(StoreError::Corrupt(
                "the list of operator keys holds a value that is not a public key".into(),
            ));
        }
    }
    Ok(Some(keys))
}

/// Write the operator-key row inside `tx`: the keys already stored, then any
/// of `keys` it lacks (append-only: a key is never removed).
fn write_operator_keys(tx: &rusqlite::Connection, keys: &[String]) -> Result<(), StoreError> {
    let mut all = read_operator_keys(tx)?.unwrap_or_default();
    merge_keys(&mut all, keys);
    let json = serde_json::to_string(&all).map_err(|e| StoreError::Io(io::Error::other(e)))?;
    tx.execute(
        "INSERT INTO meta(key, value) VALUES('operator_keys', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![json],
    )?;
    Ok(())
}

/// Add to `into` the keys of `more` it lacks, keeping order.
fn merge_keys(into: &mut Vec<String>, more: &[String]) {
    for key in more {
        if !into.contains(key) {
            into.push(key.clone());
        }
    }
}

/// Fail [`StoreError::DevelopmentGrants`] when the store at `path` is an
/// older one (below the current schema) holding a room whose signed journal
/// has an unsigned `operator` or `operator_revoked` record, in its room rows
/// or its clean-stop snapshot. Reads only.
fn refuse_development_grants(path: &Path) -> Result<(), StoreError> {
    let Some(found) = stored_schema_version(path)? else {
        return Ok(());
    };
    if found >= SCHEMA_VERSION {
        return Ok(());
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has_grant = room_has_unsigned_grant;
    let name_of = room_label;
    let mut rooms: Vec<String> = Vec::new();
    let tolerant = |e: rusqlite::Error| match e {
        rusqlite::Error::SqliteFailure(_, Some(m)) if m.contains("no such table") => None,
        other => Some(StoreError::from(other)),
    };
    match conn.prepare("SELECT record_json FROM rooms") {
        Ok(mut stmt) => {
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                if let Ok(room) = serde_json::from_str::<serde_json::Value>(&row?) {
                    if has_grant(&room) {
                        rooms.push(name_of(&room));
                    }
                }
            }
        }
        Err(e) => {
            if let Some(e) = tolerant(e) {
                return Err(e);
            }
        }
    }
    let payload: Result<Option<String>, _> = conn
        .query_row("SELECT payload FROM state_snapshot WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional();
    match payload {
        Ok(Some(payload)) => {
            if let Ok(snap) = serde_json::from_str::<serde_json::Value>(&payload) {
                for room in snap
                    .get("rooms")
                    .and_then(|r| r.as_array())
                    .into_iter()
                    .flatten()
                {
                    if has_grant(room) {
                        rooms.push(name_of(room));
                    }
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            if let Some(e) = tolerant(e) {
                return Err(e);
            }
        }
    }
    rooms.sort();
    rooms.dedup();
    if rooms.is_empty() {
        Ok(())
    } else {
        Err(StoreError::DevelopmentGrants { rooms })
    }
}

/// Whether the room record `room` (JSON) has an unsigned `operator` or
/// `operator_revoked` record in its signed journal. A system room never
/// counts: its seats are derived from roles and the daemon rebuilds it on
/// restore, keeping only the operator's own seat.
fn room_has_unsigned_grant(room: &serde_json::Value) -> bool {
    let is_system = room
        .get("name")
        .and_then(|n| n.as_str())
        .is_some_and(|n| super::SystemRoom::of_folded(&n.to_ascii_lowercase()).is_some());
    !is_system
        && room
            .pointer("/signed/journal")
            .and_then(|j| j.as_array())
            .is_some_and(|journal| {
                journal.iter().any(|r| {
                    matches!(
                        r.get("kind").and_then(|k| k.as_str()),
                        Some("operator" | "operator_revoked")
                    )
                })
            })
}

/// The name of the room record `room` (JSON), `?` when it has none.
fn room_label(room: &serde_json::Value) -> String {
    room.get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("?")
        .to_string()
}

/// [`refuse_development_grants`] for a legacy `snapshot.json` (`bytes`), which
/// is an import source like the database's own rows and is checked the same
/// way before anything is opened, copied or removed.
///
/// # Errors
///
/// [`StoreError::DevelopmentGrants`] naming the rooms.
pub(super) fn refuse_development_grants_in_snapshot(bytes: &[u8]) -> Result<(), StoreError> {
    let Ok(snap) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Ok(());
    };
    let mut rooms: Vec<String> = snap
        .get("rooms")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter(|room| room_has_unsigned_grant(room))
        .map(room_label)
        .collect();
    rooms.sort();
    rooms.dedup();
    if rooms.is_empty() {
        Ok(())
    } else {
        Err(StoreError::DevelopmentGrants { rooms })
    }
}

/// The name of the copy [`Store::open`] makes before it upgrades the store at
/// `path`: the file's name and `.pre-0.6.0`, then `.2`, `.3`... for each later
/// upgrade, so a copy from an earlier round trip is never reused or replaced.
fn backup_name(path: &Path, attempt: u32) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".pre-0.6.0");
    if attempt > 1 {
        name.push(format!(".{attempt}"));
    }
    path.with_file_name(name)
}

/// Copy the store at `path` to a new private file, and check the copy, when
/// it is a database of an older schema that this build is about to upgrade.
/// Returns the copy's path, or `None` for a missing, empty, non-SQLite or
/// already current file.
///
/// The copy is a `VACUUM INTO` of a read-only connection (a consistent image
/// that includes the write-ahead log), into a file created with mode 0600, and
/// is verified: SQLite's integrity check passes and each table holds as many
/// rows as the original. A copy that fails either is removed and the upgrade
/// does not proceed.
fn backup_before_upgrade(path: &Path) -> Result<Option<(PathBuf, Option<PathBuf>)>, StoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(found) = stored_schema_version(path)? else {
        return Ok(None);
    };
    if found >= SCHEMA_VERSION {
        return Ok(None);
    }
    // One free pair: the database copy and the registry copy share a number,
    // and neither name may be taken, so a leftover of either kind is never
    // overwritten and a rollback finds matching files.
    let registry = path.with_file_name(super::keyring::KEY_REGISTRY_FILE);
    let (target, registry_copy) = (1u32..)
        .map(|n| (backup_name(path, n), backup_name(&registry, n)))
        .find(|(db, keys)| fs::symlink_metadata(db).is_err() && fs::symlink_metadata(keys).is_err())
        .expect("a free backup name exists");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)?;
    // Files this attempt created, so a failure removes those and no others.
    let mut created = vec![target.clone()];
    let made = (|| -> Result<(), StoreError> {
        let source = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        source.execute("VACUUM INTO ?1", params![target.to_string_lossy()])?;
        let copy =
            Connection::open_with_flags(&target, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let verdict: String = copy.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if verdict != "ok" {
            return Err(StoreError::BackupFailed(format!(
                "integrity check: {verdict}"
            )));
        }
        for table in ["agents", "rooms", "mail_journal", "state_snapshot", "meta"] {
            let count = |c: &Connection| -> Result<i64, StoreError> {
                match c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)) {
                    Ok(n) => Ok(n),
                    // A table an old release never made has no rows to lose.
                    Err(rusqlite::Error::SqliteFailure(_, Some(m)))
                        if m.contains("no such table") =>
                    {
                        Ok(0)
                    }
                    Err(e) => Err(e.into()),
                }
            };
            if count(&source)? != count(&copy)? {
                return Err(StoreError::BackupFailed(format!("table {table} differs")));
            }
        }
        Ok(())
    })();
    // The key registry goes with it, under the same number: a rollback that
    // restores the database must restore the bindings it was written with.
    let made = made.and_then(|()| {
        let wrote = copy_private(&registry, &registry_copy);
        // Ours unless the name turned out to be taken after all.
        let taken = matches!(&wrote, Err(e) if e.kind() == io::ErrorKind::AlreadyExists);
        if !taken && registry_copy.exists() {
            created.push(registry_copy.clone());
        }
        wrote.map_err(StoreError::Io)
    });
    if let Err(e) = made {
        for file in &created {
            let _ = fs::remove_file(file);
        }
        return Err(e);
    }
    let registry_written = created.contains(&registry_copy).then_some(registry_copy);
    Ok(Some((target, registry_written)))
}

/// An import must not replace durable state with a capture that left a live
/// room out: refuse, leaving the source as it was.
pub(super) fn refuse_unsaved(unsaved: &[String]) -> Result<(), StoreError> {
    if unsaved.is_empty() {
        return Ok(());
    }
    Err(StoreError::Corrupt(format!(
        "rooms that cannot be saved ({}); the import was refused and its source left as it was",
        unsaved.join(", ")
    )))
}

/// Copy `from` to the new file `to` with mode `0600` (nothing when `from` does
/// not exist). Fails rather than replace an existing `to`.
fn copy_private(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut source = match fs::File::open(from) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    io::copy(&mut source, &mut copy)?;
    copy.sync_all()
}

fn stored_schema_version(path: &Path) -> Result<Option<i64>, StoreError> {
    use std::io::Read;
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut header = [0u8; 100];
    if file.read_exact(&mut header).is_err() || !header.starts_with(b"SQLite format 3\0") {
        return Ok(None);
    }
    Ok(Some(i64::from(u32::from_be_bytes([
        header[60], header[61], header[62], header[63],
    ]))))
}

/// Fail [`StoreError::SchemaTooNew`] when the file at `path` was written by a
/// newer schema version. An older or zero version passes (and migrates).
fn refuse_newer_schema(path: &Path) -> Result<(), StoreError> {
    match stored_schema_version(path)? {
        Some(found) if found > SCHEMA_VERSION => Err(StoreError::SchemaTooNew {
            found,
            supported: SCHEMA_VERSION,
        }),
        _ => Ok(()),
    }
}

/// Set the connection up and bring the schema to the current version.
/// `upgrading` is true for a new or older store: the empty operator-key row
/// is written in the same transaction that marks the new version, so a store
/// at the current version always has the row, and one without it is damaged.
fn init_connection(
    conn: &Connection,
    file_backed: bool,
    opened_version: i64,
    staged: bool,
) -> Result<(), StoreError> {
    if file_backed {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(
        None,
        "busy_timeout",
        DEFAULT_BUSY_TIMEOUT.as_millis() as i64,
    )?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    if staged {
        // Everything the start writes, the schema upgrade included, is one
        // transaction that `Store::commit_outer` commits at readiness and
        // that a refused start rolls back by dropping the connection.
        conn.execute_batch("BEGIN IMMEDIATE")?;
    }
    conn.execute_batch(SCHEMA_SQL)?;
    if opened_version < SCHEMA_VERSION {
        // Never recreate missing key metadata on stores that already require it.
        let keys = if opened_version < OPERATOR_KEYS_VERSION {
            "INSERT OR IGNORE INTO meta(key, value) VALUES('operator_keys', '[]');"
        } else {
            ""
        };
        let steps = format!(
            "{keys}
             INSERT OR IGNORE INTO stats_hours(hour_ms, msgs_sent, direct_sent, room_sent)
             SELECT bucket_ms / {HOUR_MS} * {HOUR_MS}, SUM(msgs_sent), SUM(direct_sent), SUM(room_sent)
             FROM stats_buckets
             WHERE msgs_sent > 0 AND NOT EXISTS
                 (SELECT 1 FROM meta WHERE key = 'stats_hours_backfilled')
             GROUP BY 1;
             INSERT OR IGNORE INTO meta(key, value) VALUES('stats_hours_backfilled', '1');
             PRAGMA user_version = {SCHEMA_VERSION};"
        );
        if staged {
            conn.execute_batch(&steps)?;
        } else {
            conn.execute_batch(&format!("BEGIN; {steps} COMMIT;"))?;
        }
    }
    Ok(())
}

const UPSERT_MAIL_SQL: &str =
    "INSERT INTO mail_journal(id, from_name, to_name, to_folded, body, created_ms, read_ms)
     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
     ON CONFLICT(id) DO UPDATE SET read_ms = MAX(read_ms, excluded.read_ms)";

/// Upsert the `room_topics` row of the room `folded`.
fn write_topics(
    conn: &Connection,
    folded: &str,
    rec: &TopicsRec,
    now_ms: u64,
) -> Result<(), StoreError> {
    let json = serde_json::to_string(rec).map_err(|e| StoreError::Io(io::Error::other(e)))?;
    conn.execute(
        "INSERT INTO room_topics(name_folded, record_json, updated_ms) VALUES(?1, ?2, ?3)
         ON CONFLICT(name_folded) DO UPDATE SET
           record_json = excluded.record_json,
           updated_ms = excluded.updated_ms",
        params![folded, json, now_ms as i64],
    )?;
    Ok(())
}

/// The `meta` key holding a sender's highest journaled signed counter.
fn counter_key(folded: &str) -> String {
    format!("direct_counter:{folded}")
}

/// Raise the sender's persisted signed-send counter to the one in `body`, if
/// it is a signed envelope. Kept in `meta`, not on the mail row, so it
/// survives the row being read, pruned or compacted: the counter must never
/// go backwards across a crash or a replayed envelope is accepted again.
fn note_counter_tx(tx: &rusqlite::Connection, from: &str, body: &str) -> Result<(), StoreError> {
    let Ok(env) = crate::signed::Envelope::parse(body) else {
        return Ok(());
    };
    tx.execute(
        "INSERT INTO meta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = CASE
            WHEN CAST(excluded.value AS INTEGER) > CAST(value AS INTEGER)
            THEN excluded.value ELSE value END",
        params![
            counter_key(&from.to_ascii_lowercase()),
            env.counter.to_string()
        ],
    )?;
    Ok(())
}

/// Count a daemon start and record when, inside `tx`: the last fallible
/// write of the readiness commit, so a failure rolls the whole commit back.
fn daemon_start_tx(tx: &rusqlite::Connection, now_ms: u64) -> Result<u64, StoreError> {
    let prev: u64 = tx
        .query_row(
            "SELECT value FROM meta WHERE key = 'daemon_starts'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let next = prev.saturating_add(1);
    tx.execute(
        "INSERT INTO meta(key, value) VALUES('daemon_starts', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![next.to_string()],
    )?;
    tx.execute(
        "INSERT INTO meta(key, value) VALUES('last_started_ms', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![now_ms.to_string()],
    )?;
    Ok(next)
}

fn mark_committed(rooms: &[RoomRec]) {
    for r in rooms
        .iter()
        .flat_map(|room| &room.messages)
        .filter_map(|msg| msg.retry.as_ref())
    {
        let _ = r.committed.set(());
    }
}

fn receipt_tx(
    conn: &Connection,
    record: &super::retry::Record,
    now: u64,
) -> Result<(), StoreError> {
    if now.saturating_sub(record.created) >= super::retry::WINDOW_MS {
        return Ok(());
    }
    let sender = record.receipt.from.to_ascii_lowercase();
    let json = serde_json::to_string(record).map_err(|e| StoreError::Io(io::Error::other(e)))?;
    if conn
        .prepare("INSERT OR IGNORE INTO journal_receipts VALUES (?1,?2,?3,?4)")?
        .execute(params![
            sender,
            record.id as i64,
            record.created as i64,
            json
        ])?
        != 0
    {
        conn.execute(
            "DELETE FROM journal_receipts WHERE sender=?1 AND id <=
             (SELECT id FROM journal_receipts WHERE sender=?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![sender, super::retry::CAP as i64],
        )?;
    }
    Ok(())
}

fn mail_params<'a>(
    id: u64,
    from: &'a str,
    to: &'a str,
    body: &'a str,
    created_ms: u64,
    read_ms: u64,
) -> (i64, &'a str, &'a str, String, &'a str, i64, i64) {
    (
        id as i64,
        from,
        to,
        to.to_ascii_lowercase(),
        body,
        created_ms as i64,
        read_ms as i64,
    )
}

/// True when a serialized room was founded end-to-end encrypted: its signed
/// `create` is marked `secure`. The same answer as the live room's flag.
fn room_rec_is_encrypted(room: &RoomRec) -> bool {
    room.signed.as_ref().is_some_and(|s| {
        s.journal
            .first()
            .is_some_and(|op| op.kind == "create" && op.secure == Some(true))
    })
}

/// Advance the persisted `next_id` watermark monotonically inside a transaction.
fn upsert_next_id_tx(tx: &rusqlite::Connection, next_id: u64) -> Result<(), StoreError> {
    let prev: u64 = tx
        .query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let max_id = prev.max(next_id).max(1);
    tx.execute(
        "INSERT INTO meta(key, value) VALUES('next_id', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![max_id.to_string()],
    )?;
    Ok(())
}

/// Tighten permissions on SQLite WAL/SHM sidecar files to `0600` when present.
fn restrict_sidecar_perms(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let sidecar = std::path::PathBuf::from(os);
        let _ = fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;
    use std::sync::Arc;

    const T: u64 = 1_700_000_000_000;

    /// Many threads, so many shards: every count arrives exactly once, and
    /// one name written in two cases is one row.
    #[test]
    fn counts_from_many_threads_are_exact_and_names_fold() {
        let telemetry = Arc::new(Telemetry::default());
        let (threads, rounds) = (12u64, 2_000u64);
        let workers: Vec<_> = (0..threads)
            .map(|i| {
                let telemetry = telemetry.clone();
                std::thread::spawn(move || {
                    let (vega, hall) = if i % 2 == 0 {
                        ("Vega", "Hall")
                    } else {
                        ("vega", "hall")
                    };
                    for _ in 0..rounds {
                        telemetry.record_direct_send(vega, 3, T);
                        telemetry.record_room_sends(vega, hall, false, 2, 10, T);
                        let page = [(Some(hall), T - 2), (Some(hall), T - 1), (None, T)];
                        telemetry.record_deliveries("Orion", page, i % 3 == 0, T);
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        assert!(telemetry.has_pending());
        let taken = telemetry.take();
        assert!(!telemetry.has_pending(), "a take empties every shard");

        let n = threads * rounds;
        let vega = &taken.agents["vega"];
        assert_eq!(
            (
                vega.msgs_sent,
                vega.direct_sent,
                vega.room_sent,
                vega.bytes_sent
            ),
            (3 * n, n, 2 * n, 13 * n)
        );
        assert_eq!(taken.agents["orion"].msgs_received, 3 * n);
        assert_eq!(
            taken.agents.len(),
            2,
            "{:?}",
            taken.agents.keys().collect::<Vec<_>>()
        );
        let hall = &taken.rooms["hall"];
        assert_eq!(
            (hall.msgs_sent, hall.msgs_delivered, hall.bytes_sent),
            (2 * n, 2 * n, 10 * n)
        );
        assert_eq!(taken.rooms.len(), 1);

        let b = &taken.buckets[&bucket_of(T)];
        let pushed = (0..threads).filter(|i| i % 3 == 0).count() as u64 * rounds * 3;
        assert_eq!(
            (b.msgs_sent, b.msgs_delivered, b.ws_pushes),
            (3 * n, 3 * n, pushed)
        );
        assert_eq!(
            (b.latency_samples, b.latency_sum_us, b.latency_max_us),
            (3 * n, 3_000 * n, 2_000)
        );
        assert_eq!(b.lat_buckets[0] + b.lat_buckets[1], 3 * n);
    }

    /// Deliveries count once per message for each room, also when the rooms
    /// of a page alternate.
    #[test]
    fn a_page_counts_every_room_it_touches() {
        let telemetry = Telemetry::default();
        let page = [
            (Some("a"), T),
            (Some("b"), T),
            (Some("a"), T),
            (None, T),
            (Some("a"), T),
        ];
        telemetry.record_deliveries("Orion", page, false, T);
        telemetry.record_deliveries("Orion", [], false, T);
        let taken = telemetry.take();
        assert_eq!(taken.rooms["a"].msgs_delivered, 3);
        assert_eq!(taken.rooms["b"].msgs_delivered, 1);
        assert_eq!(taken.agents["orion"].msgs_received, 5);
        assert_eq!(taken.buckets[&bucket_of(T)].msgs_delivered, 5);
        telemetry.record_room_sends("Orion", "a", false, 0, 0, T);
        assert!(
            !telemetry.has_pending(),
            "an empty page or batch records nothing"
        );
    }

    /// Metadata and events are rare records: the merge keeps the newest
    /// metadata over the counts' empty fields, and the events in order.
    #[test]
    fn metadata_events_and_privacy_survive_the_merge() {
        let telemetry = Arc::new(Telemetry::default());
        telemetry.record_agent_meta("Vega", Some("anthropic"), Some("tester"), T);
        telemetry.record_room_created("Den", true, "Vega", T);
        telemetry.record_room_membership("den", "join", Some("Orion"), None, T + 1);
        {
            let telemetry = telemetry.clone();
            std::thread::spawn(move || {
                telemetry.record_direct_send("VEGA", 1, T + 5);
                telemetry.record_room_sends("Vega", "den", false, 1, 1, T + 5);
            })
            .join()
            .unwrap();
        }
        let merged = telemetry.merged();
        assert!(telemetry.has_pending(), "merged leaves everything pending");
        let taken = telemetry.take();
        assert_eq!(merged.agents.len(), taken.agents.len());

        let vega = &taken.agents["vega"];
        assert_eq!(
            (
                vega.provider.as_deref(),
                vega.description.as_deref(),
                vega.msgs_sent
            ),
            (Some("anthropic"), Some("tester"), 2)
        );
        assert_eq!((vega.first_ms, vega.last_ms), (T, T + 5));
        let den = &taken.rooms["den"];
        assert!(den.private, "a room created private stays private");
        assert_eq!(
            (den.joins, den.msgs_sent, den.first_ms, den.last_ms),
            (1, 1, T, T + 5)
        );
        let kinds: Vec<_> = taken.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["room_created", "join"]);
    }

    /// Regression: a flush that failed after taking the counts dropped them,
    /// so a busy or full disk lost up to one flush interval of statistics and
    /// audit events. They go back, ahead of anything recorded meanwhile, and
    /// the next flush writes them once.
    #[test]
    fn a_failed_flush_keeps_its_counts_for_the_next() {
        let store = Store::open_in_memory().unwrap();
        let telemetry = Telemetry::default();
        telemetry.record_direct_send("Vega", 5, T);
        telemetry.record_event("first", Some("Vega"), None, None, T);

        store.inject_fault(Some(super::super::health::StoreFault::Busy));
        store
            .flush_telemetry(&telemetry, 7)
            .expect_err("the store is busy");
        telemetry.record_direct_send("vega", 5, T);
        telemetry.record_event("second", Some("Vega"), None, None, T);

        store.inject_fault(None);
        store.flush_telemetry(&telemetry, 7).unwrap();
        assert!(!telemetry.has_pending());
        let report = store
            .stats_report(&telemetry, StatsWindow::All, T, 7)
            .unwrap();
        assert_eq!((report.totals.msgs_sent, report.totals.bytes_sent), (2, 10));
        assert_eq!(report.top_agents.len(), 1);
        assert_eq!(report.top_agents[0].msgs_sent, 2);
        let kinds: Vec<_> = report
            .recent_events
            .iter()
            .rev()
            .map(|e| e.kind.as_str())
            .collect();
        assert_eq!(kinds, ["first", "second"], "events keep their order");
    }
}
