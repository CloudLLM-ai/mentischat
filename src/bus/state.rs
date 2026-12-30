//! The mailbox state and every operation on it. Nothing here waits or does
//! I/O: [`crate::bus::Bus`] calls one of these, and builds its response from
//! the `Arc`'d results after every lock is released.
//!
//! The pieces, and the lock that guards each:
//!
//! - **Roster** (a [`Sharded`] map of `RwLock`s): agents by folded name. The
//!   hot path read-locks one shard to turn a name into an [`Agent`] handle, so
//!   agents that hash apart never touch the same lock word.
//! - **`holds`** (`Mutex`): released names. Registering, removing and
//!   sweeping agents all take it first, which serializes membership changes
//!   (the roster-full check, a name's hold) without involving the hot path.
//! - **[`Agent`]** (one `Mutex` each): its profile, its unread queue
//!   (`Arc<Msg>` in send order, so a pull and the per-recipient cap are O(1))
//!   and its read queue. Its [`Signal`] is lock-free.
//! - **Conversations** (a [`Sharded`] map of [`Convo`], one `Mutex` each): the
//!   log of everything two agents exchanged, found by the pair's folded
//!   names. History reads these, newest first. A room log (later) is the same
//!   shape.
//! - **Rooms** (a [`Sharded`] map of [`Room`], one `Mutex` each): see
//!   `rooms.rs`. An agent keeps a list of the rooms it is in so a pull knows
//!   where to look.
//! - **Read queues** (inside each agent's lock): the mail an agent has read,
//!   in the order it was read, with the read time and id of the front
//!   published in atomics, so the oldest read mail anywhere (pruned at the
//!   global cap) is found by comparing those, and expired mail (swept) is at
//!   each front.
//! - **Counters** (padded atomics): live messages, live unread messages and
//!   the next message id carry the global caps and the order. Messages sent
//!   are counted per sending agent under the lock the send takes anyway.
//!
//! # Lock order
//!
//! Every path takes locks in this order, skipping the ones it does not need,
//! and never holds a lock across an `.await`:
//!
//! 0. For keyed sends only, the sender’s async receipts lock (before the send gate).
//! 1. For full-sync read marks only, the reader's commit gate (after
//!    releasing the roster shard), or `holds` for membership changes.
//! 2. a roster shard
//! 3. an agent
//! 4. a room-map shard, or a conversation-map shard
//! 5. a room, or a conversation log
//! 6. leaf locks, held with nothing else taken: an agent's hot-room set
//!    (`Signal::hot`, which a room's send fills under the room's lock) and a
//!    conversation-index set (`convos.rs`)
//!
//! Two agents are never locked at once, nor two conversation logs, nor two
//! rooms, nor two shards of one map. A send locks its recipient, then the conversation, and
//! touches the sender (and prunes at the global cap, which locks whichever
//! agent has read longest) only after releasing the recipient. A message's id
//! is taken under its conversation's lock, so every log is sorted by id, and
//! under its recipient's lock, so every unread queue is too.
//!
//! Names are folded (ASCII-lowercased) for every key and compared without
//! regard to case; entries keep the spelling they were registered with.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use super::convos::ConvoMap;
use super::lease::Lease;
use super::log::{Convo, Msg, Target};
use super::park::{Hot, Signal};
use super::rooms::Room;
use super::sharded::{Padded, Sharded};
use super::{
    MailErr, MAX_BATCH, MAX_LIMITED_PAGE_BYTES, MAX_PAGE, MAX_PENDING_PER_AGENT, MAX_RETURN_BYTES,
    MAX_TOTAL_MESSAGES,
};
use crate::errors::TakenReason;

/// A test hook run by `deregister_with` after it decided and before it
/// removes the agent.
#[cfg(test)]
pub(super) type DeregHook = Box<dyn FnOnce()>;

/// A test hook run where `register_key` commits.
#[cfg(test)]
pub(super) type BindHook = Box<dyn FnOnce(&State)>;

// Test seam: where `register_key` is about to commit its binding.
#[cfg(test)]
thread_local! {
    pub(super) static RELEASED_HOOK: std::cell::RefCell<Option<DeregHook>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static DEREG_HOOK: std::cell::RefCell<Option<DeregHook>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static LEASE_CHECK_HOOK: std::cell::RefCell<Option<DeregHook>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static BIND_HOOK: std::cell::RefCell<Option<BindHook>> =
        const { std::cell::RefCell::new(None) };
}

/// What a removal checks under the lock before it changes anything.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RemoveGuard {
    /// The key the caller's decision was made for (`Some(None)`: keyless).
    /// The removal fails [`RemoveFail::Changed`] when the registration's key
    /// is another by then.
    pub key: Option<Option<crate::signed::PublicKey>>,
    /// The proof counter to spend: it must be above the registration's, and
    /// is committed only once the removal is certain to go ahead.
    pub counter: Option<u64>,
}

/// Why a removal did not happen (other than the registration being gone).
#[derive(Debug)]
pub(super) enum RemoveFail {
    /// The key registry could not release the binding.
    Io(std::io::Error),
    /// The registration's key changed since the caller decided.
    Changed,
    /// The counter is not above the registration's (carries its counter).
    Stale(u64),
}

/// What a removal hands back: the agent, how many messages it discarded and
/// the folded names of the rooms it left.
pub(super) type Removed = (Arc<Agent>, i64, Vec<String>);

// Test seam for `State::remove_agent_as`, see there.
#[cfg(test)]
thread_local! {
    pub(super) static REMOVAL_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// What becomes of a name when its agent is removed from the roster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NameFate {
    /// Hold the name for its key (and registration time) for a while, and
    /// leave a bound key bound: only that key can take it back at once.
    Hold,
    /// Release the key binding and leave no hold: anyone may take the name.
    Free,
    /// Release the key binding and hold the name (with the key and its
    /// counter) for the agent that just proved the key by signing its own
    /// deregistration: it may take the name back at once, nobody else can.
    HoldReleased,
}

/// A released name and what its previous holder needs to resume it.
#[derive(Debug, Clone)]
pub(super) struct Hold {
    /// Milliseconds since the Unix epoch when anyone may take the name.
    pub until_ms: u64,
    /// The previous registration's start; a reclaim keeps it, so the agent's
    /// sent mail is still in its `history`.
    pub registered_ms: u64,
    /// The key the previous registration had bound, if any: a reclaim during
    /// the hold must then be signed by it.
    pub key: Option<HeldKey>,
}

/// The key a registration had bound when its name left the roster.
#[derive(Debug, Clone, Copy)]
pub(super) struct HeldKey {
    /// The bound key.
    pub key: crate::signed::PublicKey,
    /// The proof-of-possession signature that bound it, kept so a restored
    /// snapshot can verify the key again.
    pub proof: crate::signed::Signature,
    /// The highest counter the key had signed.
    pub counter: u64,
}

/// A message pushed to a stream and awaiting its acknowledgement.
#[derive(Debug)]
pub(super) struct Leased {
    pub msg: Arc<Msg>,
    /// The room it came from; `None` for direct mail.
    pub room: Option<Arc<Room>>,
    /// Membership generation in `room` when the message was leased (0 for
    /// direct mail), so a stale lease cannot affect a later rejoin.
    pub member_gen: u64,
    /// `None` for mail a stream pushed (owned by the stream, given back when
    /// it ends); `Some(ms)` for mail an HTTP pull leased, which goes back to
    /// unread once the bus clock reaches `ms` unless it is acknowledged first.
    pub expires_ms: Option<u64>,
}

/// What each room said about the agent's membership during one counting pass:
/// the room (by identity, so a recreated name is another room) and the
/// generation `agent` holds in it now.
type Memberships = Vec<(*const Room, Option<u64>)>;

impl AgentState {
    /// The leases that are still unread mail of `agent`, the owner of this
    /// state: direct mail always, and a room post only while the membership it
    /// was leased under lasts. Leaving, the room's deletion and a rejoin
    /// (another generation) all end it for good.
    ///
    /// Asks each distinct room once, so every lease of one membership gets the
    /// same answer even when a leave lands in the middle of the pass: both
    /// are counted or neither. Takes a room's lock, one at a time, which is
    /// the codebase's order (the caller holds `agent`'s, never a room's).
    pub(super) fn waiting_leases(&self, agent: &Agent) -> Vec<&Leased> {
        let mut seen: Memberships = Vec::new();
        self.leased
            .iter()
            .filter(|l| {
                let Some(room) = l.room.as_ref() else {
                    return true;
                };
                let id = Arc::as_ptr(room);
                let now = match seen.iter().find(|(r, _)| *r == id) {
                    Some((_, now)) => *now,
                    None => {
                        let now = room.current_gen(agent);
                        seen.push((id, now));
                        now
                    }
                };
                now == Some(l.member_gen)
            })
            .collect()
    }
}

