//! Signed rooms: key binding, pinned membership, replay counters.
//!
//! A signed room is an ordinary room (same log, cursors and caps) whose
//! [`RoomState`] also holds a [`SignedState`]: who is admin, the key pinned
//! for each member and each pending invitation, the bans, and one counter
//! watermark per key. Every operation that changes it, and every send, arrives with an
//! Ed25519 signature the daemon checks (see [`crate::signed`]); the plain
//! tools and routes are refused with `signature_required`.
//!
//! Locks: the signature is checked with no lock held (it is the slow part);
//! counters, pins and membership are checked and changed under the room's
//! lock, so a check and the append it permits are one critical section. The
//! agent lock is never taken under a room's here, and the room lock order of
//! `rooms.rs` is unchanged.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use serde::Serialize;

use super::rooms::{not_in_room, Room, RoomSend, RoomState};
use super::signed_persist::{OpRec, ADOPT_TAIL, MAX_JOURNAL};
use super::state::{Agent, Key, State};
use super::{
    validate_body, validate_description, Bus, LeaveOutcome, MailErr, Reach, RoomInfo, SendReceipt,
    MAX_ROOMS_PER_AGENT, MAX_ROOM_MEMBERS,
};
use crate::invite::{InviteError, SignedInvite};
use crate::names::{AgentName, RoomName};
use crate::signed::{register_key_payload_for, Envelope, PublicKey, Signature, SignedOp};

/// Most distinct keys a signed room remembers a counter for: the live members
/// and invitations plus the departed, so a rejoin cannot replay old counters.
pub(super) const MAX_WATERMARKS: usize = 4 * MAX_ROOM_MEMBERS;

/// What a send must prove to enter a room.
pub(super) enum SendGate<'a> {
    /// A plain `send_message`: only an unsigned room takes it.
    Unsigned,
    /// A verified signed send by the holder of `key`: only a signed room
    /// whose pinned key for the sender is `key`, and with a fresh `counter`.
    Signed {
        /// The key the signature verified under.
        key: &'a PublicKey,
        /// The counter that was signed.
        counter: u64,
        /// The epoch the body commits from when it is an MLS Commit
        /// message (see [`crate::signed::mls_commit_epoch`]).
        commit_epoch: Option<u64>,
        /// The journal record of a Commit (`Some` exactly when `commit_epoch` is).
        entry: Option<Box<OpRec>>,
        /// When it arrived, for a public room's rate limit.
        now_ms: u64,
    },
}

/// Most bans a signed room keeps.
pub const MAX_BANS: usize = 4 * MAX_ROOM_MEMBERS;

/// Most messages one participant's key may send to a public room per
/// [`RATE_WINDOW_MS`]. Admins are not limited.
pub const PUBLIC_SENDS_PER_MINUTE: usize = 60;
/// Most times one key may join a public room per [`RATE_WINDOW_MS`]: a key
/// cannot churn in and out.
pub const PUBLIC_JOINS_PER_KEY: usize = 3;
/// Most joins a public room takes from everyone together per
/// [`RATE_WINDOW_MS`].
pub const PUBLIC_JOINS_PER_MINUTE: usize = 30;
/// Width of the public-room rate windows.
pub const RATE_WINDOW_MS: u64 = 60_000;

/// Sliding-window counters of a public room: what the room took in the last
/// [`RATE_WINDOW_MS`]. Live state only; it is not saved or replayed.
#[derive(Debug, Default)]
pub(super) struct Limits {
    /// When each key's recent sends landed, oldest first.
    sends: HashMap<PublicKey, VecDeque<u64>>,
    /// When each key's recent joins landed, oldest first.
    joins: HashMap<PublicKey, VecDeque<u64>>,
    /// When the room's recent joins landed, oldest first.
    room_joins: VecDeque<u64>,
}

/// `Err(retry_after_ms)` when `times` already holds `max` events within the
/// window ending at `now`; drops the events that fell out of it.
fn window(times: &mut VecDeque<u64>, now: u64, max: usize) -> Result<(), u64> {
    while times
        .front()
        .is_some_and(|at| now.saturating_sub(*at) >= RATE_WINDOW_MS)
    {
        times.pop_front();
    }
    match times.front() {
        Some(oldest) if times.len() >= max => {
            Err((oldest + RATE_WINDOW_MS).saturating_sub(now).max(1))
        }
        _ => Ok(()),
    }
}

impl Limits {
    /// Whether `key` may send now.
    fn check_send(&mut self, key: PublicKey, now: u64) -> Result<(), MailErr> {
        let times = self.sends.entry(key).or_default();
        let verdict = window(times, now, PUBLIC_SENDS_PER_MINUTE);
        if times.is_empty() {
            self.sends.remove(&key);
        }
        verdict.map_err(|retry_after_ms| MailErr::RateLimited { retry_after_ms })
    }

    /// Count a send by `key` that was admitted.
    fn note_send(&mut self, key: PublicKey, now: u64) {
        self.sends.entry(key).or_default().push_back(now);
    }

    /// Whether `key` may join now, by its own rate and the room's.
    fn check_join(&mut self, key: PublicKey, now: u64) -> Result<(), MailErr> {
        let times = self.joins.entry(key).or_default();
        let own = window(times, now, PUBLIC_JOINS_PER_KEY);
        if times.is_empty() {
            self.joins.remove(&key);
        }
        own.and_then(|()| window(&mut self.room_joins, now, PUBLIC_JOINS_PER_MINUTE))
            .map_err(|retry_after_ms| MailErr::RateLimited { retry_after_ms })
    }

    /// Count a join by `key`.
    fn note_join(&mut self, key: PublicKey, now: u64) {
        self.joins.entry(key).or_default().push_back(now);
        self.room_joins.push_back(now);
    }
}

/// The extra state of a signed room.
///
/// # Roles
///
/// Every member is an admin or a participant. The founder starts as the only
/// admin; admins promote, demote, invite, remove, ban and unban. When no member
/// is an admin (the last one left, was removed or dropped off the roster), the
/// member that has been in the room longest is the admin, so a room is never
/// left without one. That rule is computed from the join order, not stored, so
/// a replayed journal gives every member the same role it had.
#[derive(Debug)]
pub(super) struct SignedState {
    /// Listed and open to any agent with a bound key that is not banned.
    pub(super) public: bool,
    /// Members made admin, by folded name: the founder and those promoted.
    pub(super) admins: HashSet<String>,
    /// The key pinned for each member, by folded name.
    pub(super) pins: HashMap<String, PublicKey>,
    /// When each member joined (an increasing number), by folded name.
    pub(super) seats: HashMap<String, u64>,
    /// The next join number.
    next_seat: u64,
    /// Banned names, by folded name, with the key banned with each.
    pub(super) banned: BTreeMap<String, Option<PublicKey>>,
    /// The key each pending invitation pinned, by folded name.
    pub(super) invitations: HashMap<String, PublicKey>,
    /// Highest counter each key has signed in this room.
    pub(super) watermarks: HashMap<PublicKey, u64>,
    /// How many Commit messages the room has accepted: the epoch a member's
    /// next Commit must name. Starts at 0.
    pub(super) epoch: u64,
    /// MLS Welcomes waiting for invitees, by folded name.
    pub(super) welcomes: HashMap<String, Vec<u8>>,
    /// Ids of invite tokens redeemed or revoked: each works once. Rebuilt
    /// from the journal, which keeps the records that set them.
    pub(super) spent: HashSet<[u8; crate::invite::ID_LEN]>,
    /// The signed operations that built the room, in order, for the snapshot.
    pub(super) journal: Vec<OpRec>,
    /// Set when the journal outgrew its cap: the room is not saved.
    pub(super) overflow: bool,
    /// Live only: journal slots promised to key rotations in flight (see
    /// [`State::reserve_rotation`]). They count against every new record, so
    /// nothing can take a slot a rotation was promised.
    rotating: usize,
    /// Paused by an admin: only admins can send, and nobody can join.
    pub(super) paused: bool,
    /// Public-room rate limits; unused in a private room.
    limits: Limits,
    /// Founded as an end-to-end encrypted room, by the founder's signed
    /// `create`. Nothing a member sends changes it, and the daemon's operator
    /// has no seat, powers or protections in such a room.
    pub(super) secure: bool,
    /// The daemon's current operator, when it is known (live state only: set
    /// by the daemon, never by a replay, so a journal replays the same whoever
    /// the operator is now). Its protections apply only while this pair is
    /// pinned in the room and the room is not [`secure`](Self::secure).
    pub(super) operator: Option<OperatorId>,
    /// The names (folded) the operator's `adopt` seated, with the key each
    /// adopted under. Used only while a journal replays, to give an operator
    /// of the past the admin rights it had when it signed; a room that is
    /// live derives the operator's rights from the current operator alone.
    adopted: HashMap<String, PublicKey>,
    /// Replay only: adopted seats whose historical admin rights an old-style
    /// demotion took back. The seat stays in [`adopted`](Self::adopted) (where
    /// it came from, which keeps it out of succession) until it is unseated.
    demoted_adopts: HashSet<String>,
    /// True while a journal replays (see [`adopted`](Self::adopted)).
    pub(super) replaying: bool,
    /// A system room (see [`SystemRoom`](super::SystemRoom)): the seats of
    /// its members come from the roster's roles, not from signed records, so
    /// they and their departures and key rotations are never journaled (see
    /// the notes in `system.rs`).
    pub(super) system: bool,
}

/// The daemon's operator as the room rules know it: its folded name and the
/// key bound to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OperatorId {
    /// The operator's folded name.
    pub(super) name: String,
    /// The key bound to the operator's name.
    pub(super) key: PublicKey,
}

/// Why [`SignedState::adopt`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdoptFault {
    /// The room is end-to-end encrypted.
    Secure,
    /// The operator's name is pinned in the room under another key.
    KeyConflict,
    /// The room already holds its member cap.
    Full,
}

/// Why [`SignedState::token_admits`] refused an invite token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenFault {
    /// Forged, for another room, or from someone who is not an admin (any
    /// more): to the holder the room does not exist.
    Forged,
    /// Redeemed or revoked already.
    Spent,
    /// The redeemer is a member already.
    Member,
    /// The redeemer, or its key, is banned.
    Banned,
}

/// Why [`SignedState::manage`] refused an operation, before it is put in
/// the room's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Deny {
    /// The signer is not an admin.
    NotAdmin,
    /// The target is not a member (or, for `remove`, an invitee; for `demote`,
    /// an admin; for `unban`, banned).
    NoTarget,
    /// An admin acting on itself where that is not allowed (remove, ban).
    SelfTarget,
    /// The key a `ban` names is not the key pinned for the target.
    WrongKey,
    /// The room already keeps [`MAX_BANS`] bans.
    Full,
    /// The target is the daemon's operator, whom nobody can remove, ban or
    /// demote.
    OperatorProtected,
}

impl Deny {
    /// The error a caller gets.
    fn into_err(self, signer: &str, target: &str, room: &str) -> MailErr {
        match self {
            Self::NotAdmin => MailErr::NotAnAdmin {
                agent: signer.to_string(),
                room: room.to_string(),
            },
            Self::NoTarget | Self::SelfTarget => MailErr::NotAMember {
                agent: target.to_string(),
                room: room.to_string(),
            },
            Self::WrongKey => MailErr::KeyConflict {
                agent: target.to_string(),
            },
            Self::Full => MailErr::RoomFull {
                room: room.to_string(),
                members: MAX_BANS as i64,
            },
            Self::OperatorProtected => MailErr::OperatorProtected {
                agent: target.to_string(),
                room: room.to_string(),
            },
        }
    }
}

impl SignedState {
    /// A room founded by `founder` (folded name) at `counter`.
    fn founded(
        founder: &str,
        key: PublicKey,
        (public, secure): (bool, bool),
        counter: u64,
        entry: &OpRec,
    ) -> Self {
        let mut state = Self::empty();
        state.public = public;
        state.secure = secure;
        state.seat(founder, key);
        state.admins.insert(founder.to_string());
        state.watermarks.insert(key, counter);
        state.record(entry);
        state
    }

    /// Whether `token` admits the agent `name` (folded) under `key` to the
    /// room `room`: its issuer's signature verifies, it is for this room, its
    /// issuer is an admin still holding the key it signed with, it is unspent
    /// and the redeemer is neither a member nor banned. Expiry and audience
    /// are the caller's to check (a replay does not repeat them: the
    /// redemption was accepted in time and by the right key).
    pub(super) fn token_admits(
        &self,
        room: &str,
        token: &SignedInvite,
        name: &str,
        key: PublicKey,
        lineage: &[PublicKey],
    ) -> Result<(), TokenFault> {
        let invite = &token.invite;
        let issuer = invite.issuer.to_ascii_lowercase();
        if token.verify().is_err()
            || !invite.room.eq_ignore_ascii_case(room)
            || self.pins.get(&issuer) != Some(&invite.issuer_key)
            || !self.is_admin(&issuer)
        {
            return Err(TokenFault::Forged);
        }
        if self.spent.contains(&invite.id) {
            return Err(TokenFault::Spent);
        }
        if self.pins.contains_key(name) {
            return Err(TokenFault::Member);
        }
        if self.banned_under(name, key, lineage) {
            return Err(TokenFault::Banned);
        }
        Ok(())
    }

    /// Seat `name` under `key` on the strength of `token`, and spend it.
    pub(super) fn redeem(&mut self, token: &SignedInvite, name: &str, key: PublicKey) {
        self.spent.insert(token.invite.id);
        self.invitations.remove(name);
        self.welcomes.remove(name);
        self.seat(name, key);
    }

    /// A room with nothing in it, the starting point of a replay.
    pub(super) fn empty() -> Self {
        Self {
            public: false,
            admins: HashSet::new(),
            pins: HashMap::new(),
            seats: HashMap::new(),
            next_seat: 0,
            banned: BTreeMap::new(),
            invitations: HashMap::new(),
            watermarks: HashMap::new(),
            epoch: 0,
            welcomes: HashMap::new(),
            spent: HashSet::new(),
            journal: Vec::new(),
            overflow: false,
            rotating: 0,
            paused: false,
            limits: Limits::default(),
            secure: false,
            operator: None,
            adopted: HashMap::new(),
            demoted_adopts: HashSet::new(),
            replaying: false,
            system: false,
        }
    }

    /// Whether `name` (folded) is the daemon's current operator in this room:
    /// the pair the daemon knows, pinned here, in a room that is not
    /// end-to-end encrypted, **and** seated by its own signed `adopt` under
    /// that key. Only then do its live powers and protections apply; a past
    /// operator key that replays is an ordinary member, and so is a plain pin
    /// without an adoption (a member that joined the way anyone does, as the
    /// 0.5 operator did): the keeper adopts it, and until then it has no extra
    /// authority a replay could not reproduce.
    pub(super) fn is_live_operator(&self, name: &str) -> bool {
        !self.secure
            && self.operator.as_ref().is_some_and(|op| {
                op.name == name
                    && self.pins.get(name) == Some(&op.key)
                    && self.adopted.get(name) == Some(&op.key)
                    && !self.demoted_adopts.contains(name)
            })
    }

