//! Rooms: named conversations with any number of members.
//!
//! A room is an append-only ring of `Arc`'d messages (the last
//! [`State::room_capacity`] of them, oldest pushed out first) and a cursor
//! per member: the id of the last room message that member has taken. What a
//! member has not read is the room's messages past its cursor that others
//! sent. A send touches no member: it appends, and counts itself in the room's
//! total and in its sender's own count. Everything about a member's backlog is
//! worked out when the member looks: its unread messages are those retained
//! past its cursor that others sent, and the ones it lost are the others'
//! messages the room has counted for it (`appended - own - settled`) that are
//! no longer retained, reported as `skipped` on its next pull. So a send costs
//! the same in a room of two members and a room of a thousand, and a member
//! that never pulls costs the room nothing. The members' wake-ups run after
//! the room's lock is released. New members start at the head of the log:
//! they see what comes next, and `history` shows the retained past.
//!
//! Locks: a room has one `Mutex`, taken after an agent's (a pull reads and
//! advances its cursors under its own agent lock) and before the
//! conversation map. No path holds two room locks, and nothing takes an
//! agent's lock while holding a room's. An agent's `rooms` list is a hint:
//! the room's `members` map decides membership, so the two being briefly out
//! of step (between the two halves of a join or leave) is harmless.
//!
//! Identity is the caller-supplied name, like every other call. A private
//! room is invite-only and unlisted for everyone else; any local process can
//! still claim a member's name, so it is etiquette, not a security boundary.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Bound;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use parking_lot::Mutex;

use super::log::{Msg, Target};
use super::park::Signal;
use super::signed::{SendGate, SignedState};
use super::state::{page_from_newest, Agent, Key, State};
use super::{
    MailErr, RoomEntry, RoomInfo, MAX_BATCH, MAX_DIGEST_NAMES, MAX_ROOMS, MAX_ROOMS_PER_AGENT,
    MAX_ROOM_MEMBERS,
};
use crate::names::RoomName;

/// Monotonic generator for [`Member::gen`], unique across every join in this
/// process so a stale lease from an earlier membership can never touch a
/// later one.
static NEXT_MEMBER_GEN: AtomicU64 = AtomicU64::new(1);

/// Mint a fresh membership generation id.
pub(super) fn next_member_gen() -> u64 {
    NEXT_MEMBER_GEN.fetch_add(1, Relaxed)
}

/// One agent's place in a room.
#[derive(Debug)]
pub(super) struct Member {
    /// Unique generation of this membership (changes on leave + rejoin).
    pub gen: u64,
    /// The agent's name as registered.
    pub name: Arc<str>,
    /// What a send to the room pokes.
    pub signal: Arc<Signal>,
    /// Id of the last room message this member has taken, or the log's head
    /// when it joined.
    pub cursor: u64,
    /// Highest acknowledged id. A lease advances only the delivery cursor.
    pub acknowledged: u64,
    /// Messages this member has sent to the room since it joined.
    pub own: u64,
    /// The ids of those the room may still retain, ascending: what lets the
    /// room count a member's unread messages without looking at them.
    pub own_ids: VecDeque<u64>,
    /// How many of the room's messages from others (`appended - own`) the
    /// member has settled: taken, reported lost, or sent before it joined.
    /// What is left over is its backlog, retained or lost.
    pub settled: u64,
}

/// The members of a room by folded name, and the signals a send wakes.
///
/// Reads go through [`Deref`]; adding and removing members rebuilds
/// [`Members::signals`], so a send can hand the list to the wake-up it runs
/// after the room's lock is released without touching any member.
#[derive(Debug, Default)]
pub(super) struct Members {
    map: HashMap<String, Member>,
    signals: Arc<[Arc<Signal>]>,
}

impl Deref for Members {
    type Target = HashMap<String, Member>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Members {
    /// Seat `member` under the folded name `key`.
    pub(super) fn insert(&mut self, key: String, member: Member) -> Option<Member> {
        let old = self.map.insert(key, member);
        self.rebuild();
        old
    }

    /// Take the member under `key` out.
    pub(super) fn remove(&mut self, key: &str) -> Option<Member> {
        let old = self.map.remove(key);
        if old.is_some() {
            self.rebuild();
        }
        old
    }

    /// The member under `key`, to change its cursor or counts.
    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut Member> {
        self.map.get_mut(key)
    }

    /// The signal of every member, shared: cloning it is one reference count.
    pub(super) fn signals(&self) -> Arc<[Arc<Signal>]> {
        self.signals.clone()
    }

    fn rebuild(&mut self) {
        self.signals = self.map.values().map(|m| m.signal.clone()).collect();
    }
}

/// What [`State::send_room_many`] answers: the result of each message, in
/// order, and how many members were listening afterwards.
pub(super) type RoomSent = (Vec<Result<Arc<Msg>, MailErr>>, usize);

/// One message for [`State::send_room_many`].
pub(super) struct RoomSend<'a> {
    pub retry: Option<&'a super::retry::Attempt>,
    pub body: Box<str>,
    /// The body's JSON-escaped size.
    pub body_json_len: usize,
    /// What the message must prove to enter the room.
    pub gate: SendGate<'a>,
}

/// What [`Room::digest`] saw: one member's unread mail in one room.
#[derive(Debug)]
pub(super) struct RoomDigest {
    /// Unread room messages past the member's cursor.
    pub unread: usize,
    /// The first distinct senders among them, oldest message first.
    pub senders: Vec<Arc<str>>,
    /// Id of the newest of them.
    pub newest: u64,
}

/// What changes about a room.
#[derive(Debug)]
pub(super) struct RoomState {
    /// The retained messages, sorted by id.
    pub log: VecDeque<Arc<Msg>>,
    /// Members by folded name.
    pub members: Members,
    /// Messages ever appended to the room, for the members' backlog counts.
    pub appended: u64,
    /// Folded names invited to a private room and not yet joined.
    pub invited: HashSet<String>,
    /// Id of the oldest retained message ([`NO_MESSAGE`] when empty),
    /// published so the byte budget can find the room whose oldest message is
    /// oldest without locking every room. Shared with [`Room::oldest`].
    pub oldest: Arc<AtomicU64>,
    /// Set when the room was removed from the room map; whoever finds it
    /// treats the room as gone.
    pub retired: bool,
    /// What a signed room adds; `None` for every ordinary room.
    pub signed: Option<SignedState>,
    /// The room's active topics.
    pub topics: super::topics::RoomTopics,
}