impl AgentState {
    /// Forget the room leases of one membership (`member_gen`) of `room` with
    /// an id up to `through`: an explicit read mark has read them, so they must
    /// not be handed back (and wind the member's cursor behind the mark) when
    /// their stream ends or their pull lease lapses. Leases of either kind
    /// are settled; later ones, other rooms and other memberships stay.
    ///
    /// The caller holds this agent's lock and has just applied the mark to the
    /// room under that same hold, so nothing hands a lease back in between.
    pub(super) fn settle_marked(&mut self, room: &Arc<Room>, member_gen: u64, through: u64) {
        let marked = |l: &Leased| {
            l.msg.id <= through
                && l.member_gen == member_gen
                && l.room.as_ref().is_some_and(|r| Arc::ptr_eq(r, room))
        };
        if !self.leased.iter().any(marked) {
            return;
        }
        self.leased.retain(|l| !marked(l));
        self.leased_bytes = self.leased.iter().map(|l| l.msg.page_len()).sum();
    }

    /// Direct messages leased: still unread, so still counted against the
    /// recipient's queue.
    pub(super) fn leased_direct(&self) -> usize {
        self.leased.iter().filter(|l| l.room.is_none()).count()
    }
}

/// Metadata fields stored on a registered agent.
#[derive(Debug, Clone, Default)]
pub(super) struct AgentMeta {
    pub provider: Option<String>,
    pub description: Option<String>,
    pub model_name: Option<String>,
    pub model_version: Option<String>,
    pub harness_name: Option<String>,
    pub harness_version: Option<String>,
    pub role: super::AgentRole,
}

/// What changes about an agent while it is on the roster.
#[derive(Debug)]
pub(super) struct AgentState {
    pub provider: Option<String>,
    pub description: Option<String>,
    pub model_name: Option<String>,
    pub model_version: Option<String>,
    pub harness_name: Option<String>,
    pub harness_version: Option<String>,
    /// Chain of command role (see [`super::AgentRole`]).
    pub role: super::AgentRole,
    /// Start of this registration; `history` shows only mail created since.
    pub registered_ms: u64,
    pub last_seen_ms: u64,
    /// When this agent last took mail: a pull that returned messages or a
    /// stream acknowledgement. 0 until then; not persisted. A lease or a send
    /// does not count: only a confirmed hand-over.
    pub last_read_ms: u64,
    /// Unread mail addressed to this agent, oldest first.
    pub unread: VecDeque<Arc<Msg>>,
    /// Mail this agent has read, in the order it was read.
    pub read: VecDeque<Arc<Msg>>,
    /// Messages this agent has sent.
    pub sent: u64,
    /// The rooms this agent is in (a hint: each room's member list decides).
    pub rooms: Vec<Arc<Room>>,
    /// Messages a stream has pushed to this agent and not had acknowledged
    /// yet, in the order they were pushed. Direct mail leaves `unread` for
    /// here (and still counts as unread); a room message stays counted as
    /// taken by the member's cursor, which a release winds back.
    pub leased: Vec<Leased>,
    /// Serialized size of everything in `leased`.
    pub leased_bytes: usize,
    /// Which stream owns the leases; a new stream takes over by raising it.
    pub stream_epoch: u64,
    /// Generation of the page an HTTP pull most recently leased: raised for
    /// every new page, kept when the same page is handed out again. An
    /// acknowledgement that names a generation settles only that page.
    pub pull_page: u64,
    /// A task is armed to hand lapsed pull leases back (at most one per agent).
    pub lease_timer: bool,
    /// Which session may read this agent's mail (see [`super::lease`]).
    pub lease: Lease,
    /// Folded names of rooms this agent was invited to (a hint, bounded, so
    /// `list_rooms` can show them without searching every room; the room's
    /// own invitation list decides).
    pub invited_to: std::collections::HashSet<String>,
    /// Set once the agent has left the roster. A send that looked the agent
    /// up before that sees it here and fails `unregistered`.
    pub removed: bool,
    /// The Ed25519 key bound to this registration (trust on first use), for
    /// signed rooms and for proving a `reclaim`. Dies with the roster entry;
    /// the hold that follows keeps it only to check a reclaim.
    pub key: Option<crate::signed::PublicKey>,
    /// The proof-of-possession signature that bound `key`, kept so a restored
    /// snapshot can verify the binding again.
    pub key_proof: Option<crate::signed::Signature>,
    /// Highest counter this agent has signed for a KeyPackage publish or a
    /// reclaim.
    pub key_counter: u64,
    /// Highest counter this agent has signed a direct message with.
    pub direct_counter: u64,
    /// Serialized MLS KeyPackages others may take to add this agent to an
    /// end-to-end encrypted room, oldest first. Opaque to the daemon.
    pub key_packages: VecDeque<Vec<u8>>,
    /// The agent's last-resort KeyPackage: handed out when `key_packages` is
    /// empty and never used up, so the agent can always be added.
    pub last_resort: Option<Vec<u8>>,
    /// Recent KeyPackage requests, `(time ms, folded requester)`, oldest
    /// first, kept for the rate limit.
    pub package_takes: VecDeque<(u64, String)>,
}

/// A roster entry.
#[derive(Debug)]
pub(super) struct Agent {
    /// The name as registered.
    pub name: Arc<str>,
    /// Which registration this is; mail carries it (see `Msg::to_gen`).
    pub gen: u64,
    /// What a send pokes and a pull parks on.
    pub signal: Arc<Signal>,
    /// Read time and id of the front of the read queue, [`NEVER`] when it is
    /// empty. Written under the agent's lock, readable without it.
    pub oldest_read: (AtomicU64, AtomicU64),
    /// Whether the agent is in `State::readers`. Changed only under the
    /// agent's lock.
    pub indexed: AtomicBool,
    /// Woken when a new stream takes over from the current one.
    pub takeover: tokio::sync::Notify,
    pub receipts: tokio::sync::Mutex<super::retry::Cache>,
    /// Serializes full-sync marks for this reader from before mutation
    /// through journal commit. Never acquired with an entity lock held.
    pub mark_gate: Mutex<()>,
    pub inner: Mutex<AgentState>,
}

/// [`Agent::oldest_read`] of an agent with no read mail.
const NEVER: u64 = u64::MAX;

impl Agent {
    pub(super) fn new(
        name: Arc<str>,
        gen: u64,
        meta: AgentMeta,
        registered_ms: u64,
        now_ms: u64,
    ) -> Self {
        Self {
            name,
            gen,
            signal: Arc::new(Signal::default()),
            oldest_read: (AtomicU64::new(NEVER), AtomicU64::new(NEVER)),
            indexed: AtomicBool::new(false),
            takeover: tokio::sync::Notify::new(),
            receipts: Default::default(),
            mark_gate: Mutex::new(()),
            inner: Mutex::new(AgentState {
                provider: meta.provider,
                description: meta.description,
                model_name: meta.model_name,
                model_version: meta.model_version,
                harness_name: meta.harness_name,
                harness_version: meta.harness_version,
                role: meta.role,
                registered_ms,
                last_seen_ms: now_ms,
                last_read_ms: 0,
                unread: VecDeque::new(),
                read: VecDeque::new(),
                sent: 0,
                rooms: Vec::new(),
                leased: Vec::new(),
                leased_bytes: 0,
                stream_epoch: 0,
                pull_page: 0,
                lease_timer: false,
                lease: Lease::default(),
                invited_to: Default::default(),
                removed: false,
                key: None,
                key_proof: None,
                key_counter: 0,
                direct_counter: 0,
                key_packages: VecDeque::new(),
                last_resort: None,
                package_takes: VecDeque::new(),
            }),
        }
    }

    /// Publish the read time of the front of `st.read`; call after changing
    /// the queue, still holding the lock `st` came from.
    pub(super) fn publish_oldest_read(&self, st: &AgentState) {
        let front = st.read.front();
        let read_ms = front.and_then(|m| m.read_at_ms());
        self.oldest_read.0.store(read_ms.unwrap_or(NEVER), Relaxed);
        self.oldest_read
            .1
            .store(front.map_or(NEVER, |m| m.id), Relaxed);
    }
}

/// The values of `entries` ordered by their (folded) keys.
pub(super) fn sorted_by_key<T>(mut entries: Vec<(String, T)>) -> Vec<T> {
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().map(|(_, value)| value).collect()
}

/// Longest folded name: [`crate::names::AgentName`] caps names at this.
const NAME_MAX: usize = crate::names::MAX_NAME_LEN;

/// A folded name or a conversation key built on the stack, so the hot path
/// looks names up without allocating.
#[derive(Debug, Clone, Copy)]
pub(super) struct Key {
    buf: [u8; 2 * NAME_MAX + 1],
    len: usize,
}

