//! Notify sockets: a read-only way to learn that mail is waiting, so an idle
//! agent can be woken without anything being delivered to it.
//!
//! A [`NotifySession`] is one open `GET /notify` socket. It is *not* a
//! stream: it never leases, reads, acknowledges or marks anything, so mail
//! stays unread for `check_inbox`, which still hands each message out
//! exactly once. All it does is
//!
//! - count as something attending to the agent's mail: a send to the agent
//!   reports `notified` in its receipt, and the idle sweep leaves the agent
//!   on the roster, as for a parked pull;
//! - hear every send to the agent (through a [`tokio::sync::watch`] counter
//!   in the agent's signal, so it never takes a wake away from a parked pull
//!   or a stream, which share a [`tokio::sync::Notify`] that wakes only
//!   one);
//! - summarize what is waiting ([`Bus::notify_digest`]): the count, who from,
//!   which rooms, and the newest id, counting mail an open stream has leased
//!   and the agent has not acknowledged. Never a body, so secure-room
//!   ciphertext and the delivery contract are untouched.
//!
//! Up to [`MAX_NOTIFY_PER_AGENT`] sockets may be open for one name; they
//! coexist with each other, with a stream and with parked pulls.

use std::sync::Arc;

use tokio::sync::watch;

use super::park::WatchGuard;
use super::state::{Agent, Key, State};
use super::{Bus, MailErr, MAX_DIGEST_NAMES, MAX_NOTIFY_PER_AGENT};
use crate::names::AgentName;

/// What is waiting for an agent, as a notify frame reports it: a summary,
/// never message bodies.
///
/// Counts what `check_inbox` would return now plus the mail an open stream has
/// leased and the agent has not acknowledged. A direct lease counts until it
/// is acknowledged; a room lease only during the membership it was leased
/// under, so leaving, the room's deletion and a rejoin do not revive it. The
/// leases of one membership are counted from one snapshot of it: all or none.
/// Mail the agent sent itself is never counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailDigest {
    /// Waiting messages, direct and room together, leased mail included.
    /// Exact.
    pub unread: usize,
    /// Up to [`MAX_DIGEST_NAMES`] distinct senders, direct mail first, then
    /// room mail by room.
    pub from: Vec<String>,
    /// Up to [`MAX_DIGEST_NAMES`] names of rooms with waiting mail, as the
    /// rooms were created.
    pub rooms: Vec<String>,
    /// Id of the newest waiting message (0 when `unread` is 0). Two digests
    /// with the same `newest` and no `check_inbox` between them describe the
    /// same mail, which is how a socket avoids telling the agent twice.
    pub newest: u64,
}

/// One open notify socket for an agent. Dropping it, however the socket ends,
/// frees its slot and stops it counting as attending to the agent's mail.
#[derive(Debug)]
pub struct NotifySession {
    agent: Arc<Agent>,
    kicked: watch::Receiver<u64>,
    _watch: WatchGuard,
}

impl NotifySession {
    /// The agent's name as registered.
    pub fn name(&self) -> &str {
        &self.agent.name
    }

    /// A receiver that resolves ([`watch::Receiver::changed`]) when something
    /// happened to the agent since it last looked: mail landed, the agent
    /// left the roster, or the bus closed. Several events between two looks
    /// resolve once, which is the first level of coalescing. It starts out
    /// having seen everything so far, so take it *before* the first
    /// [`Bus::notify_digest`]: a send in between is then not missed.
    pub fn events(&self) -> watch::Receiver<u64> {
        self.agent.signal.subscribe()
    }

    /// A receiver that resolves ([`watch::Receiver::changed`]) when the
    /// operator disconnects this agent (see [`Bus::disconnect_agent`]): the
    /// socket should close. The agent stays registered and may reconnect.
    pub fn disconnected(&self) -> watch::Receiver<u64> {
        self.kicked.clone()
    }
}