    /// The role of the member `name` (folded).
    pub(super) fn role_of(&self, name: &str) -> Role {
        if self.is_live_operator(name) && self.is_admin(name) {
            Role::Operator
        } else if self.is_admin(name) {
            Role::Admin
        } else {
            Role::Participant
        }
    }

    /// Whether `name` (folded) is seated now under `key` by an adopt (or by
    /// founding the room as the operator).
    pub(super) fn is_adopted(&self, name: &str, key: PublicKey) -> bool {
        self.pins.get(name) == Some(&key)
            && self.adopted.get(name) == Some(&key)
            && !self.demoted_adopts.contains(name)
    }

    /// Note that `name` (folded) holds its seat as the operator, under `key`:
    /// by an `adopt`, or by founding the room.
    pub(super) fn mark_adopted(&mut self, name: &str, key: PublicKey) {
        self.adopted.insert(name.to_string(), key);
    }

    /// Whether seating `name` (folded) keeps the room within
    /// [`MAX_ROOM_MEMBERS`] pins plus invitations, net of the invitation the
    /// name holds (which seating spends). The one calculation for a join, a
    /// redeemed token, an adopt and a replay, which checks the same total
    /// after every record: what the live room admits, a replay accepts.
    pub(super) fn admits_seat(&self, name: &str) -> bool {
        if self.pins.contains_key(name) {
            return true;
        }
        let spent = usize::from(self.invitations.contains_key(name));
        self.pins.len() + self.invitations.len() + 1 - spent <= MAX_ROOM_MEMBERS
    }

    /// Apply an `adopt` by the operator `name` (folded) under `key`: seat it
    /// (net of an invitation it held, which is spent) and lift every ban on
    /// its name or key. It does not store an admin role: the operator is an
    /// administrator because it is the daemon's current operator (see
    /// [`is_admin`](Self::is_admin)), so a retired or renamed operator is a
    /// plain member and stays one. A pause, a ban and a missing invitation
    /// do not keep it out. The one rule for the live daemon and for a replay;
    /// the caller has checked that `key` is an operator key and the signature.
    pub(super) fn adopt(&mut self, name: &str, key: PublicKey) -> Result<(), AdoptFault> {
        if self.secure {
            return Err(AdoptFault::Secure);
        }
        match self.pins.get(name) {
            Some(pinned) if *pinned != key => return Err(AdoptFault::KeyConflict),
            Some(_) => {}
            None if !self.admits_seat(name) => return Err(AdoptFault::Full),
            None => {}
        }
        self.banned.retain(|n, k| n != name && *k != Some(key));
        if !self.pins.contains_key(name) {
            self.invitations.remove(name);
            self.welcomes.remove(name);
            self.seat(name, key);
        }
        self.adopted.insert(name.to_string(), key);
        // A new adopt is the reactivation: it clears the suppression an old
        // demotion left, live and on replay alike.
        self.demoted_adopts.remove(name);
        Ok(())
    }

    /// Whether `name` (folded) holds an administrator's rights as the
    /// operator, not by being made admin: the current operator, pinned in a
    /// room that is not secure; and while a journal replays, a member an
    /// `adopt` seated under the key it adopted with, so what an operator did
    /// when it was one replays as it was accepted.
    fn operator_admin(&self, name: &str) -> bool {
        if self.replaying {
            self.adopted
                .get(name)
                .is_some_and(|k| self.pins.get(name) == Some(k))
                && !self.demoted_adopts.contains(name)
        } else {
            self.is_live_operator(name)
        }
    }

    /// Pin `key` for the member `name` (folded), seated after everyone else.
    pub(super) fn seat(&mut self, name: &str, key: PublicKey) {
        self.pins.insert(name.to_string(), key);
        self.seats.insert(name.to_string(), self.next_seat);
        self.next_seat += 1;
    }

    /// Whether `name` (folded) holds the operator's own seat, made by a signed
    /// `adopt` or by founding the room: not the roster's to move.
    pub(super) fn holds_adopted_seat(&self, name: &str) -> bool {
        self.adopted.contains_key(name)
    }

    /// Whether a daemon-derived seat for `name` (folded) under `key` fits (see
    /// [`seat_unjournaled`](Self::seat_unjournaled)): the key has a watermark
    /// already or there is a free one, and the seat count stays within
    /// [`MAX_ROOM_MEMBERS`].
    pub(super) fn can_seat_unjournaled(&self, name: &str, key: &PublicKey) -> bool {
        self.has_watermark_space(key)
            && (self.pins.contains_key(name) || self.pins.len() < MAX_ROOM_MEMBERS)
    }

    /// Whether `key` already has a watermark or the watermark table still has
    /// room for another distinct key.
    pub(super) fn has_watermark_space(&self, key: &PublicKey) -> bool {
        self.watermarks.contains_key(key) || self.watermarks.len() < MAX_WATERMARKS
    }

    /// Pin `key` for `name` (folded) in a system room without a journal
    /// record: a seat the daemon derives from the roster. Keeps the member's
    /// original seat number if it holds one, and gives the key a counter
    /// watermark so its signed messages are admitted (and replays refused).
    pub(super) fn seat_unjournaled(&mut self, name: &str, key: PublicKey) {
        self.pins.insert(name.to_string(), key);
        if !self.seats.contains_key(name) {
            self.seats.insert(name.to_string(), self.next_seat);
            self.next_seat += 1;
        }
        self.watermarks.entry(key).or_insert(0);
    }

    /// Restore of a system room: keep only the seats a signed `adopt` (or the
    /// operator's founding `create`) made, the operator's. Every other seat
    /// is derived again from the roster's roles.
    pub(super) fn keep_only_adopted_seats(&mut self) {
        let adopted = self.adopted.clone();
        let names: Vec<String> = self
            .pins
            .iter()
            .filter(|(n, k)| adopted.get(*n) != Some(*k))
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            self.unseat(&name);
        }
    }

    /// Forget the member `name` (folded): its pin, its seat and its role.
    pub(super) fn unseat(&mut self, name: &str) {
        self.pins.remove(name);
        self.seats.remove(name);
        self.admins.remove(name);
        self.adopted.remove(name);
        self.demoted_adopts.remove(name);
    }

    /// Whether the member `name` (folded) is an admin: one made admin, or,
    /// while no member is, the member seated first. In a system room only the
    /// daemon's live operator is admin (no explicit admin grants and no
    /// succession to a Leader or retired operator).
    pub(super) fn is_admin(&self, name: &str) -> bool {
        if !self.pins.contains_key(name) {
            return false;
        }
        if self.system {
            return self.operator_admin(name);
        }
        if self.operator_admin(name) {
            return true;
        }
        if self.admins.iter().any(|a| self.pins.contains_key(a)) {
            return self.admins.contains(name);
        }
        // Succession: with no admin left, the longest-seated member. An
        // automatic seat (the operator's own adopt) is not an heir: a retired
        // operator must not inherit a room by having been seated early.
        self.seats
            .iter()
            .filter(|(n, _)| {
                self.pins.contains_key(n.as_str()) && !self.adopted.contains_key(n.as_str())
            })
            .min_by_key(|(n, seat)| (**seat, n.as_str()))
            .is_some_and(|(n, _)| n == name)
    }

    /// Whether `name` (folded), or `key`, is banned.
    /// [`is_banned`](Self::is_banned), and also banned when `key` descends, by
    /// a verified chain of rotations (`lineage`: the keys it replaced), from a
    /// key that is banned. A ban placed under an agent's old key therefore
    /// still stops its successor key under another name, whichever name the
    /// ban was placed on. It needs no journal record and no room capacity, so
    /// nobody's rotation depends on it; an unban of the banned entry lifts it.
    pub(super) fn banned_under(&self, name: &str, key: PublicKey, lineage: &[PublicKey]) -> bool {
        self.is_banned(name, Some(key))
            || lineage
                .iter()
                .any(|old| self.banned.values().any(|b| *b == Some(*old)))
    }

    pub(super) fn is_banned(&self, name: &str, key: Option<PublicKey>) -> bool {
        self.banned.contains_key(name)
            || key.is_some_and(|k| self.banned.values().any(|b| *b == Some(k)))
    }

    /// Apply an admin operation (`remove`, `promote`, `demote`, `ban`,
    /// `unban`) by the member `signer` (folded) to this state, or say why not.
    /// The same rules for the live daemon and for a replayed journal. Returns
    /// the folded target, which the caller takes out of the room's member and
    /// invitee lists for `remove` and `ban`.
    pub(super) fn manage(&mut self, signer: &str, op: &SignedOp) -> Result<String, Deny> {
        let target = op
            .target()
            .and_then(|t| AgentName::parse(t).ok())
            .map(|t| t.folded())
            .ok_or(Deny::NoTarget)?;
        if !self.is_admin(signer) {
            return Err(Deny::NotAdmin);
        }
        if self.protects(&target, op) {
            return Err(Deny::OperatorProtected);
        }
        let member = self.pins.contains_key(&target);
        let invited = self.invitations.contains_key(&target);
        match op {
            SignedOp::Remove { .. } => {
                if target == signer {
                    return Err(Deny::SelfTarget);
                }
                if !member && !invited {
                    return Err(Deny::NoTarget);
                }
                self.evict(&target);
            }
            SignedOp::Promote { .. } => {
                if !member {
                    return Err(Deny::NoTarget);
                }
                self.admins.insert(target.clone());
            }
            SignedOp::Demote { .. } => {
                // Journals written before admin rights were derived stored an
                // operator's adopt as an admin grant: a replay lets a demotion
                // of such a seat stand, as it was accepted then.
                // An explicit grant is consumed first. Only without one does a
                // replay take back the adopt's historical admin rights, and the
                // seat keeps its provenance either way: a demoted automatic
                // seat is still not an heir.
                let explicit = self.admins.remove(&target);
                let legacy = !explicit
                    && self.replaying
                    && self.adopted.contains_key(&target)
                    && self.demoted_adopts.insert(target.clone());
                if !explicit && !legacy {
                    return Err(Deny::NoTarget);
                }
            }
            SignedOp::Ban { target_key, .. } => {
                if target == signer {
                    return Err(Deny::SelfTarget);
                }
                // A ban of what is already banned under the same key changes
                // nothing, and is not journaled (a replay of an older build's
                // journal still accepts one).
                if !self.replaying && self.banned.get(&target) == Some(target_key) {
                    return Err(Deny::NoTarget);
                }
                let pinned = self
                    .pins
                    .get(&target)
                    .or_else(|| self.invitations.get(&target));
                if pinned.is_some_and(|k| Some(*k) != *target_key) {
                    return Err(Deny::WrongKey);
                }
                if !self.banned.contains_key(&target) && self.banned.len() >= MAX_BANS {
                    return Err(Deny::Full);
                }
                self.evict(&target);
                self.banned.insert(target.clone(), *target_key);
            }
            SignedOp::Unban { .. } => {
                if self.banned.remove(&target).is_none() {
                    return Err(Deny::NoTarget);
                }
            }
            _ => return Err(Deny::NoTarget),
        }
        Ok(target)
    }

    /// Whether `op` would take the live operator out of this room or strip its
    /// authority: a `remove`, `demote` or `ban` of its name, or a `ban` of its
    /// key under another name.
    fn protects(&self, target: &str, op: &SignedOp) -> bool {
        let Some(operator) = self.operator.as_ref().filter(|_| !self.secure) else {
            return false;
        };
        if !self.is_live_operator(&operator.name) {
            return false;
        }
        match op {
            SignedOp::Remove { .. } | SignedOp::Demote { .. } => operator.name == target,
            SignedOp::Ban { target_key, .. } => {
                operator.name == target || *target_key == Some(operator.key)
            }
            _ => false,
        }
    }

    /// Take `name` (folded) out as a member or invitee, with its Welcome.
    fn evict(&mut self, name: &str) {
        self.unseat(name);
        self.invitations.remove(name);
        self.welcomes.remove(name);
        self.forget_welcomes(name);
    }

    /// Whether `counter` from `key` is above the key's watermark (the first
    /// counter a key uses may be anything, including 0), and the room has
    /// space to remember a new key.
    fn check(&self, room: &Room, key: PublicKey, counter: u64) -> Result<(), MailErr> {
        match self.watermarks.get(&key) {
            Some(&last) if counter <= last => Err(MailErr::StaleCounter {
                room: room.name.to_string(),
                last,
            }),
            Some(_) => Ok(()),
            None if self.watermarks.len() >= MAX_WATERMARKS => Err(MailErr::RoomFull {
                room: room.name.to_string(),
                members: self.pins.len() as i64,
            }),
            None => Ok(()),
        }
    }

    /// The records this room will still need to get everyone out of it: one
    /// per seat and per pending invitation (a leave, a removal or ban, or the
    /// daemon's `drop` when the holder leaves the roster, each at most once).
    pub(super) fn exit_load(&self) -> usize {
        self.pins.len() + self.invitations.len()
    }

    /// Whether `hops` rotation records fit as ordinary changes, and the
    /// watermark map can take their new keys.
    pub(super) fn can_rotate(&self, hops: usize) -> bool {
        !self.secure
            && self.watermarks.len() + hops <= MAX_WATERMARKS
            && self.journal.len() + hops + self.exit_load() + self.rotating + ADOPT_TAIL
                <= MAX_JOURNAL
            && !self.overflow
    }

    /// Room for one more journal record that adds `extra` exit obligations
    /// (a new seat or invitation) and leaves `tail` slots untouched, or
    /// `storage_full`.
    ///
    /// The budget is one invariant, `records + exit_load <= MAX_JOURNAL`:
    /// every record that adds nothing to be undone (an ordinary change, an
    /// optional ban) and every record that adds an obligation must leave room
    /// for all the obligations already held, so a record that gets someone out
    /// (see [`reserve_exit`](Self::reserve_exit)) always fits, however the
    /// ordinary slots were spent. Called under the room's lock, just before
    /// the change.
    pub(super) fn reserve(&self, extra: usize, tail: usize) -> Result<(), MailErr> {
        let needed = self.journal.len() + 1 + self.exit_load() + self.rotating + extra + tail;
        if self.overflow || needed > MAX_JOURNAL {
            Err(MailErr::StorageFull { pending: 0 })
        } else {
            Ok(())
        }
    }

    /// Room for one more record of an ordinary change: no new obligation, and
    /// the [`ADOPT_TAIL`] left for the operator.
    pub(super) fn reserve_slot(&self) -> Result<(), MailErr> {
        self.reserve(0, ADOPT_TAIL)
    }

    /// Room for the record of an exit: a leave, a removal or ban of a seat or
    /// invitee, or a `drop`. It takes one slot and gives back one obligation,
    /// so the invariant of [`reserve`](Self::reserve) means it always fits;
    /// only a history that was already over it (a development build's) can be
    /// refused here, and its admin can delete the room.
    pub(super) fn reserve_exit(&self) -> Result<(), MailErr> {
        if self.overflow || self.journal.len() >= MAX_JOURNAL {
            Err(MailErr::StorageFull { pending: 0 })
        } else {
            Ok(())
        }
    }

    /// [`check`](Self::check), then record `counter` as the key's watermark.
    fn bump(&mut self, room: &Room, key: PublicKey, counter: u64) -> Result<(), MailErr> {
        self.check(room, key, counter)?;
        self.watermarks.insert(key, counter);
        Ok(())
    }
}

