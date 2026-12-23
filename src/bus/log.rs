//! Messages and the conversation logs that hold them.
//!
//! A message is written once, shared as an [`Arc`] between the log it lives
//! in, its recipient's unread queue and the read-order queue, and never
//! mutated except for its read time and its `dead` mark, both atomics. A
//! conversation log is an append-only [`VecDeque`] sorted by message id; the
//! mail between two agents is one log. Rooms (a later phase) are the same
//! shape: a log plus a cursor per reader.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;

use super::clock::rfc3339_ms;
use super::Message;

/// Bytes of a message's wire JSON that do not depend on its content: the
/// punctuation, the key names, a 24-character `createdAt` and `"readAt":null`.
const WIRE_FIXED_BYTES: usize =
    r#"{"id":"","from":"","to":"","body":,"createdAt":"2000-01-01T00:00:00.000Z","readAt":null}"#
        .len();

/// Same for a room message: `room` in place of `to`.
const ROOM_WIRE_FIXED_BYTES: usize =
    r#"{"id":"","from":"","room":"","body":,"createdAt":"2000-01-01T00:00:00.000Z","readAt":null}"#
        .len();

/// Who a message is for: an agent (`to` and the registration it was sent to),
/// or a room (then `to` is empty and `to_gen` 0, which no registration has).
pub(super) struct Target {
    pub to: Arc<str>,
    pub to_gen: u64,
    pub room: Option<Arc<str>>,
}

/// A mail message. Immutable once sent, apart from the two atomics.
#[derive(Debug)]
pub(super) struct Msg {
    /// The cache owns the receipt. A retained message must not pin an
    /// evicted key or revive it when a later read is journaled.
    pub retry: std::sync::Weak<super::retry::Record>,
    /// Delivery order: strictly increasing for the life of the process (and
    /// across a persisted restart), assigned under the bus lock. Also the
    /// `history` cursor.
    pub id: u64,
    /// Sender, spelled as the roster stored it when the message was sent.
    pub from: Arc<str>,
    /// Recipient, spelled as the roster stored it when the message was sent.
    pub to: Arc<str>,
    /// Which registration of the recipient it was addressed to, so that
    /// discarding an agent's mail never touches mail for a later holder of
    /// the same name.
    pub to_gen: u64,
    /// The room it was sent to, for a room message (then `to` is empty and
    /// `to_gen` 0, which no registration has).
    pub room: Option<Arc<str>>,
    /// Body exactly as sent (never trimmed).
    pub body: Box<str>,
    /// Milliseconds since the Unix epoch when the send was accepted.
    pub created_ms: u64,
    /// Milliseconds since the Unix epoch when the recipient read it; 0 while
    /// unread.
    pub read_ms: AtomicU64,
    /// Set when the message is gone (expired, pruned, or discarded with its
    /// recipient). Logs and queues drop dead entries lazily.
    pub dead: AtomicBool,
    /// Serialized size of the message as an unread [`Message`], computed once
    /// so sizing a page never serializes anything.
    pub wire_len: usize,
    /// The unread wire JSON, built on first use and shared by every
    /// recipient a push serves: a room message goes to many streams and is
    /// serialized once.
    wire_json: OnceLock<Box<str>>,
    /// Where the unread wire JSON was last written in the shared ring (see
    /// [`crate::ring`]), or [`NOT_IN_RING`]. Several streams push one room
    /// message; the first writes it and the rest point at the same record
    /// while the ring has not come round to it.
    ring_pos: AtomicU64,
}

/// [`Msg::ring_pos`] for a message not in the shared ring.
const NOT_IN_RING: u64 = u64::MAX;

impl Msg {
    /// Build a message. `body_json_len` is the body's size once JSON-escaped
    /// and quoted, measured by the caller outside the bus lock.
    pub(super) fn new(
        id: u64,
        from: Arc<str>,
        target: Target,
        body: Box<str>,
        body_json_len: usize,
        created_ms: u64,
    ) -> Self {
        let Target { to, to_gen, room } = target;
        // Roster names are ASCII without characters JSON escapes, and an id
        // is decimal digits, so their wire size is their length.
        let fixed = if room.is_some() {
            ROOM_WIRE_FIXED_BYTES
        } else {
            WIRE_FIXED_BYTES
        };
        let target_len = room.as_ref().map_or(to.len(), |r| r.len());
        let wire_len = fixed + digits(id) + from.len() + target_len + body_json_len;
        Self {
            retry: std::sync::Weak::new(),
            id,
            from,
            to,
            to_gen,
            room,
            body,
            created_ms,
            read_ms: AtomicU64::new(0),
            dead: AtomicBool::new(false),
            wire_len,
            wire_json: OnceLock::new(),
            ring_pos: AtomicU64::new(NOT_IN_RING),
        }
    }

    /// What this message is charged against the byte budget: its body and
    /// [`super::MESSAGE_OVERHEAD_BYTES`].
    pub(super) fn cost(&self) -> usize {
        self.body.len() + super::MESSAGE_OVERHEAD_BYTES
    }

