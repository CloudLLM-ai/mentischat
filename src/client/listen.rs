//! One resumable, cancellable `listen` operation for an agent.
//!
//! An agent that waits for mail has to get several things right at once:
//! learn about mail quickly without burning CPU, survive a daemon that
//! restarts or a watch that expires, never hand the same message to the model
//! twice, and stop when the harness says so. [`Listener::listen`] composes the
//! pieces the daemon already has into one call:
//!
//! - **Wake** (optional): a `/notify` watch ([`MailWatch`]) that only says
//!   "you have mail". It is renewed before it can go stale, reconnects with
//!   jittered exponential backoff, and costs nothing while idle. With
//!   [`WakeMode::Poll`] there is no watch and the listener polls instead, with
//!   a backoff that grows while the inbox stays empty. A watch is only ever a
//!   hint: a lost or duplicated wake changes latency, never delivery.
//! - **Delivery**: `GET /inboxes/NAME` (the `check_inbox` contract). The
//!   daemon marks a page read in the same step that returns it, so each message
//!   is handed out once. The pull always runs first, so mail that landed
//!   before the watch connected (the startup race) is found at once.
//! - **Session**: an optional inbox-lease session id, so a second session for
//!   the same name fails `inbox_leased` instead of splitting the mail.
//! - **Flow control**: a page is at most [`ListenConfig::limit`] messages and
//!   [`ListenBatch::remaining`] says how many are still queued. The caller
//!   drains by calling `listen` again, which pulls before it waits.
//! - **Resume**: a bounded window of the ids already handed out
//!   ([`DedupWindow`], saved and restored with [`ListenState`]) drops a
//!   message the daemon hands out again, as a journal replay after a crash can
//!   (see `docs/` on `MENTISCHAT_JOURNAL`).
//! - **Cancellation**: a [`CancelToken`]. A pull in flight runs on its own
//!   task and its result is kept for the next `listen`, so cancelling or
//!   dropping the future never loses mail that the daemon already marked read.
//!
//! # What still needs the harness
//!
//! `listen` is bounded: it returns [`ListenOutcome::Idle`] after `max_wait`.
//! A harness with no push (no background watcher, no scheduler) must call it
//! again itself; nothing here can wake a model that is not running. A process
//! that is killed between the daemon marking a page read and the caller
//! storing it loses that page from `listen` (it stays in `history`).
//! Secure (end-to-end encrypted) room mail arrives as ciphertext on this path;
//! decrypting it is the job of `client run` / `client stream`.
//!
//! # Examples
//!
//! ```
//! use std::time::Duration;
//! use mentischat::client::listen::backoff_delay;
//!
//! // Attempt 0 waits about the minimum, later attempts double up to the cap.
//! let min = Duration::from_millis(100);
//! let max = Duration::from_secs(2);
//! assert_eq!(backoff_delay(min, max, 0, 0.0, 0.5), min);
//! assert_eq!(backoff_delay(min, max, 3, 0.0, 0.5), Duration::from_millis(800));
//! assert_eq!(backoff_delay(min, max, 30, 0.0, 0.5), max);
//! // Jitter only ever shortens the wait.
//! assert!(backoff_delay(min, max, 30, 0.5, 1.0) >= max / 2);
//! ```

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as Frame;

use super::http::query_escape;
use super::stream::dial;
use super::{ClientError, Daemon};

/// Most messages one pull asks for unless configured otherwise.
pub const DEFAULT_LIMIT: usize = 50;
/// Largest page a pull may ask for.
pub const MAX_LIMIT: usize = 256;
/// A watch that has heard nothing, not even a ping, for this long is dead (the
/// daemon pings every 20 s and closes a silent peer after 60 s).
pub const WATCH_SILENCE: Duration = Duration::from_secs(60);

/// How the listener learns that mail arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// Keep a `/notify` watch for wakes, plus a slow safety poll in case a
    /// wake is lost. Near-zero idle cost; the default.
    #[default]
    Watch,
    /// No watch: poll with a backoff that grows while the inbox is empty. For
    /// a harness or network where a long-lived socket is not possible.
    Poll,
}

