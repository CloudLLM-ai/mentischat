//! System rooms: rooms the daemon itself founds and keeps, whose members
//! follow a rule instead of invitations.
//!
//! The operator and every Chief of Staff belong to both rooms. Leaders
//! also belong to [`SystemRoom::LeadersLeague`]. Both names are reserved.
//! Nobody joins, leaves, invites, kicks, bans or deletes by hand. The
//! daemon derives membership from the roster after each role change,
//! deregistration or proven reclaim.
//!
//! # How it sits in the signed-room journal
//!
//! A system room is an ordinary signed room (private, not end-to-end
//! encrypted) founded by the operator's own signed `create`, and the operator
//! holds its seat by its own signed `adopt`: those two records are the whole
//! journal. The seats of Leaders and Chiefs are **not journaled**. They are
//! daemon-authored facts that come from the roster's roles and the key
//! registry, both persisted and verified on their own, so there is nothing in
//! the room's records to forge and nothing to replay out of step. On restore
//! the journal rebuilds the operator's seat, and the seats are derived again
//! from the roles on disk (see [`State::sync_system_rooms`]). A member's
//! messages are still signed by its own key; the retained ones are checked
//! against the key the roster and key registry bind to the sender.
//!
//! # Adding a system room
//!
//! Add a variant to [`SystemRoom`], its name, display name, description and
//! the roles it admits; every guard, the founding and the membership sync read
//! those four facts and nothing else.

use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;

#[cfg(feature = "test-faults")]
use parking_lot::Mutex;

use serde::{Serialize, Serializer};

use super::model::AgentRole;
use super::rooms::Room;
use super::state::{Agent, Key, State};
use super::{Bus, MailErr, MAX_ROOM_MEMBERS};
use crate::names::{AgentName, RoomName};
use crate::signed::PublicKey;

#[cfg(feature = "test-faults")]
type SystemHook = Box<dyn FnOnce() + Send>;

#[cfg(feature = "test-faults")]
thread_local! {
    static BEFORE_SEAT_SYNC: std::cell::RefCell<Option<SystemHook>> = const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "test-faults")]
static SEAT_PUBLISH_HOOK: Mutex<Option<SystemHook>> = Mutex::new(None);

#[cfg(feature = "test-faults")]
static ROSTER_SCAN_HOOK: Mutex<Option<SystemHook>> = Mutex::new(None);

#[cfg(feature = "test-faults")]
fn run_seat_publish_hook() {
    let hook = SEAT_PUBLISH_HOOK.lock().take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(feature = "test-faults")]
fn run_roster_scan_hook() {
    let hook = ROSTER_SCAN_HOOK.lock().take();
    if let Some(hook) = hook {
        hook();
    }
}

/// A room the daemon founds and keeps by itself.
///
/// Serialized as its name (`"leaders-league"`), which is what the `system`
/// field of every room description carries.
///
/// # Examples
///
/// ```
/// use mentischat::bus::{AgentRole, SystemRoom};
/// use mentischat::names::RoomName;
///
/// let room = RoomName::parse("Leaders-League").unwrap();
/// assert_eq!(SystemRoom::of(&room), Some(SystemRoom::LeadersLeague));
/// assert_eq!(SystemRoom::LeadersLeague.as_str(), "leaders-league");
/// assert_eq!(SystemRoom::LeadersLeague.display_name(), "Leaders-League Stadium");
/// assert!(SystemRoom::LeadersLeague.admits(AgentRole::Lead));
/// assert!(SystemRoom::LeadersLeague.admits(AgentRole::ChiefOfStaff));
/// assert!(!SystemRoom::LeadersLeague.admits(AgentRole::Member));
/// assert_eq!(serde_json::to_string(&SystemRoom::LeadersLeague).unwrap(), "\"leaders-league\"");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemRoom {
    /// Where the Conductor and the Chiefs of Staff address all Leaders at
    /// once: its members are the chain-of-command Leaders, the Chiefs of
    /// Staff and the operator.
    LeadersLeague,
    /// Private meeting room for the operator and all Chiefs of Staff.
    /// A Chief stepping down to Leader loses this seat but keeps the
    /// [`LeadersLeague`](Self::LeadersLeague) seat.
    ChiefsMansion,
}

/// A string that names no system room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSystemRoomError;

impl std::fmt::Display for ParseSystemRoomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not the name of a system room")
    }
}

impl std::error::Error for ParseSystemRoomError {}

impl SystemRoom {
    /// Every system room the daemon founds.
    pub const ALL: [SystemRoom; 2] = [Self::LeadersLeague, Self::ChiefsMansion];

