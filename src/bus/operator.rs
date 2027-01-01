//! The operator's view of the whole mailbox, for the web dashboard: every
//! agent with its key fingerprint, and every room (private ones included)
//! with its members, roles, invitations and bans.
//!
//! Read-only: building it never delivers anything, moves a cursor or touches
//! `last_seen`. It holds no message text.

use serde::Serialize;

use super::clock::rfc3339_ms;
use super::log::Msg;
use super::signed::{Ban, OperatorId, Role};
use super::state::{Key, State};
use super::{roster_row, Bus, MailErr, OperatorSelf, Stats, MAX_OVERVIEW_AGENTS};
use crate::signed::Envelope;

/// The base name of the copy of the database made, verified, before the first
/// 0.6 open of an older store (`.2`, `.3`... for each later upgrade): restore
/// it, with the 0.5 release, to go back. 0.5 refuses the upgraded store
/// itself, which is marked with a newer schema version.
pub const PRE_0_6_BACKUP: &str = "mentischat.db.pre-0.6.0";

/// One agent as the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorAgent {
    /// The name as registered.
    pub name: String,
    /// The model's vendor, if given or inferred.
    pub provider: Option<String>,
    /// What it said it is, if anything.
    pub description: Option<String>,
    /// Model name, if it said.
    pub model_name: Option<String>,
    /// Model version, if it said.
    pub model_version: Option<String>,
    /// Harness name, if it said.
    pub harness_name: Option<String>,
    /// Harness version, if it said.
    pub harness_version: Option<String>,
    /// Chain of command role.
    pub role: super::AgentRole,
    /// Compatibility flag for Leaders only.
    pub lead: bool,
    /// Whole seconds since it was last seen.
    pub seen_secs_ago: i64,
    /// Messages waiting for it, direct and room, including those a stream
    /// has taken and it has not acknowledged (the roster's count).
    pub queued: i64,
    /// The direct messages among `queued`.
    pub direct: i64,
    /// Its bound key's fingerprint; `None` for a keyless name.
    pub fingerprint: Option<String>,
    /// How many rooms it is in.
    pub rooms: usize,
    /// UTC RFC 3339 time it last took mail (a pull that returned messages or
    /// a stream acknowledgement); `None` before that since the daemon
    /// started. Operator-only: the roster and `whois` never carry it.
    pub last_read: Option<String>,
    /// What is attending to its mail right now.
    pub presence: super::Presence,
}

/// One member of a room as the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorMember {
    /// The member's name.
    pub agent: String,
    /// Admin or participant; `None` in a room from before rooms were signed.
    pub role: Option<Role>,
    /// The fingerprint of the key pinned for it in the room.
    pub fingerprint: Option<String>,
    /// Room messages it has not taken yet.
    pub unread: usize,
}

/// One room as the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorRoom {
    /// The room's name.
    pub room: String,
    /// What it is for, if its creator said.
    pub description: Option<String>,
    /// Listed for everyone.
    pub public: bool,
    /// Its operations and messages are signed.
    pub signed: bool,
    /// Its founder declared it end-to-end encrypted in the signed `create`
    /// (`secure`): the daemon never posts plaintext to it and the operator has
    /// no seat there. The one answer to "is this room encrypted" everywhere:
    /// the overview, the posting form, the key-rotation guard and the stored
    /// room rows. It is a declaration, not verified encryption.
    pub encrypted: bool,
    /// MLS Commits were seen in a room that is not declared secure (created
    /// before the flag existed, or by a client that did not set it). The
    /// daemon treats it as the plaintext room it is signed as; this only tells
    /// the owner the members may be encrypting their messages.
    pub observed_mls: bool,
    /// Members sorted by name.
    pub members: Vec<OperatorMember>,
    /// Names invited and not yet joined, sorted.
    pub invited: Vec<String>,
    /// Bans, sorted by name.
    pub banned: Vec<Ban>,
    /// Messages the room still holds.
    pub messages: usize,
    /// Id of the newest message the room holds, 0 when it holds none: how far
    /// a view that showed this entry has shown the room, and so the `up_to`
    /// to give [`Bus::mark_room_read`](crate::bus::Bus::mark_room_read) for
    /// it. Message ids are unique across the daemon and only grow, also
    /// across restarts, so a post made after this view was read, even in a
    /// room deleted and created again under the same name, has a larger id
    /// and stays unread.
    pub newest: u64,
    /// An admin paused it: only admins can speak and nobody can join.
    pub paused: bool,
    /// The system designation (`"leaders-league"` or `"chiefs-mansion"`). Absent for an
    /// ordinary room. Its members follow the chain of command and nothing
    /// can be managed by hand in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<super::SystemRoom>,
}

/// One retained room message decoded for the local operator's live viewer.
///
/// End-to-end encrypted (`mls/`) payloads carry `encrypted: true` and
/// `text: None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorRoomMessage {
    /// Monotonic message id.
    pub id: u64,
    /// Sender's registered name.
    pub from: String,
    /// UTC RFC 3339 timestamp when the message was sent.
    pub created_at: String,
    /// Decoded plaintext body, or `None` when end-to-end encrypted.
    pub text: Option<String>,
    /// True when the message was wrapped in a signed envelope.
    pub signed: bool,
    /// True for a signed room envelope verified at admission or replay.
    pub verified: bool,
    /// True when the body is end-to-end encrypted (`mls/`).
    pub encrypted: bool,
}

