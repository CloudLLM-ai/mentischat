//! The operator's view of the whole mailbox, for the web dashboard: every
//! agent with its key fingerprint, and every room (private ones included)
//! with its members, roles, invitations and bans.
//!
//! Read-only: building it never delivers anything, moves a cursor or touches
//! `last_seen`. It holds no message text.

use std::sync::Arc;

use serde::Serialize;

use super::clock::rfc3339_ms;
use super::log::Msg;
use super::signed::{Ban, OperatorId, Role, Seating};
use super::state::Key;
use super::{roster_row, Bus, MailErr, Stats, MAX_OVERVIEW_AGENTS};
use crate::signed::Envelope;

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
    /// Whole seconds since it was last seen.
    pub seen_secs_ago: i64,
    /// Messages waiting for it, direct and room, including those a stream
    /// has taken and it has not acknowledged (the roster's count).
    pub queued: i64,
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
    /// It carries MLS Commits: its bodies are end-to-end encrypted.
    pub encrypted: bool,
    /// Members sorted by name.
    pub members: Vec<OperatorMember>,
    /// Names invited and not yet joined, sorted.
    pub invited: Vec<String>,
    /// Bans, sorted by name.
    pub banned: Vec<Ban>,
    /// Messages the room still holds.
    pub messages: usize,
    /// An admin paused it: only admins can speak and nobody can join.
    pub paused: bool,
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
    /// True when the signed envelope verified against the room and sender.
    pub verified: bool,
    /// True when the body is end-to-end encrypted (`mls/`).
    pub encrypted: bool,
}

/// Everything the dashboard's overview shows, in one read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorView {
    /// The first [`MAX_OVERVIEW_AGENTS`] agents, sorted by name.
    pub agents: Vec<OperatorAgent>,
    /// Agents on the roster in all.
    pub agents_total: usize,
    /// Every room, sorted by name.
    pub rooms: Vec<OperatorRoom>,
    /// Messages sent since the daemon started.
    pub messages_sent: u64,
    /// Unread messages held.
    pub unread: i64,
    /// Read messages kept for `history`.
    pub read: i64,
    /// Whether every write must be signed.
    pub signatures_required: bool,
}

/// What [`Bus::seat_operator`] did across the rooms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperatorSeating {
    /// Rooms that exist.
    pub rooms: usize,
    /// Rooms the operator was seated in, or made admin of, just now.
    pub changed: usize,
    /// End-to-end encrypted rooms, where the operator has no automatic place.
    pub secure: usize,
    /// Rooms at their member cap, which the operator could not be added to.
    pub full: usize,
}

/// A room the operator is in, as [`Bus::operator_rooms`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorRoomRef {
    /// The room's name.
    pub room: String,
    /// It is end-to-end encrypted: the operator cannot post to it for the
    /// daemon, because that would need the members' group keys.
    pub encrypted: bool,
}

impl Bus {
    /// Tell the bus who its operator is: the daemon's own agent, `name`,
    /// whose bound key is `key`. From then on the room rules treat it as the
    /// administrator of every room that is not end-to-end encrypted: it
    /// cannot be removed, banned or demoted (`operator_protected`), no ban
    /// applies to its name or key, and it may join any such room without an
    /// invitation. It is not yet *in* those rooms: call
    /// [`seat_operator`](Self::seat_operator) once the agent is on the roster,
    /// which the dashboard's operator does by itself.
    ///
    /// Set once per bus, after the saved state is restored; a replay never
    /// knows the operator, so a journal replays the same whoever it is now.
    /// Returns false when an operator was already set (the first one stays).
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
    /// assert!(bus.set_operator(&name, key));
    /// assert!(!bus.set_operator(&name, key), "the first operator stays");
    /// ```
    pub fn set_operator(
        &self,
        name: &crate::names::AgentName,
        key: crate::signed::PublicKey,
    ) -> bool {
        self.state
            .operator
            .set(OperatorId {
                name: name.folded(),
                key,
            })
            .is_ok()
    }

    /// Whether `name` is the operator this bus was told about.
    pub fn is_operator(&self, name: &crate::names::AgentName) -> bool {
        self.state
            .operator
            .get()
            .is_some_and(|op| op.name == name.folded())
    }