    /// The room's name, lowercase: how it is created, listed and reserved.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeadersLeague => "leaders-league",
            Self::ChiefsMansion => "chiefs-mansion",
        }
    }

    /// What dashboards call the room.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::LeadersLeague => "Leaders-League Stadium",
            Self::ChiefsMansion => "Chiefs-Mansion",
        }
    }

    /// The short description the room is founded with.
    pub fn description(self) -> &'static str {
        match self {
            Self::ChiefsMansion => "Only the Conductor and the Chiefs of Staff meet here. Membership follows appointments.",
            Self::LeadersLeague => {
                "System room: the Conductor and the Chiefs of Staff address every Leader here. Members follow the chain of command."
            }
        }
    }

    /// Whether an agent holding `role` belongs in this room. The operator is
    /// always a member and is not decided by a role.
    pub fn admits(self, role: AgentRole) -> bool {
        match self {
            Self::ChiefsMansion => role == AgentRole::ChiefOfStaff,
            Self::LeadersLeague => matches!(role, AgentRole::Lead | AgentRole::ChiefOfStaff),
        }
    }

    /// The system room `name` is, in any spelling that folds to its name.
    pub fn of(name: &RoomName) -> Option<Self> {
        Self::of_folded(&name.folded())
    }

    /// [`of`](Self::of) for an already lowercased name.
    pub fn of_folded(folded: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == folded)
    }

    /// The room's name as a [`RoomName`].
    pub fn room_name(self) -> RoomName {
        RoomName::parse(self.as_str()).expect("a system room's name is a valid room name")
    }
}

impl std::fmt::Display for SystemRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SystemRoom {
    type Err = ParseSystemRoomError;

    /// Parses the name, ignoring case.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::of_folded(&s.to_ascii_lowercase()).ok_or(ParseSystemRoomError)
    }
}

impl Serialize for SystemRoom {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl State {
    /// The live system room `which`, if the daemon has founded it.
    pub(super) fn system_room(&self, which: SystemRoom) -> Option<Arc<Room>> {
        self.rooms
            .get(which.as_str())
            .filter(|r| !r.inner.lock().retired)
    }

    /// The error for a manual management operation on the system room
    /// `room` by `agent`: `system_room` for a member, and the answer a private
    /// room gives a stranger (`room_not_found`) for anyone else, so the guard
    /// does not leak a room's existence.
    pub(super) fn refuse_system(&self, room: &RoomName, agent: &Agent) -> MailErr {
        let member = self.rooms.get(&room.folded()).is_some_and(|r| {
            let st = r.inner.lock();
            !st.retired && st.member(agent).is_some()
        });
        if member {
            MailErr::SystemRoom {
                room: room.to_string(),
            }
        } else {
            MailErr::RoomNotFound {
                room: room.to_string(),
            }
        }
    }

    /// The key `agent` would be seated under in `which`, or `None` when it
    /// does not belong (its role is not admitted, it left the roster, it is
    /// the operator, whose seat is its own `adopt`) or cannot sign (no key).
    fn system_seat_key(&self, agent: &Agent, which: SystemRoom) -> Option<PublicKey> {
        let st = agent.inner.lock();
        let operator = self
            .operator
            .get()
            .is_some_and(|op| op.name == Key::fold(&agent.name).as_str());
        (!st.removed && !operator && which.admits(st.role))
            .then_some(st.key)
            .flatten()
    }

    /// Whether the roster and key registry say the agent called `from` holds,
    /// or held through a verified rotation, `key`: what vouches for a
    /// retained message of a system room when it is restored.
    pub(super) fn trusts_sender_key(&self, from: &str, key: &PublicKey) -> bool {
        let folded = from.to_ascii_lowercase();
        let current = self
            .keyring
            .as_ref()
            .and_then(|ring| ring.get(&folded))
            .map(|bound| bound.key)
            .or_else(|| self.roster.get(&folded).and_then(|a| a.inner.lock().key));
        current.is_some_and(|held| held == *key || self.key_lineage(held).contains(key))
    }

    /// Restore of a system room: normalize away any legacy ordinary-room
    /// attributes (`public`, `paused`, `invitations`, `welcomes`, `banned`,
    /// explicit `admins`), keep only the operator's adopted seat, and reseat
    /// every saved member the roster still admits under its current key so
    /// cursors and unread counts survive a restart. Anyone else is seated by
    /// the sync that follows.
    pub(super) fn reseat_restored_system(
        &self,
        signed: &mut super::signed::SignedState,
        which: SystemRoom,
        saved: &[String],
    ) {
        signed.system = true;
        signed.public = false;
        signed.paused = false;
        signed.invitations.clear();
        signed.welcomes.clear();
        signed.banned.clear();
        signed.admins.clear();
        signed.keep_only_adopted_seats();
        for name in saved {
            let folded = name.to_ascii_lowercase();
            let Some(agent) = self.roster.get(&folded) else {
                continue;
            };
            if let Some(key) = self.system_seat_key(&agent, which) {
                if signed.can_seat_unjournaled(&folded, &key) {
                    signed.seat_unjournaled(&folded, key);
                }
            }
        }
    }