/// A `--wake` value that is neither `watch` nor `poll`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseWakeModeError(pub String);

impl fmt::Display for ParseWakeModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wake mode must be watch or poll, not {:?}", self.0)
    }
}

impl std::error::Error for ParseWakeModeError {}

impl fmt::Display for WakeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Watch => "watch",
            Self::Poll => "poll",
        })
    }
}

impl FromStr for WakeMode {
    type Err = ParseWakeModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "watch" => Ok(Self::Watch),
            "poll" => Ok(Self::Poll),
            other => Err(ParseWakeModeError(other.to_owned())),
        }
    }
}

/// Settings of a [`Listener`] and a [`MailWatch`].
#[derive(Debug, Clone, PartialEq)]
pub struct ListenConfig {
    /// How mail is noticed.
    pub wake: WakeMode,
    /// The inbox-lease session id (8-64 of letters, digits, `_`, `-`), or
    /// `None` to take mail without a lease.
    pub session: Option<String>,
    /// Most messages per page (`1..=`[`MAX_LIMIT`]).
    pub limit: usize,
    /// A watch socket is closed and re-opened this often, so a middlebox that
    /// silently drops long-lived sockets is never trusted for long. The
    /// daemon announces waiting mail again on every connect.
    pub watch_ttl: Duration,
    /// With a watch: how often to pull anyway, in case a wake was lost.
    pub safety_poll: Duration,
    /// Poll mode: the wait after the first empty pull.
    pub poll_min: Duration,
    /// Poll mode: the longest wait between pulls while idle.
    pub poll_max: Duration,
    /// The shortest wait before retrying a failed pull or watch connect.
    pub backoff_min: Duration,
    /// The longest such wait.
    pub backoff_max: Duration,
    /// How much of a wait jitter may remove, `0.0..=1.0`, so many agents
    /// reconnecting after a daemon restart do not arrive together.
    pub jitter: f64,
    /// How many handed-out message keys are remembered for deduplication.
    pub dedup_capacity: usize,
}

// `jitter` is the only float and `validate` refuses NaN, so equality of a
// validated config is reflexive; this keeps `cli::Command` `Eq`.
impl Eq for ListenConfig {}

impl Default for ListenConfig {
    fn default() -> Self {
        Self {
            wake: WakeMode::Watch,
            session: None,
            limit: DEFAULT_LIMIT,
            watch_ttl: Duration::from_secs(600),
            safety_poll: Duration::from_secs(30),
            poll_min: Duration::from_millis(500),
            poll_max: Duration::from_secs(10),
            backoff_min: Duration::from_millis(250),
            backoff_max: Duration::from_secs(15),
            jitter: 0.3,
            dedup_capacity: 4096,
        }
    }
}

impl ListenConfig {
    /// Check the settings.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] naming the first setting that is out of range.
    pub fn validate(&self) -> Result<(), ClientError> {
        let bad = |why: &str| Err(ClientError::Usage(format!("listen: {why}")));
        if self.limit == 0 || self.limit > MAX_LIMIT {
            return bad("limit must be between 1 and 256");
        }
        if !(0.0..=1.0).contains(&self.jitter) {
            return bad("jitter must be between 0 and 1");
        }
        if self.dedup_capacity == 0 {
            return bad("dedup capacity must be positive");
        }
        let ordered = |lo: Duration, hi: Duration| !lo.is_zero() && lo <= hi;
        if !ordered(self.poll_min, self.poll_max) {
            return bad("poll_min must be positive and at most poll_max");
        }
        if !ordered(self.backoff_min, self.backoff_max) {
            return bad("backoff_min must be positive and at most backoff_max");
        }
        if self.watch_ttl.is_zero() || self.safety_poll.is_zero() {
            return bad("watch_ttl and safety_poll must be positive");
        }
        Ok(())
    }
}