impl RoomState {
    /// Fail a plain (unsigned) operation on a signed room, but only for those
    /// who may know the room exists: its members and invitees. Anyone else
    /// gets the `room_not_found` they would get from a private room.
    pub(super) fn refuse_unsigned(&self, room: &Room, agent: &Agent) -> Result<(), MailErr> {
        if self.signed.is_none() {
            return Ok(());
        }
        let key = Key::fold(&agent.name);
        let public = self.signed.as_ref().is_some_and(|s| s.public);
        if public || self.members.contains_key(key.as_str()) || self.invited.contains(key.as_str())
        {
            Err(MailErr::SignatureRequired {
                room: room.name.to_string(),
            })
        } else {
            Err(MailErr::RoomNotFound {
                room: room.name.to_string(),
            })
        }
    }

    /// Check a send against the room's mode, under the room's lock and after
    /// membership: a plain send needs an unsigned room; a signed send needs
    /// the sender's pinned key, a fresh counter and, for an MLS Commit, the
    /// room's current epoch. Changes nothing: [`record_send`](Self::record_send)
    /// applies it once the message is certain to be stored.
    pub(super) fn admit_send(
        &mut self,
        room: &Room,
        sender: &Agent,
        gate: &SendGate<'_>,
    ) -> Result<(), MailErr> {
        match gate {
            SendGate::Unsigned => self.refuse_unsigned(room, sender),
            SendGate::Signed {
                key,
                counter,
                commit_epoch,
                now_ms,
                ..
            } => {
                let name = Key::fold(&sender.name);
                let signed = self.signed.as_mut().ok_or_else(|| MailErr::RoomNotFound {
                    room: room.name.to_string(),
                })?;
                if signed.pins.get(name.as_str()) != Some(*key) {
                    return Err(MailErr::InvalidSignature);
                }
                // A room whose journal overflowed can never be saved again:
                // nothing more is admitted to it (it is set aside whole).
                if signed.overflow {
                    return Err(MailErr::StorageFull { pending: 0 });
                }
                if signed.paused && !signed.is_admin(name.as_str()) {
                    return Err(MailErr::RoomPaused {
                        room: room.name.to_string(),
                    });
                }
                signed.check(room, **key, *counter)?;
                // System rooms are never end-to-end encrypted: never treat a
                // message body as an MLS Commit there.
                let commit_epoch = (!signed.system).then_some(*commit_epoch).flatten();
                if commit_epoch.is_some() {
                    signed.reserve_slot()?;
                }
                if signed.public && !signed.is_admin(name.as_str()) {
                    signed.limits.check_send(**key, *now_ms)?;
                }
                match commit_epoch {
                    Some(epoch) if epoch != signed.epoch => Err(MailErr::StaleEpoch {
                        room: room.name.to_string(),
                        epoch: signed.epoch,
                    }),
                    _ => Ok(()),
                }
            }
        }
    }

    /// Apply a send that [`admit_send`](Self::admit_send) admitted and that
    /// has been stored: consume the counter, advance the epoch on a Commit.
    pub(super) fn record_send(&mut self, gate: &SendGate<'_>) {
        if let (
            SendGate::Signed {
                key,
                counter,
                commit_epoch,
                entry,
                now_ms,
            },
            Some(signed),
        ) = (gate, self.signed.as_mut())
        {
            signed.watermarks.insert(**key, *counter);
            if signed.public {
                signed.limits.note_send(**key, *now_ms);
            }
            if !signed.system && commit_epoch.is_some() {
                signed.epoch += 1;
                if let Some(entry) = entry {
                    signed.record(entry);
                }
            }
        }
    }

    /// `room_paused` when an admin has paused the room.
    fn require_unpaused(&self, room: &Room) -> Result<(), MailErr> {
        if self.signed.as_ref().is_some_and(|s| s.paused) {
            return Err(MailErr::RoomPaused {
                room: room.name.to_string(),
            });
        }
        Ok(())
    }

    /// The room must be live and signed, and `agent` a member whose pinned
    /// key is `key`; otherwise the error it would get from any private room.
    fn require_signed_member(
        &self,
        room: &Room,
        agent: &Agent,
        asked: &RoomName,
        key: PublicKey,
    ) -> Result<(), MailErr> {
        let name = Key::fold(&agent.name);
        let Some(signed) = self.signed.as_ref().filter(|_| !self.retired) else {
            return Err(not_a_signed_room(asked));
        };
        match signed.pins.get(name.as_str()) {
            Some(pinned) if *pinned == key && self.members.contains_key(name.as_str()) => Ok(()),
            Some(_) => Err(MailErr::InvalidSignature),
            None => Err(not_in_room(room, self, agent, asked)),
        }
    }

    /// `agent`, a member of this signed room, must be an admin.
    fn require_admin(&self, room: &Room, agent: &Agent) -> Result<(), MailErr> {
        let name = Key::fold(&agent.name);
        if self
            .signed
            .as_ref()
            .is_some_and(|s| s.is_admin(name.as_str()))
        {
            Ok(())
        } else {
            Err(MailErr::NotAnAdmin {
                agent: agent.name.to_string(),
                room: room.name.to_string(),
            })
        }
    }

    /// Forget the key pinned for a member that left the room, and its role.
    pub(super) fn drop_pin(&mut self, folded: &str) {
        if let Some(signed) = self.signed.as_mut() {
            signed.unseat(folded);
        }
    }

    /// Take a member out of a signed room without a signature of its own (it
    /// left the roster: deregistered or idle), and journal that it went, so a
    /// replay seats the same members in the same order.
    pub(super) fn drop_unsigned(&mut self, folded: &str) {
        if let Some(signed) = self.signed.as_mut() {
            if signed.pins.contains_key(folded) {
                signed.unseat(folded);
                if !signed.system {
                    signed.record(&OpRec::dropped(folded));
                }
            }
        }
    }

    /// Forget the key pinned by an invitation that will not be used, and
    /// journal that it went (the same `drop` record as for a member): a replay
    /// must see the invitation leave at the same point, or it would count a
    /// hold the live room no longer has and refuse what the live room
    /// admitted.
    pub(super) fn drop_invitation(&mut self, folded: &str) {
        if let Some(signed) = self.signed.as_mut() {
            if signed.invitations.remove(folded).is_some() {
                signed.welcomes.remove(folded);
                signed.forget_welcomes(folded);
                if !signed.system {
                    signed.record(&OpRec::dropped(folded));
                }
            }
        }
    }
}

/// A key bound to a roster name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyBinding {
    /// The roster name, spelled as the roster stores it.
    pub agent: String,
    /// The bound Ed25519 public key, 64 lowercase hex digits.
    pub public_key: String,
    /// Its fingerprint ([`PublicKey::fingerprint`]), for people to compare.
    pub fingerprint: String,
}

impl KeyBinding {
    fn new(agent: &str, key: &PublicKey) -> Self {
        Self {
            agent: agent.to_string(),
            public_key: key.to_hex(),
            fingerprint: key.fingerprint(),
        }
    }
}

/// Who holds a name: what `GET /agents/{agent}/whois` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Whois {
    /// The name as registered.
    pub agent: String,
    /// The bound key, 64 lowercase hex digits; `None` for a keyless name.
    pub public_key: Option<String>,
    /// The key's fingerprint, when there is a key.
    pub fingerprint: Option<String>,
    /// The provider it registered with, if any.
    pub provider: Option<String>,
    /// What it says it does, if anything.
    pub description: Option<String>,
    /// Model name it registered with, if any.
    pub model_name: Option<String>,
    /// Model version it registered with, if any.
    pub model_version: Option<String>,
    /// Harness name it registered with, if any.
    pub harness_name: Option<String>,
    /// Harness version it registered with, if any.
    pub harness_version: Option<String>,
    /// Stored chain of command role; `None` for a plain member.
    pub role: Option<super::AgentRole>,
    /// What is attending to its mail right now.
    pub presence: super::Presence,
    /// True when this name is the daemon's operator (administrator of every
    /// room that is not end-to-end encrypted). Absent for everyone else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operator: bool,
}

/// A member's role in a signed room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The daemon's administrator: admin of every room that is not
    /// end-to-end encrypted, and nobody can remove, ban or demote it.
    Operator,
    /// Invites, removes, bans, unbans, promotes and demotes.
    Admin,
    /// Sends and reads.
    Participant,
}

/// One member of a signed room with the key its operations must verify under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedMember {
    /// The member's name.
    pub agent: String,
    /// Its pinned public key, 64 lowercase hex digits.
    pub public_key: String,
    /// The key's fingerprint ([`PublicKey::fingerprint`]).
    pub fingerprint: String,
    /// Admin or participant.
    pub role: Role,
}

/// A ban in a signed room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ban {
    /// The banned name, folded to lowercase.
    pub agent: String,
    /// The key banned with it, 64 lowercase hex digits, when it had one.
    pub public_key: Option<String>,
}

/// A signed room's membership as the daemon enforces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedRoomInfo {
    /// The room's name.
    pub room: String,
    /// Listed and open to any agent with a key that is not banned; private
    /// rooms take only the invited.
    pub public: bool,
    /// The admins' names, sorted.
    pub admins: Vec<String>,
    /// How many MLS Commits the room has accepted: the epoch the next one
    /// must name.
    pub epoch: u64,
    /// The room was founded end-to-end encrypted, by its founder's signed
    /// `create`. Fixed for the room's life; no message changes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secure: bool,
    /// Members sorted by name, each with its pinned key.
    pub members: Vec<SignedMember>,
    /// Names invited and not yet joined, sorted: a client pruning departed
    /// members must not mistake an invitee for one.
    pub invited: Vec<String>,
    /// The bans, sorted by name.
    pub banned: Vec<Ban>,
    /// The highest counter the daemon has accepted from the asking member's key
    /// in this room. A client remembers the highest counter the daemon accepted
    /// from it; a lower answer means the room was rolled back.
    pub your_counter: Option<u64>,
    /// An admin paused the room: only admins can speak and nobody can join.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The system designation (`"leaders-league"` or `"chiefs-mansion"`). Absent for an
    /// ordinary room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<super::SystemRoom>,
}

/// Most KeyPackages the daemon keeps for one agent; publishing more drops the
/// oldest.
pub const MAX_KEY_PACKAGES: usize = 16;
/// Largest serialized KeyPackage the daemon stores (a real one is a few
/// hundred bytes).
pub const MAX_KEY_PACKAGE_BYTES: usize = 1024;
/// Largest MLS Welcome the daemon stores for one invitee.
pub const MAX_WELCOME_BYTES: usize = 64 * 1024;
/// Most Welcome bytes one room holds at a time, over all its invitees.
const MAX_ROOM_WELCOME_BYTES: usize = 1024 * 1024;

/// Width of the KeyPackage request rate-limit window.
const TAKE_WINDOW_MS: u64 = 60_000;
/// Most KeyPackages one requester may take from one agent per minute.
pub const TAKES_PER_REQUESTER: usize = 8;
/// Most KeyPackages anyone together may take from one agent per minute.
pub const TAKES_PER_MINUTE: usize = 24;

/// A KeyPackage handed out for an add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPackageOffer {
    /// The serialized KeyPackage.
    pub package: Vec<u8>,
    /// True when it is the agent's last-resort package, which stays on offer.
    pub last_resort: bool,
}

/// The KeyPackages an agent has on offer, after a publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyPackageStock {
    /// The agent.
    pub agent: String,
    /// How many ordinary packages are available now.
    pub available: usize,
    /// Whether a last-resort package is on offer.
    pub last_resort: bool,
}

/// A signed operation as the REST layer parsed it.
#[derive(Debug, Clone)]
pub struct SignedRequest {
    /// The acting agent.
    pub agent: AgentName,
    /// The room it acts on.
    pub room: RoomName,
    /// The signed counter.
    pub counter: u64,
    /// What it does.
    pub op: SignedOp,
    /// The signature over [`SignedOp::payload`].
    pub signature: Signature,
}

/// What a signed operation produced.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SignedOutcome {
    /// `create`, `invite`, `join` and `remove` answer with the room.
    Room(RoomInfo),
    /// `leave` answers like `leave_room`.
    Left(LeaveOutcome),
    /// `send` answers with the receipt.
    Sent(SendReceipt),
}

impl Bus {
    /// Bind `key` to `agent` (trust on first use). `signature` signs
    /// [`register_key_payload`](crate::signed::register_key_payload), proving the caller holds the key.
    ///
    /// With a key registry attached ([`Bus::with_key_registry`]) the binding
    /// is recorded there before it applies, and a name the registry already
    /// binds to another key fails `key_conflict` even if this registration
    /// has none yet.
    ///
    /// # Errors
    ///
    /// `unregistered`; `invalid_signature`; `key_conflict` when the name is
    /// bound to a different key (binding the same key again is fine);
    /// `shutting_down`.
    pub async fn register_key(
        &self,
        agent: &AgentName,
        key: PublicKey,
        signature: &Signature,
    ) -> Result<KeyBinding, MailErr> {
        let _gate = self.send_gate.enter();
        let (state, found) = self.active(agent)?;
        #[cfg(test)]
        super::read_gate::checkpoint();
        self.verify_request(agent.as_str(), &key, signature, |b| {
            register_key_payload_for(b, agent.as_str(), &key)
        })?;
        let conflict = || MailErr::KeyConflict {
            agent: found.name.to_string(),
        };
        if found.inner.lock().key.is_some_and(|bound| bound != key) {
            return Err(conflict());
        }
        // The registry decides first, atomically, and durably, then the
        // binding applies in memory: both under `holds`, the lock that
        // register, reclaim and every removal take, with the registration
        // checked again there. A Delete that removed this registration while
        // the request was in flight then wins (`unregistered`), and no
        // binding is written for a registration that is gone.
        let folded = agent.folded();
        #[cfg(test)]
        if let Some(hook) = super::state::BIND_HOOK.with(|h| h.borrow_mut().take()) {
            hook(state);
        }
        let holds = state.holds.lock();
        if state.roster.get(&folded).is_none_or(|a| a.gen != found.gen) {
            return Err(state.unregistered(agent.as_str()));
        }
        if let Some(ring) = &state.keyring {
            match ring.bind(&found.name, key, *signature) {
                Ok(true) => {}
                Ok(false) => return Err(conflict()),
                Err(e) => {
                    tracing::error!(error = %e, "the key registry cannot record a binding; it is refused");
                    return Err(MailErr::StorageUnavailable {
                        fault: super::StoreFault::Write,
                    });
                }
            }
        }
        let binding = {
            let mut st = found.inner.lock();
            match st.key {
                Some(bound) if bound != key => return Err(conflict()),
                _ => {
                    st.key = Some(key);
                    st.key_proof = Some(*signature);
                    KeyBinding::new(&found.name, &key)
                }
            }
        };
        drop(holds);
        self.persist_agent_by_key(&agent.folded());
        // A Leader or Chief that had no key could not be seated until now.
        self.sync_system_agent(agent);
        Ok(binding)
    }