impl Key {
    /// The folded (ASCII-lowercased) form of a validated name.
    pub(super) fn fold(name: &str) -> Self {
        let mut key = Self {
            buf: [0; 2 * NAME_MAX + 1],
            len: name.len().min(NAME_MAX),
        };
        key.buf[..key.len].copy_from_slice(&name.as_bytes()[..key.len]);
        key.buf[..key.len].make_ascii_lowercase();
        key
    }

    /// The key as text.
    pub(super) fn as_str(&self) -> &str {
        // Only ASCII-lowercased prefixes of valid UTF-8 names are stored, and
        // names are ASCII, so the cut never splits a character.
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or_default()
    }
}

/// The key of the conversation between two agents: their folded names, the
/// smaller first. Names never hold a newline, so the pair cannot be confused.
pub(super) fn convo_key(a: &Key, b: &Key) -> Key {
    let (lo, hi) = if a.as_str() <= b.as_str() {
        (a, b)
    } else {
        (b, a)
    };
    let mut key = Key {
        buf: [0; 2 * NAME_MAX + 1],
        len: lo.len + 1 + hi.len,
    };
    key.buf[..lo.len].copy_from_slice(&lo.buf[..lo.len]);
    key.buf[lo.len] = b'\n';
    key.buf[lo.len + 1..key.len].copy_from_slice(&hi.buf[..hi.len]);
    key
}

/// How big a page of messages is: how many, and how many bytes of their JSON.
#[derive(Debug, Clone, Copy)]
pub(super) struct Page {
    pub items: usize,
    pub bytes: usize,
}

impl Page {
    /// The contract's page: [`MAX_BATCH`] messages within
    /// [`MAX_RETURN_BYTES`].
    pub(super) const DEFAULT: Self = Self {
        items: MAX_BATCH as usize,
        bytes: MAX_RETURN_BYTES,
    };

    /// A page a caller asked for: `limit` messages (1 to [`MAX_PAGE`]) within
    /// [`MAX_LIMITED_PAGE_BYTES`]. `None` is [`Page::DEFAULT`].
    pub(super) fn limited(limit: Option<usize>) -> Self {
        limit.map_or(Self::DEFAULT, |n| Self {
            items: n.clamp(1, MAX_PAGE),
            bytes: MAX_LIMITED_PAGE_BYTES,
        })
    }
}

/// How many of `sizes`, in order, fit `page`.
/// The first always fits: progress must be possible.
///
/// Size is each message's serialized JSON, not its raw body: escaping can
/// make a body several times longer on the wire (a control character becomes
/// six bytes), and the wire size is what has to stay under client truncation
/// limits.
pub(super) fn fitting(sizes: impl Iterator<Item = usize>, page: Page) -> usize {
    let mut take = 0usize;
    let mut bytes = 0usize;
    for size in sizes.take(page.items) {
        if take > 0 && bytes + size > page.bytes {
            break;
        }
        bytes += size;
        take += 1;
    }
    take
}

/// A history page from `rows`, the newest messages first (one more than a
/// page, if there are more): trims them to what fits [`Page::DEFAULT`], the
/// cursor for the next (older) page, and the page oldest first.
pub(super) fn page_from_newest(mut rows: Vec<Arc<Msg>>) -> (Vec<Arc<Msg>>, Option<i64>) {
    let take = fitting(rows.iter().map(|m| m.page_len()), Page::DEFAULT);
    let next = (rows.len() > take).then(|| rows[take - 1].id as i64);
    rows.truncate(take);
    rows.reverse();
    (rows, next)
}

/// How [`State::take_merged`] hands out what it picked.
#[derive(Debug, Clone, Copy)]
pub(super) enum Take {
    /// A pull: direct mail is marked read at this time (milliseconds since
    /// the Unix epoch).
    Read(u64),
    /// A stream push: out of the queue but unread, until acked.
    Lease,
    /// An HTTP pull that leases: as [`Take::Lease`], but the lease lapses at
    /// this time (milliseconds since the Unix epoch) and is not tied to a
    /// stream.
    PullLease(u64),
}

/// What acknowledging an HTTP pull's lease found.
pub(super) enum PullAck {
    /// The agent has left the roster.
    Gone,
    /// Another session holds the agent's inbox lease; retry in this many ms.
    Leased(u64),
    /// The mail acknowledged (none when the lease had lapsed).
    Acked(Vec<Arc<Msg>>),
}

/// What one pull found.
pub(super) enum Pulled {
    /// The agent has left the roster.
    Gone,
    /// Another session holds the agent's inbox lease; retry in this many ms.
    Leased(u64),
    /// The agent is there and nothing is unread.
    Nothing,
    /// A batch of unread mail.
    Batch(Batch),
}

/// Whether another owner holds unacknowledged mail from `room` under the same
/// membership `member_gen`, so a take of kind `how` must not go past it. A
/// room's durable position is the highest acknowledged id: a later read (or a
/// lease of another kind, whose settlement is independent) could otherwise
/// save a position beyond mail still leased, which a restart would skip and an
/// expiry would deliver twice. Mail leased by the same owner (a stream pushing
/// more, in order) or from an older membership after a leave/rejoin does not
/// block.
fn held_by_other(st: &AgentState, room: &Arc<Room>, member_gen: u64, how: Take) -> bool {
    st.leased
        .iter()
        .filter(|l| {
            l.room.as_ref().is_some_and(|r| Arc::ptr_eq(r, room)) && l.member_gen == member_gen
        })
        .any(|l| match how {
            Take::Read(_) => true,
            Take::Lease => l.expires_ms.is_some(),
            Take::PullLease(_) => l.expires_ms.is_none(),
        })
}

/// Where a room candidate in [`State::take_merged`] came from: the room's
/// index in the slice being drained and the membership generation that read it.
#[derive(Clone, Copy)]
struct RoomOrigin {
    idx: usize,
    member_gen: u64,
}

/// Lease `chosen` (candidates in id order, tagged with their [`RoomOrigin`]
/// in `rooms`, or `None` for direct mail): the first `direct` unread direct
/// messages move to the lease list, room messages are leased as they are.
fn lease_chosen(
    st: &mut AgentState,
    chosen: &[(Arc<Msg>, Option<RoomOrigin>)],
    rooms: &[Arc<Room>],
    direct: usize,
    expires_ms: Option<u64>,
) {
    let moved: Vec<Arc<Msg>> = st.unread.drain(..direct).collect();
    for msg in moved {
        st.leased_bytes += msg.page_len();
        st.leased.push(Leased {
            msg,
            room: None,
            member_gen: 0,
            expires_ms,
        });
    }
    for (msg, room) in chosen {
        if let Some(origin) = room {
            st.leased_bytes += msg.page_len();
            st.leased.push(Leased {
                msg: msg.clone(),
                room: Some(rooms[origin.idx].clone()),
                member_gen: origin.member_gen,
                expires_ms,
            });
        }
    }
}

/// A message on its way: what `send` hands down once both names resolve.
struct Outgoing<'a> {
    retry: Option<&'a super::retry::Attempt>,
    heard: bool,
    /// The conversation it belongs to, see [`convo_key`].
    key: &'a str,
    /// The body, taken once the message is filed.
    body: &'a mut Option<Box<str>>,
    /// The body's JSON-escaped size.
    body_json_len: usize,
    now_ms: u64,
}

/// Why `deliver` did not queue a message.
enum Refused {
    /// A contract error: the send fails with it.
    Error(MailErr),
    /// The byte budget is full: delete the oldest read message and retry.
    NoRoom,
}

/// How many roster names an `unregistered` error lists.
pub(super) const MAX_KNOWN: usize = 256;

/// Mail taken by a pull.
pub(super) struct Batch {
    /// Direct and room messages together, oldest first.
    pub messages: Vec<Arc<Msg>>,
    /// Unread messages left, in direct mail and every room.
    pub remaining: usize,
    /// Room messages lost to rooms filling up since the last pull.
    pub skipped: u64,
    /// Generation of the leased page (see [`AgentState::pull_page`]); 0 when
    /// the batch is not an HTTP pull lease.
    pub page: u64,
}