    /// Milliseconds since the Unix epoch when it was read; `None` while unread.
    pub(super) fn read_at_ms(&self) -> Option<u64> {
        Some(self.read_ms.load(Relaxed)).filter(|&ms| ms != 0)
    }

    /// True once the message is gone.
    pub(super) fn is_dead(&self) -> bool {
        self.dead.load(Relaxed)
    }

    /// Mark the message gone. Returns true for the call that did it.
    pub(super) fn kill(&self) -> bool {
        !self.dead.swap(true, Relaxed)
    }

    /// Serialized size as it would go in a page: [`Msg::wire_len`] plus what
    /// a read time adds over `null`.
    pub(super) fn page_len(&self) -> usize {
        // `"2000-01-01T00:00:00.000Z"` is 26 bytes where `null` is 4.
        self.wire_len + self.read_at_ms().map_or(0, |_| 22)
    }

    /// The wire JSON of this message, as [`Msg::to_wire`] would serialize it.
    /// An unread message's is built once and shared.
    pub(super) fn wire_json(&self) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        let build = |m: &Self| serde_json::to_string(&m.to_wire()).unwrap_or_default();
        if self.read_at_ms().is_some() {
            return Cow::Owned(build(self));
        }
        Cow::Borrowed(self.wire_json.get_or_init(|| build(self).into_boxed_str()))
    }

    /// Where this message was last written in the shared ring, if it was.
    pub(super) fn ring_pos(&self) -> Option<u64> {
        Some(self.ring_pos.load(Relaxed)).filter(|&pos| pos != NOT_IN_RING)
    }

    /// Remember where this message was written in the shared ring.
    pub(super) fn set_ring_pos(&self, pos: u64) {
        self.ring_pos.store(pos, Relaxed);
    }

    /// The wire shape. Builds the id and timestamps here, so call it after
    /// releasing the bus lock.
    pub(super) fn to_wire(&self) -> Message {
        Message {
            id: self.id.to_string(),
            from: self.from.to_string(),
            to: self.to.to_string(),
            room: self.room.as_ref().map(ToString::to_string),
            body: self.body.to_string(),
            created_at: rfc3339_ms(self.created_ms),
            read_at: self.read_at_ms().map(rfc3339_ms),
        }
    }
}

fn digits(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |d| d as usize + 1)
}

/// The size of `body` once JSON-escaped and quoted, counted without building
/// the escaped string.
pub(super) fn json_len(body: &str) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Serializing a str cannot fail and Count never errors; the fallback
    // only keeps the signature honest.
    serde_json::to_writer(&mut count, body).map_or(body.len(), |()| count.0)
}

/// Dead entries a log tolerates before its first compaction.
const MIN_COMPACT_LEN: usize = 64;

/// Every message exchanged between two agents, in both directions, behind
/// its own lock so unrelated conversations never wait on each other.
#[derive(Debug, Default)]
pub(super) struct Convo {
    pub log: Mutex<ConvoLog>,
}

/// The log itself: sorted by id, so a position is found by binary search
/// however many dead entries lie between.
#[derive(Debug)]
pub(super) struct ConvoLog {
    log: VecDeque<Arc<Msg>>,
    /// Length at which the next append sweeps dead entries out of the middle.
    compact_at: usize,
    /// Set when the log was removed from the conversation map: an append that
    /// finds it must look the conversation up again.
    pub retired: bool,
}

impl Default for ConvoLog {
    fn default() -> Self {
        Self {
            log: VecDeque::new(),
            compact_at: MIN_COMPACT_LEN,
            retired: false,
        }
    }
}

impl ConvoLog {
    /// Append `msg`, whose id exceeds every id in the log. Dead entries at
    /// the front are dropped now; the ones between live messages when the
    /// log doubles past its last compaction, so appends stay O(1) amortized
    /// and a log never holds more than twice its live messages.
    pub(super) fn push(&mut self, msg: Arc<Msg>) {
        while self.log.front().is_some_and(|m| m.is_dead()) {
            self.log.pop_front();
        }
        if self.log.len() >= self.compact_at {
            self.compact();
        }
        self.log.push_back(msg);
    }

    /// Drop every dead entry.
    pub(super) fn compact(&mut self) {
        self.log.retain(|m| !m.is_dead());
        self.compact_at = (self.log.len() * 2).max(MIN_COMPACT_LEN);
    }

    /// True when no message in the log is alive.
    pub(super) fn is_empty(&self) -> bool {
        self.log.iter().all(|m| m.is_dead())
    }

    /// Live messages with an id below `before` (all of them for `None`),
    /// newest first.
    pub(super) fn newest_first(&self, before: Option<u64>) -> impl Iterator<Item = &Arc<Msg>> {
        let end = before.map_or(self.log.len(), |b| self.log.partition_point(|m| m.id < b));
        self.log.range(..end).rev().filter(|m| !m.is_dead())
    }

    /// Every live message, oldest first.
    pub(super) fn live(&self) -> impl Iterator<Item = &Arc<Msg>> {
        self.log.iter().filter(|m| !m.is_dead())
    }
}