/// A room.
#[derive(Debug)]
pub(super) struct Room {
    /// The name as the room was created.
    pub name: Arc<str>,
    /// Invite-only and unlisted.
    pub private: bool,
    pub description: Option<String>,
    /// The system room this is, from its reserved name; `None` for every
    /// ordinary room. Immutable, so readable without the room's lock.
    pub system: Option<super::SystemRoom>,
    /// [`RoomState::oldest`], readable without the room's lock.
    pub oldest: Arc<AtomicU64>,
    pub inner: Mutex<RoomState>,
}

/// [`RoomState::oldest`] of a room with no messages.
pub(super) const NO_MESSAGE: u64 = u64::MAX;

impl Default for RoomState {
    fn default() -> Self {
        Self {
            log: VecDeque::new(),
            members: Members::default(),
            appended: 0,
            invited: HashSet::new(),
            oldest: Arc::new(AtomicU64::new(NO_MESSAGE)),
            retired: false,
            signed: None,
            topics: super::topics::RoomTopics::default(),
        }
    }
}

impl RoomState {
    /// Publish the id of the oldest retained message.
    pub(super) fn publish_oldest(&self) {
        let id = self.log.front().map_or(NO_MESSAGE, |m| m.id);
        self.oldest.store(id, Relaxed);
    }

    /// Id of the newest retained message, 0 when there is none.
    fn head(&self) -> u64 {
        self.log.back().map_or(0, |m| m.id)
    }

    pub(super) fn member(&self, agent: &Agent) -> Option<&Member> {
        self.members.get(Key::fold(&agent.name).as_str())
    }

    /// A new member at the head of the log: nothing of the room's past is
    /// its backlog.
    pub(super) fn member_for(&self, agent: &Agent) -> Member {
        Member {
            gen: next_member_gen(),
            name: agent.name.clone(),
            signal: agent.signal.clone(),
            cursor: self.head(),
            acknowledged: self.head(),
            own: 0,
            own_ids: VecDeque::new(),
            settled: self.appended,
        }
    }

    /// The room's messages from others that `member` has not settled.
    fn outstanding(&self, member: &Member) -> u64 {
        (self.appended - member.own).saturating_sub(member.settled)
    }

    /// The retained messages past `cursor` that were not sent by `name`.
    fn unread_after<'a>(
        &'a self,
        name: &'a str,
        cursor: u64,
    ) -> impl Iterator<Item = &'a Arc<Msg>> {
        let start = self.log.partition_point(|m| m.id <= cursor);
        self.log
            .range(start..)
            .filter(move |m| !m.from.eq_ignore_ascii_case(name))
    }

    /// How many retained messages past `cursor` `member` did not send: the
    /// retained ones past the cursor, less its own among them, both found by
    /// binary search.
    fn unread_count(&self, member: &Member, cursor: u64) -> usize {
        let past = self.log.len() - self.log.partition_point(|m| m.id <= cursor);
        let from = self
            .log
            .front()
            .map_or(u64::MAX, |m| m.id)
            .max(cursor.saturating_add(1));
        let own = member.own_ids.len() - member.own_ids.partition_point(|&id| id < from);
        past.saturating_sub(own)
    }

    /// How many messages `member` has unread, and how many it lost to the
    /// room filling up that it has not been told of.
    pub(super) fn backlog(&self, member: &Member) -> (usize, u64) {
        let unread = self.unread_count(member, member.cursor);
        (
            unread,
            self.outstanding(member).saturating_sub(unread as u64),
        )
    }

    /// Push the oldest message out. Returns the bytes freed; `None` when the
    /// log is empty. Members that had not taken it find it lost when they
    /// look (see [`backlog`](Self::backlog)); none is touched here.
    fn evict_oldest(&mut self) -> Option<usize> {
        let oldest = self.log.pop_front()?;
        self.publish_oldest();
        Some(oldest.cost())
    }

    /// Append `msg`, sent by the member under `sender` (its id exceeds every
    /// id in the log; the caller has made room). Returns the signals of the
    /// room's members, to be woken once the room's lock is released.
    fn append(&mut self, msg: Arc<Msg>, sender: &str) -> Arc<[Arc<Signal>]> {
        let front = self.log.front().map_or(msg.id, |m| m.id);
        if let Some(member) = self.members.get_mut(sender) {
            member.own += 1;
            while member.own_ids.front().is_some_and(|&id| id < front) {
                member.own_ids.pop_front();
            }
            member.own_ids.push_back(msg.id);
        }
        self.appended += 1;
        self.log.push_back(msg);
        self.publish_oldest();
        self.members.signals()
    }

    /// The room as it goes on the wire.
    pub(super) fn info(&self, room: &Room) -> RoomInfo {
        let mut names: Vec<(&String, &Member)> = self.members.iter().collect();
        names.sort_unstable_by(|a, b| a.0.cmp(b.0));
        RoomInfo {
            room: room.name.to_string(),
            description: room.description.clone(),
            private: room.private,
            members: names.into_iter().map(|(_, m)| m.name.to_string()).collect(),
            paused: self.signed.as_ref().is_some_and(|s| s.paused),
            system: room.system,
        }
    }
}

/// Tell the members of a room (all but the sender, whose signal is `sender`)
/// that a message landed: point each at the room, wake a pull parked on it and
/// ring its notify sockets. Returns how many were listening (a parked pull, a
/// stream or a notify socket), the `notified` count of the sender's receipt.
///
/// Runs after the room's lock is released, with the message already in the
/// room: a member that took it meanwhile is only pointed at a room with
/// nothing new, and one that parks meanwhile is left a permit by
/// `notify_one`, so no wake-up is lost.
fn wake_members(signals: &[Arc<Signal>], sender: &Arc<Signal>, room: &Arc<str>) -> usize {
    let mut heard = 0;
    for signal in signals {
        if Arc::ptr_eq(signal, sender) {
            continue;
        }
        heard += usize::from(signal.listening());
        signal.mark_room(room);
        if signal.parked() > 0 {
            signal.notify.notify_one();
        }
        signal.ring();
    }
    heard
}