/// Everything the dashboard's overview shows, in one read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorView {
    /// Agents other than the operator, sorted by name: at most
    /// [`MAX_OVERVIEW_AGENTS`].
    pub agents: Vec<OperatorAgent>,
    /// Agents on the roster in all, the operator left out.
    pub agents_total: usize,
    /// The operator; `None` when the daemon has none.
    pub you: Option<OperatorSelf>,
    /// Every room, sorted by name.
    pub rooms: Vec<OperatorRoom>,
    /// Messages sent since the daemon started.
    pub messages_sent: u64,
    /// Unread direct messages held for agents: the operator's are in `you`.
    pub unread: i64,
    /// Read messages kept for `history`.
    pub read: i64,
    /// Whether every write must be signed.
    pub signatures_required: bool,
    /// The rooms the operator is not in and why (full, unsigned, a journal at
    /// its cap, ...), encrypted ones left out: what `/broadcast` cannot reach.
    pub unseated: Vec<OperatorGap>,
}

/// Whether the agent called `name` is the operator `you`.
pub(super) fn is_you(you: &Option<OperatorSelf>, name: &str) -> bool {
    you.as_ref()
        .is_some_and(|y| y.name.eq_ignore_ascii_case(name))
}

/// A room the operator is in, as [`Bus::operator_rooms`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorRoomRef {
    /// The room's name.
    pub room: String,
    /// It was founded end-to-end encrypted: the operator never posts to it
    /// for the daemon, because that would need the members' group keys.
    pub encrypted: bool,
    /// It is a signed room. An unsigned room cannot take the operator's
    /// signed messages and gives it no protected seat.
    pub signed: bool,
}

/// A room the operator is not in, and why, as [`Bus::operator_coverage`]
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorGap {
    /// The room's name.
    pub room: String,
    /// Why the operator has no seat there.
    pub reason: super::signed::Unseated,
}

impl Bus {
    /// Tell the bus who its operator is: the daemon's own agent, `name`,
    /// whose bound key is `key`. From then on the room rules treat that pair
    /// as the administrator of every signed room that is not end-to-end
    /// encrypted, once it is seated there by its own signed `adopt`: it cannot
    /// be removed, banned or demoted (`operator_protected`).
    ///
    /// The key is added to the append-only list of every key that has ever
    /// been the operator, saved in the store before it is used, so a room's
    /// journal keeps replaying after the operator changes. The first time a
    /// store gains that list (the first 0.6 start on a 0.5 database) the
    /// database is copied to `mentischat.db.pre-0.6.0` next to it, mode
    /// `0600`, before anything new is written.
    ///
    /// Returns whether the operator was newly set; calling again with the same
    /// pair returns `Ok(false)`.
    ///
    /// # Errors
    ///
    /// `key_conflict` when an operator is already set and is not this name and
    /// key (an operator is set once per run); `storage_unavailable` when the
    /// key list or the backup cannot be written.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::bus::Bus;
    /// use mentischat::names::AgentName;
    /// use mentischat::signed::Keypair;
    ///
    /// # let dir = std::env::temp_dir().join("mentischat_set_operator_doc");
    /// let bus = Bus::new(&dir).unwrap();
    /// let key = Keypair::from_seed([7; 32]).public();
    /// let name = AgentName::parse("Operator").unwrap();
    /// assert!(bus.set_operator(&name, key).unwrap());
    /// assert!(!bus.set_operator(&name, key).unwrap(), "the same pair is a no-op");
    /// let other = Keypair::from_seed([8; 32]).public();
    /// assert!(bus.set_operator(&name, other).is_err());
    /// ```
    pub fn set_operator(
        &self,
        name: &crate::names::AgentName,
        key: crate::signed::PublicKey,
    ) -> Result<bool, MailErr> {
        let id = OperatorId {
            name: name.folded(),
            key,
        };
        // One installer at a time: the check, the durable key, the
        // publication and the rooms' reconciliation are one step, so two
        // first callers with different pairs cannot both persist a key, and
        // a same-pair caller returns only after the rooms know the operator.
        let _installing = self.state.operator_install.lock();
        if let Some(current) = self.state.operator.get() {
            return if *current == id {
                Ok(false)
            } else {
                Err(MailErr::KeyConflict {
                    agent: name.to_string(),
                })
            };
        }
        self.record_operator_key(key)?;
        let set = self.state.operator.set(id.clone()).is_ok();
        if set {
            self.install_operator_in_rooms();
            self.sync_system_rooms();
            self.state.wake_operator();
        }
        Ok(set)
    }

    /// Tell every room that exists who the live operator is. Safe to repeat
    /// and to race with room creation: the keeper's pass
    /// ([`State::operator_gap`]) installs it in any room that still lacks it,
    /// so a room that was being made while this ran is not missed.
    pub(super) fn install_operator_in_rooms(&self) {
        for (_, room) in self.state.rooms.entries() {
            self.state.install_operator(&room);
        }
    }

    /// Add `key` to the saved list of operator keys (and to the live one),
    /// Durable before it returns.
    fn record_operator_key(&self, key: crate::signed::PublicKey) -> Result<(), MailErr> {
        let fault = || MailErr::StorageUnavailable {
            fault: super::StoreFault::Write,
        };
        let mut keys = self.state.operator_keys.write();
        if keys.contains(&key) {
            return Ok(());
        }
        if let Some(store) = &self.store {
            let mut saved: Vec<String> = keys.iter().map(|k| k.to_hex()).collect();
            saved.push(key.to_hex());
            store.save_operator_keys(&saved).map_err(|_| fault())?;
        }
        keys.push(key);
        Ok(())
    }