impl Bus {
    /// Open a notify socket for `name`.
    ///
    /// Counts as attending to the agent's mail from now on. Takes nothing
    /// from the inbox. Also marks the agent as seen, so the idle sweep
    /// cannot drop it between sockets (see [`Bus::notify_touch`]).
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`; `too_many_waiters` when
    /// [`MAX_NOTIFY_PER_AGENT`] notify sockets are already open for this name.
    pub fn open_notify(&self, name: &AgentName) -> Result<NotifySession, MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let watch =
            WatchGuard::try_new(agent.signal.clone(), MAX_NOTIFY_PER_AGENT).map_err(|open| {
                MailErr::TooManyWaiters {
                    agent: agent.name.to_string(),
                    waiting: open,
                }
            })?;
        self.notify_touch_agent(&agent);
        Ok(NotifySession {
            kicked: agent.signal.subscribe_kick(),
            agent,
            _watch: watch,
        })
    }

    /// Summarize the mail waiting for `session`'s agent without taking,
    /// leasing, reading or marking any of it.
    ///
    /// # Errors
    ///
    /// `shutting_down`; `unregistered` when the agent has left the roster.
    pub fn notify_digest(&self, session: &NotifySession) -> Result<MailDigest, MailErr> {
        let state = self.open()?;
        state
            .digest(&session.agent)
            .ok_or_else(|| state.unregistered(&session.agent.name))
    }

    /// Mark `session`'s agent as seen now. A socket calls this on every ping
    /// so that, when it closes, the agent's last-seen time is recent and the
    /// idle sweep does not drop the agent in the gap before it re-arms.
    pub fn notify_touch(&self, session: &NotifySession) {
        self.notify_touch_agent(&session.agent);
    }

    fn notify_touch_agent(&self, agent: &Agent) {
        let mut st = agent.inner.lock();
        if !st.removed {
            st.last_seen_ms = self.now_ms();
        }
    }
}

impl State {
    /// [`MailDigest`] of the mail waiting for `agent`; `None` when it has
    /// left.
    ///
    /// Locks the agent, copies what it needs (asking the rooms of leased posts
    /// whether they still count), and releases it before reading any room's
    /// mail (a room's lock is taken after an agent's, never held across
    /// another).
    fn digest(&self, agent: &Arc<Agent>) -> Option<MailDigest> {
        let (direct, leased, rooms) = {
            let st = agent.inner.lock();
            if st.removed {
                return None;
            }
            let direct: Vec<(u64, Arc<str>)> =
                st.unread.iter().map(|m| (m.id, m.from.clone())).collect();
            // Mail a `/ws` stream has taken is still unread until it is
            // acknowledged, so it is still waiting for the agent: without it
            // a watcher beside a stream (every client since 0.3.0) never
            // sees the mail the stream took and never wakes anyone.
            // A room post of a membership that has ended is not.
            let leased: Vec<(u64, Arc<str>, Option<Arc<str>>)> = st
                .waiting_leases(agent)
                .into_iter()
                .map(|l| {
                    (
                        l.msg.id,
                        l.msg.from.clone(),
                        l.room.as_ref().map(|r| r.name.clone()),
                    )
                })
                .collect();
            (direct, leased, st.rooms.clone())
        };
        let mut digest = MailDigest {
            unread: direct.len() + leased.len(),
            from: Vec::new(),
            rooms: Vec::new(),
            newest: direct
                .iter()
                .map(|(id, _)| *id)
                .chain(leased.iter().map(|(id, _, _)| *id))
                .max()
                .unwrap_or(0),
        };
        let add_sender = |from: &mut Vec<String>, sender: &str| {
            if from.len() < MAX_DIGEST_NAMES && !from.iter().any(|f| f.eq_ignore_ascii_case(sender))
            {
                from.push(sender.to_string());
            }
        };
        for (_, from) in &direct {
            add_sender(&mut digest.from, from);
        }
        for (_, from, room) in &leased {
            add_sender(&mut digest.from, from);
            if let Some(room) = room {
                if digest.rooms.len() < MAX_DIGEST_NAMES
                    && !digest.rooms.iter().any(|r| r.as_str() == &**room)
                {
                    digest.rooms.push(room.to_string());
                }
            }
        }
        for room in rooms {
            let Some(seen) = room.digest(agent) else {
                continue;
            };
            digest.unread += seen.unread;
            digest.newest = digest.newest.max(seen.newest);
            if digest.rooms.len() < MAX_DIGEST_NAMES
                && !digest.rooms.iter().any(|r| r.as_str() == &*room.name)
            {
                digest.rooms.push(room.name.to_string());
            }
            for sender in &seen.senders {
                add_sender(&mut digest.from, sender);
            }
        }
        Some(digest)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::bus::state::{Key, LEASE_CHECK_HOOK};
    use crate::bus::{Bus, StreamSession};
    use crate::names::{AgentName, RoomName};

    fn who(s: &str) -> AgentName {
        AgentName::parse(s).expect("name")
    }

    /// A bus where `b`, in room `r`, has had two posts of `a` leased by a
    /// stream and acknowledged neither.
    async fn two_leased_posts() -> (tempfile::TempDir, Arc<Bus>, StreamSession) {
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = Arc::new(Bus::new(&dir.path().join("mail")).expect("bus"));
        let r = RoomName::parse("r").expect("room");
        for n in ["a", "b"] {
            bus.register(&who(n)).await.expect("register");
        }
        bus.create_room(&who("a"), &r, false, None)
            .await
            .expect("create");
        bus.join_room(&who("b"), &r).await.expect("join");
        let stream = bus.open_stream(&who("b")).expect("stream");
        for body in ["p1", "p2"] {
            bus.send_room(&who("a"), &r, body.into())
                .await
                .expect("post");
        }
        let pushed = bus.stream_push(&stream).expect("push").expect("mail");
        assert_eq!(pushed.messages.len(), 2);
        // The caller keeps the stream: it holds the lease for the test's length.
        (dir, bus, stream)
    }

    /// Arm the seam: when the counting pass has read the room's answer for the
    /// first lease, `b` leaves the room on another thread, and the pass waits
    /// until the room has dropped the member. The thread's last step takes
    /// `b`'s lock, which the pass holds, so it finishes after the pass.
    fn leave_during_the_count(
        bus: &Arc<Bus>,
    ) -> Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>> {
        let slot = Arc::new(std::sync::Mutex::new(None));
        let (bus, out) = (bus.clone(), slot.clone());
        LEASE_CHECK_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let r = RoomName::parse("r").expect("room");
                // Not `active`: it takes b's lock, which the pass holds.
                let state = bus.open().expect("open");
                let room = state.live_room(&r).expect("room");
                let leaver = {
                    let (bus, r) = (bus.clone(), r.clone());
                    std::thread::spawn(move || {
                        let state = bus.open().expect("open");
                        let agent = state.agent("b", Key::fold("b").as_str()).expect("agent");
                        state.leave_room(&agent, &r).expect("leave");
                    })
                };
                // The pass holds b's lock while it waits here, so a leaver
                // that panics or blocks must fail the test, not hang it: the
                // panic unwinds out of the hook and releases the lock.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while room
                    .inner
                    .lock()
                    .members
                    .get(Key::fold("b").as_str())
                    .is_some()
                {
                    assert!(!leaver.is_finished(), "the leaver ended without leaving");
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the leaver did not remove b from the room in time"
                    );
                    std::thread::yield_now();
                }
                *out.lock().expect("slot") = Some(leaver);
            }));
        });
        slot
    }

    /// A leave that lands between two leased posts of one membership, while
    /// the digest is counting, cannot split them: both count or neither.
    #[tokio::test]
    async fn test_a_leave_during_the_digest_does_not_split_a_membership() {
        let (_d, bus, _stream) = two_leased_posts().await;
        let slot = leave_during_the_count(&bus);
        let watcher = bus.open_notify(&who("b")).expect("watch");
        let digest = bus.notify_digest(&watcher).expect("digest");
        assert!(
            digest.unread == 0 || digest.unread == 2,
            "a partial snapshot of one membership: {}",
            digest.unread
        );
        let leaver = slot.lock().expect("slot").take().expect("hook ran");
        leaver.join().expect("leaver");
        assert_eq!(bus.notify_digest(&watcher).expect("digest").unread, 0);
    }

    /// The same for the roster's `queued`.
    #[tokio::test]
    async fn test_a_leave_during_the_roster_does_not_split_a_membership() {
        let (_d, bus, _stream) = two_leased_posts().await;
        let slot = leave_during_the_count(&bus);
        let roster = bus.list_agents().await.expect("roster");
        let queued = roster
            .agents
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("b"))
            .map(|a| a.queued);
        assert!(
            matches!(queued, Some(0 | 2)),
            "a partial snapshot: {queued:?}"
        );
        let leaver = slot.lock().expect("slot").take().expect("hook ran");
        leaver.join().expect("leaver");
    }
}