/// The error for `agent` using a room it is not in. A private room answers
/// `room_not_found` unless the agent was invited, so asking about a name
/// cannot tell a private room from none; `create_room`'s `room_exists` can
/// still reveal that a name is taken.
pub(super) fn not_in_room(room: &Room, st: &RoomState, agent: &Agent, asked: &RoomName) -> MailErr {
    let invited = st.invited.contains(Key::fold(&agent.name).as_str());
    if st.retired || (room.private && !invited) {
        MailErr::RoomNotFound {
            room: asked.to_string(),
        }
    } else {
        MailErr::NotAMember {
            agent: agent.name.to_string(),
            room: room.name.to_string(),
        }
    }
}

/// Room mail waiting for one agent, as one pull sees it.
pub(super) struct Waiting {
    /// The oldest unread messages, at most a page's worth, oldest first.
    pub messages: Vec<Arc<Msg>>,
    /// All the agent's unread messages in the room.
    pub unread: usize,
    /// Messages it lost to the room filling up.
    pub skipped: u64,
    /// Generation of the membership these messages belong to.
    pub member_gen: u64,
}

impl Room {
    /// What `me` has waiting in this room (up to `limit` messages); `None` when it is not a member.
    ///
    /// With `is_blocked(member.gen)` true (another owner, a stream versus an
    /// HTTP pull or a plain read, still holds unacknowledged mail from this
    /// membership) no message is handed out, only the counts: reading past
    /// held mail would let a restart skip it, or a lease expiry deliver the
    /// later mail twice.
    pub(super) fn waiting(
        &self,
        me: &Agent,
        limit: usize,
        is_blocked: impl FnOnce(u64) -> bool,
    ) -> Option<Waiting> {
        let st = self.inner.lock();
        let member = st.members.get(Key::fold(&me.name).as_str())?;
        let blocked = is_blocked(member.gen);
        let messages: Vec<_> = if blocked {
            Vec::new()
        } else {
            st.unread_after(&member.name, member.cursor)
                .take(limit)
                .cloned()
                .collect()
        };
        let (unread, skipped) = st.backlog(member);
        Some(Waiting {
            messages,
            unread,
            skipped,
            member_gen: member.gen,
        })
    }

    /// What `me` has unread in this room, without taking or marking anything:
    /// the count, the first [`MAX_DIGEST_NAMES`] distinct senders (oldest
    /// message first) and the newest id. `None` when it is not a member or
    /// has nothing unread. Costs one pass over the room's retained log.
    pub(super) fn digest(&self, me: &Agent) -> Option<RoomDigest> {
        let st = self.inner.lock();
        let member = st.members.get(Key::fold(&me.name).as_str())?;
        let (mut senders, mut newest, mut unread): (Vec<Arc<str>>, u64, usize) = (Vec::new(), 0, 0);
        for msg in st.unread_after(&member.name, member.cursor) {
            newest = msg.id;
            unread += 1;
            if senders.len() < MAX_DIGEST_NAMES
                && !senders.iter().any(|s| s.eq_ignore_ascii_case(&msg.from))
            {
                senders.push(msg.from.clone());
            }
        }
        (unread > 0 && newest > 0).then_some(RoomDigest {
            unread,
            senders,
            newest,
        })
    }

    /// Record that `me` took the messages with these `ids` (ascending) from
    /// this room, and report its skipped count. Returns what is still unread
    /// and how many messages were skipped.
    ///
    /// A message pushed out between the pull's look and this call was already
    /// counted as skipped, so it is not taken off the unread count again.
    pub(super) fn commit(&self, me: &Agent, ids: &[u64], read: bool) -> (usize, u64) {
        let mut guard = self.inner.lock();
        let st = &mut *guard;
        let Some(member) = st.members.get(Key::fold(&me.name).as_str()) else {
            return (0, 0);
        };
        let (_, skipped) = st.backlog(member);
        let cursor = ids
            .last()
            .map_or(member.cursor, |&last| member.cursor.max(last));
        let left = st.unread_count(member, cursor);
        let settled = (st.appended - member.own).saturating_sub(left as u64);
        let member = st
            .members
            .get_mut(Key::fold(&me.name).as_str())
            .expect("the member was just found");
        member.cursor = cursor;
        if read {
            if let Some(&id) = ids.last() {
                member.acknowledged = member.acknowledged.max(id);
            }
        }
        member.settled = settled;
        (left, skipped)
    }
}

/// What [`Room::mark_read`] did for a member: whether its position moved, and
/// the membership and the newest message the mark covers, which the caller
/// uses to settle the member's outstanding leases that the mark reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RoomMark {
    /// The member's read position moved, so it is worth journaling.
    pub moved: bool,
    /// The member's membership generation the mark applied to.
    pub member_gen: u64,
    /// The newest message the mark reads, never past the room's newest post.
    pub through: u64,
}

impl Room {
    /// Mark every message up to `up_to` read for the member `me`, handing none
    /// out, so later posts stay unread. `None` when it is not a member.
    ///
    /// The caller holds `me`'s lock (the codebase's order: agent before room)
    /// and settles, in the same hold, the leases the mark covers (see
    /// [`AgentState::settle_marked`](super::state::AgentState::settle_marked)):
    /// a lease left behind would wind the cursor back through the mark.
    pub(super) fn mark_read(&self, me: &Agent, up_to: u64) -> Option<RoomMark> {
        let mut guard = self.inner.lock();
        let st = &mut *guard;
        let key = Key::fold(&me.name);
        let member = st.members.get(key.as_str())?;
        let member_gen = member.gen;
        let through = up_to.min(st.head());
        if through <= member.cursor && through <= member.acknowledged {
            return Some(RoomMark {
                moved: false,
                member_gen,
                through,
            });
        }
        let cursor = member.cursor.max(through);
        let left = st.unread_count(member, cursor);
        let settled = (st.appended - member.own).saturating_sub(left as u64);
        let member = st
            .members
            .get_mut(key.as_str())
            .expect("the member was just found");
        member.cursor = cursor;
        member.acknowledged = member.acknowledged.max(through);
        member.settled = settled;
        Some(RoomMark {
            moved: true,
            member_gen,
            through,
        })
    }