    /// `key_conflict` when the key registry already binds `name` to a key
    /// other than `key`: the daemon asks this before it opens its store, so a
    /// name it cannot claim is refused before anything is consumed.
    ///
    /// # Errors
    ///
    /// `key_conflict` for a name bound to another key.
    pub fn check_operator_name(
        &self,
        name: &crate::names::AgentName,
        key: crate::signed::PublicKey,
    ) -> Result<(), MailErr> {
        let held = self
            .state
            .keyring
            .as_ref()
            .and_then(|ring| ring.get(&name.folded()));
        match held {
            Some(bound) if bound.key != key => Err(MailErr::KeyConflict {
                agent: name.to_string(),
            }),
            _ => Ok(()),
        }
    }

    /// How many rooms a restore could not verify and the store holds aside
    /// (`quarantined_rooms`): never restored, never deleted. Zero without a
    /// store.
    pub fn quarantined_rooms(&self) -> u64 {
        self.store
            .as_ref()
            .and_then(|store| store.quarantined_rooms().ok())
            .unwrap_or(0)
    }

    /// Whether `name` is the operator this bus was told about.
    pub fn is_operator(&self, name: &crate::names::AgentName) -> bool {
        self.state
            .operator
            .get()
            .is_some_and(|op| op.name == name.folded())
    }

    /// The rooms that need the operator's `adopt` and can take it now: signed,
    /// not end-to-end encrypted, without the operator seated as admin, with
    /// space and journal room for it. Sorted by name. The operator's keeper
    /// signs one `adopt` for each.
    pub fn operator_pending(&self) -> Vec<String> {
        self.operator_gaps()
            .into_iter()
            .filter(|g| g.reason == super::signed::Unseated::Pending)
            .map(|g| g.room)
            .collect()
    }

    /// Whether the operator still has to adopt `room`, and could now. O(1):
    /// what an action in one room checks before it acts.
    pub fn operator_needs_adopt(&self, room: &crate::names::RoomName) -> bool {
        self.state
            .rooms
            .get(room.folded().as_str())
            .is_some_and(|r| self.state.operator_gap(&r) == Some(super::signed::Unseated::Pending))
    }

    /// Every room the operator is not in and why, sorted by name: the data
    /// behind `/broadcast`'s report and the dashboard's "unseated" line.
    pub fn operator_coverage(&self) -> Vec<OperatorGap> {
        self.operator_gaps()
    }

    fn operator_gaps(&self) -> Vec<OperatorGap> {
        let mut gaps: Vec<OperatorGap> = self
            .state
            .rooms
            .entries()
            .into_iter()
            .filter_map(|(_, room)| {
                if room.inner.lock().retired {
                    return None;
                }
                let reason = self.state.operator_gap(&room)?;
                Some(OperatorGap {
                    room: room.name.to_string(),
                    reason,
                })
            })
            .collect();
        gaps.sort_unstable_by_key(|g| g.room.to_ascii_lowercase());
        gaps
    }

    /// Resolves when a room may need the operator's `adopt`: a room was
    /// created, or something happened that can open space in a full one.
    /// One waiter; the keeper in [`Operator::spawn_keeper`](crate::dashboard::operator::Operator::spawn_keeper).
    pub async fn operator_wake(&self) {
        self.state.operator_wake.notified().await;
    }

    /// The rooms `name` is a member of, sorted by name, with whether each is
    /// end-to-end encrypted and whether it is signed. Read-only.
    pub fn operator_rooms(&self, name: &crate::names::AgentName) -> Vec<OperatorRoomRef> {
        let folded = name.folded();
        let mut rooms: Vec<OperatorRoomRef> = self
            .state
            .rooms
            .entries()
            .into_iter()
            .filter_map(|(_, room)| {
                let st = room.inner.lock();
                (!st.retired && st.members.contains_key(&folded)).then(|| OperatorRoomRef {
                    room: room.name.to_string(),
                    encrypted: st.signed.as_ref().is_some_and(|s| s.secure),
                    signed: st.signed.is_some(),
                })
            })
            .collect();
        rooms.sort_unstable_by(|a, b| {
            a.room
                .to_ascii_lowercase()
                .cmp(&b.room.to_ascii_lowercase())
        });
        rooms
    }

    /// The operator's own entry in `state`'s roster, for the views that show
    /// it apart from the agents.
    pub(super) fn operator_self(&self, state: &State) -> Option<OperatorSelf> {
        let id = self.state.operator.get()?;
        let agent = state.agent(&id.name, Key::fold(&id.name).as_str()).ok()?;
        let st = agent.inner.lock();
        Some(OperatorSelf {
            name: agent.name.to_string(),
            direct: (st.unread.len() + st.leased_direct()) as i64,
        })
    }