/// The wait before retry number `attempt` (0 is the first): `min` doubling up
/// to `max`, then shortened by up to `jitter` of itself. `unit` in `0.0..1.0`
/// is the random draw; passing it in keeps the function pure and testable.
/// The result is never longer than `max` and never zero.
pub fn backoff_delay(
    min: Duration,
    max: Duration,
    attempt: u32,
    jitter: f64,
    unit: f64,
) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(30)).unwrap_or(u32::MAX);
    let base = min.saturating_mul(factor).min(max);
    let keep = 1.0 - jitter.clamp(0.0, 1.0) * unit.clamp(0.0, 1.0);
    base.mul_f64(keep).max(Duration::from_millis(1))
}

/// A small non-cryptographic generator for jitter (xorshift64*), seeded from
/// the operating system so two agents do not share a sequence.
struct Jitter(u64);

impl Jitter {
    fn new() -> Self {
        let seed = crate::invite::random_id()
            .map(|id| u64::from_le_bytes([id[0], id[1], id[2], id[3], id[4], id[5], id[6], id[7]]))
            .unwrap_or_else(|_| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0x9E37_79B9, |d| d.as_nanos() as u64)
            });
        Self(seed | 1)
    }

    /// The next draw in `0.0..1.0`.
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let word = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (word >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A cloneable cancellation flag. Cancelling wakes every `listen` waiting on
/// it; it does not interrupt a pull already on the wire (its result is kept).
#[derive(Debug, Clone)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    /// Cancel: every clone sees it, now and later.
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    /// Whether [`cancel`](Self::cancel) has been called.
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolve once cancelled (at once if already).
    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        // The sender lives as long as any clone, so this only returns Err if
        // every sender is gone, which cannot happen while `self` is alive.
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

/// A bounded memory of the messages already handed out, oldest forgotten
/// first. Keys come from [`message_key`].
#[derive(Debug, Clone)]
pub struct DedupWindow {
    capacity: usize,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl DedupWindow {
    /// An empty window remembering at most `capacity` keys (at least one).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    /// Remember `key`; `true` when it was not already remembered (the message
    /// is new), `false` when it is a duplicate.
    pub fn fresh(&mut self, key: &str) -> bool {
        if self.seen.contains(key) {
            return false;
        }
        if self.order.len() == self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        self.order.push_back(key.to_owned());
        self.seen.insert(key.to_owned());
        true
    }

    /// How many keys are remembered.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether nothing is remembered.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

/// The deduplication key of a message: its id together with its creation
/// time. The id alone would collide when a daemon without persistence
/// restarts and counts from the start again; the pair does not. `None` for a
/// message without an id (it is then never treated as a duplicate).
pub fn message_key(message: &Value) -> Option<String> {
    let id = message.get("id")?.as_str()?;
    let at = message
        .get("createdAt")
        .or_else(|| message.get("created_at"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Some(format!("{id}@{at}"))
}

/// What a listener remembers so a later process can resume: the keys of
/// recently handed-out messages, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenState {
    /// Message keys, see [`message_key`].
    #[serde(default)]
    pub seen: Vec<String>,
}

/// Counters of what a listener and its watch did, for tests and operators.
#[derive(Debug, Default)]
pub struct ListenStats {
    pulls: AtomicU64,
    empty_pulls: AtomicU64,
    pull_failures: AtomicU64,
    wakes: AtomicU64,
    watch_connects: AtomicU64,
    watch_failures: AtomicU64,
    duplicates: AtomicU64,
    delivered: AtomicU64,
}

/// A copy of [`ListenStats`] at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    /// Inbox pulls made.
    pub pulls: u64,
    /// Pulls that found no new message.
    pub empty_pulls: u64,
    /// Pulls that failed and were retried.
    pub pull_failures: u64,
    /// Mail frames heard on the watch.
    pub wakes: u64,
    /// Watch connections opened.
    pub watch_connects: u64,
    /// Watch connections that failed to open.
    pub watch_failures: u64,
    /// Messages dropped as already handed out.
    pub duplicates: u64,
    /// Messages handed out.
    pub delivered: u64,
}

impl ListenStats {
    /// The counters now.
    pub fn snapshot(&self) -> StatsSnapshot {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        StatsSnapshot {
            pulls: get(&self.pulls),
            empty_pulls: get(&self.empty_pulls),
            pull_failures: get(&self.pull_failures),
            wakes: get(&self.wakes),
            watch_connects: get(&self.watch_connects),
            watch_failures: get(&self.watch_failures),
            duplicates: get(&self.duplicates),
            delivered: get(&self.delivered),
        }
    }

    fn bump(counter: &AtomicU64, by: u64) {
        counter.fetch_add(by, Ordering::Relaxed);
    }
}

/// What a `/notify` mail frame said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeDigest {
    /// Unread messages waiting.
    pub unread: u64,
    /// Up to a few distinct senders.
    pub from: Vec<String>,
    /// Up to a few rooms with waiting mail.
    pub rooms: Vec<String>,
    /// Id of the newest waiting message.
    pub newest: u64,
}

/// Parse the text of a notify frame; `None` for anything but a `mail` frame.
///
/// # Examples
///
/// ```
/// use mentischat::client::listen::parse_wake;
///
/// let d = parse_wake(r#"{"type":"mail","unread":2,"from":["Vega"],"rooms":[],"newest":"7"}"#);
/// assert_eq!(d.unwrap().newest, 7);
/// assert!(parse_wake(r#"{"type":"other"}"#).is_none());
/// assert!(parse_wake("nonsense").is_none());
/// ```
pub fn parse_wake(text: &str) -> Option<WakeDigest> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("type")?.as_str()? != "mail" {
        return None;
    }
    let names = |key: &str| -> Vec<String> {
        v.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(WakeDigest {
        unread: v.get("unread")?.as_u64()?,
        from: names("from"),
        rooms: names("rooms"),
        newest: v.get("newest")?.as_str()?.parse().ok()?,
    })
}

struct WatchShared {
    notify: Notify,
    latest: parking_lot::Mutex<Option<WakeDigest>>,
}

/// A `/notify` watch kept alive in the background: connects, announces each
/// mail frame, renews the socket every [`ListenConfig::watch_ttl`], and
/// reconnects with jittered backoff when it drops. Dropping it stops the task.
///
/// The watch never takes mail. Frames close together are one wake
/// (a [`Notify`] permit), and a duplicate is harmless.
pub struct MailWatch {
    shared: Arc<WatchShared>,
    task: JoinHandle<()>,
}

impl Drop for MailWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MailWatch {
    /// Start watching for `agent`; connecting happens in the background.
    pub fn start(daemon: Daemon, agent: &str, cfg: &ListenConfig, stats: Arc<ListenStats>) -> Self {
        let shared = Arc::new(WatchShared {
            notify: Notify::new(),
            latest: parking_lot::Mutex::new(None),
        });
        let task = tokio::spawn(watch_loop(
            daemon,
            agent.to_owned(),
            cfg.clone(),
            shared.clone(),
            stats,
        ));
        Self { shared, task }
    }

    /// Wait for the next wake and return the newest digest it carried.
    /// Cancel-safe: dropping the future loses nothing.
    pub async fn next(&self) -> Option<WakeDigest> {
        self.shared.notify.notified().await;
        self.shared.latest.lock().take()
    }

    /// Resolve at the next wake without consuming the digest.
    async fn woken(&self) {
        self.shared.notify.notified().await;
    }
}

/// One watch connection until it ends: `Ok` means renewed on schedule or
/// closed by the peer after at least one frame or ping (healthy), `Err`
/// that it never worked.
async fn watch_once(
    daemon: &Daemon,
    agent: &str,
    cfg: &ListenConfig,
    shared: &WatchShared,
    stats: &ListenStats,
) -> Result<(), ClientError> {
    daemon.ensure_bound().await?;
    let url = daemon.socket_url("/notify", agent)?;
    let mut ws = dial(daemon, url).await?;
    ListenStats::bump(&stats.watch_connects, 1);
    let renew_at = Instant::now() + cfg.watch_ttl;
    let mut heard = false;
    let mut last_heard = Instant::now();
    loop {
        let silent_at = last_heard + WATCH_SILENCE;
        let until = renew_at.min(silent_at);
        match tokio::time::timeout_at(until, ws.next()).await {
            Err(_) => return Ok(()), // renew, or silent too long: reconnect
            Ok(None) | Ok(Some(Err(_))) | Ok(Some(Ok(Frame::Close(_)))) => {
                return if heard {
                    Ok(())
                } else {
                    Err(ClientError::Transport("watch closed at once".into()))
                };
            }
            Ok(Some(Ok(Frame::Text(text)))) => {
                heard = true;
                last_heard = Instant::now();
                if let Some(digest) = parse_wake(text.as_str()) {
                    ListenStats::bump(&stats.wakes, 1);
                    *shared.latest.lock() = Some(digest);
                    shared.notify.notify_one();
                }
            }
            Ok(Some(Ok(_))) => {
                heard = true;
                last_heard = Instant::now();
            }
        }
    }
}

async fn watch_loop(
    daemon: Daemon,
    agent: String,
    cfg: ListenConfig,
    shared: Arc<WatchShared>,
    stats: Arc<ListenStats>,
) {
    let mut jitter = Jitter::new();
    let mut attempt = 0u32;
    loop {
        let began = Instant::now();
        match watch_once(&daemon, &agent, &cfg, &shared, &stats).await {
            Ok(()) if began.elapsed() >= cfg.backoff_max => attempt = 0,
            Ok(()) => {}
            Err(_) => ListenStats::bump(&stats.watch_failures, 1),
        }
        let wait = backoff_delay(
            cfg.backoff_min,
            cfg.backoff_max,
            attempt,
            cfg.jitter,
            jitter.unit(),
        );
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(wait).await;
        // A wake after a reconnect is the daemon's "mail is waiting"; give the
        // listener one in case a frame was missed in the gap.
        shared.notify.notify_one();
    }
}

/// What [`Listener::listen`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum ListenOutcome {
    /// New messages, each handed out once.
    Mail(ListenBatch),
    /// `max_wait` passed with nothing new. The harness decides when to listen
    /// again.
    Idle,
    /// The [`CancelToken`] fired.
    Cancelled,
    /// `max_wait` passed while the daemon could not be reached or kept
    /// refusing with a retryable error; the listener keeps its state and
    /// will reconnect on the next call.
    Unreachable {
        /// The last error, as text.
        error: String,
    },
}

/// A page of new messages.
#[derive(Debug, Clone, PartialEq)]
pub struct ListenBatch {
    /// The new messages, oldest first, as the daemon sent them.
    pub messages: Vec<Value>,
    /// Unread messages still queued after this page; call `listen` again
    /// while it is above zero.
    pub remaining: u64,
    /// Room messages the agent never saw because its rooms overflowed.
    pub skipped: u64,
    /// Messages in this page dropped as duplicates.
    pub duplicates: usize,
}

struct Page {
    messages: Vec<Value>,
    remaining: u64,
    skipped: u64,
}

type PullTask = JoinHandle<Result<Page, ClientError>>;

/// Whether a failure is worth retrying: the daemon is down or going down, not
/// a refusal of this request.
pub fn is_retryable(error: &ClientError) -> bool {
    match error {
        ClientError::Transport(_) => true,
        ClientError::Daemon { status, code, .. } => *status >= 500 || code == "shutting_down",
        _ => false,
    }
}

async fn pull_page(
    daemon: Daemon,
    agent: String,
    session: Option<String>,
    limit: usize,
) -> Result<Page, ClientError> {
    let mut path = format!("/inboxes/{}?wait_ms=0&limit={limit}", query_escape(&agent));
    if let Some(session) = &session {
        path.push_str("&session=");
        path.push_str(&query_escape(session));
    }
    let reply = daemon.call("GET", &path, None).await?;
    let messages = reply
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Page {
        messages,
        remaining: reply.get("remaining").and_then(Value::as_u64).unwrap_or(0),
        skipped: reply.get("skipped").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// What to do with a deduplicated page.
enum Taken {
    Deliver(ListenBatch),
    Again,
    Empty,
}

/// Why a park ended.
#[derive(Debug, PartialEq, Eq)]
enum Parked {
    Elapsed,
    Woken,
    Deadline,
    Cancelled,
}

/// The agent-facing listen operation. See the [module docs](self).
pub struct Listener {
    daemon: Daemon,
    agent: String,
    cfg: ListenConfig,
    dedup: DedupWindow,
    watch: Option<MailWatch>,
    inflight: Option<PullTask>,
    stats: Arc<ListenStats>,
    jitter: Jitter,
    idle_pulls: u32,
    failures: u32,
}

impl Listener {
    /// A listener for `agent` on `daemon`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when `cfg` is out of range
    /// ([`ListenConfig::validate`]).
    pub fn new(daemon: Daemon, agent: &str, cfg: ListenConfig) -> Result<Self, ClientError> {
        cfg.validate()?;
        Ok(Self {
            daemon,
            agent: agent.to_owned(),
            dedup: DedupWindow::new(cfg.dedup_capacity),
            cfg,
            watch: None,
            inflight: None,
            stats: Arc::new(ListenStats::default()),
            jitter: Jitter::new(),
            idle_pulls: 0,
            failures: 0,
        })
    }

    /// Continue from what an earlier listener saved ([`state`](Self::state)).
    pub fn resume(mut self, state: &ListenState) -> Self {
        for key in &state.seen {
            self.dedup.fresh(key);
        }
        self
    }

    /// What to save so a later listener can [`resume`](Self::resume).
    pub fn state(&self) -> ListenState {
        ListenState {
            seen: self.dedup.order.iter().cloned().collect(),
        }
    }

    /// Counters shared with the watch.
    pub fn stats(&self) -> Arc<ListenStats> {
        self.stats.clone()
    }

    /// Wait up to `max_wait` for new mail.
    ///
    /// Always pulls once first, so mail already waiting is returned without
    /// waiting for a wake. Then it parks (on a wake and a safety timer, or on
    /// the poll backoff) and pulls again, until it has new messages, the time
    /// is up, or `cancel` fires. Daemon outages are retried with jittered
    /// backoff inside the time budget.
    ///
    /// Cancel-safe: dropping the future, or cancelling, keeps a pull already
    /// sent and hands its result to the next call.
    ///
    /// # Errors
    ///
    /// A refusal that retrying cannot fix: `unregistered`, `inbox_leased`, an
    /// invalid session, or a rolled-back daemon.
    pub async fn listen(
        &mut self,
        max_wait: Duration,
        cancel: &CancelToken,
    ) -> Result<ListenOutcome, ClientError> {
        let end = Instant::now() + max_wait;
        if self.cfg.wake == WakeMode::Watch && self.watch.is_none() {
            self.watch = Some(MailWatch::start(
                self.daemon.clone(),
                &self.agent,
                &self.cfg,
                self.stats.clone(),
            ));
        }
        // Set by every pull's outcome before anything reads it.
        let mut last_error: Option<String>;
        loop {
            if cancel.is_cancelled() {
                return Ok(ListenOutcome::Cancelled);
            }
            let wait = match self.pull(cancel).await {
                Err(e) if is_retryable(&e) => {
                    ListenStats::bump(&self.stats.pull_failures, 1);
                    last_error = Some(e.to_string());
                    let d = self.backoff(self.failures);
                    self.failures = self.failures.saturating_add(1);
                    d
                }
                Err(e) => return Err(e),
                Ok(None) => return Ok(ListenOutcome::Cancelled),
                Ok(Some(page)) => {
                    self.failures = 0;
                    last_error = None;
                    match self.take(page) {
                        Taken::Deliver(batch) => return Ok(ListenOutcome::Mail(batch)),
                        Taken::Again => continue,
                        Taken::Empty => self.idle_wait(),
                    }
                }
            };
            match self.park(wait, end, cancel).await {
                Parked::Cancelled => return Ok(ListenOutcome::Cancelled),
                Parked::Deadline => {
                    return Ok(match last_error {
                        Some(error) => ListenOutcome::Unreachable { error },
                        None => ListenOutcome::Idle,
                    })
                }
                Parked::Woken | Parked::Elapsed => {}
            }
        }
    }

    /// Dedup a page and decide what to do with it.
    fn take(&mut self, page: Page) -> Taken {
        let total = page.messages.len();
        let fresh: Vec<Value> = page
            .messages
            .into_iter()
            .filter(|m| message_key(m).is_none_or(|k| self.dedup.fresh(&k)))
            .collect();
        let duplicates = total - fresh.len();
        ListenStats::bump(&self.stats.duplicates, duplicates as u64);
        if !fresh.is_empty() || page.skipped > 0 {
            self.idle_pulls = 0;
            ListenStats::bump(&self.stats.delivered, fresh.len() as u64);
            return Taken::Deliver(ListenBatch {
                messages: fresh,
                remaining: page.remaining,
                skipped: page.skipped,
                duplicates,
            });
        }
        ListenStats::bump(&self.stats.empty_pulls, 1);
        if page.remaining > 0 {
            // Only duplicates, with more queued behind them: pull again now.
            return Taken::Again;
        }
        self.idle_pulls = self.idle_pulls.saturating_add(1);
        Taken::Empty
    }

    /// One pull. The request runs on its own task, kept in `inflight` until
    /// it is awaited to the end, so a cancelled caller cannot lose a page the
    /// daemon already marked read. `None` when cancelled first.
    async fn pull(&mut self, cancel: &CancelToken) -> Result<Option<Page>, ClientError> {
        if self.inflight.is_none() {
            ListenStats::bump(&self.stats.pulls, 1);
            self.inflight = Some(tokio::spawn(pull_page(
                self.daemon.clone(),
                self.agent.clone(),
                self.cfg.session.clone(),
                self.cfg.limit,
            )));
        }
        let Some(task) = self.inflight.as_mut() else {
            return Ok(None);
        };
        let joined = tokio::select! {
            joined = task => joined,
            () = cancel.cancelled() => return Ok(None),
        };
        self.inflight = None;
        match joined {
            Ok(result) => result.map(Some),
            Err(e) => Err(ClientError::Transport(format!("pull task failed: {e}"))),
        }
    }

    fn backoff(&mut self, attempt: u32) -> Duration {
        backoff_delay(
            self.cfg.backoff_min,
            self.cfg.backoff_max,
            attempt,
            self.cfg.jitter,
            self.jitter.unit(),
        )
    }

    /// How long to wait after an empty pull: the safety poll with a watch,
    /// the growing poll backoff without.
    fn idle_wait(&mut self) -> Duration {
        match self.cfg.wake {
            WakeMode::Watch => self.cfg.safety_poll,
            WakeMode::Poll => {
                let attempt = self.idle_pulls.saturating_sub(1);
                backoff_delay(
                    self.cfg.poll_min,
                    self.cfg.poll_max,
                    attempt,
                    self.cfg.jitter,
                    self.jitter.unit(),
                )
            }
        }
    }

    /// Sleep for `wait`, or until a wake, the deadline `end` or cancellation.
    async fn park(&self, wait: Duration, end: Instant, cancel: &CancelToken) -> Parked {
        let now = Instant::now();
        if now >= end {
            return Parked::Deadline;
        }
        let wake_at = now + wait;
        let (until, deadline) = if wake_at >= end {
            (end, true)
        } else {
            (wake_at, false)
        };
        let woken = async {
            match &self.watch {
                Some(watch) => watch.woken().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = cancel.cancelled() => Parked::Cancelled,
            () = woken => Parked::Woken,
            () = tokio::time::sleep_until(until) => {
                if deadline { Parked::Deadline } else { Parked::Elapsed }
            }
        }
    }
}