    /// Advance the durable position only once a lease from the same membership
    /// (`member_gen`) is settled. Returns `true` when that membership is still
    /// current.
    pub(super) fn acknowledge(&self, me: &Agent, member_gen: u64, id: u64) -> bool {
        if let Some(member) = self
            .inner
            .lock()
            .members
            .get_mut(Key::fold(&me.name).as_str())
        {
            if member.gen == member_gen {
                member.acknowledged = member.acknowledged.max(id);
                return true;
            }
        }
        false
    }

    /// The generation of `me`'s current membership of this room; `None` when
    /// `me` is not in it (it left, or the room was deleted and emptied).
    ///
    /// A post leased under any other generation is no longer `me`'s mail.
    /// Takes the room's lock; a caller counting many leases of one room asks
    /// once and compares them all against the answer, so that a leave cannot
    /// fall between two of them.
    pub(super) fn current_gen(&self, me: &Agent) -> Option<u64> {
        let found = self
            .inner
            .lock()
            .members
            .get(Key::fold(&me.name).as_str())
            .map(|m| m.gen);
        #[cfg(test)]
        if let Some(hook) = super::state::LEASE_CHECK_HOOK.with(|h| h.borrow_mut().take()) {
            hook();
        }
        found
    }

    /// Take back what a stream or pull had leased from this room under
    /// `member_gen` and not yet acknowledged: `ids` ascending. If `me` left
    /// and rejoined since (`member.gen != member_gen`), the stale lease is
    /// ignored so the new membership keeps its starting cursor and counts.
    pub(super) fn rewind(&self, me: &Agent, member_gen: u64, ids: &[u64]) -> bool {
        let mut st = self.inner.lock();
        let Some(member) = st.members.get_mut(Key::fold(&me.name).as_str()) else {
            return false;
        };
        if member.gen != member_gen {
            return false;
        }
        let Some(&first) = ids.first() else {
            return false;
        };
        member.cursor = member.cursor.min(first.saturating_sub(1));
        member.settled = member.settled.saturating_sub(ids.len() as u64);
        me.signal.mark_room(&self.name);
        true
    }
}

impl State {
    /// `signature_required` for a plain room call when the bus requires
    /// signatures (a room restored from before then is still unsigned).
    fn refuse_when_required(&self, room: &RoomName) -> Result<(), MailErr> {
        if self.require_signatures {
            Err(MailErr::SignatureRequired {
                room: room.to_string(),
            })
        } else {
            Ok(())
        }
    }

    /// A room under `key`, treating a retired one as absent.
    pub(super) fn live_room(&self, room: &RoomName) -> Result<Arc<Room>, MailErr> {
        self.rooms.get(&room.folded()).ok_or_else(|| {
            if self.quarantined_names.lock().contains(&room.folded()) {
                // Set aside because it can no longer be saved: nothing more
                // is admitted to it.
                MailErr::StorageFull { pending: 0 }
            } else {
                MailErr::RoomNotFound {
                    room: room.to_string(),
                }
            }
        })
    }

    /// Create `room` with `agent` as its first member.
    pub(super) fn create_room(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        private: bool,
        description: Option<String>,
    ) -> Result<RoomInfo, MailErr> {
        self.refuse_reserved(room)?;
        self.create_room_with(agent, room, private, description, None)
    }

    /// `room_exists` for a name the daemon keeps for a system room, whoever
    /// asks: the name is reserved even before (or after) the room exists.
    pub(super) fn refuse_reserved(&self, room: &RoomName) -> Result<(), MailErr> {
        match super::SystemRoom::of(room) {
            Some(_) => Err(MailErr::RoomExists {
                room: room.to_string(),
            }),
            None => Ok(()),
        }
    }

    /// [`create_room`](Self::create_room), optionally as a signed room whose
    /// first member and owner is described by `signed`.
    pub(super) fn create_room_with(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        private: bool,
        description: Option<String>,
        signed: Option<SignedState>,
    ) -> Result<RoomInfo, MailErr> {
        if signed.is_none() && self.require_signatures {
            return Err(MailErr::SignatureRequired {
                room: room.to_string(),
            });
        }
        if self.rooms.len() >= MAX_ROOMS {
            return Err(MailErr::RoomsFull {
                rooms: self.rooms.len() as i64,
            });
        }
        if self.at_room_cap(agent, &agent.inner.lock()) {
            return Err(MailErr::TooManyRooms {
                agent: agent.name.to_string(),
                rooms: MAX_ROOMS_PER_AGENT as i64,
            });
        }
        let mut signed = signed;
        if let Some(signed) = signed.as_mut() {
            signed.operator = self.operator.get().cloned();
        }
        let state = RoomState {
            signed,
            ..RoomState::default()
        };
        let made = Arc::new(Room {
            name: room.as_str().into(),
            private,
            description,
            system: super::SystemRoom::of(room),
            oldest: state.oldest.clone(),
            inner: Mutex::new(state),
        });
        {
            let mut st = made.inner.lock();
            let member = st.member_for(agent);
            st.members
                .insert(Key::fold(&agent.name).as_str().to_string(), member);
        }
        let key = room.folded();
        // Held across the check and the insert (retired-entry retry
        // included): a name set aside for being unsavable is reserved, and
        // `retire_unsavable` reserves it before the old room leaves the map,
        // so no creation can slip between the two.
        let reserved = self.quarantined_names.lock();
        if reserved.contains(&key) {
            return Err(MailErr::StorageFull { pending: 0 });
        }
        loop {
            match self.rooms.try_insert(&key, made.clone()) {
                Ok(()) => break,
                Err(_) => match self.rooms.get(&key) {
                    // A room deleted a moment ago that has not left the map
                    // yet is not a name in use.
                    Some(old) if old.inner.lock().retired => {
                        self.rooms.remove_if(&key, |r| Arc::ptr_eq(r, &old));
                    }
                    _ => {
                        return Err(MailErr::RoomExists {
                            room: room.to_string(),
                        })
                    }
                },
            }
        }
        drop(reserved);
        if !private {
            self.public_names.write().insert(key);
        }
        self.remember_room(agent, &made);
        let info = made.inner.lock().info(&made);
        Ok(info)
    }