    /// The operator's view of every agent and room. Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub async fn operator_view(&self) -> Result<OperatorView, MailErr> {
        let now = self.now_ms();
        let Stats { unread, read, .. } = self.stats().await?;
        let state = self.open()?;
        let you = self.operator_self(state);
        let agents = state
            .agents_page(None, MAX_OVERVIEW_AGENTS)
            .0
            .iter()
            .filter(|a| !is_you(&you, &a.name))
            .map(|a| {
                let row = roster_row(state, a, now);
                let st = a.inner.lock();
                OperatorAgent {
                    name: row.name,
                    provider: row.provider,
                    description: row.description,
                    model_name: row.model_name,
                    model_version: row.model_version,
                    harness_name: row.harness_name,
                    harness_version: row.harness_version,
                    role: row.role,
                    lead: row.role == super::AgentRole::Lead,
                    seen_secs_ago: (now / 1000).saturating_sub(row.last_seen_ms / 1000) as i64,
                    queued: row.queued,
                    direct: row.direct,
                    fingerprint: st.key.map(|k| k.fingerprint()),
                    rooms: st.rooms.len(),
                    last_read: (row.last_read_ms != 0).then(|| rfc3339_ms(row.last_read_ms)),
                    presence: row.presence,
                }
            })
            .collect();
        let mut rooms: Vec<OperatorRoom> = state
            .rooms
            .entries()
            .into_iter()
            .filter_map(|(_, room)| {
                let st = room.inner.lock();
                if st.retired {
                    return None;
                }
                let signed = st.signed.as_ref();
                let mut members: Vec<OperatorMember> = st
                    .members
                    .iter()
                    .map(|(folded, m)| OperatorMember {
                        agent: m.name.to_string(),
                        role: signed.map(|s| s.role_of(folded)),
                        fingerprint: signed
                            .and_then(|s| s.pins.get(folded))
                            .map(|k| k.fingerprint()),
                        unread: st.backlog(m).0,
                    })
                    .collect();
                members.sort_by_key(|m| Key::fold(&m.agent).as_str().to_string());
                let mut invited: Vec<String> = st.invited.iter().cloned().collect();
                invited.sort();
                Some(OperatorRoom {
                    room: room.name.to_string(),
                    description: room.description.clone(),
                    public: !room.private,
                    signed: signed.is_some(),
                    encrypted: signed.is_some_and(|s| s.secure),
                    observed_mls: signed.is_some_and(|s| s.epoch > 0 && !s.secure),
                    members,
                    invited,
                    banned: signed
                        .map(|s| {
                            s.banned
                                .iter()
                                .map(|(name, key)| Ban {
                                    agent: name.clone(),
                                    public_key: key.map(|k| k.to_hex()),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    messages: st.log.len(),
                    newest: st.log.back().map_or(0, |m| m.id),
                    paused: signed.is_some_and(|s| s.paused),
                    system: room.system,
                })
            })
            .collect();
        rooms.sort_by_key(|r| r.room.to_ascii_lowercase());
        Ok(OperatorView {
            agents,
            agents_total: state
                .roster
                .len()
                .saturating_sub(usize::from(you.is_some())),
            rooms,
            messages_sent: state.messages_sent(),
            unread: unread - you.as_ref().map_or(0, |y| y.direct).min(unread),
            you,
            read,
            signatures_required: state.require_signatures,
            unseated: self
                .operator_gaps()
                .into_iter()
                .filter(|g| g.reason != super::signed::Unseated::Secure)
                .collect(),
        })
    }
}

/// What [`Bus::disconnect_agent`] closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disconnected {
    /// The agent's name as registered.
    pub agent: String,
    /// Streams that were open.
    pub streams: usize,
    /// Notify sockets that were open.
    pub watchers: usize,
}

/// What [`Bus::remove_absent_agent`] did.
#[derive(Debug)]
pub enum AgentRemoval {
    /// The agent left the roster, with the mail addressed to it.
    Removed(super::DiscardOutcome),
    /// Nothing changed: it has a stream, a watcher or a waiting
    /// `check_inbox` open, so it is here.
    Connected,
    /// Nothing changed: it was seen more recently than the caller said.
    SeenSince,
    /// Nothing changed: it is the daemon's own operator agent.
    Resident,
}

impl Bus {
    /// Drop an agent that is gone from the roster before the idle sweep
    /// would: for the operator, who cannot sign for a name whose key someone
    /// else holds.
    ///
    /// It does to one agent what [`sweep`](Self::sweep) does to every idle
    /// one. The mail addressed to it is deleted, it leaves its rooms, and its
    /// name is held for [`Retention::name_hold`](super::Retention::name_hold).
    /// A bound name stays reserved for its key, so its owner can come back
    /// with `reclaim` and nobody else can take it.
    ///
    /// `idle` is how long the caller believes the agent has been away. An
    /// agent seen more recently than that, or with a connection open, is kept.
    ///
    /// # Errors
    ///
    /// `unregistered` when the name is not on the roster; `shutting_down`.
    pub async fn remove_absent_agent(
        &self,
        name: &crate::names::AgentName,
        idle: std::time::Duration,
    ) -> Result<AgentRemoval, MailErr> {
        let state = self.open()?;
        let key = name.folded();
        let agent = state
            .roster
            .get(&key)
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        if state.residents.read().contains(&key) {
            return Ok(AgentRemoval::Resident);
        }
        if agent.signal.listening() {
            return Ok(AgentRemoval::Connected);
        }
        let now_ms = self.now_ms();
        if agent.inner.lock().last_seen_ms > now_ms.saturating_sub(idle.as_millis() as u64) {
            return Ok(AgentRemoval::SeenSince);
        }
        let until_ms = now_ms.saturating_add(self.retention().name_hold.as_millis() as u64);
        let (agent, discarded, room_keys) = state
            .remove_agent(&key, Some(agent.gen), until_ms, || {
                self.journal_forget_to(&key)
            })
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        let agent = agent.name.to_string();
        self.store_removal(&key, &room_keys);
        self.telemetry
            .record_event("agent_deregistered", Some(&agent), None, None, now_ms);
        tracing::info!(%agent, discarded, "agent removed by the operator");
        Ok(AgentRemoval::Removed(super::DiscardOutcome {
            agent,
            discarded,
        }))
    }

    /// End every live connection of `name` (its streams and notify sockets)
    /// without removing it: the agent stays on the roster with its mail and
    /// rooms and may reconnect at once. For the dashboard's Disconnect.
    ///
    /// # Errors
    ///
    /// `unregistered` when the name is not on the roster; `operator_protected`
    /// for the daemon's own operator agent; `shutting_down`.
    pub async fn disconnect_agent(
        &self,
        name: &crate::names::AgentName,
    ) -> Result<Disconnected, MailErr> {
        let state = self.open()?;
        let key = name.folded();
        let agent = state
            .roster
            .get(&key)
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        if state.residents.read().contains(&key) {
            return Err(MailErr::OperatorProtected {
                agent: agent.name.to_string(),
                room: String::new(),
            });
        }
        let presence = agent.signal.presence();
        state.end_streams_of(&agent);
        agent.signal.disconnect_sockets();
        // Parked long-poll pulls wake, see the disconnect and return.
        agent.signal.notify.notify_waiters();
        agent.signal.ring();
        tracing::info!(agent = %agent.name, action = "disconnect", "agent disconnected by the operator");
        Ok(Disconnected {
            agent: agent.name.to_string(),
            streams: presence.streams,
            watchers: presence.watchers,
        })
    }

    /// Remove `name` from the roster at the operator's word, with no proof of
    /// its key: its mail is discarded, it leaves its rooms and its parked
    /// pulls fail `unregistered`.
    ///
    /// With `free_name` false a bound name stays reserved for its key (the
    /// real agent can come back with `reclaim`). With `free_name` true the
    /// key binding and the name's hold are dropped too, so anyone may take the
    /// name afterwards.
    ///
    /// # Errors
    ///
    /// `unregistered` when the name is not on the roster; `operator_protected`
    /// for the daemon's own operator agent; `shutting_down`;
    /// `storage_unavailable` when `free_name` is set and the key registry
    /// could not write the release: nothing changed (the agent is still
    /// registered and bound) and the call may be repeated.
    ///
    /// Removal, key release and hold removal are one step under the lock
    /// that registration and reclaim take, so a reclaim racing a delete sees
    /// either the old registration or a free name, never a half-state. The
    /// agent's `/notify` sockets are closed (code 4002), as by a disconnect.
    /// It leaves end-to-end encrypted rooms too: unlike kick-all, which
    /// leaves those rooms alone because their MLS group belongs to the
    /// members, removing the whole agent cannot keep a membership for a
    /// name that is gone.
    pub async fn operator_deregister(
        &self,
        name: &crate::names::AgentName,
        free_name: bool,
    ) -> Result<super::DiscardOutcome, MailErr> {
        let state = self.open()?;
        let key = name.folded();
        let agent = state
            .roster
            .get(&key)
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        if state.residents.read().contains(&key) {
            return Err(MailErr::OperatorProtected {
                agent: agent.name.to_string(),
                room: String::new(),
            });
        }
        let now_ms = self.now_ms();
        let until_ms = now_ms.saturating_add(self.retention().name_hold.as_millis() as u64);
        let fate = if free_name {
            super::state::NameFate::Free
        } else {
            super::state::NameFate::Hold
        };
        // Removal, key release and hold removal are one transition under the
        // lock registration takes; a failed release leaves everything as it
        // was, so the operator can retry.
        let (agent, discarded, room_keys) = state
            .remove_agent_as(
                &key,
                Some(agent.gen),
                until_ms,
                fate,
                super::state::RemoveGuard::default(),
                || self.journal_forget_to(&key),
            )
            .map_err(|e| {
                tracing::warn!(error = ?e, "the key registry could not release the name");
                MailErr::StorageUnavailable {
                    fault: super::StoreFault::Write,
                }
            })?
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        let agent = agent.name.to_string();
        self.store_removal(&key, &room_keys);
        self.telemetry
            .record_event("agent_deregistered", Some(&agent), None, None, now_ms);
        tracing::info!(
            %agent,
            discarded,
            action = if free_name { "delete" } else { "deregister" },
            "agent removed by the operator"
        );
        Ok(super::DiscardOutcome { agent, discarded })
    }

    /// Never let the idle sweep drop `name`: for the daemon's own operator
    /// agent, which acts only when someone uses the dashboard and must not
    /// lose its rooms and roles in between. Leaving the roster on purpose
    /// still works.
    pub fn keep_resident(&self, name: &crate::names::AgentName) {
        self.state.residents.write().insert(name.folded());
    }

    /// Whether `room` exists and, if it does, whether it was founded
    /// end-to-end encrypted (its founder's signed `create` says so; no message
    /// changes it). Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub fn room_encrypted(&self, room: &crate::names::RoomName) -> Result<Option<bool>, MailErr> {
        let state = self.open()?;
        Ok(state.rooms.get(room.folded().as_str()).and_then(|r| {
            let st = r.inner.lock();
            (!st.retired).then(|| st.signed.as_ref().is_some_and(|s| s.secure))
        }))
    }

    /// Whether `room` is a signed room (`Some(true)`), an unsigned one
    /// (`Some(false)`), or does not exist (`None`). The operator acts only in
    /// signed rooms: it signs everything it does. Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub fn room_signed(&self, room: &crate::names::RoomName) -> Result<Option<bool>, MailErr> {
        let state = self.open()?;
        Ok(state.rooms.get(room.folded().as_str()).and_then(|r| {
            let st = r.inner.lock();
            (!st.retired).then(|| st.signed.is_some())
        }))
    }

