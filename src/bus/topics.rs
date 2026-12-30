//! A room's active topics (see [`crate::topics`]): kept in the room's state,
//! saved with the room, gone with it.
//!
//! Any member opens a topic and owns it. The owner updates and closes it; so
//! may the room's admins and the daemon's operator, for any topic in the room.
//! A key-bound agent proves each change with a signature over
//! [`set_topic_payload_for`] or [`close_topic_payload_for`] at a counter above
//! every one its key has used, as for a role change; a keyless one needs no
//! proof. Leaving the room does not close an agent's topics; a kick or a ban
//! closes them.
//!
//! A member who is not an admin owns at most [`MAX_TOPICS_PER_OWNER`] topics
//! in a room, and each agent changes a room's topics at most
//! [`TOPIC_CHANGE_BURST`] times in a burst, then once each
//! [`TOPIC_CHANGE_INTERVAL_MS`] (the operator is not limited). A change is
//! saved on its own (`Store::upsert_topics`), never by writing the whole room.

use std::collections::HashMap;

use serde::Serialize;

use super::model::KeyProof;
use super::ownership::{ownership, Ownership};
use super::rooms::{not_in_room, Room, RoomState};
use super::state::{Agent, Key, State};
use super::{persist, Bus, MailErr};
use crate::names::{AgentName, RoomName};
use crate::signed::{close_topic_payload_for, set_topic_payload_for, Binding};
use crate::topics::{
    Topic, TopicCap, TopicEdit, TopicFault, MAX_TOPICS, MAX_TOPICS_PER_OWNER, TOPIC_CHANGE_BURST,
    TOPIC_CHANGE_INTERVAL_MS,
};

/// The active topics of one room and the id the next one gets.
#[derive(Debug)]
pub(super) struct RoomTopics {
    /// Active topics, by id (the order they were opened).
    pub(super) list: Vec<Topic>,
    /// The id the next topic opened gets; ids are never reused in a room.
    pub(super) next_id: u64,
    /// Live only: when each agent (folded) may next change the topics with
    /// its burst whole again, in milliseconds (a GCRA "theoretical arrival
    /// time").
    pace: HashMap<String, u64>,
}

impl Default for RoomTopics {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next_id: 1,
            pace: HashMap::new(),
        }
    }
}

impl RoomTopics {
    /// The topics a saved room comes back with: the valid ones, at most
    /// [`MAX_TOPICS`], with distinct ids, and a next id above every one of
    /// them and at least `next_id`.
    pub(super) fn restored(saved: Vec<Topic>, next_id: u64) -> Self {
        let mut list: Vec<Topic> = Vec::new();
        for topic in saved.into_iter().filter(Topic::is_valid) {
            if list.len() < MAX_TOPICS && list.iter().all(|t| t.id != topic.id) {
                list.push(topic);
            }
        }
        list.sort_by_key(|t| t.id);
        let above = list.last().map_or(1, |t| t.id.saturating_add(1));
        Self {
            list,
            next_id: next_id.max(above),
            pace: HashMap::new(),
        }
    }

    /// Count one change by `agent` (folded) at `now` against its pace:
    /// [`TOPIC_CHANGE_BURST`] at once, then one each
    /// [`TOPIC_CHANGE_INTERVAL_MS`].
    ///
    /// # Errors
    ///
    /// The milliseconds until the next change would be allowed; the change
    /// is not counted.
    fn pace(&mut self, agent: &str, now: u64) -> Result<(), u64> {
        let window = TOPIC_CHANGE_BURST * TOPIC_CHANGE_INTERVAL_MS;
        if self.pace.len() > 64 {
            self.pace.retain(|_, until| *until > now);
        }
        let until = self.pace.get(agent).copied().unwrap_or(0).max(now) + TOPIC_CHANGE_INTERVAL_MS;
        if until - now > window {
            return Err(until - now - window);
        }
        self.pace.insert(agent.to_string(), until);
        Ok(())
    }

    /// Close every topic `agent` (folded) owns: it was kicked or banned from
    /// the room. Whether any was closed.
    pub(super) fn close_owned_by(&mut self, agent: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|t| !t.owner.eq_ignore_ascii_case(agent));
        self.list.len() != before
    }
}

/// What opening or changing a topic left: the topic, and the room's whole
/// list after the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicChange {
    /// The room, as created.
    pub room: String,
    /// The topic as it is now.
    pub topic: Topic,
    /// Every active topic of the room, by id.
    pub topics: Vec<Topic>,
}