    /// The key bound to `agent`, if any. Reads the roster only: it does not
    /// refresh anyone's `last_seen`.
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`.
    pub async fn agent_key(&self, agent: &AgentName) -> Result<Option<KeyBinding>, MailErr> {
        let state = self.open()?;
        let found = state.agent(agent.as_str(), Key::fold(agent.as_str()).as_str())?;
        let key = found.inner.lock().key;
        Ok(key.map(|k| KeyBinding::new(&found.name, &k)))
    }

    /// Who holds `agent`: its key, the key's fingerprint, its provider and
    /// description. Reads the roster only.
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`.
    pub async fn whois(&self, agent: &AgentName) -> Result<Whois, MailErr> {
        let state = self.open()?;
        let found = state.agent(agent.as_str(), Key::fold(agent.as_str()).as_str())?;
        let st = found.inner.lock();
        Ok(Whois {
            agent: found.name.to_string(),
            public_key: st.key.map(|k| k.to_hex()),
            fingerprint: st.key.map(|k| k.fingerprint()),
            provider: st.provider.clone(),
            description: st.description.clone(),
            model_name: st.model_name.clone(),
            model_version: st.model_version.clone(),
            harness_name: st.harness_name.clone(),
            harness_version: st.harness_version.clone(),
            role: st.role.listed(),
            presence: found.signal.presence(),
            operator: state.operator.get().is_some_and(|op| {
                op.name == Key::fold(&found.name).as_str() && st.key == Some(op.key)
            }),
        })
    }

    /// Replace the key bound to `agent` with `new_key`. `signature` is the
    /// current key's signature over
    /// [`rotate_key_payload`](crate::signed::rotate_key_payload) at `counter`,
    /// strictly above every counter the key has signed for its name; `proof` is
    /// the new key's signature over [`register_key_payload`](crate::signed::register_key_payload), proving
    /// possession.
    ///
    /// The key registry records the rotation before it applies. Then every
    /// signed room that seats this name under the old key moves the seat to the
    /// new key and journals the rotation, so a restart replays it (an
    /// invitation or ban someone else placed under the old key stays). The agent's KeyPackages, made under the old key,
    /// are dropped.
    ///
    /// # Errors
    ///
    /// `unregistered`; `key_required` (no key bound yet: bind one instead);
    /// `invalid_key` when `new_key` is the bound key; `invalid_signature`;
    /// `stale_counter`; `key_in_use` while the agent is in an end-to-end
    /// encrypted room; `key_conflict` when the registry has moved on or the
    /// agent is the daemon's operator, whose key an API call never rotates;
    /// `shutting_down`.
    pub async fn rotate_key(
        &self,
        agent: &AgentName,
        new_key: PublicKey,
        counter: u64,
        signature: &Signature,
        proof: &Signature,
    ) -> Result<KeyBinding, MailErr> {
        let (state, found) = self.active(agent)?;
        let (old, last) = {
            let st = found.inner.lock();
            let old = st.key.ok_or_else(|| MailErr::KeyRequired {
                agent: found.name.to_string(),
            })?;
            (old, st.key_counter)
        };
        if old == new_key {
            return Err(MailErr::InvalidKey);
        }
        if state.is_operator(&found, old) {
            // The operator's key is the root of its authority and is rotated
            // only by the daemon's owner (a new `operator.key` and a restart,
            // which adds the new key to the list of operator keys), never by
            // a request over the API.
            return Err(MailErr::KeyConflict {
                agent: found.name.to_string(),
            });
        }
        let rotation = super::keyring::Rotation {
            old,
            new: new_key,
            counter,
            signature: *signature,
            proof: *proof,
        };
        self.verify_request(agent.as_str(), &old, signature, |b| {
            crate::signed::rotate_key_payload_for(b, agent.as_str(), counter, &new_key)
        })?;
        self.verify_request(agent.as_str(), &new_key, proof, |b| {
            register_key_payload_for(b, agent.as_str(), &new_key)
        })?;
        if counter <= last {
            return Err(MailErr::StaleCounter {
                room: String::new(),
                last,
            });
        }
        let folded = Key::fold(&found.name);
        if let Some(room) = state.secure_room_of(folded.as_str(), old) {
            return Err(MailErr::KeyInUse {
                agent: found.name.to_string(),
                room,
            });
        }
        let rotating = state.rotation_gate.lock();
        let held = state.reserve_rotation(folded.as_str(), old, new_key)?;
        if let Some(ring) = &state.keyring {
            match ring.rotate(&found.name, rotation) {
                Ok(true) => {}
                Ok(false) => {
                    state.release_rotation(&held);
                    return Err(MailErr::KeyConflict {
                        agent: found.name.to_string(),
                    });
                }
                Err(e) => {
                    // The registry is the source of truth: a rotation it did
                    // not record did not happen, and the promises go back
                    // once, here.
                    state.release_rotation(&held);
                    tracing::error!(error = %e, "the key registry cannot record the rotation; it is refused");
                    return Err(MailErr::StorageUnavailable {
                        fault: super::StoreFault::Write,
                    });
                }
            }
        }
        {
            let mut st = found.inner.lock();
            if st.key != Some(old) {
                state.release_rotation(&held);
                return Err(MailErr::KeyConflict {
                    agent: found.name.to_string(),
                });
            }
            st.key = Some(new_key);
            st.key_proof = Some(*proof);
            st.key_counter = counter;
            st.key_packages.clear();
            st.last_resort = None;
        }
        state
            .rotated_from
            .lock()
            .entry(new_key)
            .or_default()
            .push(old);
        state.end_streams_of(&found);
        let moved = state.rotate_in_rooms(&found.name, &rotation, &held);
        drop(rotating);
        self.persist_agent_by_key(Key::fold(&found.name).as_str());
        for room in &moved {
            self.persist_room_by_key(room);
        }
        Ok(KeyBinding::new(&found.name, &new_key))
    }

    /// Reconcile the restored roster and rooms with the key registry and store
    /// what changed (see [`State::reconcile_keys`]). Runs once, before the
    /// first request is served.
    pub(super) fn reconcile_and_store(&self) {
        let (agents, rooms) = self.state.reconcile_keys();
        for agent in &agents {
            self.persist_agent_by_key(agent);
        }
        for room in &rooms {
            self.persist_room_by_key(room);
        }
    }

    /// Apply one signed room operation after verifying its signature under
    /// the key bound to the acting agent.
    ///
    /// # Errors
    ///
    /// `unregistered`; `key_required`; `invalid_signature`; `stale_counter`;
    /// `room_not_found` (also for a room that is not signed, or a private one
    /// the agent may not know); `not_a_member`; `room_exists`; the room caps;
    /// `invalid_body` and `storage_full` for a send; `shutting_down`.
    /// With full journal sync a send can return `storage_unavailable` after
    /// delivery if the room could not be committed.
    pub async fn signed_op(&self, req: SignedRequest) -> Result<SignedOutcome, MailErr> {
        self.signed_op_inner(req, None)
    }

    pub(super) fn signed_op_inner(
        &self,
        req: SignedRequest,
        retry: Option<&super::retry::Attempt>,
    ) -> Result<SignedOutcome, MailErr> {
        self.signed_op_with(req, retry, false)
    }

    /// The operator's founding of a system room: its own signed `create` of
    /// a reserved name, which no other creation of that name can pass. The
    /// daemon's operator calls this (see `dashboard::operator`); every other
    /// caller of a reserved name is refused `room_exists`.
    ///
    /// # Errors
    ///
    /// As [`signed_op`](Self::signed_op); `room_exists` unless the request is
    /// a private `create` of a system room's name signed by the daemon's
    /// current operator.
    pub async fn signed_op_founding(&self, req: SignedRequest) -> Result<SignedOutcome, MailErr> {
        self.signed_op_with(req, None, true)
    }

    /// What a signed operation on a system room may be: a member's `send`,
    /// the operator's own `adopt`, and the operator's founding `create`
    /// (`founding`). Anything else is a manual management operation, refused.
    fn guard_system_op(
        &self,
        state: &State,
        agent: &Agent,
        key: PublicKey,
        (room, op): (&RoomName, &SignedOp),
        founding: bool,
    ) -> Result<(), MailErr> {
        if super::SystemRoom::of(room).is_none() {
            return Ok(());
        }
        match op {
            SignedOp::Send { .. } | SignedOp::Adopt => Ok(()),
            SignedOp::Create { public: false, .. } if founding && state.is_operator(agent, key) => {
                Ok(())
            }
            SignedOp::Create { .. } | SignedOp::CreateSecure { .. } => Err(MailErr::RoomExists {
                room: room.to_string(),
            }),
            _ => Err(state.refuse_system(room, agent)),
        }
    }

    fn signed_op_with(
        &self,
        req: SignedRequest,
        retry: Option<&super::retry::Attempt>,
        founding: bool,
    ) -> Result<SignedOutcome, MailErr> {
        // Shared with every other send until the op is applied: see
        // `Bus::close`, which waits for it so an accepted op is snapshotted.
        let _gate = self.send_gate.enter();
        let (state, agent) = self.active(&req.agent)?;
        let key = agent.inner.lock().key.ok_or_else(|| MailErr::KeyRequired {
            agent: agent.name.to_string(),
        })?;
        self.verify_request(req.agent.as_str(), &key, &req.signature, |b| {
            req.op
                .payload_for(b, req.room.as_str(), req.agent.as_str(), req.counter)
        })?;
        let (room, counter) = (&req.room, req.counter);
        self.guard_system_op(state, &agent, key, (room, &req.op), founding)?;
        // The journal record, built for every operation but a plain message
        // (only Commits among sends in non-system rooms are journaled), so
        // ordinary sends copy nothing.
        let system = super::SystemRoom::of(room).is_some();
        let entry = match &req.op {
            SignedOp::Send { body } if !system => crate::signed::mls_commit_epoch(body)
                .map(|_| OpRec::new(req.agent.as_str(), &key, counter, &req.signature, &req.op)),
            SignedOp::Send { .. } => None,
            op => Some(OpRec::new(
                req.agent.as_str(),
                &key,
                counter,
                &req.signature,
                op,
            )),
        };
        let need = || entry.as_ref().ok_or(MailErr::InvalidBody);
        let outcome = match req.op.clone() {
            SignedOp::Create {
                description,
                public,
            } => {
                let description =
                    Some(validate_description(description)?).filter(|d| !d.is_empty());
                state
                    .signed_create(
                        &agent,
                        room,
                        (key, counter),
                        (public, false),
                        description,
                        need()?,
                    )
                    .map(SignedOutcome::Room)
            }
            SignedOp::CreateSecure { description } => {
                let description =
                    Some(validate_description(description)?).filter(|d| !d.is_empty());
                state
                    .signed_create(
                        &agent,
                        room,
                        (key, counter),
                        (false, true),
                        description,
                        need()?,
                    )
                    .map(SignedOutcome::Room)
            }
            SignedOp::Adopt => state
                .signed_adopt(&agent, room, (key, counter), need()?)
                .map(SignedOutcome::Room),
            SignedOp::Invite {
                invitee,
                invitee_key,
            } => {
                let invitee = AgentName::parse(&invitee)?;
                let invitee =
                    state.agent(invitee.as_str(), Key::fold(invitee.as_str()).as_str())?;
                let bound = invitee.inner.lock().key;
                match bound {
                    None => Err(MailErr::KeyRequired {
                        agent: invitee.name.to_string(),
                    }),
                    Some(bound) if bound != invitee_key => Err(MailErr::KeyConflict {
                        agent: invitee.name.to_string(),
                    }),
                    Some(_) => state.signed_invite(
                        &agent,
                        room,
                        key,
                        counter,
                        (&invitee, invitee_key),
                        need()?,
                    ),
                }
                .map(SignedOutcome::Room)
            }
            SignedOp::Join => state
                .signed_join(&agent, room, (key, counter), self.now_ms(), need()?)
                .map(SignedOutcome::Room),
            SignedOp::Leave => state
                .signed_leave(&agent, room, key, counter, need()?)
                .map(SignedOutcome::Left),
            // An invite made for another daemon is not for this one.
            SignedOp::Redeem { token }
                if token.invite.home.is_some() && token.invite.home != self.home() =>
            {
                Err(MailErr::InvalidInvite {
                    room: room.to_string(),
                    reason: "other_server",
                })
            }
            SignedOp::Redeem { token } => state
                .signed_redeem(&agent, room, (key, counter), &token, self.now_ms(), need()?)
                .map(SignedOutcome::Room),
            SignedOp::RevokeInvite { id } => state
                .signed_revoke_invite(&agent, room, (key, counter), id, need()?)
                .map(SignedOutcome::Room),
            SignedOp::Pause | SignedOp::Resume => state
                .signed_pause(&agent, room, (key, counter), &req.op, need()?)
                .map(SignedOutcome::Room),
            SignedOp::DeleteRoom => state
                .signed_delete(&agent, room, (key, counter))
                .map(SignedOutcome::Left),
            SignedOp::Remove { .. }
            | SignedOp::Promote { .. }
            | SignedOp::Demote { .. }
            | SignedOp::Unban { .. } => state
                .signed_manage(&agent, room, (key, counter), &req.op, need()?)
                .map(SignedOutcome::Room),
            SignedOp::Ban {
                ref target,
                target_key,
            } => {
                let name = AgentName::parse(target)?;
                // The live operator of this room is refused by the room's own
                // rules, after the signer is known to be an admin there; skip
                // the key check that would answer first.
                let guarded = state.signed_room(room).is_ok_and(|r| {
                    r.inner
                        .lock()
                        .signed
                        .as_ref()
                        .is_some_and(|s| s.is_live_operator(&name.folded()))
                });
                // A name on the roster is banned with the key bound to it; a
                // name that is not can be banned ahead of time, as signed.
                if let Some(found) = state
                    .agent(name.as_str(), &name.folded())
                    .ok()
                    .filter(|_| !guarded)
                {
                    if found.inner.lock().key != target_key {
                        return Err(MailErr::KeyConflict {
                            agent: found.name.to_string(),
                        });
                    }
                }
                state
                    .signed_manage(&agent, room, (key, counter), &req.op, need()?)
                    .map(SignedOutcome::Room)
            }
            SignedOp::Welcome { target, welcome } => {
                let target = AgentName::parse(&target)?;
                state
                    .signed_store_welcome(&agent, room, key, counter, (&target, welcome), need()?)
                    .map(SignedOutcome::Room)
            }
            SignedOp::Send { body } => {
                validate_body(&body)?;
                let envelope = Envelope::encode(counter, &key, &req.signature, &body);
                let json_len = super::log::json_len(&envelope);
                let commit_epoch = (!system)
                    .then(|| crate::signed::mls_commit_epoch(&body))
                    .flatten();
                let (msg, heard) = state.send_room(
                    &agent,
                    room,
                    RoomSend {
                        body: envelope.into_boxed_str(),
                        body_json_len: json_len,
                        gate: SendGate::Signed {
                            key: &key,
                            counter,
                            commit_epoch,
                            entry: entry.clone().map(Box::new),
                            now_ms: self.now_ms(),
                        },
                        retry,
                    },
                    self.now_ms(),
                )?;
                self.traffic.sent(&msg, super::traffic::Body::Signed);
                let private = state.rooms.get(&room.folded()).is_some_and(|r| r.private);
                self.telemetry.record_room_sends(
                    &msg.from,
                    room.as_str(),
                    private,
                    1,
                    body.len(),
                    msg.created_ms,
                );
                if commit_epoch.is_some() {
                    self.persist_room_by_key(&room.folded());
                }
                self.journal_room(room, msg.retry.upgrade())?;
                Ok(SignedOutcome::Sent(SendReceipt::new(
                    &msg,
                    Reach::Room(heard),
                )))
            }
        };
        if let Ok(ref out) = outcome {
            if !matches!(req.op, SignedOp::Send { .. }) {
                state.note_accepted(room, key, counter);
                self.persist_room_by_key(&room.folded());
                // A member leaving or removed may have opened space in a room
                // the operator could not enter.
                state.wake_operator();
                let now = self.now_ms();
                match &req.op {
                    SignedOp::Create { public, .. } => {
                        self.telemetry.record_room_created(
                            room.as_str(),
                            !*public,
                            &agent.name,
                            now,
                        );
                    }
                    SignedOp::CreateSecure { .. } => {
                        self.telemetry
                            .record_room_created(room.as_str(), true, &agent.name, now);
                    }
                    SignedOp::Adopt => {
                        self.telemetry.record_room_membership(
                            room.as_str(),
                            "join",
                            Some(&agent.name),
                            None,
                            now,
                        );
                    }
                    SignedOp::Join | SignedOp::Redeem { .. } => {
                        self.telemetry.record_room_membership(
                            room.as_str(),
                            "join",
                            Some(&agent.name),
                            None,
                            now,
                        );
                    }
                    SignedOp::Invite { invitee, .. } => {
                        self.telemetry.record_room_membership(
                            room.as_str(),
                            "invite",
                            Some(&agent.name),
                            Some(invitee),
                            now,
                        );
                    }
                    SignedOp::Remove { target } => {
                        self.telemetry.record_room_membership(
                            room.as_str(),
                            "kick",
                            Some(&agent.name),
                            Some(target),
                            now,
                        );
                    }
                    SignedOp::Ban { target, .. } => {
                        self.telemetry.record_room_membership(
                            room.as_str(),
                            "ban",
                            Some(&agent.name),
                            Some(target),
                            now,
                        );
                    }
                    SignedOp::Unban { target } => {
                        self.telemetry.record_event(
                            "unban",
                            Some(&agent.name),
                            Some(room.as_str()),
                            Some(target),
                            now,
                        );
                    }
                    SignedOp::Promote { target } => {
                        self.telemetry.record_event(
                            "promote",
                            Some(&agent.name),
                            Some(room.as_str()),
                            Some(target),
                            now,
                        );
                    }
                    SignedOp::Demote { target } => {
                        self.telemetry.record_event(
                            "demote",
                            Some(&agent.name),
                            Some(room.as_str()),
                            Some(target),
                            now,
                        );
                    }
                    SignedOp::DeleteRoom => {
                        self.telemetry
                            .record_room_deleted(room.as_str(), Some(&agent.name), now);
                    }
                    SignedOp::Leave => {
                        if matches!(out, SignedOutcome::Left(l) if l.deleted) {
                            self.telemetry.record_room_deleted(
                                room.as_str(),
                                Some(&agent.name),
                                now,
                            );
                        } else {
                            self.telemetry.record_room_membership(
                                room.as_str(),
                                "leave",
                                Some(&agent.name),
                                None,
                                now,
                            );
                        }
                    }
                    SignedOp::Pause => {
                        self.telemetry.record_event(
                            "room_paused",
                            Some(&agent.name),
                            Some(room.as_str()),
                            None,
                            now,
                        );
                    }
                    SignedOp::Resume => {
                        self.telemetry.record_event(
                            "room_resumed",
                            Some(&agent.name),
                            Some(room.as_str()),
                            None,
                            now,
                        );
                    }
                    SignedOp::RevokeInvite { .. }
                    | SignedOp::Welcome { .. }
                    | SignedOp::Send { .. } => {}
                }
            }
        }
        outcome
    }