    /// Up to `limit` newest retained messages of `room`, oldest first, for the
    /// daemon's operator viewer.
    ///
    /// Read-only: never delivers mail, moves any agent's cursor, or refreshes
    /// `last_seen`. Works for public and private rooms alike; end-to-end
    /// encrypted (`mls/`) messages return `encrypted: true` and `text: None`.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed, or `room_not_found` when the
    /// room does not exist or has been retired.
    pub async fn operator_room_messages(
        &self,
        room: &crate::names::RoomName,
        limit: usize,
    ) -> Result<Vec<OperatorRoomMessage>, MailErr> {
        let state = self.open()?;
        let found =
            state
                .rooms
                .get(room.folded().as_str())
                .ok_or_else(|| MailErr::RoomNotFound {
                    room: room.to_string(),
                })?;
        let cap = limit.max(1);
        let (msgs, signed) = {
            let st = found.inner.lock();
            if st.retired {
                return Err(MailErr::RoomNotFound {
                    room: room.to_string(),
                });
            }
            let start = st.log.len().saturating_sub(cap);
            (
                st.log.range(start..).cloned().collect::<Vec<_>>(),
                st.signed.is_some(),
            )
        };
        Ok(msgs
            .iter()
            .map(|m| decode_operator_message(signed, m))
            .collect())
    }
}