    /// Bring every room in line with the operator: seat it in each room that
    /// is not end-to-end encrypted (a member, admin by grant, journaled in
    /// signed rooms), take back authority granted to any other name or key
    /// (the operator was renamed), and lift bans that name it. Idempotent;
    /// the daemon runs it at start, and a new room does the same for itself
    /// when it is created. A no-op until [`set_operator`](Self::set_operator)
    /// and while the operator's name is not on the roster under its key.
    pub fn seat_operator(&self) -> OperatorSeating {
        let state = &self.state;
        let mut report = OperatorSeating::default();
        for (key, room) in state.rooms.entries() {
            let (changed, seating) = state.adopt_operator_in(&room);
            report.rooms += 1;
            match seating {
                Seating::Secure => report.secure += 1,
                Seating::Full => report.full += 1,
                _ => {}
            }
            if changed {
                report.changed += 1;
                self.persist_room_by_key(&key);
            }
        }
        report
    }

    /// The rooms `name` is a member of, sorted by name, with whether each is
    /// end-to-end encrypted. Read-only.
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
                    encrypted: st.signed.as_ref().is_some_and(|s| s.epoch > 0),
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

    /// The operator's view of every agent and room. Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub async fn operator_view(&self) -> Result<OperatorView, MailErr> {
        let now = self.now_ms();
        let Stats { unread, read, .. } = self.stats().await?;
        let state = self.open()?;
        let agents = state
            .agents_page(None, MAX_OVERVIEW_AGENTS)
            .0
            .iter()
            .map(|a| {
                let row = roster_row(state, a);
                let st = a.inner.lock();
                OperatorAgent {
                    name: row.name,
                    provider: row.provider,
                    description: row.description,
                    model_name: row.model_name,
                    model_version: row.model_version,
                    harness_name: row.harness_name,
                    harness_version: row.harness_version,
                    seen_secs_ago: (now / 1000).saturating_sub(row.last_seen_ms / 1000) as i64,
                    queued: row.queued,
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
                    encrypted: signed.is_some_and(|s| s.epoch > 0),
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
                    paused: signed.is_some_and(|s| s.paused),
                })
            })
            .collect();
        rooms.sort_by_key(|r| r.room.to_ascii_lowercase());
        Ok(OperatorView {
            agents,
            agents_total: state.roster.len(),
            rooms,
            messages_sent: state.messages_sent(),
            unread,
            read,
            signatures_required: state.require_signatures,
        })
    }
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
            .remove_agent(&key, Some(agent.gen), until_ms)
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

    /// Never let the idle sweep drop `name`: for the daemon's own operator
    /// agent, which acts only when someone uses the dashboard and must not
    /// lose its rooms and roles in between. Leaving the roster on purpose
    /// still works.
    pub fn keep_resident(&self, name: &crate::names::AgentName) {
        self.state.residents.write().insert(name.folded());
    }

    /// Whether `room` exists and, if it does, whether it is end-to-end
    /// encrypted (it has carried an MLS Commit). Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub fn room_encrypted(&self, room: &crate::names::RoomName) -> Result<Option<bool>, MailErr> {
        let state = self.open()?;
        Ok(state.rooms.get(room.folded().as_str()).and_then(|r| {
            let st = r.inner.lock();
            (!st.retired).then(|| st.signed.as_ref().is_some_and(|s| s.epoch > 0))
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
        let canonical = found.name.to_string();
        let cap = limit.max(1);
        let msgs: Vec<Arc<Msg>> = {
            let st = found.inner.lock();
            if st.retired {
                return Err(MailErr::RoomNotFound {
                    room: room.to_string(),
                });
            }
            let start = st.log.len().saturating_sub(cap);
            st.log.range(start..).cloned().collect()
        };
        Ok(msgs
            .iter()
            .map(|m| decode_operator_message(&canonical, m))
            .collect())
    }
}

fn decode_operator_message(room: &str, msg: &Msg) -> OperatorRoomMessage {
    let envelope = Envelope::parse(&msg.body).ok();
    let encrypted = envelope
        .as_ref()
        .is_some_and(|e| e.body.starts_with("mls/"));
    let text = match &envelope {
        Some(_) if encrypted => None,
        Some(e) => Some(e.body.to_string()),
        None => Some(msg.body.to_string()),
    };
    let verified = envelope
        .as_ref()
        .is_some_and(|e| e.verify(room, &msg.from).is_ok());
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