    /// Put `agent` in `room`: a public room takes anyone, a private one
    /// takes the invited. Already a member is fine.
    pub(super) fn join_room(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.live_room(room)?;
        if found.system.is_some() {
            return Err(self.refuse_system(room, agent));
        }
        let key = Key::fold(&agent.name);
        let info = {
            // Agent before room, per the lock order: a pull holds the agent
            // while it locks the agent's rooms, so taking the agent under the
            // room's lock could deadlock against it (tests/lock_order.rs).
            let agent_st = agent.inner.lock();
            let mut st = found.inner.lock();
            if st.retired {
                return Err(MailErr::RoomNotFound {
                    room: room.to_string(),
                });
            }
            st.refuse_unsigned(&found, agent)?;
            self.refuse_when_required(room)?;
            if !st.members.contains_key(key.as_str()) {
                if st.members.len() >= MAX_ROOM_MEMBERS {
                    return Err(MailErr::RoomFull {
                        room: found.name.to_string(),
                        members: st.members.len() as i64,
                    });
                }
                if self.at_room_cap(agent, &agent_st) {
                    return Err(MailErr::TooManyRooms {
                        agent: agent.name.to_string(),
                        rooms: MAX_ROOMS_PER_AGENT as i64,
                    });
                }
                if found.private && !st.invited.remove(key.as_str()) {
                    // A private room does not admit it exists to an agent
                    // that was not invited.
                    return Err(MailErr::RoomNotFound {
                        room: room.to_string(),
                    });
                }
                let member = st.member_for(agent);
                st.members.insert(key.as_str().to_string(), member);
            }
            st.info(&found)
        };
        self.remember_room(agent, &found);
        Ok(info)
    }

    /// Let `invitee` (a roster agent) join the private room `room`; only a
    /// member may.
    pub(super) fn invite(
        &self,
        agent: &Agent,
        room: &RoomName,
        invitee: &Agent,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.live_room(room)?;
        if found.system.is_some() {
            return Err(self.refuse_system(room, agent));
        }
        let mut st = found.inner.lock();
        if st.retired || st.member(agent).is_none() {
            return Err(not_in_room(&found, &st, agent, room));
        }
        st.refuse_unsigned(&found, agent)?;
        self.refuse_when_required(room)?;
        let invitee_key = Key::fold(&invitee.name);
        if !st.members.contains_key(invitee_key.as_str())
            && !st.invited.contains(invitee_key.as_str())
        {
            // Invitations count toward the room's size, so a room cannot be
            // made to remember an unbounded list of names.
            if st.members.len() + st.invited.len() >= MAX_ROOM_MEMBERS {
                return Err(MailErr::RoomFull {
                    room: found.name.to_string(),
                    members: st.members.len() as i64,
                });
            }
            st.invited.insert(invitee_key.as_str().to_string());
            let info = st.info(&found);
            drop(st);
            self.reconcile_invite(invitee, &found);
            return Ok(info);
        }
        Ok(st.info(&found))
    }

    /// Take `agent` out of `room`, deleting the room with its last member.
    pub(super) fn leave_room(&self, agent: &Arc<Agent>, room: &RoomName) -> Result<bool, MailErr> {
        let found = self.live_room(room)?;
        if found.system.is_some() {
            return Err(self.refuse_system(room, agent));
        }
        let emptied = {
            let mut st = found.inner.lock();
            if st.retired || st.member(agent).is_none() {
                return Err(not_in_room(&found, &st, agent, room));
            }
            st.refuse_unsigned(&found, agent)?;
            st.members.remove(Key::fold(&agent.name).as_str());
            st.members.is_empty()
        };
        self.reconcile_link(agent, &found);
        if emptied {
            self.reap_room(&found);
        }
        Ok(emptied)
    }

    /// Take a departing agent out of every room it is in. `rooms` is the list
    /// the agent held, taken under its lock; none is held here.
    ///
    /// Only this registration's membership goes: a member under the same name
    /// that belongs to a newer registration (the name was freed and taken
    /// again before this ran) is left alone, matched by its signal.
    pub(super) fn leave_all_rooms(&self, agent: &Agent, rooms: Vec<Arc<Room>>) {
        let key = Key::fold(&agent.name);
        for room in rooms {
            let emptied = {
                let mut st = room.inner.lock();
                let ours = st
                    .members
                    .get(key.as_str())
                    .is_some_and(|m| Arc::ptr_eq(&m.signal, &agent.signal));
                if ours {
                    st.drop_unsigned(key.as_str());
                    st.members.remove(key.as_str());
                }
                ours && st.members.is_empty()
            };
            if emptied {
                self.reap_room(&room);
            }
        }
    }

    /// Push out the oldest message of the room whose oldest message is the
    /// oldest anywhere, giving its memory back. Room mail is lossy by design,
    /// so a direct send does this before failing `storage_full` when the
    /// budget is held by rooms. False when no room holds a message.
    pub(super) fn evict_from_rooms(&self) -> bool {
        loop {
            let oldest = self.rooms.min_by_rank(|r| {
                let id = r.oldest.load(Relaxed);
                (id != NO_MESSAGE).then_some(id)
            });
            let Some(room) = oldest else { return false };
            let mut st = room.inner.lock();
            if let Some(freed) = st.evict_oldest() {
                self.release_bytes(freed);
                return true;
            }
        }
    }

    /// Forget invitations to agents that have left the roster. The sweep calls
    /// this, so churn of invited names cannot grow a room without bound.
    /// Returns the folded names of the rooms it changed, for the caller to
    /// save.
    pub(super) fn prune_invites(&self) -> Vec<String> {
        let mut changed = Vec::new();
        for (key, room) in self.rooms.entries() {
            let invited: Vec<String> = room.inner.lock().invited.iter().cloned().collect();
            if invited.is_empty() {
                continue;
            }
            // The roster is read with no room lock held (it comes first in the
            // lock order).
            let gone: Vec<String> = invited
                .into_iter()
                .filter(|name| self.roster.get(name).is_none())
                .collect();
            if !gone.is_empty() {
                let mut st = room.inner.lock();
                for name in &gone {
                    st.invited.remove(name);
                    st.drop_invitation(name);
                }
                changed.push(key.to_string());
            }
        }
        changed
    }

    /// Delete `room` if it has no members: retire it, give its bytes back and
    /// take it out of the maps. Looks at this room only, so deleting rooms
    /// costs the same however many exist.
    pub(super) fn reap_room(&self, room: &Arc<Room>) {
        // A system room outlives its members: it is the daemon's, and is
        // seated again as roles change.
        if room.system.is_some() {
            return;
        }
        let names = {
            let mut st = room.inner.lock();
            if !st.members.is_empty() || st.retired {
                return;
            }
            self.retire_locked(&mut st)
        };
        self.unlink_retired(room, names);
    }