/// The whole mailbox. See the module docs for what each lock guards and the
/// order to take them in.
pub(super) struct State {
    /// Agents by folded name.
    pub roster: Sharded<Arc<Agent>>,
    /// Released names by folded name; also the lock that serializes changes
    /// to the roster's membership.
    pub holds: Mutex<HashMap<String, Hold>>,
    /// Folded roster names in order, for paging and for the `known` list
    /// without sorting the roster. Changed under `holds`.
    pub names: RwLock<BTreeSet<String>>,
    /// Agents that have read mail, by folded name: the only ones a prune or
    /// an expiry has to look at (at most [`MAX_TOTAL_MESSAGES`]). Entries
    /// are added, and removed, under the agent's lock.
    pub readers: Sharded<Arc<Agent>>,
    /// Folded names of the public rooms in order, so `list_rooms` pages through
    /// them without visiting private rooms it cannot show.
    pub public_names: RwLock<BTreeSet<String>>,
    /// Conversations by [`convo_key`].
    pub convos: ConvoMap,
    /// Rooms by folded name.
    pub rooms: Sharded<Arc<Room>>,
    /// How many messages a room keeps.
    pub room_capacity: usize,
    /// The times of the inbox lease (see [`super::lease`]).
    pub lease_timing: super::lease::LeaseTiming,
    /// Least time between two frames on one notify socket.
    pub notify_cooldown: std::time::Duration,
    /// The recipient of a room message, which has none.
    pub no_agent: Arc<str>,
    /// Live messages, read and unread.
    pub total: Padded<AtomicUsize>,
    /// Live unread messages.
    pub unread: Padded<AtomicUsize>,
    /// Bytes of message bodies held, direct and room.
    pub bytes: Padded<AtomicUsize>,
    /// What `bytes` may reach.
    pub byte_budget: usize,
    /// Id of the next message.
    pub next_id: Padded<AtomicU64>,
    /// Generation of the next registration.
    pub next_gen: AtomicU64,
    /// Messages sent by agents that have since left the roster (or by the
    /// run a snapshot came from); the live ones count their own.
    pub sent_by_gone: AtomicU64,
    /// Set once the bus is closed; nothing is accepted after.
    pub closed: AtomicBool,
    /// The on-disk key registry, when one is attached
    /// ([`Bus::with_key_registry`](super::Bus::with_key_registry)): names it
    /// holds stay reserved for their keys while off the roster.
    pub keyring: Option<super::keyring::KeyRing>,
    /// Every send and every room operation must be signed
    /// ([`Bus::with_signatures_required`](super::Bus::with_signatures_required)).
    pub require_signatures: bool,
    /// Folded names the idle sweep never drops: the daemon's own operator
    /// agent ([`Bus::keep_resident`](super::Bus::keep_resident)).
    pub residents: RwLock<HashSet<String>>,
    /// The daemon's operator, once known ([`Bus::set_operator`](super::Bus::set_operator)):
    /// the administrator of every room that is not end-to-end encrypted.
    /// Set after a restore, never replayed.
    pub operator: std::sync::OnceLock<super::signed::OperatorId>,
    /// Every key that has ever been the daemon's operator, oldest first,
    /// append-only. Loaded before any room is replayed, so the signed `adopt`
    /// of a past operator still replays; saved in the store's metadata.
    pub operator_keys: RwLock<Vec<crate::signed::PublicKey>>,
    /// The home ids signatures stored in this state may name (see [`crate::home`]).
    pub homes: Vec<crate::signed::HomeId>,
    /// Rooms a restore could not verify (and why), kept for the store to set
    /// aside: a room that fails verification is never silently lost with the
    /// next save. Drained by the bus when it attaches the store.
    pub quarantine: Mutex<Vec<(super::snapshot::RoomRec, String)>>,
    /// Folded names of restored rooms the restore itself changed (it journals
    /// a `drop` for a seat or invitation whose holder left the roster). The
    /// store saves them as part of the start, so a crash before the next
    /// operation on the room cannot bring the stale state back.
    pub restore_dirty: Mutex<Vec<String>>,
    /// Serializes the installation of the operator: the check for one, the
    /// durable write of its key, its publication and the reconciliation of the
    /// rooms happen under it, so two first installers cannot both persist a key.
    pub operator_install: Mutex<()>,
    /// Serializes key rotations: slots are reserved in every room seating the
    /// old key, the registry changes and the seats move, all under it, so two
    /// rotations cannot both count the same last slot.
    pub rotation_gate: Mutex<()>,
    /// Folded names of live rooms that were set aside because they can no
    /// longer be saved; a request for one says `storage_full`, not that it
    /// never existed.
    pub quarantined_names: Mutex<std::collections::HashSet<String>>,
    /// Rooms set aside because they can no longer be saved, as the records a
    /// file snapshot keeps (a bus with no store has nowhere else to put
    /// them). Drained into the store's quarantine when one is attached.
    pub set_aside: Mutex<Vec<serde_json::Value>>,
    /// Whether the roster and rooms have been reconciled with the key
    /// registry (once, before the first request is served).
    pub reconciled: std::sync::atomic::AtomicBool,
    /// New key -> the keys it replaced, for the rotations applied in this
    /// process (the registry keeps the durable lineage): what a ban's reach
    /// over successor keys reads when there is no registry.
    pub rotated_from:
        Mutex<std::collections::HashMap<crate::signed::PublicKey, Vec<crate::signed::PublicKey>>>,
    /// Woken when a room may need the operator's `adopt` (a room was created,
    /// or space opened in one that was full).
    pub operator_wake: tokio::sync::Notify,
    /// Whether [`prune_oldest_read`](Self::prune_oldest_read) records what it
    /// deletes in `pruned` (set when the mail journal is on).
    pub track_pruned: AtomicBool,
    /// Messages the byte or count cap pruned from memory and the journal has
    /// not yet been told about; the bus drains it into delete ops. A leaf
    /// lock: nothing else is locked while it is held.
    pub pruned: Mutex<Vec<Arc<Msg>>>,
}

impl State {
    /// A mailbox with nothing in it.
    pub(super) fn new() -> Self {
        Self {
            roster: Sharded::new(),
            holds: Mutex::default(),
            names: RwLock::default(),
            readers: Sharded::new(),
            public_names: RwLock::default(),
            convos: ConvoMap::new(),
            rooms: Sharded::new(),
            room_capacity: super::DEFAULT_ROOM_CAPACITY,
            lease_timing: super::lease::LeaseTiming::default(),
            notify_cooldown: crate::notify::COOLDOWN,
            no_agent: "".into(),
            total: Padded(AtomicUsize::new(0)),
            unread: Padded(AtomicUsize::new(0)),
            bytes: Padded(AtomicUsize::new(0)),
            byte_budget: super::MAX_RETAINED_BYTES,
            next_id: Padded(AtomicU64::new(1)),
            next_gen: AtomicU64::new(1),
            sent_by_gone: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            keyring: None,
            require_signatures: false,
            residents: RwLock::default(),
            operator: std::sync::OnceLock::new(),
            operator_keys: RwLock::default(),
            homes: Vec::new(),
            quarantine: Mutex::default(),
            restore_dirty: Mutex::default(),
            operator_install: Mutex::new(()),
            rotation_gate: Mutex::new(()),
            quarantined_names: Mutex::new(std::collections::HashSet::new()),
            set_aside: Mutex::default(),
            reconciled: std::sync::atomic::AtomicBool::new(false),
            rotated_from: Mutex::new(std::collections::HashMap::new()),
            operator_wake: tokio::sync::Notify::new(),
            track_pruned: AtomicBool::new(false),
            pruned: Mutex::default(),
        }
    }

    /// Roster entries sorted by folded name. Walks the whole roster: for
    /// snapshots, not for requests.
    pub(super) fn agents_sorted(&self) -> Vec<Arc<Agent>> {
        sorted_by_key(self.roster.entries())
    }

    /// Put `agent` on the roster under `key` (a folded name). The caller
    /// holds `holds`.
    pub(super) fn add_agent(&self, key: String, agent: Arc<Agent>) {
        self.names.write().insert(key.clone());
        self.roster.insert(key, agent);
    }

    /// Up to `limit` roster entries after `after` (a folded name; from the
    /// start for `None`), in name order, and whether more follow. O(limit),
    /// however large the roster.
    pub(super) fn agents_page(&self, after: Option<&str>, limit: usize) -> (Vec<Arc<Agent>>, bool) {
        let lower = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut keys: Vec<String> = self
            .names
            .read()
            .range::<str, _>((lower, Bound::Unbounded))
            .take(limit + 1)
            .cloned()
            .collect();
        let more = keys.len() > limit;
        keys.truncate(limit);
        let agents = keys.iter().filter_map(|k| self.roster.get(k)).collect();
        (agents, more)
    }

    /// The `unregistered` error for `name`, with the first
    /// [`MAX_KNOWN`] names on the roster. Takes roster locks: call it with none
    /// of the later locks held.
    pub(super) fn unregistered(&self, name: &str) -> MailErr {
        let (agents, _) = self.agents_page(None, MAX_KNOWN);
        MailErr::Unregistered {
            agent: name.to_string(),
            known: agents.iter().map(|a| a.name.to_string()).collect(),
        }
    }

    /// `name_taken` for `agent`, with free names to pick instead. `holds` is
    /// the caller's guard.
    pub(super) fn name_taken(
        &self,
        holds: &HashMap<String, Hold>,
        agent: String,
        reason: TakenReason,
        now_ms: u64,
    ) -> MailErr {
        MailErr::NameTaken {
            agent,
            reason,
            suggestions: self.free_suggestions(holds, now_ms),
        }
    }