/// What closing a topic left: the topic as it was, and the room's list
/// without it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicClosed {
    /// The room, as created.
    pub room: String,
    /// The topic that was closed, as it was last.
    pub closed: Topic,
    /// Every active topic left in the room, by id.
    pub topics: Vec<Topic>,
}

/// A room's active topics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicList {
    /// The room, as created.
    pub room: String,
    /// Every active topic of the room, by id; empty in an end-to-end
    /// encrypted room.
    pub topics: Vec<Topic>,
}

/// Who is changing a topic.
#[derive(Clone, Copy)]
enum Actor<'a> {
    /// A member, by its registered name.
    Member(&'a Agent),
    /// The daemon's operator, from the dashboard.
    Operator,
}

impl Bus {
    /// Open a topic in `room` as `agent` (`edit.topic_id` is `None`), or
    /// change one (`Some`). The agent must be a member of the room; to change
    /// a topic it must own it, be an admin of the room or be the operator.
    /// A key-bound agent proves the request with `proof`: a signature over
    /// [`set_topic_payload`](crate::signed::set_topic_payload) for this room
    /// and edit, at a counter above every one its key has used.
    ///
    /// # Errors
    ///
    /// `invalid_topic` (see [`TopicEdit::check`]; `secure_room` in an
    /// end-to-end encrypted room); `unregistered`; `room_not_found`;
    /// `not_a_member`; `proof_required`, `invalid_signature` or
    /// `stale_counter`; `rate_limited` past [`TOPIC_CHANGE_BURST`] changes
    /// (one more each [`TOPIC_CHANGE_INTERVAL_MS`]; never for the operator);
    /// `too_many_topics` when the room has [`MAX_TOPICS`] already (reason
    /// `room`) or the agent, not an admin, owns [`MAX_TOPICS_PER_OWNER`]
    /// there (reason `owner`); `topic_not_found`; `not_an_admin` to change
    /// another agent's topic; `shutting_down`.
    pub async fn set_topic(
        &self,
        agent: &AgentName,
        room: &RoomName,
        edit: TopicEdit,
        proof: Option<KeyProof>,
    ) -> Result<TopicChange, MailErr> {
        edit.check()
            .map_err(|reason| MailErr::InvalidTopic { reason })?;
        let _gate = self.send_gate.enter();
        let (state, caller) = self.active(agent)?;
        let found = room_of(state, room)?;
        self.prove(state, agent, &caller, proof, |b, n, c| {
            set_topic_payload_for(b, room.as_str(), n, c, &edit)
        })?;
        let now = self.now_ms();
        let change = {
            let mut st = found.inner.lock();
            let operator = self.is_operator(agent);
            usable(&found, &st, &caller, room)?;
            paced(&mut st, agent, operator, now)?;
            edit_topics(
                &mut st,
                &found,
                Actor::Member(&caller),
                operator,
                &edit,
                now,
            )?
        };
        self.save_topics(room);
        Ok(change)
    }

    /// Close the topic `topic_id` of `room` as `agent`: its owner, an admin
    /// of the room or the operator. `proof` as for
    /// [`set_topic`](Self::set_topic), over
    /// [`close_topic_payload`](crate::signed::close_topic_payload).
    ///
    /// # Errors
    ///
    /// As [`set_topic`](Self::set_topic), less `too_many_topics`.
    pub async fn close_topic(
        &self,
        agent: &AgentName,
        room: &RoomName,
        topic_id: u64,
        proof: Option<KeyProof>,
    ) -> Result<TopicClosed, MailErr> {
        let _gate = self.send_gate.enter();
        let (state, caller) = self.active(agent)?;
        let found = room_of(state, room)?;
        self.prove(state, agent, &caller, proof, |b, n, c| {
            close_topic_payload_for(b, room.as_str(), n, c, topic_id)
        })?;
        let now = self.now_ms();
        let closed = {
            let mut st = found.inner.lock();
            let operator = self.is_operator(agent);
            usable(&found, &st, &caller, room)?;
            paced(&mut st, agent, operator, now)?;
            close(&mut st, &found, Actor::Member(&caller), operator, topic_id)?
        };
        self.save_topics(room);
        Ok(closed)
    }

