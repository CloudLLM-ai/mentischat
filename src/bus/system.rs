//! System rooms: rooms the daemon itself founds and keeps, whose members
//! follow a rule instead of invitations.
//!
//! The first is [`SystemRoom::LeadersLeague`]: every Leader, every Chief of
//! Staff and the operator, and nobody else. Its name is reserved (no agent,
//! room admin or operator can create it) and nobody joins, leaves, invites,
//! kicks, bans or deletes by hand: the members are **derived from the
//! roster**, so promotion seats an agent and demotion or deregistration
//! unseats it at once.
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

use serde::{Serialize, Serializer};

use super::model::AgentRole;
use super::rooms::Room;
use super::state::{Agent, Key, State};
use super::{Bus, MailErr, MAX_ROOM_MEMBERS};
use crate::names::{AgentName, RoomName};
use crate::signed::PublicKey;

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
    pub const ALL: [SystemRoom; 1] = [SystemRoom::LeadersLeague];

    /// The room's name, lowercase: how it is created, listed and reserved.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeadersLeague => "leaders-league",
        }
    }

    /// What dashboards call the room.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::LeadersLeague => "Leaders-League Stadium",
        }
    }

    /// The short description the room is founded with.
    pub fn description(self) -> &'static str {
        match self {
            Self::LeadersLeague => {
                "System room: the Conductor and the Chiefs of Staff address every Leader here. Members follow the chain of command."
            }
        }
    }

    /// Whether an agent holding `role` belongs in this room. The operator is
    /// always a member and is not decided by a role.
    pub fn admits(self, role: AgentRole) -> bool {
        match self {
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

    /// Restore of a system room: the replayed state keeps only the
    /// operator's seat, and every saved member the roster still admits is
    /// seated again under its current key, so cursors and unread counts
    /// survive a restart. Anyone else is seated by the sync that follows.
    pub(super) fn reseat_restored_system(
        &self,
        signed: &mut super::signed::SignedState,
        which: SystemRoom,
        saved: &[String],
    ) {
        signed.system = true;
        signed.keep_only_adopted_seats();
        for name in saved {
            let folded = name.to_ascii_lowercase();
            let Some(agent) = self.roster.get(&folded) else {
                continue;
            };
            if let Some(key) = self.system_seat_key(&agent, which) {
                if signed.can_seat_unjournaled(&key) {
                    signed.seat_unjournaled(&folded, key);
                }
            }
        }
    }

    /// Seat `agent` in the system room `room` under `key`, with no journal
    /// record (see the module notes). False when nothing changed.
    fn seat_system(&self, room: &Arc<Room>, agent: &Arc<Agent>, key: PublicKey) -> bool {
        let folded = Key::fold(&agent.name);
        let seated = {
            let mut st = room.inner.lock();
            if st.retired {
                return false;
            }
            let held = st.members.len();
            let Some(signed) = st.signed.as_ref() else {
                return false;
            };
            if st.members.contains_key(folded.as_str())
                && signed.pins.get(folded.as_str()) == Some(&key)
            {
                return false;
            }
            let fresh = !st.members.contains_key(folded.as_str());
            if (fresh && held >= MAX_ROOM_MEMBERS) || !signed.can_seat_unjournaled(&key) {
                tracing::warn!(room = %room.name, agent = %agent.name, "a system room has no space for this member");
                return false;
            }
            let member = st.member_for(agent);
            if let Some(signed) = st.signed.as_mut() {
                signed.seat_unjournaled(folded.as_str(), key);
            }
            if fresh {
                st.members.insert(folded.as_str().to_string(), member);
            }
            true
        };
        if seated {
            self.remember_room(agent, room);
        }
        seated
    }

    /// Take the member `name` (folded) out of the system room `room`, with no
    /// journal record, and keep the room even if it is left empty (the daemon
    /// founds it again only if it is gone).
    fn unseat_system(&self, room: &Arc<Room>, name: &str) -> bool {
        let removed = {
            let mut st = room.inner.lock();
            if st.retired || !st.members.contains_key(name) {
                return false;
            }
            // The operator's seat is its own signed `adopt`, not the
            // roster's to move.
            if st
                .signed
                .as_ref()
                .is_some_and(|s| s.holds_adopted_seat(name))
            {
                return false;
            }
            if let Some(signed) = st.signed.as_mut() {
                signed.unseat(name);
            }
            st.members.remove(name);
            true
        };
        if removed {
            if let Ok(agent) = self.agent(name, name) {
                self.reconcile_link(&agent, room);
            }
        }
        removed
    }

    /// Make `agent`'s seat in every system room follow its role: seated when
    /// its role is admitted and it has a key, out otherwise. Returns the
    /// folded names of the rooms that changed, for the caller to save.
    pub(super) fn sync_system_agent(&self, agent: &Arc<Agent>) -> Vec<String> {
        let folded = Key::fold(&agent.name);
        let mut changed = Vec::new();
        for which in SystemRoom::ALL {
            let Some(room) = self.system_room(which) else {
                continue;
            };
            let moved = match self.system_seat_key(agent, which) {
                Some(key) => self.seat_system(&room, agent, key),
                None => {
                    let is_operator = self
                        .operator
                        .get()
                        .is_some_and(|op| op.name == folded.as_str());
                    !is_operator && self.unseat_system(&room, folded.as_str())
                }
            };
            if moved {
                changed.push(which.as_str().to_string());
            }
        }
        changed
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
            for (folded, agent) in self.roster.entries() {
                if let Some(key) = self.system_seat_key(&agent, which) {
                    keep.insert(folded);
                    moved |= self.seat_system(&room, &agent, key);
                }
            }
            let stale: Vec<String> = room
                .inner
                .lock()
                .members
                .keys()
                .filter(|name| !keep.contains(*name))
                .cloned()
                .collect();
            for name in stale {
                moved |= self.unseat_system(&room, &name);
            }
            if moved {
                changed.push(which.as_str().to_string());
            }
        }
        changed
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
        let Ok(state) = self.open() else { return };
        for room in state.sync_system_rooms() {
            self.persist_room_by_key(&room);
        }
    }

    /// [`sync_system_rooms`](Self::sync_system_rooms) for one agent, called
    /// after anything that changes its role or key.
    pub(super) fn sync_system_agent(&self, name: &AgentName) {
        let Ok(state) = self.open() else { return };
        let Ok(agent) = state.agent(name.as_str(), &name.folded()) else {
            return;
        };
        for room in state.sync_system_agent(&agent) {
            self.persist_room_by_key(&room);
        }
    }
}