    /// Retire once under the room lock. Take the membership map wholesale
    /// so removal does not rebuild the wake list for every departing member.
    pub(super) fn retire_locked(&self, st: &mut RoomState) -> Vec<String> {
        st.retired = true;
        self.release_bytes(st.log.iter().map(|m| m.cost()).sum());
        let members = std::mem::take(&mut st.members);
        members.map.into_keys().chain(st.invited.drain()).collect()
    }

    /// Resolve roster entries only after releasing the room lock.
    pub(super) fn unlink_retired(&self, room: &Arc<Room>, names: Vec<String>) {
        let key = Key::fold(&room.name);
        self.rooms.remove_if(key.as_str(), |r| Arc::ptr_eq(r, room));
        self.public_names.write().remove(key.as_str());
        for name in names {
            if let Some(agent) = self.roster.get(&name) {
                agent.inner.lock().rooms.retain(|r| !Arc::ptr_eq(r, room));
                self.reconcile_invite(&agent, room);
                agent.signal.notify.notify_waiters();
            }
        }
    }

    /// The reverse index uses the room name, so a delayed publication or
    /// cleanup must respect a replacement room. Never nest the locks.
    pub(super) fn reconcile_invite(&self, agent: &Agent, room: &Room) {
        let key = Key::fold(&room.name);
        let who = Key::fold(&agent.name);
        let pending = || {
            self.rooms.get(key.as_str()).is_some_and(|current| {
                let st = current.inner.lock();
                !st.retired && st.invited.contains(who.as_str())
            })
        };
        loop {
            let want = pending();
            {
                let mut inv = agent.inner.lock();
                if !want {
                    inv.invited_to.remove(key.as_str());
                } else if inv.invited_to.len() < MAX_ROOMS_PER_AGENT {
                    inv.invited_to.insert(key.as_str().to_owned());
                }
            }
            if pending() == want {
                break;
            }
        }
    }

    /// Note on the agent that it is in `room`, so a pull knows where to look.
    /// An agent that left the roster meanwhile is taken out again.
    pub(super) fn remember_room(&self, agent: &Arc<Agent>, room: &Arc<Room>) {
        let gone = {
            let mut st = agent.inner.lock();
            if st.removed {
                true
            } else {
                st.invited_to.remove(Key::fold(&room.name).as_str());
                false
            }
        };
        if gone {
            self.leave_all_rooms(agent, vec![room.clone()]);
        }
        self.reconcile_link(agent, room);
    }

    /// Make the agent's link to `room` agree with the room's membership, in
    /// both directions, however the publication and the cleanups interleave.
    ///
    /// The link is published by a join after the room accepted the member and
    /// removed by a leave, a removal or a delete after the room dropped it, and
    /// each runs after its room-side change with no lock shared. So a leave
    /// before the publication would leave a link for a room the agent is not
    /// in, and a cleanup delayed past a rejoin would erase the link the rejoin
    /// published. Here the room is asked who is in it, the link is set to
    /// match, and the room is asked again: if membership changed meanwhile the
    /// link is set again, until the two agree. The locks are never nested.
    pub(super) fn reconcile_link(&self, agent: &Arc<Agent>, room: &Arc<Room>) {
        let folded = Key::fold(&agent.name);
        let member = || {
            let st = room.inner.lock();
            !st.retired
                && st
                    .members
                    .get(folded.as_str())
                    .is_some_and(|m| Arc::ptr_eq(&m.signal, &agent.signal))
        };
        loop {
            let want = member();
            let mut gone = false;
            {
                let mut st = agent.inner.lock();
                let linked = st.rooms.iter().any(|r| Arc::ptr_eq(r, room));
                if want && st.removed {
                    // The registration ended after the room took the member
                    // and before the link was published: the deregistration
                    // found no link to walk, so the seat is still here. Take
                    // the member out (and the room if it was the last), or a
                    // later registration of the same name would find it in
                    // the room.
                    gone = true;
                } else if want && !linked {
                    st.rooms.push(room.clone());
                } else if !want && linked {
                    st.rooms.retain(|r| !Arc::ptr_eq(r, room));
                }
            }
            if gone {
                self.leave_all_rooms(agent, vec![room.clone()]);
            }
            if member() == want && !gone {
                return;
            }
        }
    }

    /// Make room in `st`, the locked log of one room, for a message of `len`
    /// bytes: first the room's own capacity, then the byte budget, each by
    /// pushing out this room's oldest message, and reserve the bytes. Fails
    /// `storage_full` when the budget is held elsewhere or the room has
    /// nothing left to push out.
    fn make_room(&self, st: &mut RoomState, len: usize) -> Result<(), MailErr> {
        while st.log.len() >= self.room_capacity {
            let freed = st.evict_oldest().unwrap_or(0);
            self.release_bytes(freed);
        }
        let mut checked = false;
        while !self.try_reserve_bytes(len) {
            // Pushing out this whole room cannot help when the rest of
            // the budget is held elsewhere: fail before evicting anything.
            if !checked {
                checked = true;
                let own: usize = st.log.iter().map(|m| m.cost()).sum();
                let others = self.bytes.0.load(Relaxed).saturating_sub(own);
                if others.saturating_add(len) > self.byte_budget {
                    return Err(self.storage_full());
                }
            }
            match st.evict_oldest() {
                Some(n) => self.release_bytes(n),
                None => return Err(self.storage_full()),
            }
        }
        Ok(())
    }

    fn storage_full(&self) -> MailErr {
        MailErr::StorageFull {
            pending: self.unread.0.load(Relaxed) as i64,
        }
    }

    /// Append `body` from `sender` to `room`. The sender must be a member.
    /// Nothing is counted against the direct-mail caps: a room is bounded by
    /// its own capacity.
    pub(super) fn send_room(
        &self,
        sender: &Arc<Agent>,
        room: &RoomName,
        item: RoomSend<'_>,
        now_ms: u64,
    ) -> Result<(Arc<Msg>, usize), MailErr> {
        let (mut sent, heard) = self.send_room_many(sender, room, vec![item], now_ms)?;
        sent.remove(0).map(|msg| {
            let heard = msg
                .retry
                .upgrade()
                .and_then(|r| r.receipt.notified_members)
                .unwrap_or(heard);
            (msg, heard)
        })
    }