    /// Suggested names that are neither on the roster nor held at `now_ms`:
    /// a lookup per suggestion, not a pass over the roster.
    pub(super) fn free_suggestions(
        &self,
        holds: &HashMap<String, Hold>,
        now_ms: u64,
    ) -> Vec<String> {
        crate::names::suggestions(|n| {
            let key = n.to_ascii_lowercase();
            self.roster.get(&key).is_some()
                || holds.get(&key).is_some_and(|h| h.until_ms > now_ms)
                || self.keyring.as_ref().is_some_and(|k| k.contains(&key))
        })
    }

    /// The agent under `key` (a folded name), or `unregistered` for `name`.
    pub(super) fn agent(&self, name: &str, key: &str) -> Result<Arc<Agent>, MailErr> {
        self.roster.get(key).ok_or_else(|| self.unregistered(name))
    }

    /// Messages accepted since the daemon started.
    pub(super) fn messages_sent(&self) -> u64 {
        // An agent removed since the snapshot already folded its count into
        // `sent_by_gone`, under the same lock.
        let mut live = 0;
        self.roster.for_each(|a| {
            let st = a.inner.lock();
            if !st.removed {
                live += st.sent;
            }
        });
        live + self.sent_by_gone.load(Relaxed)
    }

    /// Accept `body` from `from` for `to`, which must both be registered
    /// (`from` is checked first). Enforces the per-recipient and global
    /// caps, makes room at the global cap by deleting the oldest read
    /// message, refreshes the sender's `last_seen`, and wakes the oldest pull
    /// parked on the recipient. Nothing changes when it fails.
    ///
    /// `body_json_len` is the body's JSON-escaped size, measured by the
    /// caller before taking any lock.
    pub(super) fn send(
        &self,
        from: &str,
        to: &str,
        body: Box<str>,
        body_json_len: usize,
        now_ms: u64,
        retry: Option<&super::retry::Attempt>,
    ) -> Result<(Arc<Msg>, bool), MailErr> {
        let (from_key, to_key) = (Key::fold(from), Key::fold(to));
        let sender = self.agent(from, from_key.as_str())?;
        let recipient = self.agent(to, to_key.as_str())?;
        let key = convo_key(&from_key, &to_key);
        let mut body = Some(body);
        let (msg, at_cap, heard) = loop {
            let delivered = {
                let mut to_state = recipient.inner.lock();
                if to_state.removed {
                    None
                } else {
                    let out = Outgoing {
                        retry,
                        heard: recipient.signal.listening(),
                        key: key.as_str(),
                        body: &mut body,
                        body_json_len,
                        now_ms,
                    };
                    Some(self.deliver(&mut to_state, &sender, &recipient, out))
                }
            };
            // The roster is only read, and another agent only locked (to
            // prune), once the recipient's lock is released.
            match delivered {
                None => return Err(self.unregistered(to)),
                Some(Ok(done)) => break done,
                Some(Err(Refused::Error(e))) => return Err(e),
                Some(Err(Refused::NoRoom)) => {
                    if !self.prune_oldest_read() && !self.evict_from_rooms() {
                        return Err(MailErr::StorageFull {
                            pending: self.unread.0.load(Relaxed) as i64,
                        });
                    }
                }
            }
        };
        // The live count was raised with the message; at the cap the oldest
        // read message makes room. Unread mail is under the cap, so there is
        // read mail to prune.
        if at_cap {
            self.prune_oldest_read();
        }
        // Sending is activity: an agent that only sends must not age off the
        // roster.
        self.note_sent(&sender, now_ms, 1);
        Ok((msg, heard))
    }

    /// Count a send against `sender` and mark it seen: sending is activity.
    /// A sender that left the roster meanwhile is counted in `sent_by_gone`
    /// so [`State::messages_sent`] stays exact.
    pub(super) fn note_sent(&self, sender: &Agent, now_ms: u64, count: u64) {
        let mut from_state = sender.inner.lock();
        if from_state.removed {
            self.sent_by_gone.fetch_add(count, Relaxed);
        } else {
            from_state.last_seen_ms = now_ms;
            from_state.sent += count;
        }
    }

    /// Queue a message for `recipient`, whose state `to_state` is locked by the
    /// caller: check its queue, count the message, file it in the
    /// conversation `key` and wake a parked pull. Nothing changes on failure.
    fn deliver(
        &self,
        to_state: &mut AgentState,
        sender: &Agent,
        recipient: &Agent,
        out: Outgoing<'_>,
    ) -> Result<(Arc<Msg>, bool, bool), Refused> {
        let pending = to_state.unread.len() + to_state.leased_direct();
        if pending >= MAX_PENDING_PER_AGENT as usize {
            return Err(Refused::Error(MailErr::QueueFull {
                to: recipient.name.to_string(),
                pending: pending as i64,
            }));
        }
        let len = out
            .body
            .as_ref()
            .map_or(0, |b| b.len() + super::MESSAGE_OVERHEAD_BYTES);
        if !self.try_reserve_bytes(len) {
            return Err(Refused::NoRoom);
        }
        let at_cap = self.reserve().map_err(|e| {
            self.release_bytes(len);
            Refused::Error(e)
        })?;
        let heard = out.heard;
        let msg = self.file(out, sender, recipient);
        to_state.unread.push_back(msg.clone());
        if recipient.signal.parked() > 0 {
            recipient.signal.notify.notify_one();
        }
        recipient.signal.ring();
        Ok((msg, at_cap, heard))
    }

    /// Count one more unread and one more live message, failing
    /// `storage_full` when every slot is unread. Returns true when the live
    /// count was already at the cap, so the caller prunes the oldest read
    /// message once it has released the recipient's lock.
    ///
    /// Both counts are raised under the recipient's lock, so `clear` and
    /// `remove_agent` (which lock the agent first) never see a message that
    /// is filed but not counted.
    fn reserve(&self) -> Result<bool, MailErr> {
        let mut unread = self.unread.0.load(Relaxed);
        loop {
            if unread >= MAX_TOTAL_MESSAGES as usize {
                return Err(MailErr::StorageFull {
                    pending: unread as i64,
                });
            }
            match self
                .unread
                .0
                .compare_exchange_weak(unread, unread + 1, Relaxed, Relaxed)
            {
                Ok(_) => break,
                Err(now) => unread = now,
            }
        }
        Ok(self.total.0.fetch_add(1, Relaxed) >= MAX_TOTAL_MESSAGES as usize)
    }

    /// Count `n` more body bytes, unless that passes the budget.
    pub(super) fn try_reserve_bytes(&self, n: usize) -> bool {
        let mut held = self.bytes.0.load(Relaxed);
        loop {
            if held.saturating_add(n) > self.byte_budget {
                return false;
            }
            match self
                .bytes
                .0
                .compare_exchange_weak(held, held + n, Relaxed, Relaxed)
            {
                Ok(_) => return true,
                Err(now) => held = now,
            }
        }
    }

    /// Give `n` body bytes back (never below zero).
    pub(super) fn release_bytes(&self, n: usize) {
        let mut held = self.bytes.0.load(Relaxed);
        while let Err(now) =
            self.bytes
                .0
                .compare_exchange_weak(held, held.saturating_sub(n), Relaxed, Relaxed)
        {
            held = now;
        }
    }

    /// Delete the message that has been read longest, comparing the read
    /// times the agents publish and locking only the one that holds it.
    /// Retries when it lost a race for that message to another prune or a
    /// sweep. False when no read message is left to delete.
    fn prune_oldest_read(&self) -> bool {
        loop {
            let oldest = self.readers.min_by_rank(|a| {
                let read_ms = a.oldest_read.0.load(Relaxed);
                (read_ms != NEVER).then(|| (read_ms, a.oldest_read.1.load(Relaxed)))
            });
            let Some(agent) = oldest else { return false };
            let mut st = agent.inner.lock();
            let killed = st.read.pop_front().filter(|m| m.kill());
            agent.publish_oldest_read(&st);
            if let Some(msg) = killed {
                self.total.0.fetch_sub(1, Relaxed);
                self.release_bytes(msg.cost());
                if self.track_pruned.load(Relaxed) {
                    self.pruned.lock().push(msg);
                }
                return true;
            }
        }
    }

    /// Take back a message just filed whose durable write failed: remove it
    /// from its recipient's unread queue and count it out, so the send that
    /// reports failure leaves nothing delivered. False when the recipient
    /// already took it (a concurrent pull or stream lease), in which case it
    /// stays delivered.
    pub(super) fn retract(&self, msg: &Arc<Msg>) -> bool {
        let Some(agent) = self.roster.get(&msg.to.to_ascii_lowercase()) else {
            return false;
        };
        let mut st = agent.inner.lock();
        let Some(at) = st.unread.iter().rposition(|m| Arc::ptr_eq(m, msg)) else {
            return false;
        };
        st.unread.remove(at);
        if !msg.kill() {
            return false;
        }
        self.unread.0.fetch_sub(1, Relaxed);
        self.total.0.fetch_sub(1, Relaxed);
        self.release_bytes(msg.cost());
        true
    }