    /// Reconcile `folded`'s seat in the system room `room` against the current
    /// roster registration, role, and bound key under the documented lock
    /// order (`holds` -> roster shard -> agent -> room), keeping link
    /// reconciliation outside those locks.
    ///
    /// Re-checking under the locks prevents an older reconciliation pass from
    /// undoing a completed promotion or acting on a replaced registration, and
    /// checks signal identity before reusing an existing seat.
    fn reconcile_system_member(
        &self,
        room: &Arc<Room>,
        which: SystemRoom,
        folded: &str,
    ) -> MemberSync {
        enum LinkAction {
            None,
            Remember(Arc<Agent>),
            Reconcile(Arc<Agent>),
        }

        let (sync, link) = {
            let _holds = self.holds.lock();
            let current = self.roster.get(folded);
            match current {
                Some(agent) => {
                    let agent_st = agent.inner.lock();
                    let is_operator = self.operator.get().is_some_and(|op| op.name == folded);
                    let want_key =
                        (!agent_st.removed && !is_operator && which.admits(agent_st.role))
                            .then_some(agent_st.key)
                            .flatten();
                    let mut st = room.inner.lock();
                    if st.retired {
                        (MemberSync::unchanged(), LinkAction::None)
                    } else {
                        if let Some(op) = self.operator.get() {
                            if let Some(signed) = st.signed.as_mut() {
                                if signed.operator.as_ref() != Some(op) {
                                    signed.operator = Some(op.clone());
                                }
                            }
                        }
                        match want_key {
                            Some(key) => {
                                let held = st.members.len();
                                let Some(signed) = st.signed.as_ref() else {
                                    return MemberSync::unchanged();
                                };
                                let same_member = st
                                    .members
                                    .get(folded)
                                    .is_some_and(|m| Arc::ptr_eq(&m.signal, &agent.signal));
                                if same_member && signed.pins.get(folded) == Some(&key) {
                                    (MemberSync::admitted_unchanged(), LinkAction::None)
                                } else {
                                    let fresh = !st.members.contains_key(folded);
                                    if fresh && held >= MAX_ROOM_MEMBERS {
                                        tracing::warn!(
                                            room = %room.name,
                                            agent = %agent.name,
                                            reason = "member_cap",
                                            members = held,
                                            limit = MAX_ROOM_MEMBERS,
                                            "a system room is at its live member cap; admitted agent left unseated"
                                        );
                                        (
                                            MemberSync::unseated(
                                                agent.name.to_string(),
                                                SystemSeatCap::Members,
                                            ),
                                            LinkAction::None,
                                        )
                                    } else if !signed.has_watermark_space(&key) {
                                        tracing::warn!(
                                            room = %room.name,
                                            agent = %agent.name,
                                            reason = "watermark_cap",
                                            keys = signed.watermarks.len(),
                                            limit = super::signed::MAX_WATERMARKS,
                                            "a system room is at its lifetime key watermark cap; admitted agent left unseated"
                                        );
                                        (
                                            MemberSync::unseated(
                                                agent.name.to_string(),
                                                SystemSeatCap::Watermarks,
                                            ),
                                            LinkAction::None,
                                        )
                                    } else {
                                        if let Some(signed) = st.signed.as_mut() {
                                            signed.seat_unjournaled(folded, key);
                                        }
                                        // Replace a missing seat or one belonging to an earlier
                                        // registration (different signal identity).
                                        if !same_member {
                                            let member = st.member_for(&agent);
                                            st.members.insert(folded.to_string(), member);
                                        }
                                        (
                                            MemberSync::admitted_changed(),
                                            LinkAction::Remember(agent.clone()),
                                        )
                                    }
                                }
                            }
                            None => {
                                // Only protect the live operator (or an adopted seat during
                                // startup before `set_operator` has run); retired operators
                                // are unseated once a new operator is live.
                                let keep_operator = st.signed.as_ref().is_some_and(|s| match self
                                    .operator
                                    .get()
                                {
                                    Some(_) => s.is_live_operator(folded),
                                    None => s.holds_adopted_seat(folded),
                                });
                                if keep_operator || !st.members.contains_key(folded) {
                                    (MemberSync::unchanged(), LinkAction::None)
                                } else {
                                    if let Some(signed) = st.signed.as_mut() {
                                        signed.unseat(folded);
                                    }
                                    st.members.remove(folded);
                                    (MemberSync::changed(), LinkAction::Reconcile(agent.clone()))
                                }
                            }
                        }
                    }
                }
                None => {
                    let mut st = room.inner.lock();
                    if st.retired || !st.members.contains_key(folded) {
                        (MemberSync::unchanged(), LinkAction::None)
                    } else {
                        let keep_operator =
                            st.signed
                                .as_ref()
                                .is_some_and(|s| match self.operator.get() {
                                    Some(_) => s.is_live_operator(folded),
                                    None => s.holds_adopted_seat(folded),
                                });
                        if keep_operator {
                            (MemberSync::unchanged(), LinkAction::None)
                        } else {
                            if let Some(signed) = st.signed.as_mut() {
                                signed.unseat(folded);
                            }
                            st.members.remove(folded);
                            (MemberSync::changed(), LinkAction::None)
                        }
                    }
                }
            }
        };
        match link {
            LinkAction::Remember(agent) => {
                #[cfg(feature = "test-faults")]
                run_seat_publish_hook();
                self.remember_room(&agent, room);
            }
            LinkAction::Reconcile(agent) => {
                self.reconcile_link(&agent, room);
            }
            LinkAction::None => {}
        }
        sync
    }

