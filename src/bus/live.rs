//! The live tap: what the dashboard's event stream
//! (`GET /dashboard/api/events`) reads from the bus.
//!
//! Two pieces, neither of which sits on a lock the send path already holds:
//!
//! * [`LiveTap`] hands each accepted message to whoever listens. The send
//!   path pays **one relaxed atomic load** while nobody does; while someone
//!   does, one `Arc` clone and one `tokio::sync::broadcast` send. It is
//!   called after every bus lock is released, from the same place the
//!   traffic log and the activity feed are.
//! * [`Bus::live_view`] reads the roster and the rooms for the stream's
//!   snapshot and for its once-per-tick comparison (joins, leaves, presence,
//!   registrations and room changes are found by comparing two views, not by
//!   a hook in every place that changes one). It takes each room's and each
//!   agent's lock once, briefly, and never one the send path holds across an
//!   `await`.
//!
//! Nothing here shows more than the dashboard's activity feed already does:
//! a message's text is only ever [`LiveMessage::preview`], which is `None` for
//! an end-to-end encrypted message.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::broadcast;

use super::clock::rfc3339_ms;
use super::log::Msg;
use super::state::Key;
use super::{Bus, MailErr, MAX_OVERVIEW_AGENTS};

/// How many messages the tap keeps for a listener that is behind. A listener
/// further behind than this misses messages and is told so (`Lagged`), which
/// the dashboard turns into a `resync`.
pub const LIVE_TAP_CAPACITY: usize = 4096;

/// One accepted message, as the live tap hands it on: a pointer to the stored
/// message, nothing copied.
#[derive(Debug, Clone)]
pub struct LiveMessage(Arc<Msg>, super::traffic::Body);

impl LiveMessage {
    /// The message id (the room's or the mailbox's delivery order).
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// The sender, as the roster spells it.
    pub fn from(&self) -> &str {
        &self.0.from
    }

    /// The recipient of a direct message; `None` for a room message.
    pub fn to(&self) -> Option<&str> {
        self.0.room.is_none().then(|| &*self.0.to)
    }

    /// The room of a room message; `None` for a direct message.
    pub fn room(&self) -> Option<&str> {
        self.0.room.as_deref()
    }

    /// When it was accepted, UTC RFC 3339.
    pub fn at(&self) -> String {
        rfc3339_ms(self.0.created_ms)
    }

    /// Milliseconds since the Unix epoch when it was accepted.
    pub fn created_ms(&self) -> u64 {
        self.0.created_ms
    }

    /// Whether the body is end-to-end encrypted (an MLS message): the daemon
    /// cannot read it, and nothing built from this tap may show any of it.
    pub fn encrypted(&self) -> bool {
        crate::signed::Envelope::parse(&self.0.body).is_ok_and(|e| e.body.starts_with("mls/"))
    }

    /// Whether the bus accepted this message through signed admission,
    /// checking the signature and the sender’s bound or pinned key.
    /// Plain sends are unverified regardless of their text.
    pub fn verified(&self) -> bool {
        self.1 == super::traffic::Body::Signed
    }

    /// The start of the text, as the activity feed's preview: the first line,
    /// cut to [`PREVIEW_CHARS`](super::PREVIEW_CHARS) characters. `None` for
    /// an end-to-end encrypted message.
    pub fn preview(&self) -> Option<String> {
        let envelope = crate::signed::Envelope::parse(&self.0.body).ok();
        match envelope {
            None => Some(super::traffic::preview(&self.0.body)),
            Some(e) if !e.body.starts_with("mls/") => Some(super::traffic::preview(e.body)),
            Some(_) => None,
        }
    }
}

/// The hand-off of accepted messages to the dashboard's event stream.
///
/// Off until a [`LiveGuard`] exists, so a daemon with no stream open pays one
/// relaxed load per message. The count of guards is shared by every dashboard
/// listener on the bus (the loopback one and the remote one each have their
/// own stream hub), so the tap goes off only when the last stream anywhere
/// has closed, and [`Bus::live_subscribe`] enforces one daemon-wide cap.
#[derive(Debug)]
pub(super) struct LiveTap {
    streams: AtomicUsize,
    tx: broadcast::Sender<LiveMessage>,
}