    /// Take the messages pruned from memory since the last call.
    pub(super) fn take_pruned(&self) -> Vec<Arc<Msg>> {
        std::mem::take(&mut *self.pruned.lock())
    }

    /// Give a message its id and file it in the conversation `out.key`, creating
    /// the conversation on first use.
    fn file(&self, out: Outgoing<'_>, sender: &Agent, recipient: &Agent) -> Arc<Msg> {
        let Outgoing {
            retry,
            heard,
            key,
            body,
            body_json_len,
            now_ms,
        } = out;
        let body = body.take().unwrap_or_default();
        loop {
            let convo = self.convo(key);
            let mut log = convo.log.lock();
            if log.retired {
                drop(log);
                self.convos.remove_if(key, |c| Arc::ptr_eq(c, &convo));
                continue;
            }
            let id = self.next_id.0.fetch_add(1, Relaxed);
            let mut msg = Msg::new(
                id,
                sender.name.clone(),
                Target {
                    to: recipient.name.clone(),
                    to_gen: recipient.gen,
                    room: None,
                },
                body,
                body_json_len,
                now_ms,
            );
            if let Some(a) = retry {
                a.stamp(&mut msg, super::Reach::Direct(heard));
            }
            let msg = Arc::new(msg);
            log.push(msg.clone());
            return msg;
        }
    }

    /// The conversation under `key`, created if need be.
    fn convo(&self, key: &str) -> Arc<Convo> {
        self.convos.get_or_insert_with(key, Arc::default)
    }

    /// Stamp `agent` as seen at `now_ms`, then take its next batch of unread
    /// mail, marking it read at `now_ms`; `None` when nothing is unread.
    /// `unregistered` when the agent has left.
    ///
    /// Up to `page.items` messages within `page.bytes` of serialized JSON,
    /// the first always included. Taking and marking happen
    /// under the agent's lock in this one call, so a pull hands each message
    /// out exactly once.
    pub(super) fn pull(
        &self,
        agent: &Arc<Agent>,
        who: Option<&super::SessionId>,
        now_ms: u64,
        page: Page,
        lease_ms: Option<u32>,
    ) -> Pulled {
        let mut st = agent.inner.lock();
        if st.removed {
            return Pulled::Gone;
        }
        // Decided in the same section that takes the mail, so a takeover
        // cannot land between the check and the take.
        if let Err(retry_after_ms) = st.lease.pull(who, now_ms, self.lease_timing) {
            return Pulled::Leased(retry_after_ms);
        }
        // Mail an earlier leased pull held and nobody acknowledged goes back
        // to unread first, so this pull (leased or not) can take it again.
        super::stream::expire_pull_leases(agent, &mut st, now_ms);
        st.last_seen_ms = now_ms;
        if let Some(ms) = lease_ms {
            return self.pull_leased(agent, &mut st, now_ms, ms, page);
        }
        let hot = agent.signal.take_hot();
        let batch = if !hot.all && hot.rooms.is_empty() {
            self.take_direct(agent, &mut st, now_ms, page)
                .map(|messages| Batch {
                    remaining: st.unread.len(),
                    messages,
                    skipped: 0,
                    page: 0,
                })
        } else {
            self.take_merged(agent, &mut st, hot, Take::Read(now_ms), page)
        };
        if batch.as_ref().is_some_and(|b| !b.messages.is_empty()) {
            st.last_read_ms = now_ms;
        }
        batch.map_or(Pulled::Nothing, Pulled::Batch)
    }

    /// The next batch of `agent`'s unread direct mail, marked read; its room
    /// posts are left as they are.
    pub(super) fn pull_direct(&self, agent: &Arc<Agent>, now_ms: u64, page: Page) -> Pulled {
        let mut st = agent.inner.lock();
        if st.removed {
            return Pulled::Gone;
        }
        if let Err(retry_after_ms) = st.lease.pull(None, now_ms, self.lease_timing) {
            return Pulled::Leased(retry_after_ms);
        }
        super::stream::expire_pull_leases(agent, &mut st, now_ms);
        st.last_seen_ms = now_ms;
        let Some(messages) = self.take_direct(agent, &mut st, now_ms, page) else {
            return Pulled::Nothing;
        };
        st.last_read_ms = now_ms;
        Pulled::Batch(Batch {
            remaining: st.unread.len(),
            messages,
            skipped: 0,
            page: 0,
        })
    }

    /// A pull that leases (see [`Take::PullLease`]) for `ms` from `now_ms`.
    ///
    /// At most one page is out at a time: while an earlier leased pull's mail
    /// is neither acknowledged nor expired, this hands that same page out
    /// again (same ids, lease renewed) instead of taking more. A caller whose
    /// reply was lost therefore gets the page back on retry, and an
    /// acknowledgement of the page's highest id covers exactly that page.
    fn pull_leased(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        now_ms: u64,
        ms: u32,
        page: Page,
    ) -> Pulled {
        let at = now_ms.saturating_add(u64::from(ms));
        if st.leased.iter().any(|l| l.expires_ms.is_some()) {
            let mut messages: Vec<Arc<Msg>> = Vec::new();
            for held in st.leased.iter_mut().filter(|l| l.expires_ms.is_some()) {
                held.expires_ms = Some(at);
                messages.push(held.msg.clone());
            }
            messages.sort_unstable_by_key(|m| m.id);
            let remaining = st.unread.len() + self.room_unread(agent, &st.rooms);
            return Pulled::Batch(Batch {
                messages,
                remaining,
                skipped: 0,
                page: st.pull_page,
            });
        }
        let hot = agent.signal.take_hot();
        let Some(batch) = self.take_merged(agent, st, hot, Take::PullLease(at), page) else {
            return Pulled::Nothing;
        };
        // A new page gets a new generation, so an acknowledgement of an older
        // page (a retry, a late reply) cannot settle this one.
        st.pull_page += 1;
        Pulled::Batch(Batch {
            page: st.pull_page,
            ..batch
        })
    }

    /// Acknowledge the mail an HTTP pull leased with an id up to `up_to` for
    /// `agent`: direct mail becomes read at `now_ms`, room mail is forgotten
    /// (its cursor already passed it). Mail a stream holds is left alone.
    /// With `page` (the generation a leased pull reported) only that page can
    /// be settled: after the page expired or was replaced, a repeated or late
    /// acknowledgement settles nothing. Without it, any pull-leased mail up to
    /// `up_to` is settled. Returns the messages acknowledged.
    pub(super) fn pull_ack(
        &self,
        agent: &Arc<Agent>,
        who: Option<&super::SessionId>,
        up_to: u64,
        page: Option<u64>,
        now_ms: u64,
    ) -> PullAck {
        let mut st = agent.inner.lock();
        if st.removed {
            return PullAck::Gone;
        }
        if let Err(retry_after_ms) = st.lease.pull(who, now_ms, self.lease_timing) {
            return PullAck::Leased(retry_after_ms);
        }
        st.last_seen_ms = now_ms;
        // Mail that lapsed goes back to unread, and whoever waits for it is
        // woken even though this call settles nothing.
        if super::stream::expire_pull_leases(agent, &mut st, now_ms) {
            agent.signal.notify.notify_one();
            agent.signal.ring();
        }
        if page.is_some_and(|generation| generation != st.pull_page) {
            return PullAck::Acked(Vec::new());
        }
        let acked = self.settle_leases(agent, &mut st, up_to, now_ms, true);
        PullAck::Acked(acked)
    }

    /// Forget the leases with an id up to `up_to` that a pull (`pulled`) or a
    /// stream owns, marking the direct ones read at `now_ms`. Returns the
    /// messages settled.
    pub(super) fn settle_leases(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        up_to: u64,
        now_ms: u64,
        pulled: bool,
    ) -> Vec<Arc<Msg>> {
        let (acked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut st.leased)
            .into_iter()
            .partition(|l| l.msg.id <= up_to && l.expires_ms.is_some() == pulled);
        st.leased_bytes = kept.iter().map(|l| l.msg.page_len()).sum();
        st.leased = kept;
        // One acknowledgement per (room, membership generation), at the highest
        // id acked in it: a stream ack settles many leases of the same room,
        // and each room acknowledgement takes that room's lock (the storm's hot
        // lock).
        let mut per_room: Vec<(&Arc<Room>, u64, u64)> = Vec::new();
        for lease in &acked {
            if let Some(room) = &lease.room {
                match per_room
                    .iter_mut()
                    .find(|(r, gen, _)| Arc::ptr_eq(r, room) && *gen == lease.member_gen)
                {
                    Some((_, _, id)) => *id = (*id).max(lease.msg.id),
                    None => per_room.push((room, lease.member_gen, lease.msg.id)),
                }
            }
        }
        for (room, member_gen, id) in per_room {
            if room.acknowledge(agent, member_gen, id) {
                // Reads of this room held back by these leases may go on.
                agent.signal.mark_room(&room.name);
                agent.signal.notify.notify_one();
            }
        }
        let direct: Vec<Arc<Msg>> = acked
            .iter()
            .filter(|l| l.room.is_none())
            .map(|l| l.msg.clone())
            .collect();
        self.mark_read(agent, st, &direct, now_ms);
        if !acked.is_empty() {
            st.last_read_ms = now_ms;
        }
        acked.into_iter().map(|l| l.msg).collect()
    }