    /// Make `agent`'s seat in every system room follow its role: seated when
    /// its role is admitted and it has a key, out otherwise. Returns the
    /// folded names of the rooms that changed (for the caller to save) and
    /// any warnings for system rooms at capacity.
    pub(super) fn sync_system_agent(&self, agent: &Arc<Agent>) -> (Vec<String>, Vec<String>) {
        let folded = Key::fold(&agent.name);
        let mut changed = Vec::new();
        let mut warnings = Vec::new();
        for which in SystemRoom::ALL {
            let Some(room) = self.system_room(which) else {
                continue;
            };
            let res = self.reconcile_system_member(&room, which, folded.as_str());
            if res.changed {
                changed.push(which.as_str().to_string());
            }
            if let Some((who, cap)) = res.unseated {
                warnings.push(cap.warning(room.name.as_ref(), &who));
            }
        }
        (changed, warnings)
    }

    /// Make every system room's members exactly the agents whose role it
    /// admits (and that hold a key), plus the operator. Run at startup, when
    /// the operator founds the rooms, and as a backstop by its keeper; the
    /// per-agent paths keep it true in between. Returns the folded names of
    /// the rooms that changed.
    pub(super) fn sync_system_rooms(&self) -> Vec<String> {
        let mut changed = Vec::new();
        let operator = self.operator.get().map(|op| op.name.clone());
        for which in SystemRoom::ALL {
            let Some(room) = self.system_room(which) else {
                continue;
            };
            let mut keep: HashSet<String> = operator.iter().cloned().collect();
            let mut moved = false;
            let mut unseated: Vec<(String, SystemSeatCap)> = Vec::new();
            for (folded, _) in self.roster.entries() {
                let res = self.reconcile_system_member(&room, which, &folded);
                if res.admitted {
                    keep.insert(folded);
                }
                moved |= res.changed;
                if let Some(miss) = res.unseated {
                    unseated.push(miss);
                }
            }
            #[cfg(feature = "test-faults")]
            run_roster_scan_hook();
            // Revalidate every stale candidate individually under the locks so
            // an older roster scan can never undo a newer promotion.
            let stale: Vec<String> = room
                .inner
                .lock()
                .members
                .keys()
                .filter(|name| !keep.contains(*name))
                .cloned()
                .collect();
            for name in stale {
                let res = self.reconcile_system_member(&room, which, &name);
                moved |= res.changed;
                if let Some(miss) = res.unseated {
                    unseated.push(miss);
                }
            }
            if !unseated.is_empty() {
                unseated.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                unseated.dedup_by(|a, b| a.0 == b.0);
                let sample: Vec<&str> = unseated.iter().take(16).map(|(n, _)| n.as_str()).collect();
                let member_caps = unseated
                    .iter()
                    .filter(|(_, c)| *c == SystemSeatCap::Members)
                    .count();
                let watermark_caps = unseated
                    .iter()
                    .filter(|(_, c)| *c == SystemSeatCap::Watermarks)
                    .count();
                tracing::warn!(
                    room = %room.name,
                    unseated_count = unseated.len(),
                    member_cap_count = member_caps,
                    watermark_cap_count = watermark_caps,
                    agents = ?sample,
                    "admitted agents could not be seated in system room"
                );
            }
            if moved {
                changed.push(which.as_str().to_string());
            }
        }
        changed
    }
}

/// Why an admitted agent could not be seated in a system room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SystemSeatCap {
    /// Live member limit ([`MAX_ROOM_MEMBERS`]) reached.
    Members,
    /// Distinct lifetime key watermark limit ([`super::signed::MAX_WATERMARKS`]) reached.
    Watermarks,
}