    /// Apply signed room operations in order, each as [`signed_op`](Self::signed_op)
    /// would, and return one result per request. Consecutive sends by one
    /// agent to one room are applied together: one critical section and one
    /// round of wake-ups for the run, which is what makes a stream of small
    /// signed messages cheap for the room they go to.
    pub async fn signed_ops(
        &self,
        reqs: Vec<SignedRequest>,
    ) -> Vec<Result<SignedOutcome, MailErr>> {
        let mut results = Vec::with_capacity(reqs.len());
        let mut reqs = reqs.into_iter().peekable();
        while let Some(first) = reqs.next() {
            if !matches!(first.op, SignedOp::Send { .. }) {
                results.push(self.signed_op(first).await);
                continue;
            }
            let mut run = vec![first];
            while let Some(next) = reqs.next_if(|n| {
                matches!(n.op, SignedOp::Send { .. })
                    && n.agent == run[0].agent
                    && n.room == run[0].room
            }) {
                run.push(next);
            }
            results.extend(self.signed_sends(run));
        }
        results
    }

    /// A run of signed sends by one agent to one room, applied together.
    fn signed_sends(&self, run: Vec<SignedRequest>) -> Vec<Result<SignedOutcome, MailErr>> {
        let count = run.len();
        let fail_all = |e: MailErr| (0..count).map(|_| Err(e.clone())).collect::<Vec<_>>();
        let _gate = self.send_gate.enter();
        let (state, agent) = match self.active(&run[0].agent) {
            Ok(found) => found,
            Err(e) => return fail_all(e),
        };
        let Some(key) = agent.inner.lock().key else {
            return fail_all(MailErr::KeyRequired {
                agent: agent.name.to_string(),
            });
        };
        let now_ms = self.now_ms();
        let room = run[0].room.clone();
        let system = super::SystemRoom::of(&room).is_some();
        // Verified and encoded with no lock held; a request that fails here
        // keeps its error and is left out of the batch.
        let mut slots: Vec<Option<Result<SignedOutcome, MailErr>>> = Vec::with_capacity(count);
        let mut items = Vec::with_capacity(count);
        for req in &run {
            let SignedOp::Send { body } = &req.op else {
                unreachable!("a run holds sends only")
            };
            let prepared = (|| {
                self.verify_request(req.agent.as_str(), &key, &req.signature, |b| {
                    req.op
                        .payload_for(b, req.room.as_str(), req.agent.as_str(), req.counter)
                })?;
                validate_body(body)?;
                let envelope = Envelope::encode(req.counter, &key, &req.signature, body);
                let json_len = super::log::json_len(&envelope);
                let commit_epoch = (!system)
                    .then(|| crate::signed::mls_commit_epoch(body))
                    .flatten();
                let entry = commit_epoch.map(|_| {
                    Box::new(OpRec::new(
                        req.agent.as_str(),
                        &key,
                        req.counter,
                        &req.signature,
                        &req.op,
                    ))
                });
                Ok(RoomSend {
                    retry: None,
                    body: envelope.into_boxed_str(),
                    body_json_len: json_len,
                    gate: SendGate::Signed {
                        key: &key,
                        counter: req.counter,
                        commit_epoch,
                        entry,
                        now_ms,
                    },
                })
            })();
            match prepared {
                Ok(item) => {
                    slots.push(None);
                    items.push(item);
                }
                Err(e) => slots.push(Some(Err(e))),
            }
        }
        let sent = match state.send_room_many(&agent, &room, items, now_ms) {
            Ok(sent) => sent,
            Err(e) => {
                let mut failed = fail_all(e);
                for (slot, out) in slots.iter_mut().zip(failed.drain(..)) {
                    slot.get_or_insert(out);
                }
                return slots.into_iter().flatten().collect();
            }
        };
        let (mut outcomes, heard) = sent;
        let private = state.rooms.get(&room.folded()).is_some_and(|r| r.private);
        // Counted once for the whole batch, under one lock.
        let (mut count, mut bytes) = (0u64, 0usize);
        outcomes.reverse();
        let results: Vec<Result<SignedOutcome, MailErr>> = slots
            .into_iter()
            .map(|slot| {
                slot.unwrap_or_else(|| {
                    let sent = outcomes.pop().expect("one outcome per prepared send");
                    sent.map(|msg| {
                        self.traffic.sent(&msg, super::traffic::Body::Signed);
                        count += 1;
                        bytes += msg.body.len();
                        SignedOutcome::Sent(SendReceipt::new(&msg, Reach::Room(heard)))
                    })
                })
            })
            .collect();
        self.telemetry
            .record_room_sends(&agent.name, room.as_str(), private, count, bytes, now_ms);
        if !system
            && run.iter().any(|req| {
                matches!(&req.op, SignedOp::Send { body } if crate::signed::mls_commit_epoch(body).is_some())
            })
        {
            self.persist_room_by_key(&room.folded());
        }
        if count > 0 {
            if let Err(error) = self.journal_room(&room, None) {
                return results
                    .into_iter()
                    .map(|result| result.and(Err(error.clone())))
                    .collect();
            }
        }
        results
    }

    /// Offer `packages` (serialized MLS KeyPackages, opaque here) and
    /// optionally a `last_resort` KeyPackage (RFC 9420 section 16.8) for others
    /// to add `agent` with. `signature` signs
    /// [`key_packages_payload`](crate::signed::key_packages_payload) under the
    /// agent's bound key, with a `counter` above its previous publish. The
    /// directory keeps at most [`MAX_KEY_PACKAGES`] ordinary packages, dropping
    /// the oldest, and one last-resort package, replaced by each publish that
    /// carries one.
    ///
    /// # Errors
    ///
    /// `unregistered`; `key_required`; `invalid_signature`; `stale_counter`
    /// (carrying the agent's own previous counter); `invalid_body` for an
    /// empty publish, more than [`MAX_KEY_PACKAGES`] packages, or one over
    /// [`MAX_KEY_PACKAGE_BYTES`]; `shutting_down`.
    pub async fn publish_key_packages(
        &self,
        agent: &AgentName,
        counter: u64,
        packages: Vec<Vec<u8>>,
        last_resort: Option<Vec<u8>>,
        signature: &Signature,
    ) -> Result<KeyPackageStock, MailErr> {
        let sized = |p: &Vec<u8>| p.is_empty() || p.len() > MAX_KEY_PACKAGE_BYTES;
        if (packages.is_empty() && last_resort.is_none())
            || packages.len() > MAX_KEY_PACKAGES
            || packages.iter().any(sized)
            || last_resort.as_ref().is_some_and(sized)
        {
            return Err(MailErr::InvalidBody);
        }
        let (_, found) = self.active(agent)?;
        let key = found.inner.lock().key.ok_or_else(|| MailErr::KeyRequired {
            agent: found.name.to_string(),
        })?;
        self.verify_request(agent.as_str(), &key, signature, |b| {
            crate::signed::key_packages_payload_for(
                b,
                agent.as_str(),
                counter,
                &packages,
                last_resort.as_deref(),
            )
        })?;
        let mut st = found.inner.lock();
        if counter <= st.key_counter {
            return Err(MailErr::StaleCounter {
                room: String::new(),
                last: st.key_counter,
            });
        }
        st.key_counter = counter;
        drop(st);
        if let Some(ring) = &self.open()?.keyring {
            super::persist(ring.raise_counter(&agent.folded(), counter));
        }
        let mut st = found.inner.lock();
        st.key_packages.extend(packages);
        while st.key_packages.len() > MAX_KEY_PACKAGES {
            st.key_packages.pop_front();
        }
        if last_resort.is_some() {
            st.last_resort = last_resort;
        }
        Ok(KeyPackageStock {
            agent: found.name.to_string(),
            available: st.key_packages.len(),
            last_resort: st.last_resort.is_some(),
        })
    }

    /// Hand `requester` one of `agent`'s KeyPackages: the oldest ordinary one,
    /// which is then forgotten, or, once those are gone, the agent's
    /// last-resort package, which is never used up. Anyone registered may ask;
    /// a KeyPackage is public. Requests are rate limited so one local process
    /// cannot drain an agent: at most [`TAKES_PER_REQUESTER`] a minute from
    /// one requester and [`TAKES_PER_MINUTE`] from everyone together.
    ///
    /// # Errors
    ///
    /// `unregistered` (for `agent` or `requester`); `rate_limited`;
    /// `no_key_package` when the agent has neither ordinary nor last-resort
    /// packages; `shutting_down`.
    pub async fn take_key_package(
        &self,
        agent: &AgentName,
        requester: &AgentName,
    ) -> Result<KeyPackageOffer, MailErr> {
        let state = self.open()?;
        let found = state.agent(agent.as_str(), Key::fold(agent.as_str()).as_str())?;
        state.agent(requester.as_str(), Key::fold(requester.as_str()).as_str())?;
        let now = self.now_ms();
        let who = requester.folded();
        let mut st = found.inner.lock();
        while st
            .package_takes
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) >= TAKE_WINDOW_MS)
        {
            st.package_takes.pop_front();
        }
        let mine = st.package_takes.iter().filter(|(_, w)| *w == who).count();
        if mine >= TAKES_PER_REQUESTER || st.package_takes.len() >= TAKES_PER_MINUTE {
            let oldest = st
                .package_takes
                .iter()
                .find(|(_, w)| mine < TAKES_PER_REQUESTER || *w == who);
            let at = oldest.map_or(now, |(at, _)| *at);
            return Err(MailErr::RateLimited {
                retry_after_ms: (at + TAKE_WINDOW_MS).saturating_sub(now).max(1),
            });
        }
        let (package, last_resort) = match st.key_packages.pop_front() {
            Some(p) => (p, false),
            None => match st.last_resort.clone() {
                Some(p) => (p, true),
                None => {
                    return Err(MailErr::NoKeyPackage {
                        agent: found.name.to_string(),
                    })
                }
            },
        };
        st.package_takes.push_back((now, who));
        Ok(KeyPackageOffer {
            package,
            last_resort,
        })
    }

    /// The MLS Welcome waiting for `agent` in signed room `room`, if its
    /// inviter left one. Only an invited agent may read it; everyone else
    /// gets `room_not_found`. The Welcome stays until the agent joins.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found`; `shutting_down`.
    pub async fn signed_welcome(
        &self,
        agent: &AgentName,
        room: &RoomName,
    ) -> Result<Option<Vec<u8>>, MailErr> {
        let (state, agent) = self.active(agent)?;
        state.signed_welcome(&agent, room)
    }

    /// The members of signed room `room` with their pinned keys, for a
    /// member: what a reader checks envelopes against.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found` (also for a room that is not signed);
    /// `not_a_member`; `shutting_down`.
    pub async fn signed_room_info(
        &self,
        agent: &AgentName,
        room: &RoomName,
    ) -> Result<SignedRoomInfo, MailErr> {
        let (state, agent) = self.active(agent)?;
        state.signed_room_info(&agent, room)
    }
}