    /// Mark the first `n` (at most) of the agent's unread direct mail read at
    /// `now_ms` and hand it out, oldest first, within the batch caps.
    fn take_direct(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        now_ms: u64,
        page: Page,
    ) -> Option<Vec<Arc<Msg>>> {
        let take = fitting(st.unread.iter().map(|m| m.page_len()), page);
        if take == 0 {
            return None;
        }
        Some(self.read_first(agent, st, take, now_ms))
    }

    /// Move the first `take` unread messages to the read queue.
    fn read_first(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        take: usize,
        now_ms: u64,
    ) -> Vec<Arc<Msg>> {
        let batch: Vec<Arc<Msg>> = st.unread.drain(..take).collect();
        self.mark_read(agent, st, &batch, now_ms);
        batch
    }

    /// Mark direct `batch` (already out of the unread queue) read at `now_ms`:
    /// stamp it, queue it in read order and index the agent as a reader.
    pub(super) fn mark_read(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        batch: &[Arc<Msg>],
        now_ms: u64,
    ) {
        for msg in batch {
            msg.read_ms.store(now_ms, Relaxed);
        }
        st.read.extend(batch.iter().cloned());
        agent.publish_oldest_read(st);
        if !agent.indexed.swap(true, Relaxed) {
            self.readers
                .insert(Key::fold(&agent.name).as_str().to_string(), agent.clone());
        }
        self.unread.0.fetch_sub(batch.len(), Relaxed);
    }

    /// A pull for an agent that is in rooms: the oldest unread messages of
    /// its direct mail and every room, merged by id, within the batch caps.
    /// Direct mail is marked read; each room's cursor advances past what was
    /// taken, and its skipped count is reported and reset.
    pub(super) fn take_merged(
        &self,
        agent: &Arc<Agent>,
        st: &mut AgentState,
        hot: Hot,
        how: Take,
        page: Page,
    ) -> Option<Batch> {
        let rooms = self.hot_rooms(st, hot);
        let rooms = rooms.as_slice();
        let mut waiting: Vec<_> = rooms
            .iter()
            .enumerate()
            .filter_map(|(i, room)| {
                room.waiting(agent, page.items, |gen| held_by_other(st, room, gen, how))
                    .map(|w| (i, w))
            })
            .collect();
        if waiting.len() < rooms.len() {
            let member_of: Vec<&Arc<Room>> = waiting.iter().map(|(i, _)| &rooms[*i]).collect();
            st.rooms.retain(|r| {
                member_of.iter().any(|m| Arc::ptr_eq(m, r))
                    || !rooms.iter().any(|m| Arc::ptr_eq(m, r))
            });
        }
        let mut candidates: Vec<(Arc<Msg>, Option<RoomOrigin>)> = st
            .unread
            .iter()
            .take(page.items)
            .map(|m| (m.clone(), None))
            .collect();
        // Each room's messages move in, not clone: a room message is shared by
        // every member it goes to, so each reference count touched is a cache
        // line the other members' pulls are fighting for.
        for (i, w) in &mut waiting {
            let origin = RoomOrigin {
                idx: *i,
                member_gen: w.member_gen,
            };
            candidates.extend(
                std::mem::take(&mut w.messages)
                    .into_iter()
                    .map(|m| (m, Some(origin))),
            );
        }
        candidates.sort_unstable_by_key(|(m, _)| m.id);
        let take = fitting(candidates.iter().map(|(m, _)| m.page_len()), page);
        candidates.truncate(take);
        if take == 0 && waiting.iter().all(|(_, w)| w.skipped == 0) {
            for (i, w) in &waiting {
                if w.unread > 0 {
                    agent.signal.mark_room(&rooms[*i].name);
                }
            }
            return None;
        }
        let chosen = &candidates[..];
        let direct = chosen.iter().filter(|(_, room)| room.is_none()).count();
        match how {
            Take::Read(now_ms) => {
                self.read_first(agent, st, direct, now_ms);
            }
            Take::Lease => lease_chosen(st, chosen, rooms, direct, None),
            Take::PullLease(at) => lease_chosen(st, chosen, rooms, direct, Some(at)),
        }
        let (mut remaining, mut skipped) = (st.unread.len(), 0);
        for (i, w) in &waiting {
            let ids: Vec<u64> = chosen
                .iter()
                .filter(|(_, room)| room.is_some_and(|origin| origin.idx == *i))
                .map(|(m, _)| m.id)
                .collect();
            let left = if ids.is_empty() && w.skipped == 0 {
                w.unread
            } else {
                let (unread, lost) = rooms[*i].commit(agent, &ids, matches!(how, Take::Read(_)));
                skipped += lost;
                unread
            };
            if left > 0 {
                agent.signal.mark_room(&rooms[*i].name);
            }
            remaining += left;
        }
        Some(Batch {
            messages: candidates.into_iter().map(|(m, _)| m).collect(),
            remaining,
            skipped,
            page: 0,
        })
    }

    /// The rooms a pull has to look at: all the agent is in, or those
    /// named in `hot` that exist (once each).
    fn hot_rooms(&self, st: &AgentState, hot: Hot) -> Vec<Arc<Room>> {
        if hot.all {
            return st.rooms.clone();
        }
        let mut rooms: Vec<Arc<Room>> = hot
            .rooms
            .iter()
            .filter_map(|name| self.rooms.get(Key::fold(name).as_str()))
            .collect();
        rooms.sort_unstable_by_key(|r| Arc::as_ptr(r) as usize);
        rooms.dedup_by(|a, b| Arc::ptr_eq(a, b));
        rooms
    }

    /// Delete read mail read before `cutoff_ms`. Returns how many.
    pub(super) fn expire_read(&self, cutoff_ms: u64) -> i64 {
        let mut expired = 0;
        for (key, agent) in self.readers.entries() {
            if agent.oldest_read.0.load(Relaxed) == NEVER {
                // Drained since it was indexed: drop it from the index,
                // unless a pull refilled it first.
                let st = agent.inner.lock();
                if st.read.is_empty() {
                    agent.indexed.store(false, Relaxed);
                    self.readers.remove_if(&key, |a| Arc::ptr_eq(a, &agent));
                }
                continue;
            }
            if agent.oldest_read.0.load(Relaxed) >= cutoff_ms {
                continue;
            }
            let mut st = agent.inner.lock();
            while let Some(front) = st.read.front() {
                if front.read_at_ms().is_some_and(|ms| ms >= cutoff_ms) {
                    break;
                }
                if let Some(msg) = st.read.pop_front().filter(|m| m.kill()) {
                    self.total.0.fetch_sub(1, Relaxed);
                    self.release_bytes(msg.cost());
                    expired += 1;
                }
            }
            agent.publish_oldest_read(&st);
        }
        expired
    }

    /// Remove the agent under `key` from the roster with all the mail
    /// addressed to it, read or not, wake its parked pulls (they fail
    /// `unregistered`) and hold the name until `until_ms`. Messages it sent
    /// stay with their recipients. Returns the agent and how many messages
    /// were discarded; `None` when it is not on the roster, or when `gen` is
    /// given and the name's registration is no longer that one.
    pub(super) fn remove_agent(
        &self,
        key: &str,
        gen: Option<u64>,
        until_ms: u64,
        before_reuse: impl FnOnce(),
    ) -> Option<Removed> {
        self.remove_agent_as(
            key,
            gen,
            until_ms,
            NameFate::Hold,
            RemoveGuard::default(),
            before_reuse,
        )
        .ok()
        .flatten()
    }