impl SystemSeatCap {
    fn warning(self, room: &str, agent: &str) -> String {
        match self {
            Self::Members => format!(
                "system_room_full: {agent} holds its role, but could not be seated in {room} (live member cap {MAX_ROOM_MEMBERS} reached)"
            ),
            Self::Watermarks => format!(
                "system_room_full: {agent} holds its role, but could not be seated in {room} (lifetime key watermark cap {} reached)",
                super::signed::MAX_WATERMARKS
            ),
        }
    }
}

/// Result of reconciling one agent's seat in a system room.
struct MemberSync {
    changed: bool,
    admitted: bool,
    unseated: Option<(String, SystemSeatCap)>,
}

impl MemberSync {
    fn unchanged() -> Self {
        Self {
            changed: false,
            admitted: false,
            unseated: None,
        }
    }

    fn changed() -> Self {
        Self {
            changed: true,
            admitted: false,
            unseated: None,
        }
    }

    fn admitted_unchanged() -> Self {
        Self {
            changed: false,
            admitted: true,
            unseated: None,
        }
    }

    fn admitted_changed() -> Self {
        Self {
            changed: true,
            admitted: true,
            unseated: None,
        }
    }

    fn unseated(agent: String, cap: SystemSeatCap) -> Self {
        Self {
            changed: false,
            admitted: true,
            unseated: Some((agent, cap)),
        }
    }
}

impl Bus {
    /// The system rooms the daemon has not founded yet (or lost): what the
    /// operator's keeper creates. Empty once they all exist.
    pub fn missing_system_rooms(&self) -> Vec<SystemRoom> {
        let Ok(state) = self.open() else {
            return Vec::new();
        };
        SystemRoom::ALL
            .into_iter()
            .filter(|which| state.system_room(*which).is_none())
            .collect()
    }

    /// Make the members of every system room follow the roster's roles, and
    /// save the rooms that changed. Safe to repeat. The paths that change a
    /// role, bind a key or remove an agent already keep the rooms right one
    /// agent at a time; this is the whole-roster pass (startup, and the
    /// operator's keeper as a backstop).
    pub fn sync_system_rooms(&self) {
        let _gate = self.send_gate.enter();
        let Ok(state) = self.open() else { return };
        #[cfg(test)]
        super::read_gate::checkpoint();
        for room in state.sync_system_rooms() {
            self.persist_room_by_key(&room);
        }
    }

    /// [`sync_system_rooms`](Self::sync_system_rooms) for one agent, called
    /// after anything that changes its role or key. Returns warnings for any
    /// system room that could not seat the agent due to capacity limits.
    pub(super) fn sync_system_agent(&self, name: &AgentName) -> Vec<String> {
        // The caller passed open under send_gate. Finish even if close is
        // waiting for this writer before taking its final snapshot.
        let state = &self.state;
        let Ok(agent) = state.agent(name.as_str(), &name.folded()) else {
            return Vec::new();
        };
        #[cfg(feature = "test-faults")]
        if let Some(hook) = BEFORE_SEAT_SYNC.take() {
            hook();
        }
        let (changed, warnings) = state.sync_system_agent(&agent);
        for room in changed {
            self.persist_room_by_key(&room);
        }
        warnings
    }

    /// Run once on this thread before the next single-agent seat reconciliation.
    #[cfg(feature = "test-faults")]
    #[doc(hidden)]
    pub fn before_next_seat_sync(hook: Box<dyn FnOnce() + Send>) {
        BEFORE_SEAT_SYNC.set(Some(hook));
    }

    /// Install a one-shot hook run after seating a member in a system room
    /// and before publishing the agent's reverse link. Test-only.
    #[cfg(feature = "test-faults")]
    #[doc(hidden)]
    pub fn set_system_seat_publish_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
        *SEAT_PUBLISH_HOOK.lock() = hook;
    }

    /// Install a one-shot hook run in [`sync_system_rooms`](Self::sync_system_rooms)
    /// after scanning the roster and before pruning stale seats. Test-only.
    #[cfg(feature = "test-faults")]
    #[doc(hidden)]
    pub fn set_system_roster_scan_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
        *ROSTER_SCAN_HOOK.lock() = hook;
    }
}