fn decode_operator_message(signed: bool, msg: &Msg) -> OperatorRoomMessage {
    let envelope = Envelope::parse(&msg.body).ok();
    let encrypted = envelope
        .as_ref()
        .is_some_and(|e| e.body.starts_with("mls/"));
    let text = match &envelope {
        Some(_) if encrypted => None,
        Some(e) => Some(e.body.to_string()),
        None => Some(msg.body.to_string()),
    };
    let verified = signed && envelope.is_some();
    OperatorRoomMessage {
        id: msg.id,
        from: msg.from.to_string(),
        created_at: rfc3339_ms(msg.created_ms),
        text,
        signed: envelope.is_some(),
        verified,
        encrypted,
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::state::REMOVAL_HOOK;
    use crate::bus::{Bus, Registration};
    use crate::names::AgentName;
    use crate::signed::{reclaim_payload, register_key_payload, Keypair};
    use std::sync::{Arc, Barrier};

    /// A reclaim that starts while the operator's Delete is inside its
    /// membership transition (the hook runs with the registration lock held)
    /// cannot slip in between the removal and the key release: it waits, and
    /// then finds a free name. So the fresh registration is neither bound by
    /// a registry entry the Delete released, nor stripped of its own.
    #[tokio::test]
    async fn test_a_reclaim_started_inside_a_delete_waits_for_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (bus, _) = Bus::new(&dir.path().join("mail"))
            .expect("bus")
            .with_signatures_required()
            .with_key_registry(&dir.path().join("keys.jsonl"))
            .expect("registry");
        let bus = Arc::new(bus);
        let orion = AgentName::parse("Orion").expect("name");
        bus.register(&orion).await.expect("register");
        let keys = Keypair::from_seed([7; 32]);
        let key = keys.public();
        bus.register_key(
            &orion,
            key,
            &keys.sign(&register_key_payload("Orion", &key)),
        )
        .await
        .expect("bind");
        let proof = crate::bus::KeyProof {
            counter: 9,
            signature: keys.sign(&reclaim_payload("Orion", 9)),
        };
        let (handle, at_gate) = (tokio::runtime::Handle::current(), Arc::new(Barrier::new(2)));
        let reclaim = {
            let (bus, orion, at_gate) = (bus.clone(), orion.clone(), at_gate.clone());
            move || {
                std::thread::spawn(move || {
                    at_gate.wait();
                    let opts = Registration {
                        reclaim: true,
                        proof: Some(proof),
                        ..Registration::default()
                    };
                    handle.block_on(bus.register_with(&orion, opts))
                })
            }
        };
        let joined = Arc::new(parking_lot::Mutex::new(None));
        let hook_joined = joined.clone();
        REMOVAL_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                *hook_joined.lock() = Some(reclaim());
                at_gate.wait();
            }));
        });
        bus.operator_deregister(&orion, true).await.expect("delete");
        let outcome = joined
            .lock()
            .take()
            .expect("the hook ran")
            .join()
            .expect("reclaim thread");
        outcome.expect("the free name registers fresh");
        let live = bus.whois(&orion).await.expect("registered");
        assert_eq!(live.public_key, None, "a fresh, unbound registration");
        bus.operator_deregister(&orion, false).await.expect("hold");
        let err = bus.register(&orion).await.expect_err("held");
        assert!(
            matches!(
                err,
                crate::errors::MailboxError::NameTaken {
                    reason: crate::errors::TakenReason::Held { .. },
                    ..
                }
            ),
            "the registry holds no binding: {err:?}"
        );
    }

    fn keyed_bus(dir: &std::path::Path) -> Arc<Bus> {
        let (bus, _) = Bus::new(&dir.join("mail"))
            .expect("bus")
            .with_signatures_required()
            .with_key_registry(&dir.join("keys.jsonl"))
            .expect("registry");
        Arc::new(bus)
    }

    /// A key binding that was past its registration check when a Delete
    /// removed the registration is refused (`unregistered`) and writes no
    /// binding: the registry reopened shows a free name.
    #[tokio::test]
    async fn test_a_key_binding_overlapping_a_delete_leaves_no_binding() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = keyed_bus(dir.path());
        let orion = AgentName::parse("Orion").expect("name");
        bus.register(&orion).await.expect("register");
        crate::bus::state::BIND_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|state| {
                state
                    .remove_agent_as(
                        "orion",
                        None,
                        0,
                        crate::bus::state::NameFate::Free,
                        crate::bus::state::RemoveGuard::default(),
                        || {},
                    )
                    .expect("delete")
                    .expect("was registered");
            }));
        });
        let keys = Keypair::from_seed([8; 32]);
        let key = keys.public();
        let err = bus
            .register_key(
                &orion,
                key,
                &keys.sign(&register_key_payload("Orion", &key)),
            )
            .await
            .expect_err("the registration is gone");
        assert_eq!(err.code(), "unregistered");
        assert!(bus.whois(&orion).await.is_err(), "not on the roster");
        bus.close().await;
        drop(bus);
        let reopened = keyed_bus(dir.path());
        reopened
            .register(&orion)
            .await
            .expect("the registry binds nothing: the name is free");
    }

    /// The name is taken again (a new registration that joins a room and
    /// receives mail) while the old registration's removal is in progress.
    /// The old cleanup (rooms, journal) finishes first and never touches the
    /// new membership or its journaled mail, also after a crash and reopen.
    #[tokio::test]
    async fn test_a_name_reused_during_a_delete_keeps_its_room_and_mail() {
        use crate::bus::{JournalConfig, JournalSync};
        let dir = tempfile::tempdir().expect("tempdir");
        let open = || {
            let config = JournalConfig {
                sync: JournalSync::Full,
                ..JournalConfig::default()
            };
            Arc::new(
                Bus::new(&dir.path().join("mail"))
                    .expect("bus")
                    .with_store(&dir.path().join("mail.db"))
                    .expect("store")
                    .with_journal(config)
                    .expect("journal"),
            )
        };
        let bus = open();
        let (orion, vega) = (
            AgentName::parse("Orion").expect("name"),
            AgentName::parse("Vega").expect("name"),
        );
        let den = crate::names::RoomName::parse("den").expect("room");
        for who in [&orion, &vega] {
            bus.register(who).await.expect("register");
        }
        bus.create_room(&vega, &den, false, None)
            .await
            .expect("room");
        bus.join_room(&orion, &den).await.expect("join");
        let handle = tokio::runtime::Handle::current();
        let (b, o, v, d) = (bus.clone(), orion.clone(), vega.clone(), den.clone());
        let at_gate = Arc::new(Barrier::new(2));
        let reuse = Arc::new(parking_lot::Mutex::new(None));
        let (hook_gate, hook_reuse) = (at_gate.clone(), reuse.clone());
        // Inside the Delete (lock held) the name's next owner starts: it
        // must wait for the whole transition, then find a free name and no
        // stale membership of the old registration.
        REMOVAL_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                *hook_reuse.lock() = Some(std::thread::spawn(move || {
                    hook_gate.wait();
                    handle.block_on(async {
                        b.register(&o).await.expect("the name is free");
                        b.join_room(&o, &d).await.expect("join again");
                        b.send(&v, &o, "fresh".into()).await.expect("send");
                    })
                }));
                at_gate.wait();
            }));
        });
        bus.operator_deregister(&orion, true).await.expect("delete");
        reuse
            .lock()
            .take()
            .expect("the hook ran")
            .join()
            .expect("reuse thread");
        let members = |view: crate::bus::OperatorView| {
            view.rooms
                .iter()
                .find(|r| r.room == "den")
                .map(|r| r.members.iter().any(|m| m.agent == "Orion"))
        };
        assert_eq!(members(bus.operator_view().await.unwrap()), Some(true));
        // Crash: no close, no flush beyond what Full sync committed.
        std::mem::forget(bus);
        let reopened = open();
        assert_eq!(members(reopened.operator_view().await.unwrap()), Some(true));
        let page = reopened.check_inbox(&orion, 0).await.expect("pull");
        let bodies: Vec<_> = page.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["fresh"], "the new registration's mail survived");
    }

    fn dereg_proof(keys: &Keypair, counter: u64) -> crate::bus::KeyProof {
        crate::bus::KeyProof {
            counter,
            signature: keys.sign(&crate::signed::deregister_payload("Orion", counter)),
        }
    }

    fn set_fault(bus: &Bus, on: bool) {
        bus.state
            .keyring
            .as_ref()
            .expect("registry")
            .inject_fault(on);
    }

    /// A key binding that lands after a keyless deregistration was decided
    /// but before the removal (same registration) is not left reserved with
    /// the agent gone: the decision is made again under the lock, finds a
    /// bound name and asks for the proof. The agent stays, and the reopened
    /// registry agrees.
    #[tokio::test]
    async fn test_a_bind_between_the_decision_and_the_removal_is_not_orphaned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = keyed_bus(dir.path());
        let orion = AgentName::parse("Orion").expect("name");
        bus.register(&orion).await.expect("register");
        let keys = Keypair::from_seed([9; 32]);
        let key = keys.public();
        let sig = keys.sign(&register_key_payload("Orion", &key));
        let (b, o) = (bus.clone(), orion.clone());
        let handle = tokio::runtime::Handle::current();
        crate::bus::state::DEREG_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::thread::spawn(move || handle.block_on(b.register_key(&o, key, &sig)))
                    .join()
                    .expect("bind thread")
                    .expect("bound");
            }));
        });
        let outcome = bus.deregister_with(&orion, None).await;
        let live = bus.whois(&orion).await;
        let removed = outcome.is_ok();
        assert_eq!(live.is_err(), removed, "the roster follows the outcome");
        if let Err(e) = outcome {
            assert_eq!(e.code(), "proof_required", "{e:?}");
            assert!(live.expect("still registered").public_key.is_some());
        }
        drop(bus);
        let reopened = keyed_bus(dir.path());
        let reserved = matches!(
            reopened.register(&orion).await,
            Err(crate::errors::MailboxError::NameTaken { .. })
        );
        assert_eq!(
            reserved, !removed,
            "the registry reserves the name exactly when the agent is still bound"
        );
    }

    /// Two overlapping signed deregistrations that both fail on the registry
    /// leave the proof counter where it was: a failure never touches it.
    #[tokio::test]
    async fn test_overlapping_failed_deregisters_leave_the_counter_alone() {
        use std::sync::Barrier;
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = keyed_bus(dir.path());
        let orion = AgentName::parse("Orion").expect("name");
        bus.register(&orion).await.expect("register");
        let keys = Keypair::from_seed([9; 32]);
        let key = keys.public();
        bus.register_key(
            &orion,
            key,
            &keys.sign(&register_key_payload("Orion", &key)),
        )
        .await
        .expect("bind");
        set_fault(&bus, true);
        let (reached, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let handle = tokio::runtime::Handle::current();
        let (b, o, pb) = (bus.clone(), orion.clone(), dereg_proof(&keys, 10));
        let (hook_reached, hook_release) = (reached.clone(), release.clone());
        let second = Arc::new(parking_lot::Mutex::new(None));
        let stored = second.clone();
        crate::bus::state::DEREG_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                // The second request decides inside the first one's window
                // and finishes (failing) after the first has failed.
                *stored.lock() = Some(std::thread::spawn(move || {
                    crate::bus::state::DEREG_HOOK.with(|h| {
                        *h.borrow_mut() = Some(Box::new(move || {
                            hook_reached.wait();
                            hook_release.wait();
                        }));
                    });
                    handle.block_on(b.deregister_with(&o, Some(pb)))
                }));
                reached.wait();
            }));
        });
        let first = bus
            .deregister_with(&orion, Some(dereg_proof(&keys, 5)))
            .await;
        assert_eq!(first.unwrap_err().code(), "storage_unavailable");
        release.wait();
        let second = second
            .lock()
            .take()
            .expect("started")
            .join()
            .expect("thread");
        assert_eq!(second.unwrap_err().code(), "storage_unavailable");
        set_fault(&bus, false);
        let reclaim = Registration {
            reclaim: true,
            proof: Some(crate::bus::KeyProof {
                counter: 1,
                signature: keys.sign(&reclaim_payload("Orion", 1)),
            }),
            ..Registration::default()
        };
        bus.register_with(&orion, reclaim)
            .await
            .expect("counter 1 is still above the untouched counter");
    }

    /// A KeyPackage publish that spends a higher counter between the
    /// removal's check and its commit is not overwritten by the older one:
    /// the hold keeps the highest counter, so a proof the publish already
    /// spent cannot be replayed against the hold.
    #[tokio::test]
    async fn test_a_publish_during_a_deregister_keeps_the_highest_counter() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = keyed_bus(dir.path());
        let orion = AgentName::parse("Orion").expect("name");
        bus.register(&orion).await.expect("register");
        let keys = Keypair::from_seed([9; 32]);
        let key = keys.public();
        bus.register_key(
            &orion,
            key,
            &keys.sign(&register_key_payload("Orion", &key)),
        )
        .await
        .expect("bind");
        let packages = vec![vec![1u8, 2, 3]];
        let sig = keys.sign(&crate::signed::key_packages_payload(
            "Orion", 9, &packages, None,
        ));
        let (b, o) = (bus.clone(), orion.clone());
        let handle = tokio::runtime::Handle::current();
        crate::bus::state::RELEASED_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::thread::spawn(move || {
                    handle.block_on(b.publish_key_packages(&o, 9, packages, None, &sig))
                })
                .join()
                .expect("publish thread")
                .expect("published");
            }));
        });
        bus.deregister_with(&orion, Some(dereg_proof(&keys, 5)))
            .await
            .expect("deregistered");
        let reclaim = |counter: u64| Registration {
            reclaim: true,
            proof: Some(crate::bus::KeyProof {
                counter,
                signature: keys.sign(&reclaim_payload("Orion", counter)),
            }),
            ..Registration::default()
        };
        let replay = bus.register_with(&orion, reclaim(7)).await;
        assert_eq!(
            replay.expect_err("9 was already spent").code(),
            "stale_counter"
        );
        bus.register_with(&orion, reclaim(10))
            .await
            .expect("a higher counter works");
    }
}