    /// The active topics of `room`, for `agent`: a member, or anyone for a
    /// public room. An end-to-end encrypted room has none.
    ///
    /// # Errors
    ///
    /// `unregistered`; `room_not_found` (also for a private room the agent
    /// is not in); `not_a_member`; `shutting_down`.
    pub fn topics(&self, agent: &AgentName, room: &RoomName) -> Result<TopicList, MailErr> {
        let (state, caller) = self.active(agent)?;
        let found = room_of(state, room)?;
        let st = found.inner.lock();
        let member = st.member(&caller).is_some();
        if st.retired || (found.private && !member) {
            return Err(not_in_room(&found, &st, &caller, room));
        }
        Ok(list_of(&found, &st))
    }

    /// The active topics of `room` as the daemon's operator sees them, in
    /// any room.
    ///
    /// # Errors
    ///
    /// `room_not_found`; `shutting_down`.
    pub fn operator_topics(&self, room: &RoomName) -> Result<TopicList, MailErr> {
        let state = self.open()?;
        let found = room_of(state, room)?;
        let st = found.inner.lock();
        if st.retired {
            return Err(MailErr::RoomNotFound {
                room: room.to_string(),
            });
        }
        Ok(list_of(&found, &st))
    }

    /// Close the topic `topic_id` of `room` as the daemon's operator, in any
    /// room: no proof, no seat needed.
    ///
    /// # Errors
    ///
    /// `room_not_found`; `topic_not_found`; `shutting_down`.
    pub async fn operator_close_topic(
        &self,
        room: &RoomName,
        topic_id: u64,
    ) -> Result<TopicClosed, MailErr> {
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        let found = room_of(state, room)?;
        let closed = {
            let mut st = found.inner.lock();
            if st.retired {
                return Err(MailErr::RoomNotFound {
                    room: room.to_string(),
                });
            }
            close(&mut st, &found, Actor::Operator, true, topic_id)?
        };
        self.save_topics(room);
        Ok(closed)
    }

    /// Check `proof` for a request by `name` and spend its counter: nothing
    /// for a keyless name, `proof_required` for a key-bound name without one.
    fn prove(
        &self,
        state: &State,
        name: &AgentName,
        caller: &Agent,
        proof: Option<KeyProof>,
        payload: impl Fn(Binding, &str, u64) -> Vec<u8>,
    ) -> Result<(), MailErr> {
        let bound = {
            let st = caller.inner.lock();
            st.key.map(|k| (k, st.key_counter))
        };
        match ownership(self, name, bound, proof, payload)? {
            Ownership::Keyless => Ok(()),
            Ownership::Unproven => Err(MailErr::ProofRequired {
                agent: caller.name.to_string(),
            }),
            Ownership::Proven(counter) => {
                let mut st = caller.inner.lock();
                // The key may have rotated, or another request spent the
                // counter, since the proof was checked.
                if st.key != bound.map(|(k, _)| k) {
                    return Err(MailErr::InvalidSignature);
                }
                if counter <= st.key_counter {
                    return Err(MailErr::StaleCounter {
                        room: String::new(),
                        last: st.key_counter,
                    });
                }
                st.key_counter = counter;
                drop(st);
                if let Some(ring) = &state.keyring {
                    persist(ring.raise_counter(&name.folded(), counter));
                }
                Ok(())
            }
        }
    }

    /// Save the room's topics after they changed, on their own: a small
    /// record, not the room with its message log. A failed write marks the
    /// room unsaved, so the caller's reply says `persisted: false` and the
    /// next reconciliation writes the whole room (topics included).
    fn save_topics(&self, room: &RoomName) {
        let Some(store) = &self.store else {
            return;
        };
        let folded = room.folded();
        let _ordered = store.persist_gate();
        let Some(rec) = self
            .state
            .rooms
            .get(&folded)
            .and_then(|found| super::snapshot::topics_rec(&found))
        else {
            return;
        };
        if let Err(e) = store.upsert_topics(&folded, &rec, self.now_ms()) {
            let _ = self.settle(&super::health::room_entity(&folded), Err(e), "topics");
        }
    }
}

/// The live room named `room`.
fn room_of(state: &State, room: &RoomName) -> Result<std::sync::Arc<Room>, MailErr> {
    state
        .rooms
        .get(room.folded().as_str())
        .ok_or_else(|| MailErr::RoomNotFound {
            room: room.to_string(),
        })
}

/// The room is live, not end-to-end encrypted, and `caller` is in it.
fn usable(found: &Room, st: &RoomState, caller: &Agent, asked: &RoomName) -> Result<(), MailErr> {
    if st.retired || st.member(caller).is_none() {
        return Err(not_in_room(found, st, caller, asked));
    }
    if is_secure(st) {
        return Err(MailErr::InvalidTopic {
            reason: TopicFault::SecureRoom,
        });
    }
    Ok(())
}