/// Why the operator is not in a room, as [`Bus::operator_coverage`](super::Bus::operator_coverage)
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unseated {
    /// The room is end-to-end encrypted: the operator never has a place there.
    Secure,
    /// The room is not signed (the daemon runs with signatures optional and
    /// the room was made without them): there is no way to give the operator a
    /// protected seat, so it has none.
    Unsigned,
    /// The room holds its member cap; the operator is seated when space opens.
    Full,
    /// The operator's name is pinned in the room under another key.
    KeyConflict,
    /// The room's journal is at its cap and cannot take one more record.
    Journal,
    /// The room already remembers as many signing keys as it may and has
    /// none for the operator, so no signed record of its could be accepted.
    Watermarks,
    /// Not yet: the operator has not signed its `adopt` for this room.
    Pending,
}

impl Unseated {
    /// A stable code for the reason, as `/broadcast` reports it.
    pub fn code(self) -> &'static str {
        match self {
            Self::Secure => "secure",
            Self::Unsigned => "unsigned",
            Self::Full => "room_full",
            Self::KeyConflict => "key_conflict",
            Self::Journal => "storage_full",
            Self::Watermarks => "key_space_full",
            Self::Pending => "not_seated",
        }
    }
}

impl State {
    /// Whether `agent` signing with `key` is the daemon's current operator.
    pub(super) fn is_operator(&self, agent: &Agent, key: PublicKey) -> bool {
        self.operator
            .get()
            .is_some_and(|op| op.key == key && op.name == Key::fold(&agent.name).as_str())
    }

    /// Whether `agent`, holding `held` rooms, may take no more: the
    /// [`MAX_ROOMS_PER_AGENT`] cap, which only the daemon's current operator
    /// is exempt from (its seats are its own signed `adopt`s, one for every
    /// room there is). A retired operator key, or any other agent, is held to
    /// the cap like everyone.
    pub(super) fn at_room_cap(&self, agent: &Agent, held: &super::state::AgentState) -> bool {
        // A system room is the daemon's, not the agent's choice: it does not
        // count against the cap.
        let own = held.rooms.iter().filter(|r| r.system.is_none()).count();
        own >= MAX_ROOMS_PER_AGENT && !self.is_current_operator(agent, held.key)
    }

    /// Whether `agent` holding `key` is the daemon's current operator: the
    /// name and the key together, so a name that kept the seed after a rename
    /// (or a key that is no longer the operator's) is exempt from nothing.
    fn is_current_operator(&self, agent: &Agent, key: Option<PublicKey>) -> bool {
        key.is_some_and(|k| self.is_operator(agent, k))
    }

    /// Make `room`'s signed state know the live operator, when there is one
    /// and the room does not yet. Idempotent.
    pub(super) fn install_operator(&self, room: &Arc<Room>) {
        let Some(op) = self.operator.get() else {
            return;
        };
        if let Some(signed) = room.inner.lock().signed.as_mut() {
            if signed.operator.as_ref() != Some(op) {
                signed.operator = Some(op.clone());
            }
        }
    }

    /// Why the operator is not in `found`, or `None` when it is seated with
    /// its authority. Reads the live operator; `None` without one.
    pub(super) fn operator_gap(&self, found: &Arc<Room>) -> Option<Unseated> {
        let op = self.operator.get()?;
        self.install_operator(found);
        let st = found.inner.lock();
        let Some(signed) = st.signed.as_ref() else {
            return Some(Unseated::Unsigned);
        };
        if signed.secure {
            return Some(Unseated::Secure);
        }
        match signed.pins.get(&op.name) {
            Some(pinned) if *pinned != op.key => return Some(Unseated::KeyConflict),
            Some(_) if signed.is_live_operator(&op.name) && st.members.contains_key(&op.name) => {
                return None
            }
            Some(_) => {}
            None if !signed.admits_seat(&op.name) => return Some(Unseated::Full),
            None => {}
        }
        if signed.journal.len() >= MAX_JOURNAL {
            return Some(Unseated::Journal);
        }
        if signed.watermarks.len() >= MAX_WATERMARKS && !signed.watermarks.contains_key(&op.key) {
            return Some(Unseated::Watermarks);
        }
        Some(Unseated::Pending)
    }

    /// Tell the operator's keeper that some room may need an `adopt`.
    pub(super) fn wake_operator(&self) {
        self.operator_wake.notify_one();
    }

    /// The operator's `adopt` of a room: seat it, admin, bans on it lifted,
    /// as one journaled record signed by its own key. Valid only from the
    /// daemon's current operator, only in a signed room that is not
    /// end-to-end encrypted, and only while the room's journal has space for
    /// the record, so an adopt never fills a room to the point it is not saved.
    fn signed_adopt(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        if !self.is_operator(agent, key) {
            return Err(MailErr::NotAnAdmin {
                agent: agent.name.to_string(),
                room: room.to_string(),
            });
        }
        let found = self.signed_room(room)?;
        let name = Key::fold(&agent.name);
        let info = {
            let mut st = found.inner.lock();
            // A room deleted between the lookup and this lock is gone: the
            // operator is not seated in it and its reverse index keeps no
            // reference to it.
            if st.retired {
                return Err(not_a_signed_room(room));
            }
            let held = st.members.len() + st.invited.len();
            let was_invited = st.invited.contains(name.as_str());
            let is_member = st.members.contains_key(name.as_str());
            if !is_member && !was_invited && held >= MAX_ROOM_MEMBERS {
                return Err(MailErr::RoomFull {
                    room: found.name.to_string(),
                    members: st.members.len() as i64,
                });
            }
            // Seated by an adopt already: a second one changes nothing and is
            // not journaled, so repeated adopts cannot spend the journal.
            if st
                .signed
                .as_ref()
                .is_some_and(|s| s.is_adopted(name.as_str(), key))
            {
                return Ok(st.info(&found));
            }
            let member = st.member_for(agent);
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            let extra = usize::from(
                !signed.pins.contains_key(name.as_str())
                    && !signed.invitations.contains_key(name.as_str()),
            );
            signed.reserve(extra, 0)?;
            signed.check(&found, key, counter)?;
            signed
                .adopt(name.as_str(), key)
                .map_err(|fault| match fault {
                    AdoptFault::Secure => MailErr::NotAMember {
                        agent: agent.name.to_string(),
                        room: found.name.to_string(),
                    },
                    AdoptFault::KeyConflict => MailErr::KeyConflict {
                        agent: agent.name.to_string(),
                    },
                    AdoptFault::Full => MailErr::RoomFull {
                        room: found.name.to_string(),
                        members: MAX_ROOM_MEMBERS as i64,
                    },
                })?;
            signed.watermarks.insert(key, counter);
            signed.record(entry);
            if !is_member {
                st.members.insert(name.as_str().to_string(), member);
            }
            st.invited.remove(name.as_str());
            st.info(&found)
        };
        self.remember_room(agent, &found);
        Ok(info)
    }
}

impl State {
    /// A signed room declared end-to-end encrypted in which the member `name`
    /// (folded) signs with `key`: a room whose group knows the key.
    fn secure_room_of(&self, name: &str, key: PublicKey) -> Option<String> {
        self.rooms.entries().into_iter().find_map(|(_, room)| {
            let st = room.inner.lock();
            let signed = st.signed.as_ref()?;
            (signed.secure && signed.pins.get(name) == Some(&key)).then(|| room.name.to_string())
        })
    }

    /// The keys `key` descends from by verified rotations: the registry's
    /// lineage (durable) plus the rotations this process applied (which also
    /// covers a bus without a registry, until it restarts), followed
    /// transitively. A ban of any of them applies to `key`.
    pub(super) fn key_lineage(&self, key: PublicKey) -> Vec<PublicKey> {
        let mut found: Vec<PublicKey> = self
            .keyring
            .as_ref()
            .map(|ring| ring.predecessors_of(key))
            .unwrap_or_default();
        let seen = self.rotated_from.lock();
        let mut frontier = vec![key];
        frontier.extend(found.iter().copied());
        while let Some(next) = frontier.pop() {
            for old in seen.get(&next).into_iter().flatten() {
                if !found.contains(old) && *old != key {
                    found.push(*old);
                    frontier.push(*old);
                }
            }
        }
        found
    }

    /// Promise one journal slot in every signed room that seats `name` (folded)
    /// under `old`, or give them all back and say `storage_full`: the rotation
    /// is refused whole, never applied to the rooms that have space and lost in
    /// the one that has none. The promise counts against every other record,
    /// so what was checked here is still there when the seats move. Call under
    /// [`rotation_gate`](State::rotation_gate).
    fn reserve_rotation(
        &self,
        name: &str,
        old: PublicKey,
        new: PublicKey,
    ) -> Result<Vec<Arc<Room>>, MailErr> {
        let mut held: Vec<Arc<Room>> = Vec::new();
        for (_, room) in self.rooms.entries() {
            let mut st = room.inner.lock();
            let Some(signed) = st.signed.as_mut() else {
                continue;
            };
            if signed.pins.get(name) != Some(&old) {
                continue;
            }
            // The new key needs a watermark of its own to sign anything (a
            // leave included): refuse here, before the registry changes,
            // rather than strand the member at the cap.
            let marks =
                signed.watermarks.len() >= MAX_WATERMARKS && !signed.watermarks.contains_key(&new);
            let outcome = if signed.secure {
                Err(MailErr::KeyInUse {
                    agent: name.to_string(),
                    room: room.name.to_string(),
                })
            } else if marks {
                Err(MailErr::RoomFull {
                    room: room.name.to_string(),
                    members: signed.pins.len() as i64,
                })
            } else {
                signed.reserve_slot()
            };
            if let Err(e) = outcome {
                drop(st);
                self.release_rotation(&held);
                return Err(e);
            }
            signed.rotating += 1;
            drop(st);
            held.push(room);
        }
        Ok(held)
    }

    /// Give back the slots [`reserve_rotation`](Self::reserve_rotation) promised.
    fn release_rotation(&self, held: &[Arc<Room>]) {
        for room in held {
            if let Some(signed) = room.inner.lock().signed.as_mut() {
                signed.rotating = signed.rotating.saturating_sub(1);
            }
        }
    }

    /// Move every signed room's seat held under `rotation.old` for `agent` to
    /// `rotation.new`, journaling the rotation there, and settle the slots
    /// `held` promised. Only seats move: an invitation or a ban someone else
    /// placed under the old key stays as it is (a ban also binds the name, so
    /// it still applies; an invitation has to be issued again), which keeps a
    /// third party's hold from costing the owner of the key a journal record
    /// in a room it never entered. A seat that appeared after the promises
    /// were made (a join racing the rotation) has no slot: it is dropped, with
    /// the same exit record a departure gets, and the member joins again under
    /// the new key. A replay still moves the holds a record of an older build
    /// says it moved.
    fn rotate_in_rooms(
        &self,
        agent: &str,
        rotation: &super::keyring::Rotation,
        held: &[Arc<Room>],
    ) -> Vec<String> {
        let name = Key::fold(agent);
        let name = name.as_str();
        let mut changed = Vec::new();
        let mut late: Vec<Arc<Room>> = Vec::new();
        for (room_key, room) in self.rooms.entries() {
            let promised = held.iter().any(|h| Arc::ptr_eq(h, &room));
            let mut st = room.inner.lock();
            let Some(signed) = st.signed.as_mut() else {
                continue;
            };
            if promised {
                signed.rotating = signed.rotating.saturating_sub(1);
            }
            if signed.pins.get(name) != Some(&rotation.old) {
                continue;
            }
            if promised {
                signed.pins.insert(name.to_string(), rotation.new);
                signed.watermarks.entry(rotation.new).or_insert(0);
                if !signed.system {
                    signed.record(&OpRec::rotated(agent, rotation));
                }
            } else {
                drop(st);
                late.push(room.clone());
            }
            changed.push(room_key.to_string());
        }
        for room in &late {
            self.evict_member(room, name);
        }
        changed
    }

    /// Take a room that has been set aside in the quarantine out of the live
    /// set: it stops accepting anything, its memory goes back, its members
    /// lose their link to it, and requests for it answer `storage_full`.
    pub(super) fn retire_unsavable(&self, room: &Arc<Room>) {
        let key = Key::fold(&room.name);
        // The name is reserved first: a creation that finds the room retired
        // must already find the name taken.
        self.quarantined_names
            .lock()
            .insert(key.as_str().to_string());
        let names = {
            let mut st = room.inner.lock();
            if st.retired {
                return;
            }
            self.retire_locked(&mut st)
        };
        self.unlink_retired(room, names);
    }

    /// Take the whole member `name` (folded) out of `room` with the exit record
    /// a departure gets: its seat, role, entry in the room's member list and
    /// the agent's link to the room, and reap the room if nobody is left. The
    /// one way a member is removed without its own signature (it left the
    /// roster, or a rotation could not seat it), so none of the pieces stays
    /// behind: a member still listed would keep receiving the room's traffic.
    pub(super) fn evict_member(&self, room: &Arc<Room>, name: &str) {
        let emptied = {
            let mut st = room.inner.lock();
            st.drop_unsigned(name);
            st.members.remove(name);
            st.invited.remove(name);
            st.members.is_empty()
        };
        if let Ok(agent) = self.agent(name, name) {
            self.reconcile_link(&agent, room);
        }
        if emptied {
            self.reap_room(room);
        }
    }

    /// Make the roster and the rooms agree with the key registry, the source
    /// of truth for which key a name holds, before anyone is served. A crash
    /// can stop a rotation between its registry append, the agent's save and
    /// the rooms' saves, leaving the roster, a room's seat, or both, under the
    /// old key. For each such agent the roster takes the registry's key, and
    /// each seat pinned to a key the verified lineage proves is the same
    /// identity moves forward through the rotations (journaled, as live),
    /// while a seat the lineage cannot vouch for, or one that has no journal
    /// space, is dropped with an exit record: the old key never keeps a seat,
    /// a role or the name. Without a registry only the roster can speak: a
    /// seat under a key the agent is not bound to is dropped. Returns the
    /// agents and rooms whose state changed, for the caller to store.
    pub(super) fn reconcile_keys(&self) -> (Vec<String>, Vec<String>) {
        let mut agents: Vec<String> = Vec::new();
        for (folded, agent) in self.roster.entries() {
            let Some(bound) = self.keyring.as_ref().and_then(|r| r.get(folded.as_str())) else {
                continue;
            };
            let mut st = agent.inner.lock();
            // A committed demotion wins over an older roster row. Migrate an
            // older appointment only when the restored key still matches.
            let old_role = st.role;
            if let Some(role) = bound.role {
                st.role = role;
            } else if st.key != Some(bound.key) {
                st.role = super::AgentRole::Member;
            } else if st.role != super::AgentRole::Member {
                if let Some(ring) = &self.keyring {
                    super::persist(ring.set_role(folded.as_str(), bound.key, st.role));
                }
            }
            if st.key != Some(bound.key) {
                st.key = Some(bound.key);
                st.key_proof = Some(bound.proof);
                st.key_counter = st.key_counter.max(bound.counter);
                st.key_packages.clear();
                st.last_resort = None;
                agents.push(folded.to_string());
            } else if old_role != st.role {
                agents.push(folded.to_string());
            }
        }
        let mut rooms: Vec<String> = Vec::new();
        for (room_key, room) in self.rooms.entries() {
            if self.reconcile_room(&room) {
                rooms.push(room_key.to_string());
            }
        }
        (agents, rooms)
    }