    /// [`remove_agent`](Self::remove_agent) with the fate of the name chosen.
    ///
    /// With [`NameFate::Free`] the key registry's binding is released first,
    /// and the removal, the release and the absence of a hold are ONE
    /// transition under the `holds` lock that `register` and `reclaim` take:
    /// no registration can slip in between, so the live roster and the
    /// registry never disagree, and the generation check covers the whole
    /// thing. When the release fails nothing changes (the agent stays
    /// registered and the call can be retried) and the I/O error is returned.
    ///
    /// `before_reuse` runs once the agent is off the roster, still under the
    /// lock, so what it cleans up for the old registration (the journal's
    /// rows) is queued before any registration of the same name can exist.
    /// The room memberships are removed under the lock too, matched by
    /// registration rather than by name.
    pub(super) fn remove_agent_as(
        &self,
        key: &str,
        gen: Option<u64>,
        until_ms: u64,
        fate: NameFate,
        guard: RemoveGuard,
        before_reuse: impl FnOnce(),
    ) -> Result<Option<Removed>, RemoveFail> {
        let mut holds = self.holds.lock();
        if gen.is_some_and(|g| self.roster.get(key).is_none_or(|a| a.gen != g)) {
            return Ok(None);
        }
        if let Some(current) = self.roster.get(key) {
            // Check, then (after the release) commit, all under `holds`: a
            // failure below never touches the agent.
            let st = current.inner.lock();
            if guard.key.is_some_and(|expected| st.key != expected) {
                return Err(RemoveFail::Changed);
            }
            if guard.counter.is_some_and(|c| c <= st.key_counter) {
                return Err(RemoveFail::Stale(st.key_counter));
            }
            drop(st);
            if fate != NameFate::Hold {
                if let Some(ring) = &self.keyring {
                    ring.release(key).map_err(RemoveFail::Io)?;
                }
            }
            // Test seam: between the release and the commit of the counter.
            #[cfg(test)]
            if let Some(hook) = RELEASED_HOOK.with(|h| h.borrow_mut().take()) {
                hook();
            }
        }
        let Some(agent) = self.roster.remove(key) else {
            return Ok(None);
        };
        self.names.write().remove(key);
        let rooms;
        let queued = {
            let mut st = agent.inner.lock();
            st.removed = true;
            st.read.clear();
            agent.publish_oldest_read(&st);
            agent.indexed.store(false, Relaxed);
            self.readers.remove(key);
            rooms = std::mem::take(&mut st.rooms);
            // Never lower the counter: a KeyPackage publish may have spent a
            // higher one since the check, and the hold records this value.
            if let Some(counter) = guard.counter {
                st.key_counter = st.key_counter.max(counter);
            }
            self.sent_by_gone.fetch_add(st.sent, Relaxed);
            let held_key = st.key.zip(st.key_proof).map(|(bound, proof)| HeldKey {
                key: bound,
                proof,
                counter: st.key_counter,
            });
            match fate {
                NameFate::Hold | NameFate::HoldReleased => {
                    holds.insert(
                        key.to_string(),
                        Hold {
                            until_ms,
                            registered_ms: st.registered_ms,
                            key: held_key,
                        },
                    );
                }
                NameFate::Free => {
                    holds.remove(key);
                }
            }
            let direct = st.leased_direct();
            st.leased.clear();
            st.leased_bytes = 0;
            std::mem::take(&mut st.unread).len() + direct
        };
        // Test seam: runs inside the transition, with the lock held, where a
        // racing reclaim must wait.
        #[cfg(test)]
        if let Some(hook) = REMOVAL_HOOK.with(|h| h.borrow_mut().take()) {
            hook();
        }
        before_reuse();
        // The old registration leaves its rooms before the name is reusable:
        // a new registration that joins the same room finds no stale
        // membership of the old one to be mistaken for its own.
        let room_keys = rooms
            .iter()
            .map(|r| Key::fold(&r.name).as_str().to_string())
            .collect();
        self.leave_all_rooms(&agent, rooms);
        drop(holds);
        self.unread.0.fetch_sub(queued, Relaxed);
        let discarded = self.discard_mail_to(key, agent.gen);
        self.total.0.fetch_sub(discarded, Relaxed);
        agent.signal.notify.notify_waiters();
        // Notify sockets watch the signal of this registration only: close
        // them (they would never ring again), as a disconnect does.
        agent.signal.disconnect_sockets();
        agent.signal.ring();
        Ok(Some((agent, discarded as i64, room_keys)))
    }

    /// Kill every live message addressed to registration `gen` of the folded
    /// name `key`, and tidy what that leaves behind. Returns how many it
    /// killed.
    fn discard_mail_to(&self, key: &str, gen: u64) -> usize {
        let convos = self.convos.of_agent(key);
        let (mut discarded, mut freed) = (0, 0);
        for (convo_key, convo) in convos {
            let mut log = convo.log.lock();
            for msg in log.live().filter(|m| m.to_gen == gen && m.kill()) {
                discarded += 1;
                freed += msg.cost();
            }
            log.compact();
            log.retired = log.is_empty();
            let gone = log.retired;
            drop(log);
            if gone {
                self.convos
                    .remove_if(&convo_key, |c| Arc::ptr_eq(c, &convo));
            }
        }
        self.release_bytes(freed);
        discarded
    }

    /// Drop dead entries from every conversation, and the conversations left
    /// empty.
    pub(super) fn compact_convos(&self) {
        self.convos.retain(|convo| {
            let mut log = convo.log.lock();
            log.compact();
            log.retired = log.is_empty();
            !log.retired
        });
    }

    /// Wake every parked pull: the agents are gone, or the bus closed.
    pub(super) fn wake_all(&self) {
        self.roster.for_each(|agent| {
            agent.signal.notify.notify_waiters();
            agent.signal.ring();
        });
    }

    /// Drop everything: roster, mail, holds. Wakes every parked pull (they
    /// fail `unregistered`, or `shutting_down` once the bus is closed).
    /// Returns `(messages, agents)` removed.
    pub(super) fn clear(&self) -> (i64, i64) {
        let mut holds = self.holds.lock();
        let agents = self.roster.drain();
        self.names.write().clear();
        self.readers.drain();
        self.public_names.write().clear();
        let counts = (self.total.0.load(Relaxed) as i64, agents.len() as i64);
        for agent in agents {
            let mut st = agent.inner.lock();
            st.removed = true;
            self.sent_by_gone.fetch_add(st.sent, Relaxed);
            drop(st);
            agent.signal.notify.notify_waiters();
            agent.signal.ring();
        }
        holds.clear();
        for convo in self.convos.drain() {
            convo.log.lock().retired = true;
        }
        for room in self.rooms.drain() {
            room.inner.lock().retired = true;
        }
        self.total.0.store(0, Relaxed);
        self.unread.0.store(0, Relaxed);
        self.bytes.0.store(0, Relaxed);
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::names::AgentName;

    /// After overlapping stream and HTTP pull lease returns, `take_merged`
    /// with a tight byte cap (`items = 2, bytes = 1`) must return `m1`, mark
    /// `m1` alone read, and leave `m2` unread.
    #[tokio::test]
    async fn test_take_merged_with_tiny_byte_cap_after_overlapping_lease_returns() {
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicU64::new(1_000));
        let tick = now.clone();
        let bus = Bus::new(&dir.path().join("state_merge"))
            .unwrap()
            .with_clock(move || tick.load(Relaxed));
        let (a, b) = (
            AgentName::parse("a").unwrap(),
            AgentName::parse("b").unwrap(),
        );
        bus.register(&a).await.unwrap();
        bus.register(&b).await.unwrap();

        let r1 = bus.send(&a, &b, "m1".into()).await.unwrap();
        let m1_id: u64 = r1.id.parse().unwrap();
        let stream = bus.open_stream(&b).unwrap();
        assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 1);

        let r2 = bus.send(&a, &b, "m2".into()).await.unwrap();
        let m2_id: u64 = r2.id.parse().unwrap();
        let leased = bus
            .check_inbox_leased(&b, 0, Some(1), None, 5_000)
            .await
            .unwrap();
        assert_eq!(leased.messages[0].body, "m2");

        drop(stream);
        now.fetch_add(5_000, Relaxed);

        let state = bus.open().unwrap();
        let agent = state.agent("b", "b").unwrap();
        let batch = {
            let mut st = agent.inner.lock();
            assert!(crate::bus::stream::expire_pull_leases(
                &agent,
                &mut st,
                now.load(Relaxed)
            ));
            let ids: Vec<u64> = st.unread.iter().map(|m| m.id).collect();
            assert_eq!(ids, vec![m1_id, m2_id], "unread deque stays sorted by id");
            state
                .take_merged(
                    &agent,
                    &mut st,
                    Hot::default(),
                    Take::Read(now.load(Relaxed)),
                    Page { items: 2, bytes: 1 },
                )
                .expect("first direct message fits")
        };
        assert_eq!(batch.messages.len(), 1);
        assert_eq!(batch.messages[0].id, m1_id);
        assert!(
            batch.messages[0].read_at_ms().is_some(),
            "m1 is marked read"
        );
        assert_eq!(batch.remaining, 1);

        let st = agent.inner.lock();
        assert_eq!(st.unread.len(), 1);
        assert_eq!(st.unread[0].id, m2_id, "m2 stays unread");
        assert!(st.unread[0].read_at_ms().is_none(), "m2 is still unread");
    }
}