impl Default for LiveTap {
    fn default() -> Self {
        Self {
            streams: AtomicUsize::new(0),
            tx: broadcast::channel(LIVE_TAP_CAPACITY).0,
        }
    }
}

impl LiveTap {
    /// Offer `msg` to the listeners: nothing when none is wanted.
    #[inline]
    pub(super) fn offer(&self, msg: &Arc<Msg>, body: super::traffic::Body) {
        if self.streams.load(Ordering::Relaxed) != 0 {
            // No receiver is not an error worth reporting.
            let _ = self.tx.send(LiveMessage(msg.clone(), body));
        }
    }
}

/// A claim on the live tap, held by one open event stream. The tap is on
/// while any guard exists, on any listener; dropping the last one turns it
/// off. Made by [`Bus::live_subscribe`].
pub struct LiveGuard(Arc<Bus>);

impl std::fmt::Debug for LiveGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveGuard")
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.traffic.tap.streams.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One registered agent, as the live view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAgent {
    /// The name as registered.
    pub name: String,
    /// The provider it registered with, if any.
    pub provider: Option<String>,
    /// The harness it registered with, if any.
    pub harness: Option<String>,
    /// The model it registered with, if any.
    pub model: Option<String>,
    /// Whether anything is attending to its mail right now.
    pub listening: bool,
    /// Whether the dashboards draw it awake: listening, or any request within
    /// [`ACTIVE_WINDOW`](super::ACTIVE_WINDOW). Re-judged at every sample, so
    /// it lapses by itself when the agent goes quiet.
    pub awake: bool,
    /// Whole seconds since its last request.
    pub active_ago_secs: u64,
    /// Open `/notify` watchers (what an agent's Monitor tool holds).
    pub watchers: usize,
    /// Whether the name looks shared (see [`Presence::shared`](super::Presence::shared)).
    pub shared: bool,
    /// Chain of command role.
    pub role: super::AgentRole,
    /// Whether it is a lead (see [`AgentRole`](super::AgentRole)).
    pub lead: bool,
}

/// One room, as the live view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRoom {
    /// The room's name as created.
    pub name: String,
    /// Members, sorted by name.
    pub members: Vec<String>,
    /// Members that are admins (or the operator), sorted by name. Empty in a
    /// room from before rooms were signed.
    pub admins: Vec<String>,
    /// Invite-only.
    pub private: bool,
    /// End-to-end encrypted.
    pub secure: bool,
    /// Paused by an admin.
    pub paused: bool,
    /// The id of the newest message in the room, 0 when it has none.
    pub last_id: u64,
    /// The signed counter of the room's founding operation, microseconds on
    /// the founder's clock for this crate's clients; `None` in a room from
    /// before rooms were signed.
    pub founded: Option<u64>,
    /// The room's active topics, by id; always empty in an end-to-end
    /// encrypted room.
    pub topics: Vec<crate::topics::Topic>,
    /// Which system room this is; `None` for an ordinary room.
    pub system: Option<super::SystemRoom>,
}

/// The roster and the rooms at one moment, for the event stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveView {
    /// Registered agents, sorted by name: the first [`MAX_OVERVIEW_AGENTS`].
    pub agents: Vec<LiveAgent>,
    /// Rooms, sorted by name, not counting retired ones.
    pub rooms: Vec<LiveRoom>,
    /// Names (folded) of rooms set aside, so a vanished room can be told
    /// from a deleted one.
    pub set_aside: Vec<String>,
}

impl LiveView {
    /// Whether `room` is one of the rooms set aside (so that a room that
    /// left the live set was quarantined, not deleted).
    pub fn was_set_aside(&self, room: &str) -> bool {
        let key = Key::fold(room);
        self.set_aside.iter().any(|n| n == key.as_str())
    }
}

impl Bus {
    /// Claim the live tap for one event stream: the tap hands accepted
    /// messages to [`live_messages`](Self::live_messages) receivers until the
    /// last [`LiveGuard`] is dropped. At most `max` guards exist at once, on
    /// every listener together; `None` when that many already do. Off, a
    /// send pays one relaxed load for the tap.
    pub fn live_subscribe(self: &Arc<Self>, max: usize) -> Option<LiveGuard> {
        let streams = &self.traffic.tap.streams;
        let mut open = streams.load(Ordering::Acquire);
        loop {
            if open >= max {
                return None;
            }
            match streams.compare_exchange_weak(open, open + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(LiveGuard(self.clone())),
                Err(now) => open = now,
            }
        }
    }