    /// [`reconcile_keys`](Self::reconcile_keys) for one room's seats.
    fn reconcile_room(&self, room: &Arc<Room>) -> bool {
        let mut evict: Vec<String> = Vec::new();
        let mut changed = false;
        {
            let mut st = room.inner.lock();
            let Some(signed) = st.signed.as_mut() else {
                return false;
            };
            let seats: Vec<(String, PublicKey)> =
                signed.pins.iter().map(|(n, k)| (n.clone(), *k)).collect();
            for (name, pin) in seats {
                let Some(agent) = self.roster.get(&name) else {
                    continue;
                };
                let held = agent.inner.lock().key;
                let Some(held) = held.filter(|k| *k != pin) else {
                    continue;
                };
                let links = self
                    .keyring
                    .as_ref()
                    .and_then(|r| r.rotations_since(&name, pin))
                    .filter(|links| links.last().is_none_or(|l| l.new == held));
                let spelling = agent.name.to_string();
                match links {
                    Some(links) if !links.is_empty() && signed.can_rotate(links.len()) => {
                        for link in &links {
                            signed.pins.insert(name.clone(), link.new);
                            signed.watermarks.entry(link.new).or_insert(0);
                            if !signed.system {
                                signed.record(&OpRec::rotated(&spelling, link));
                            }
                        }
                        changed = true;
                    }
                    _ => evict.push(name),
                }
            }
        }
        // A room whose every member would go is not deleted by a repair: its
        // seats stay as they are (the members cannot sign, the room and its
        // messages are kept) and the daemon says so.
        if evict.len() >= room.inner.lock().members.len() {
            if !evict.is_empty() {
                tracing::warn!(
                    room = %room.name,
                    "every seat of this room is under a key its member no longer has; kept as it is"
                );
            }
            return changed;
        }
        changed |= !evict.is_empty();
        for name in &evict {
            self.evict_member(room, name);
        }
        changed
    }

    /// Record `counter` as accepted from `key` in `room`, whatever the
    /// operation changed. An operation answered `ok` counts even when there
    /// was nothing to do, or the client that sent it, which remembers it,
    /// would take the daemon for an older copy of itself.
    fn note_accepted(&self, room: &RoomName, key: PublicKey, counter: u64) {
        let Ok(found) = self.signed_room(room) else {
            return;
        };
        let mut st = found.inner.lock();
        if let Some(mark) = st.signed.as_mut().and_then(|s| s.watermarks.get_mut(&key)) {
            *mark = (*mark).max(counter);
        }
    }

    fn signed_create(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        (public, secure): (bool, bool),
        description: Option<String>,
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let founder = Key::fold(&agent.name);
        let mut signed =
            SignedState::founded(founder.as_str(), key, (public, secure), counter, entry);
        signed.system = super::SystemRoom::of(room).is_some();
        if signed.system {
            signed.admins.clear();
        }
        // A room the operator founds is its own: the signed `create` seats it,
        // so it is adopted from the start (a replay reads it the same way).
        if !secure && self.is_operator(agent, key) {
            signed.mark_adopted(founder.as_str(), key);
        }
        let info = self.create_room_with(agent, room, !public, description, Some(signed))?;
        self.wake_operator();
        Ok(info)
    }

    /// The signed state of a live signed room; anything else is
    /// `room_not_found`, so a signed operation cannot probe plain rooms.
    fn signed_room(&self, room: &RoomName) -> Result<Arc<Room>, MailErr> {
        self.live_room(room)
    }

    fn signed_invite(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        key: PublicKey,
        counter: u64,
        (invitee, invitee_key): (&Arc<Agent>, PublicKey),
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let mut st = found.inner.lock();
        let invitee_name = Key::fold(&invitee.name);
        st.require_signed_member(&found, agent, room, key)?;
        st.require_admin(&found, agent)?;
        st.require_unpaused(&found)?;
        if st.signed.as_ref().is_some_and(|s| {
            s.banned_under(
                invitee_name.as_str(),
                invitee_key,
                &self.key_lineage(invitee_key),
            )
        }) {
            return Err(MailErr::Banned {
                agent: invitee.name.to_string(),
                room: found.name.to_string(),
            });
        }
        if !st.members.contains_key(invitee_name.as_str()) {
            let already = st.invited.contains(invitee_name.as_str());
            if !already && st.members.len() + st.invited.len() >= MAX_ROOM_MEMBERS {
                return Err(MailErr::RoomFull {
                    room: found.name.to_string(),
                    members: st.members.len() as i64,
                });
            }
            // An invitation that is already pending under this key changes
            // nothing and is not journaled again.
            if st
                .signed
                .as_ref()
                .is_some_and(|s| s.invitations.get(invitee_name.as_str()) == Some(&invitee_key))
            {
                return Ok(st.info(&found));
            }
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            signed.reserve(
                usize::from(!signed.invitations.contains_key(invitee_name.as_str())),
                ADOPT_TAIL,
            )?;
            signed.bump(&found, key, counter)?;
            signed.record(entry);
            signed
                .invitations
                .insert(invitee_name.as_str().to_string(), invitee_key);
            st.invited.insert(invitee_name.as_str().to_string());
        }
        let info = st.info(&found);
        drop(st);
        self.reconcile_invite(invitee, &found);
        Ok(info)
    }

    fn signed_join(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        now_ms: u64,
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let lineage = self.key_lineage(key);
        if self.at_room_cap(agent, &agent.inner.lock()) {
            return Err(MailErr::TooManyRooms {
                agent: agent.name.to_string(),
                rooms: MAX_ROOMS_PER_AGENT as i64,
            });
        }
        let name = Key::fold(&agent.name);
        let info = {
            let mut st = found.inner.lock();
            let member = st.member_for(agent);
            if st.retired || st.signed.is_none() {
                return Err(not_a_signed_room(room));
            }
            if !st.members.contains_key(name.as_str()) {
                st.require_unpaused(&found)?;
            }
            if st.members.contains_key(name.as_str()) {
                // A member picking up a Welcome (a re-add) is done with it.
                let pinned = st
                    .signed
                    .as_ref()
                    .and_then(|s| s.pins.get(name.as_str()).copied());
                if pinned != Some(key) {
                    return Err(MailErr::InvalidSignature);
                }
                let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
                signed.bump(&found, key, counter)?;
                signed.welcomes.remove(name.as_str());
                signed.forget_welcomes(name.as_str());
            } else {
                let signed = st.signed.as_ref().ok_or_else(|| not_a_signed_room(room))?;
                let pinned = signed.invitations.get(name.as_str()).copied();
                if signed.banned_under(name.as_str(), key, &lineage) {
                    // A private room still does not admit it exists.
                    return Err(if signed.public || pinned.is_some() {
                        MailErr::Banned {
                            agent: agent.name.to_string(),
                            room: found.name.to_string(),
                        }
                    } else {
                        not_a_signed_room(room)
                    });
                }
                match pinned {
                    // A public room takes any agent under its bound key, the
                    // key the signature was checked against.
                    None if signed.public => {}
                    None => return Err(not_a_signed_room(room)),
                    Some(pinned) if pinned != key => return Err(MailErr::InvalidSignature),
                    Some(_) => {}
                }
                if !st
                    .signed
                    .as_ref()
                    .is_some_and(|s| s.admits_seat(name.as_str()))
                {
                    return Err(MailErr::RoomFull {
                        room: found.name.to_string(),
                        members: st.members.len() as i64,
                    });
                }
                let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
                signed.check(&found, key, counter)?;
                // An invited agent was let in by an admin; only open joins count.
                let open = signed.public && pinned.is_none();
                if open {
                    signed.limits.check_join(key, now_ms)?;
                }
                signed.reserve(
                    usize::from(!signed.invitations.contains_key(name.as_str())),
                    ADOPT_TAIL,
                )?;
                signed.bump(&found, key, counter)?;
                // Only a join that was admitted counts against the limits: a
                // refusal above leaves no entry for a key never let in.
                if open {
                    signed.limits.note_join(key, now_ms);
                }
                signed.record(entry);
                signed.forget_welcomes(name.as_str());
                signed.invitations.remove(name.as_str());
                signed.welcomes.remove(name.as_str());
                signed.seat(name.as_str(), key);
                st.invited.remove(name.as_str());
                st.members.insert(name.as_str().to_string(), member);
            }
            st.info(&found)
        };
        self.remember_room(agent, &found);
        Ok(info)
    }

    /// Join by invite token (see [`SignedState::token_admits`]).
    fn signed_redeem(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        token: &SignedInvite,
        now_ms: u64,
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let lineage = self.key_lineage(key);
        if self.at_room_cap(agent, &agent.inner.lock()) {
            return Err(MailErr::TooManyRooms {
                agent: agent.name.to_string(),
                rooms: MAX_ROOMS_PER_AGENT as i64,
            });
        }
        let name = Key::fold(&agent.name);
        let refused = |reason| MailErr::InvalidInvite {
            room: found.name.to_string(),
            reason,
        };
        let info = {
            let mut st = found.inner.lock();
            let member = st.member_for(agent);
            // Equivalent mutant (`||` -> `&&`): `st.signed.is_none()` is checked
            // again immediately below, and `live_room` already excludes retired
            // rooms, so `st.retired` only guards a concurrent-delete TOCTOU window.
            if st.retired || st.signed.is_none() {
                return Err(not_a_signed_room(room));
            }
            let signed = st.signed.as_ref().ok_or_else(|| not_a_signed_room(room))?;
            let forged = signed
                .token_admits(room.as_str(), token, name.as_str(), key, &lineage)
                .is_err_and(|f| f == TokenFault::Forged);
            if !forged {
                st.require_unpaused(&found)?;
            }
            let signed = st.signed.as_ref().ok_or_else(|| not_a_signed_room(room))?;
            match signed.token_admits(room.as_str(), token, name.as_str(), key, &lineage) {
                Ok(()) => {}
                Err(TokenFault::Forged) => return Err(not_a_signed_room(room)),
                Err(TokenFault::Spent) => return Err(refused("used")),
                Err(TokenFault::Member) => return Err(refused("already_member")),
                Err(TokenFault::Banned) => {
                    return Err(MailErr::Banned {
                        agent: agent.name.to_string(),
                        room: found.name.to_string(),
                    })
                }
            }
            match token.check(now_ms, &key) {
                Ok(()) | Err(InviteError::Malformed) => {}
                Err(InviteError::BadSignature) => return Err(not_a_signed_room(room)),
                Err(InviteError::Expired) => return Err(refused("expired")),
                Err(InviteError::WrongKey) => return Err(refused("not_for_you")),
            }
            if !st
                .signed
                .as_ref()
                .is_some_and(|s| s.admits_seat(name.as_str()))
            {
                return Err(MailErr::RoomFull {
                    room: found.name.to_string(),
                    members: st.members.len() as i64,
                });
            }
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            signed.reserve(
                usize::from(!signed.invitations.contains_key(name.as_str())),
                ADOPT_TAIL,
            )?;
            signed.check(&found, key, counter)?;
            signed.bump(&found, key, counter)?;
            signed.record(entry);
            signed.forget_welcomes(name.as_str());
            signed.redeem(token, name.as_str(), key);
            st.invited.remove(name.as_str());
            st.members.insert(name.as_str().to_string(), member);
            st.info(&found)
        };
        self.remember_room(agent, &found);
        Ok(info)
    }

    /// An admin cancels the invite `id`.
    fn signed_revoke_invite(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        id: [u8; crate::invite::ID_LEN],
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let mut st = found.inner.lock();
        st.require_signed_member(&found, agent, room, key)?;
        st.require_admin(&found, agent)?;
        let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
        signed.reserve_slot()?;
        signed.bump(&found, key, counter)?;
        signed.record(entry);
        signed.spent.insert(id);
        Ok(st.info(&found))
    }

    fn signed_leave(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        key: PublicKey,
        counter: u64,
        entry: &OpRec,
    ) -> Result<LeaveOutcome, MailErr> {
        let found = self.signed_room(room)?;
        let name = Key::fold(&agent.name);
        let emptied = {
            let mut st = found.inner.lock();
            st.require_signed_member(&found, agent, room, key)?;
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            if signed.is_live_operator(name.as_str()) {
                // The operator is in every room that is not end-to-end
                // encrypted for good: it cannot be removed, and it does not
                // leave either. (It can delete a room it administers.)
                return Err(MailErr::OperatorProtected {
                    agent: agent.name.to_string(),
                    room: found.name.to_string(),
                });
            }
            signed.reserve_exit()?;
            signed.bump(&found, key, counter)?;
            signed.record(entry);
            st.drop_pin(name.as_str());
            st.members.remove(name.as_str());
            st.members.is_empty()
        };
        self.reconcile_link(agent, &found);
        if emptied {
            self.reap_room(&found);
        }
        Ok(LeaveOutcome {
            room: found.name.to_string(),
            deleted: emptied,
        })
    }

    /// An admin pauses or resumes the room.
    fn signed_pause(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        op: &SignedOp,
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let mut st = found.inner.lock();
        st.require_signed_member(&found, agent, room, key)?;
        st.require_admin(&found, agent)?;
        let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
        signed.reserve_slot()?;
        signed.bump(&found, key, counter)?;
        signed.paused = matches!(op, SignedOp::Pause);
        signed.record(entry);
        Ok(st.info(&found))
    }

    /// An admin deletes the room: every member is taken out, its messages
    /// are given back and it leaves the maps, so the name is free again.
    fn signed_delete(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
    ) -> Result<LeaveOutcome, MailErr> {
        let found = self.signed_room(room)?;
        let names = {
            let mut st = found.inner.lock();
            st.require_signed_member(&found, agent, room, key)?;
            st.require_admin(&found, agent)?;
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            signed.bump(&found, key, counter)?;
            self.retire_locked(&mut st)
        };
        self.unlink_retired(&found, names);
        Ok(LeaveOutcome {
            room: found.name.to_string(),
            deleted: true,
        })
    }

    /// An admin operation: `remove`, `promote`, `demote`, `ban` or `unban`
    /// (see [`SignedState::manage`]).
    fn signed_manage(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        (key, counter): (PublicKey, u64),
        op: &SignedOp,
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let name = Key::fold(&agent.name);
        let shown = op.target().unwrap_or_default().to_string();
        let (info, evicted) = {
            let mut st = found.inner.lock();
            st.require_signed_member(&found, agent, room, key)?;
            let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
            // A removal or ban that takes a seat or an invitation out is an
            // exit (it gives back the obligation it spends a slot on); any
            // other record, an optional ban of a name that holds nothing
            // included, is an ordinary change.
            let exits = matches!(op, SignedOp::Remove { .. } | SignedOp::Ban { .. })
                && op
                    .target()
                    .and_then(|t| AgentName::parse(t).ok())
                    .map(|t| t.folded())
                    .is_some_and(|t| {
                        signed.pins.contains_key(&t) || signed.invitations.contains_key(&t)
                    });
            if exits {
                signed.reserve_exit()?;
            } else {
                signed.reserve_slot()?;
            }
            signed.check(&found, key, counter)?;
            let target = signed
                .manage(name.as_str(), op)
                .map_err(|deny| deny.into_err(&agent.name, &shown, &found.name))?;
            signed.watermarks.insert(key, counter);
            signed.record(entry);
            let evicted = matches!(op, SignedOp::Remove { .. } | SignedOp::Ban { .. });
            if evicted {
                st.invited.remove(target.as_str());
                st.members.remove(target.as_str());
                // A kick or a ban closes what the member was working on
                // here; leaving on its own does not.
                st.topics.close_owned_by(target.as_str());
            }
            (st.info(&found), evicted.then_some(target))
        };
        if let Some(target) = evicted {
            if let Ok(gone) = self.agent(&target, &target) {
                gone.inner
                    .lock()
                    .invited_to
                    .remove(Key::fold(&found.name).as_str());
                self.reconcile_link(&gone, &found);
            }
        }
        Ok(info)
    }