fn is_secure(st: &RoomState) -> bool {
    st.signed.as_ref().is_some_and(|s| s.secure)
}

fn list_of(found: &Room, st: &RoomState) -> TopicList {
    TopicList {
        room: found.name.to_string(),
        topics: if is_secure(st) {
            Vec::new()
        } else {
            st.topics.list.clone()
        },
    }
}

/// Count a change by `agent` against its pace in the room, unless it is the
/// operator.
fn paced(st: &mut RoomState, agent: &AgentName, operator: bool, now: u64) -> Result<(), MailErr> {
    if operator {
        return Ok(());
    }
    st.topics
        .pace(&agent.folded(), now)
        .map_err(|retry_after_ms| MailErr::RateLimited { retry_after_ms })
}

/// Whether `actor` runs the room's topics: the operator, or an admin of the
/// room.
fn in_charge(st: &RoomState, actor: Actor<'_>, operator: bool) -> bool {
    match actor {
        Actor::Operator => true,
        Actor::Member(agent) => {
            operator
                || st
                    .signed
                    .as_ref()
                    .is_some_and(|s| s.is_admin(Key::fold(&agent.name).as_str()))
        }
    }
}

/// Whether `actor` may change or close `topic`: its owner, an admin of the
/// room, or the operator.
fn may_change(st: &RoomState, actor: Actor<'_>, operator: bool, topic: &Topic) -> bool {
    in_charge(st, actor, operator)
        || matches!(actor, Actor::Member(agent) if topic.owner.eq_ignore_ascii_case(&agent.name))
}

fn not_allowed(found: &Room, actor: Actor<'_>) -> MailErr {
    MailErr::NotAnAdmin {
        agent: match actor {
            Actor::Member(agent) => agent.name.to_string(),
            Actor::Operator => String::new(),
        },
        room: found.name.to_string(),
    }
}

fn not_found(found: &Room, topic_id: u64) -> MailErr {
    MailErr::TopicNotFound {
        room: found.name.to_string(),
        topic_id,
    }
}

/// Apply a checked `edit` under the room's lock.
fn edit_topics(
    st: &mut RoomState,
    found: &Room,
    actor: Actor<'_>,
    operator: bool,
    edit: &TopicEdit,
    now: u64,
) -> Result<TopicChange, MailErr> {
    let topic = match edit.topic_id {
        None => {
            let full = |topics: usize, reason| MailErr::TooManyTopics {
                room: found.name.to_string(),
                topics: topics as i64,
                reason,
            };
            if st.topics.list.len() >= MAX_TOPICS {
                return Err(full(st.topics.list.len(), TopicCap::Room));
            }
            let owner = match actor {
                Actor::Member(agent) => agent.name.to_string(),
                Actor::Operator => String::new(),
            };
            let owned = st
                .topics
                .list
                .iter()
                .filter(|t| t.owner.eq_ignore_ascii_case(&owner))
                .count();
            if owned >= MAX_TOPICS_PER_OWNER && !in_charge(st, actor, operator) {
                return Err(full(owned, TopicCap::Owner));
            }
            let topic = edit.open(st.topics.next_id, &owner, now);
            st.topics.next_id += 1;
            st.topics.list.push(topic.clone());
            topic
        }
        Some(id) => {
            let at = st
                .topics
                .list
                .iter()
                .position(|t| t.id == id)
                .ok_or_else(|| not_found(found, id))?;
            if !may_change(st, actor, operator, &st.topics.list[at]) {
                return Err(not_allowed(found, actor));
            }
            let topic = &mut st.topics.list[at];
            edit.apply(topic, now);
            topic.clone()
        }
    };
    Ok(TopicChange {
        room: found.name.to_string(),
        topic,
        topics: st.topics.list.clone(),
    })
}

/// Close the topic `topic_id` under the room's lock.
fn close(
    st: &mut RoomState,
    found: &Room,
    actor: Actor<'_>,
    operator: bool,
    topic_id: u64,
) -> Result<TopicClosed, MailErr> {
    let at = st
        .topics
        .list
        .iter()
        .position(|t| t.id == topic_id)
        .ok_or_else(|| not_found(found, topic_id))?;
    if !may_change(st, actor, operator, &st.topics.list[at]) {
        return Err(not_allowed(found, actor));
    }
    let closed = st.topics.list.remove(at);
    Ok(TopicClosed {
        room: found.name.to_string(),
        closed,
        topics: st.topics.list.clone(),
    })
}