    /// Append several messages from `sender` to `room`, in order, in one
    /// critical section and one round of wake-ups: the members are woken once
    /// for the lot, not once per message. Each message is admitted on its own
    /// (a failure leaves the rest to be tried), and the result of each comes
    /// back in order. `heard` is how many members were listening afterwards.
    ///
    /// # Errors
    ///
    /// The whole call fails when the room is gone or the sender is not in it.
    pub(super) fn send_room_many(
        &self,
        sender: &Arc<Agent>,
        room: &RoomName,
        items: Vec<RoomSend<'_>>,
        now_ms: u64,
    ) -> Result<RoomSent, MailErr> {
        let found = self.live_room(room)?;
        let key = Key::fold(&sender.name);
        let (results, signals) = {
            let mut st = found.inner.lock();
            if st.retired || st.members.get(key.as_str()).is_none() {
                return Err(not_in_room(&found, &st, sender, room));
            }
            let mut signals = None;
            let results: Vec<_> = items
                .into_iter()
                .map(|item| {
                    if matches!(item.gate, SendGate::Unsigned) {
                        self.refuse_when_required(room)?;
                    }
                    st.admit_send(&found, sender, &item.gate)?;
                    self.make_room(&mut st, item.body.len() + super::MESSAGE_OVERHEAD_BYTES)?;
                    st.record_send(&item.gate);
                    // Under the room's lock, so the log stays sorted by id.
                    let id = self.next_id.0.fetch_add(1, Relaxed);
                    let mut msg = Msg::new(
                        id,
                        sender.name.clone(),
                        Target {
                            to: self.no_agent.clone(),
                            to_gen: 0,
                            room: Some(found.name.clone()),
                        },
                        item.body,
                        item.body_json_len,
                        now_ms,
                    );
                    if let Some(a) = item.retry {
                        let heard = st
                            .members
                            .signals
                            .iter()
                            .filter(|s| !Arc::ptr_eq(s, &sender.signal) && s.listening())
                            .count();
                        a.stamp(&mut msg, super::Reach::Room(heard));
                    }
                    let msg = Arc::new(msg);
                    signals = Some(st.append(msg.clone(), key.as_str()));
                    Ok(msg)
                })
                .collect();
            (results, signals)
        };
        let sent = results.iter().filter(|r| r.is_ok()).count();
        let heard = signals.map_or(0, |signals| {
            wake_members(&signals, &sender.signal, &found.name)
        });
        if sent > 0 {
            self.note_sent(sender, now_ms, sent as u64);
        }
        Ok((results, heard))
    }

    /// The rooms `agent` can see: every public room, and the private ones it
    /// is in or was invited to.
    pub(super) fn list_rooms(
        &self,
        agent: &Agent,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<RoomEntry>, bool) {
        let key = Key::fold(&agent.name);
        let own = own_room_keys(agent);
        let mut entries = Vec::new();
        let mut cursor: Option<String> = after.map(str::to_string);
        // Walk the public index and the agent's own rooms together, in name
        // order, so a page costs O(page + the agent's rooms), not O(rooms).
        loop {
            let chunk = self.name_chunk(&own, cursor.as_deref(), limit + 1);
            let Some(last) = chunk.last().cloned() else {
                return (entries, false);
            };
            let exhausted = chunk.len() <= limit;
            for folded in chunk {
                let Some(room) = self.rooms.get(&folded) else {
                    continue;
                };
                let Some(entry) = visible_entry(&room, key.as_str()) else {
                    continue;
                };
                if entries.len() == limit {
                    return (entries, true);
                }
                entries.push(entry);
            }
            if exhausted {
                return (entries, false);
            }
            cursor = Some(last);
        }
    }

    /// The next `n` folded room names after `cursor`, in name order, from the
    /// public index merged with `own` (the agent's private rooms).
    fn name_chunk(&self, own: &BTreeSet<String>, cursor: Option<&str>, n: usize) -> Vec<String> {
        let bound = cursor.map_or(Bound::Unbounded, Bound::Excluded);
        let mut merged: BTreeSet<String> = self
            .public_names
            .read()
            .range::<str, _>((bound, Bound::Unbounded))
            .take(n)
            .cloned()
            .collect();
        merged.extend(
            own.range::<str, _>((bound, Bound::Unbounded))
                .take(n)
                .cloned(),
        );
        merged.into_iter().take(n).collect()
    }

    /// One page of the retained messages of `room`, for a member: the
    /// newest with an id below `before`, the prefix that fits the batch caps,
    /// oldest first, and the `next` cursor.
    pub(super) fn room_history(
        &self,
        agent: &Agent,
        room: &RoomName,
        before: Option<i64>,
    ) -> Result<(super::HistoryPage, bool), MailErr> {
        let found = self.live_room(room)?;
        let st = found.inner.lock();
        if st.retired || st.member(agent).is_none() {
            return Err(not_in_room(&found, &st, agent, room));
        }
        let before = before.map(|b| u64::try_from(b).unwrap_or(0));
        let end = before.map_or(st.log.len(), |b| st.log.partition_point(|m| m.id < b));
        let rows: Vec<Arc<Msg>> = st
            .log
            .range(..end)
            .rev()
            .take(MAX_BATCH as usize + 1)
            .cloned()
            .collect();
        // A signed room accepts only pinned sends. Restore verifies its
        // retained envelopes against journaled keys before publication.
        let signed = st.signed.is_some();
        drop(st);
        let (rows, next) = page_from_newest(rows);
        Ok((super::history_page(&agent.name, &rows, next), signed))
    }

    /// The posts [`room_unread`](Self::room_unread) counts, added to `out`:
    /// in each of `rooms` that `agent` is a member of, the retained posts
    /// from others past its read mark. The caller holds `agent`'s lock; each
    /// room's is taken in turn, the codebase's order.
    pub(super) fn room_waiting(&self, agent: &Agent, rooms: &[Arc<Room>], out: &mut Vec<Arc<Msg>>) {
        let key = Key::fold(&agent.name);
        for room in rooms {
            let st = room.inner.lock();
            if let Some(member) = st.members.get(key.as_str()) {
                out.extend(st.unread_after(&agent.name, member.cursor).cloned());
            }
        }
    }