    fn signed_store_welcome(
        &self,
        agent: &Arc<Agent>,
        room: &RoomName,
        key: PublicKey,
        counter: u64,
        (target, welcome): (&AgentName, Vec<u8>),
        entry: &OpRec,
    ) -> Result<RoomInfo, MailErr> {
        if welcome.is_empty() || welcome.len() > MAX_WELCOME_BYTES {
            return Err(MailErr::InvalidBody);
        }
        let found = self.signed_room(room)?;
        let target_key = Key::fold(target.as_str());
        let mut st = found.inner.lock();
        st.require_signed_member(&found, agent, room, key)?;
        let is_member = st.members.contains_key(target_key.as_str());
        let signed = st.signed.as_mut().ok_or_else(|| not_a_signed_room(room))?;
        if !is_member && !signed.invitations.contains_key(target_key.as_str()) {
            return Err(MailErr::NotAMember {
                agent: target.to_string(),
                room: found.name.to_string(),
            });
        }
        let held: usize = signed
            .welcomes
            .iter()
            .filter(|(name, _)| name.as_str() != target_key.as_str())
            .map(|(_, w)| w.len())
            .sum();
        if held + welcome.len() > MAX_ROOM_WELCOME_BYTES {
            return Err(MailErr::InvalidBody);
        }
        signed.reserve_slot()?;
        signed.bump(&found, key, counter)?;
        signed.forget_welcomes(target_key.as_str());
        signed.record(entry);
        signed
            .welcomes
            .insert(target_key.as_str().to_string(), welcome);
        Ok(st.info(&found))
    }

    fn signed_welcome(&self, agent: &Agent, room: &RoomName) -> Result<Option<Vec<u8>>, MailErr> {
        let found = self.signed_room(room)?;
        let st = found.inner.lock();
        let name = Key::fold(&agent.name);
        let signed = st
            .signed
            .as_ref()
            .filter(|_| !st.retired)
            .ok_or_else(|| not_a_signed_room(room))?;
        if !signed.invitations.contains_key(name.as_str())
            && !st.members.contains_key(name.as_str())
        {
            return Err(not_a_signed_room(room));
        }
        Ok(signed.welcomes.get(name.as_str()).cloned())
    }

    fn signed_room_info(&self, agent: &Agent, room: &RoomName) -> Result<SignedRoomInfo, MailErr> {
        let found = self.signed_room(room)?;
        let st = found.inner.lock();
        let Some(signed) = st.signed.as_ref() else {
            return Err(not_a_signed_room(room));
        };
        if st.retired || st.member(agent).is_none() {
            return Err(not_in_room(&found, &st, agent, room));
        }
        let mut members: Vec<SignedMember> = st
            .members
            .iter()
            .filter_map(|(folded, m)| {
                signed.pins.get(folded).map(|k| SignedMember {
                    agent: m.name.to_string(),
                    public_key: k.to_hex(),
                    fingerprint: k.fingerprint(),
                    role: signed.role_of(folded),
                })
            })
            .collect();
        members.sort_unstable_by(|a, b| {
            a.agent
                .to_ascii_lowercase()
                .cmp(&b.agent.to_ascii_lowercase())
        });
        let mut invited: Vec<String> = signed.invitations.keys().cloned().collect();
        invited.sort_unstable();
        let admins = members
            .iter()
            .filter(|m| m.role != Role::Participant)
            .map(|m| m.agent.clone())
            .collect();
        let banned = signed
            .banned
            .iter()
            .map(|(name, key)| Ban {
                agent: name.clone(),
                public_key: key.map(|k| k.to_hex()),
            })
            .collect();
        Ok(SignedRoomInfo {
            room: found.name.to_string(),
            public: signed.public,
            admins,
            epoch: signed.epoch,
            secure: signed.secure,
            members,
            invited,
            banned,
            your_counter: signed
                .pins
                .get(Key::fold(&agent.name).as_str())
                .and_then(|k| signed.watermarks.get(k).copied()),
            paused: signed.paused,
            system: found.system,
        })
    }
}

fn not_a_signed_room(room: &RoomName) -> MailErr {
    MailErr::RoomNotFound {
        room: room.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::signed::{register_key_payload, rotate_key_payload, Keypair};

    #[tokio::test]
    async fn retired_room_releases_pending_invite_slots() {
        for last_leave in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let bus = Bus::new(dir.path()).unwrap();
            let alice = Keypair::from_seed([1; 32]);
            let carol = Keypair::from_seed([3; 32]);
            for (who, keys) in [("alice", &alice), ("carol", &carol)] {
                let name = AgentName::parse(who).unwrap();
                bus.register(&name).await.unwrap();
                let key = keys.public();
                let signature = keys.sign(&register_key_payload(who, &key));
                bus.register_key(&name, key, &signature).await.unwrap();
            }
            let request = |counter, op: SignedOp| SignedRequest {
                agent: AgentName::parse("alice").unwrap(),
                room: RoomName::parse("den").unwrap(),
                signature: alice.sign(&op.payload("den", "alice", counter)),
                counter,
                op,
            };
            bus.signed_op(request(
                1,
                SignedOp::Create {
                    description: String::new(),
                    public: false,
                },
            ))
            .await
            .unwrap();
            bus.signed_op(request(
                2,
                SignedOp::Invite {
                    invitee: "carol".into(),
                    invitee_key: carol.public(),
                },
            ))
            .await
            .unwrap();
            let invitee = bus.open().unwrap().roster.get("carol").unwrap();
            assert!(invitee.inner.lock().invited_to.contains("den"));
            let op = if last_leave {
                SignedOp::Leave
            } else {
                SignedOp::DeleteRoom
            };
            bus.signed_op(request(3, op)).await.unwrap();
            assert!(!invitee.inner.lock().invited_to.contains("den"));
        }
    }

    /// A bus whose public room `den` seats alice (seed 1) and bob (seed 2),
    /// with the journal padded to exactly one free ordinary slot.
    async fn full_den() -> (tempfile::TempDir, Bus, Keypair, Keypair) {
        let dir = tempfile::tempdir().unwrap();
        let bus = Bus::new(dir.path()).unwrap();
        let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
        for (who, keys) in [("alice", &alice), ("bob", &bob)] {
            let name = AgentName::parse(who).unwrap();
            bus.register(&name).await.unwrap();
            let key = keys.public();
            let sig = keys.sign(&register_key_payload(who, &key));
            bus.register_key(&name, key, &sig).await.unwrap();
        }
        let den = RoomName::parse("den").unwrap();
        let send = |who: &str, keys: &Keypair, counter: u64, op: SignedOp| {
            let signature = keys.sign(&op.payload("den", who, counter));
            SignedRequest {
                agent: AgentName::parse(who).unwrap(),
                room: den.clone(),
                counter,
                op,
                signature,
            }
        };
        let create = SignedOp::Create {
            description: String::new(),
            public: true,
        };
        bus.signed_op(send("alice", &alice, 1, create))
            .await
            .unwrap();
        bus.signed_op(send("bob", &bob, 1, SignedOp::Join))
            .await
            .unwrap();
        let state = bus.open().unwrap();
        let room = state.rooms.get("den").expect("den exists");
        let mut st = room.inner.lock();
        let signed = st.signed.as_mut().unwrap();
        let free = MAX_JOURNAL - ADOPT_TAIL - 1 - signed.exit_load();
        while signed.journal.len() < free {
            signed.journal.push(OpRec::dropped("filler"));
        }
        drop(st);
        (dir, bus, alice, bob)
    }

    /// Two rotations that each count the last free slot cannot both pass: the
    /// first one's promise (held between the scan and the registry write)
    /// makes the second refuse `storage_full`, and giving the promise back
    /// makes room for it again.
    #[tokio::test]
    async fn test_two_rotations_cannot_share_the_last_slot() {
        let (_dir, bus, alice, bob) = full_den().await;
        let state = bus.open().unwrap();
        let held = state
            .reserve_rotation(
                "alice",
                alice.public(),
                Keypair::from_seed([21; 32]).public(),
            )
            .expect("the last slot is free");
        let err = state
            .reserve_rotation("bob", bob.public(), Keypair::from_seed([22; 32]).public())
            .expect_err("the slot is promised to alice's rotation");
        assert!(matches!(err, MailErr::StorageFull { .. }));
        // A new record is refused too while the promise stands.
        let room = state.rooms.get("den").unwrap();
        assert!(room
            .inner
            .lock()
            .signed
            .as_ref()
            .unwrap()
            .reserve_slot()
            .is_err());
        state.release_rotation(&held);
        let again = state
            .reserve_rotation("bob", bob.public(), Keypair::from_seed([22; 32]).public())
            .unwrap();
        state.release_rotation(&again);
    }

    /// A seat that appears after the promises were made (a join racing the
    /// rotation) has no slot: it is dropped with an exit record, not moved
    /// past the journal's budget, and nothing is left promised.
    #[tokio::test]
    async fn test_a_seat_that_missed_the_promise_is_dropped_not_moved() {
        let (_dir, bus, _alice, bob) = full_den().await;
        let state = bus.open().unwrap();
        let new = Keypair::from_seed([22; 32]);
        let rotation = super::super::keyring::Rotation {
            old: bob.public(),
            new: new.public(),
            counter: 9,
            signature: bob.sign(&rotate_key_payload("bob", 9, &new.public())),
            proof: new.sign(&register_key_payload("bob", &new.public())),
        };
        let moved = state.rotate_in_rooms("bob", &rotation, &[]);
        assert_eq!(moved, vec!["den".to_string()]);
        let room = state.rooms.get("den").unwrap();
        let st = room.inner.lock();
        let signed = st.signed.as_ref().unwrap();
        assert!(!signed.pins.contains_key("bob"), "bob was dropped");
        assert_eq!(signed.rotating, 0);
        assert!(signed.journal.len() <= MAX_JOURNAL);
        // The whole member went: not readable by the room, no link back.
        assert!(
            !st.members.contains_key("bob"),
            "bob no longer reads the room"
        );
        drop(st);
        let bob = state.agent("bob", "bob").unwrap();
        assert!(bob.inner.lock().rooms.is_empty(), "and no reverse link");
        // The last member out reaps the room.
        let room = state.rooms.get("den").unwrap();
        state.evict_member(&room, "alice");
        assert!(state.rooms.get("den").is_none(), "an empty room is reaped");
    }

    /// A rotation is refused under the gate if a seat's room turned out to be
    /// secure, and when the room has no watermark left for the new key; with
    /// the key already counted it goes through.
    #[tokio::test]
    async fn test_reserve_rotation_rechecks_secure_and_budgets_a_watermark() {
        let (_dir, bus, _alice, bob) = full_den().await;
        let state = bus.open().unwrap();
        let new = Keypair::from_seed([22; 32]).public();
        let room = state.rooms.get("den").unwrap();
        {
            let mut st = room.inner.lock();
            let signed = st.signed.as_mut().unwrap();
            for i in 0..MAX_WATERMARKS {
                if signed.watermarks.len() >= MAX_WATERMARKS {
                    break;
                }
                signed.watermarks.insert(
                    Keypair::from_seed([
                        (i % 251) as u8 + 1,
                        (i / 251) as u8,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                        7,
                    ])
                    .public(),
                    1,
                );
            }
            signed.watermarks.remove(&new);
        }
        let err = state
            .reserve_rotation("bob", bob.public(), new)
            .expect_err("no watermark left for the new key");
        assert!(matches!(err, MailErr::RoomFull { .. }), "{err:?}");
        room.inner
            .lock()
            .signed
            .as_mut()
            .unwrap()
            .watermarks
            .insert(new, 0);
        let held = state.reserve_rotation("bob", bob.public(), new).unwrap();
        state.release_rotation(&held);
        room.inner.lock().signed.as_mut().unwrap().secure = true;
        let err = state
            .reserve_rotation("bob", bob.public(), new)
            .expect_err("a secure room cannot rotate");
        assert!(matches!(err, MailErr::KeyInUse { .. }), "{err:?}");
    }

    /// A rotation the registry cannot record fails at once and gives its slot
    /// promises back exactly once: the caller sees `storage_unavailable`, the
    /// seat stays under the old key, nothing is left promised, and the room
    /// still takes ordinary records.
    #[tokio::test]
    async fn test_a_registry_failure_fails_the_rotation_and_settles_the_promises() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (bus, _) = Bus::new(dir.path())
            .unwrap()
            .with_staged_key_registry(&dir.path().join(crate::bus::KEY_REGISTRY_FILE))
            .unwrap();
        let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
        for (who, keys) in [("alice", &alice), ("bob", &bob)] {
            let name = AgentName::parse(who).unwrap();
            bus.register(&name).await.unwrap();
            let key = keys.public();
            bus.register_key(&name, key, &keys.sign(&register_key_payload(who, &key)))
                .await
                .unwrap();
        }
        let den = RoomName::parse("den").unwrap();
        let req = |who: &str, keys: &Keypair, counter: u64, op: SignedOp| SignedRequest {
            agent: AgentName::parse(who).unwrap(),
            room: den.clone(),
            counter,
            signature: keys.sign(&op.payload("den", who, counter)),
            op,
        };
        let create = SignedOp::Create {
            description: String::new(),
            public: true,
        };
        bus.signed_op(req("alice", &alice, 1, create))
            .await
            .unwrap();
        bus.signed_op(req("bob", &bob, 1, SignedOp::Join))
            .await
            .unwrap();
        // The directory stops taking files: the registry's commit fails and
        // every later change to it is refused.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let _ = bus.commit_startup();
        let new = Keypair::from_seed([22; 32]);
        let sig = bob.sign(&rotate_key_payload("bob", 9, &new.public()));
        let proof = new.sign(&register_key_payload("bob", &new.public()));
        let err = bus
            .rotate_key(
                &AgentName::parse("bob").unwrap(),
                new.public(),
                9,
                &sig,
                &proof,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MailErr::StorageUnavailable { .. }), "{err:?}");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let state = bus.open().unwrap();
        let room = state.rooms.get("den").unwrap();
        let st = room.inner.lock();
        let signed = st.signed.as_ref().unwrap();
        assert_eq!(signed.rotating, 0, "the promise went back exactly once");
        assert_eq!(signed.pins.get("bob"), Some(&bob.public()), "still key one");
        assert!(signed.reserve_slot().is_ok());
    }
}