    /// How many [`LiveGuard`]s exist: the event streams open on every
    /// listener.
    pub fn live_streams(&self) -> usize {
        self.traffic.tap.streams.load(Ordering::Acquire)
    }

    /// A receiver of the messages accepted while a [`LiveGuard`] exists
    /// ([`live_subscribe`](Self::live_subscribe)), oldest first. A receiver
    /// more than [`LIVE_TAP_CAPACITY`] behind gets `Lagged`.
    pub fn live_messages(&self) -> broadcast::Receiver<LiveMessage> {
        self.traffic.tap.tx.subscribe()
    }

    /// The roster and the rooms now. Read-only.
    ///
    /// # Errors
    ///
    /// `shutting_down` once the bus is closed.
    pub fn live_view(&self) -> Result<LiveView, MailErr> {
        let state = self.open()?;
        let now = self.now_ms();
        let agents = state
            .agents_page(None, MAX_OVERVIEW_AGENTS)
            .0
            .iter()
            .map(|a| {
                let st = a.inner.lock();
                let presence = a.signal.presence().with_activity(st.last_seen_ms, now);
                LiveAgent {
                    name: a.name.to_string(),
                    provider: st.provider.clone(),
                    harness: st.harness_name.clone(),
                    model: st.model_name.clone(),
                    listening: presence.listening,
                    awake: presence.awake(),
                    active_ago_secs: presence.active_ago_secs,
                    watchers: presence.watchers,
                    shared: presence.shared(),
                    role: st.role,
                    lead: st.role == super::AgentRole::Lead,
                }
            })
            .collect();
        let mut rooms: Vec<LiveRoom> = state
            .rooms
            .entries()
            .into_iter()
            .filter_map(|(_, room)| {
                let (mut seated, secure, paused, last_id, founded, topics) = {
                    let st = room.inner.lock();
                    if st.retired {
                        return None;
                    }
                    let signed = st.signed.as_ref();
                    let seated: Vec<(Arc<str>, bool)> = st
                        .members
                        .iter()
                        .map(|(key, m)| {
                            (
                                Arc::clone(&m.name),
                                signed.is_some_and(|s| s.role_of(key) != super::Role::Participant),
                            )
                        })
                        .collect();
                    let secure = signed.is_some_and(|s| s.secure);
                    let paused = signed.is_some_and(|s| s.paused);
                    let last_id = st
                        .log
                        .iter()
                        .rev()
                        .find(|m| !m.is_dead())
                        .map_or(0, |m| m.id);
                    let founded = signed.and_then(|s| s.founded_at());
                    let topics = if secure {
                        Vec::new()
                    } else {
                        st.topics.list.clone()
                    };
                    (seated, secure, paused, last_id, founded, topics)
                };
                seated.sort_unstable_by(|(a, _), (b, _)| {
                    Key::fold(a).as_str().cmp(Key::fold(b).as_str())
                });
                let admins = seated
                    .iter()
                    .filter(|(_, is_admin)| *is_admin)
                    .map(|(name, _)| name.to_string())
                    .collect();
                let members = seated
                    .into_iter()
                    .map(|(name, _)| name.to_string())
                    .collect();
                Some(LiveRoom {
                    name: room.name.to_string(),
                    members,
                    admins,
                    private: room.private,
                    secure,
                    paused,
                    last_id,
                    founded,
                    topics,
                    system: room.system,
                })
            })
            .collect();
        rooms.sort_by_cached_key(|r| r.name.to_ascii_lowercase());
        let set_aside = state
            .set_aside
            .lock()
            .iter()
            .filter_map(|rec| rec.get("name").and_then(|n| n.as_str()))
            .map(|n| Key::fold(n).as_str().to_string())
            .collect();
        Ok(LiveView {
            agents,
            rooms,
            set_aside,
        })
    }
}