    /// Unread room messages for `agent`, over every room it is in.
    pub(super) fn room_unread(&self, agent: &Agent, rooms: &[Arc<Room>]) -> usize {
        let key = Key::fold(&agent.name);
        rooms
            .iter()
            .filter_map(|r| {
                let st = r.inner.lock();
                st.members.get(key.as_str()).map(|m| st.backlog(m).0)
            })
            .sum()
    }
}

/// The folded names of the rooms `agent` can see besides the public ones:
/// those it is in and those it was invited to, both short lists it keeps.
fn own_room_keys(agent: &Agent) -> BTreeSet<String> {
    let st = agent.inner.lock();
    st.rooms
        .iter()
        .map(|r| Key::fold(&r.name).as_str().to_string())
        .chain(st.invited_to.iter().cloned())
        .collect()
}

/// `room` as the agent folded to `key` sees it; `None` when the room is gone
/// or private and the agent is neither in it nor invited.
fn visible_entry(room: &Room, key: &str) -> Option<RoomEntry> {
    let st = room.inner.lock();
    let member = st.members.get(key);
    let hidden = room.private && member.is_none() && !st.invited.contains(key);
    if st.retired || hidden {
        return None;
    }
    Some(RoomEntry {
        room: room.name.to_string(),
        description: room.description.clone(),
        private: room.private,
        members: st.members.len(),
        joined: member.is_some(),
        unread: member.map_or(0, |m| st.backlog(m).0),
        system: room.system,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::names::{AgentName, RoomName};

    /// A room that was deleted after the caller looked it up but before the
    /// link was published (the `adopt` and `delete` race, forced here by
    /// retiring it first): the agent keeps no reference, and the room's
    /// memory is released once the other owners drop it.
    #[tokio::test]
    async fn test_remember_room_does_not_link_a_retired_room() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Bus::new(dir.path()).unwrap();
        let who = AgentName::parse("zed").unwrap();
        bus.register(&who).await.unwrap();
        let lobby = RoomName::parse("lobby").unwrap();
        bus.create_room(&who, &lobby, false, None).await.unwrap();
        let state = bus.open().unwrap();
        let folded = Key::fold("lobby");
        let found = state.rooms.get(folded.as_str()).expect("room exists");
        let agent = state
            .agent("zed", Key::fold("zed").as_str())
            .expect("agent exists");
        // The barrier: delete wins, retiring and unlinking everyone.
        found.inner.lock().retired = true;
        agent.inner.lock().rooms.clear();
        state
            .rooms
            .remove_if(folded.as_str(), |r| Arc::ptr_eq(r, &found));
        // Then the late publication.
        state.remember_room(&agent, &found);
        assert!(
            agent.inner.lock().rooms.is_empty(),
            "the reverse list holds no retired room"
        );
        let weak = Arc::downgrade(&found);
        drop(found);
        assert!(weak.upgrade().is_none(), "nothing keeps the room alive");
    }

    /// A bus with `zed` in the room `lobby`, and the pieces to poke at.
    async fn zed_in_lobby() -> (Bus, Arc<Agent>, Arc<Room>, String) {
        let dir = tempfile::tempdir().unwrap();
        let bus = Bus::new(dir.path()).unwrap();
        std::mem::forget(dir);
        let who = AgentName::parse("zed").unwrap();
        bus.register(&who).await.unwrap();
        let lobby = RoomName::parse("lobby").unwrap();
        bus.create_room(&who, &lobby, false, None).await.unwrap();
        let state = bus.open().unwrap();
        let folded = Key::fold("lobby").as_str().to_string();
        let found = state.rooms.get(folded.as_str()).expect("room exists");
        let agent = state
            .agent("zed", Key::fold("zed").as_str())
            .expect("agent exists");
        (bus, agent, found, Key::fold("zed").as_str().to_string())
    }

    /// A leave that ran before the join published its link: the agent is no
    /// longer a member when the late publication arrives, so no link is kept
    /// for a room it is not in.
    #[tokio::test]
    async fn test_a_leave_before_publication_leaves_no_link() {
        let (bus, agent, found, zed) = zed_in_lobby().await;
        let state = bus.open().unwrap();
        // The barrier: the leave wins, removing the member and the link.
        found.inner.lock().members.remove(zed.as_str());
        agent.inner.lock().rooms.clear();
        // Then the late publication.
        state.remember_room(&agent, &found);
        assert!(
            agent.inner.lock().rooms.is_empty(),
            "no link to a room left"
        );
    }

    /// A cleanup delayed past a rejoin: the eviction removed its link after
    /// the agent had joined again, so the reconciliation puts the link back
    /// (and still removes one for a room the agent is really out of).
    #[tokio::test]
    async fn test_a_cleanup_delayed_past_a_rejoin_keeps_the_link() {
        let (bus, agent, found, zed) = zed_in_lobby().await;
        let state = bus.open().unwrap();
        // The rejoin has made zed a member again, and the late cleanup then
        // erased the link the rejoin published.
        agent.inner.lock().rooms.clear();
        state.reconcile_link(&agent, &found);
        assert_eq!(agent.inner.lock().rooms.len(), 1, "the rejoin's link stays");
        // Really out: the same reconciliation takes it away.
        found.inner.lock().members.remove(zed.as_str());
        state.reconcile_link(&agent, &found);
        assert!(agent.inner.lock().rooms.is_empty());
    }

    /// A registration that ended between the room accepting the member and the
    /// link being published (the deregistration walked an empty list): the
    /// reconciliation takes the member out of the room, and the room with it
    /// when it was the last, rather than skip the link and leave the seat for
    /// a later registration of the name to find.
    #[tokio::test]
    async fn test_a_registration_that_ended_before_publication_leaves_no_member() {
        let (bus, agent, found, _zed) = zed_in_lobby().await;
        let state = bus.open().unwrap();
        agent.inner.lock().rooms.clear();
        agent.inner.lock().removed = true;
        state.reconcile_link(&agent, &found);
        assert!(found.inner.lock().members.is_empty(), "no ghost member");
        assert!(agent.inner.lock().rooms.is_empty());
        assert!(
            state.rooms.get("lobby").is_none(),
            "the empty room is reaped"
        );
    }
}
