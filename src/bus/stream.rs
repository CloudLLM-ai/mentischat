//! Streams: a long-lived delivery path for one agent, used by the WebSocket
//! route. Mail is pushed as it lands instead of waiting for a pull, without
//! weakening "each message is handed out once".
//!
//! A pushed message is *leased*, not read: direct mail moves from the agent's
//! unread queue to its lease list (still unread, so `history` shows it as
//! the recipient's unread mail and the per-name cap still counts it), and a
//! room message is taken by the member's cursor with its id remembered.
//! `check_inbox` never sees leased mail. An acknowledgement (cumulative, by
//! id) marks the direct mail read at the ack time and forgets the leases.
//! When the stream ends, however it ends, what was not acknowledged goes
//! back: direct mail to the front of the unread queue in order, room mail by
//! winding the cursor back (messages the room pushed out meanwhile count as
//! `skipped`). At most [`MAX_STREAM_IN_FLIGHT`] messages and
//! [`MAX_STREAM_BYTES`] bytes are in flight, so a slow reader costs a bounded
//! amount and pushing pauses until acks free the window.
//!
//! An HTTP pull can lease the same way (see [`Bus::check_inbox_leased`]): the
//! mail sits in the same lease list, tagged with an expiry instead of a
//! stream, so the stream's end or takeover leaves it alone, an
//! acknowledgement through [`Bus::ack_pull`] settles it, and a lapsed one goes
//! back as unread, in order, like a stream's.
//!
//! A stream counts as a parked pull for as long as it lives: sends wake it
//! through the agent's `Notify`, the idle sweep leaves its agent alone, and,
//! as for pulls, it is counted before it looks for mail so no send is missed.
//! A new stream for the same agent takes over: it takes the old stream's
//! leases back first and the old stream's later calls do nothing.

use std::sync::Arc;

use tokio::sync::futures::Notified;

use super::clock::Clock;
use super::lease;
use super::log::Msg;
use super::park::ParkGuard;
use super::state::{Agent, AgentState, Key, Page, State, Take};
use super::{Bus, MailErr, Message, SessionId, MAX_STREAM_BYTES, MAX_STREAM_IN_FLIGHT};
use crate::names::AgentName;

/// One open stream. Dropping it returns whatever it had not had acknowledged.
pub struct StreamSession {
    agent: Arc<Agent>,
    epoch: u64,
    clock: Clock,
    _parked: ParkGuard,
}

/// Why [`State::stream_open`] refused.
enum OpenErr {
    /// The agent has left the roster.
    Gone,
    /// Another session holds the inbox lease; retry in this many ms.
    Leased(u64),
}

/// What a push carries.
#[derive(Debug)]
pub struct Push {
    /// Direct and room messages together, oldest first by id, none read yet.
    pub messages: Vec<Message>,
    /// Room messages lost to rooms filling up since the stream last heard.
    pub skipped: u64,
}

/// A push already serialized: the whole `messages` frame as JSON text.
#[derive(Debug)]
pub struct PushFrame {
    /// `{"messages":[...],"type":"messages"}`; empty when only `skipped` is set.
    pub json: String,
    /// Messages in the frame.
    pub count: usize,
    /// Room messages lost to rooms filling up since the stream last heard.
    pub skipped: u64,
}

impl StreamSession {
    /// The agent's name as registered.
    pub fn name(&self) -> &str {
        &self.agent.name
    }

    /// Completes when mail may have landed. Create and `enable` it before
    /// calling [`Bus::stream_push`], so a send in between is not missed.
    pub fn wake(&self) -> Notified<'_> {
        self.agent.signal.notify.notified()
    }

    /// Completes when a newer stream takes over. Create and `enable` it before
    /// checking [`taken_over`](Self::taken_over).
    pub fn takeover(&self) -> Notified<'_> {
        self.agent.takeover.notified()
    }

    /// True once a newer stream for the same agent has taken over.
    pub fn taken_over(&self) -> bool {
        self.agent.inner.lock().stream_epoch != self.epoch
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        let restored = {
            let mut st = self.agent.inner.lock();
            if st.stream_epoch == self.epoch {
                let restored = release(&self.agent, &mut st, Release::Streams);
                // The lease outlives the stream by a grace, so the session that
                // reconnects keeps its place and nobody else slips in between.
                st.lease.close(self.clock.now_ms());
                restored && !st.removed
            } else {
                false
            }
        };
        if restored {
            self.agent.signal.notify.notify_one();
            self.agent.signal.ring();
        }
    }
}

/// Which leases [`release`] takes back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Release {
    /// Only what a stream pushed: its end or a newer stream's takeover.
    Streams,
    /// Everything, HTTP pull leases too: a key rotation or a shutdown snapshot.
    All,
}

/// Return the leases of `agent` that `which` names (its state `st` locked by
/// the caller): direct mail merged back into the unread queue in id order, room
/// mail by rewinding the member's cursor. Returns `true` when at least one
/// direct or live room message became deliverable again.
fn release(agent: &Agent, st: &mut AgentState, which: Release) -> bool {
    let (back, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut st.leased)
        .into_iter()
        .partition(|l| which == Release::All || l.expires_ms.is_none());
    st.leased_bytes = kept.iter().map(|l| l.msg.page_len()).sum();
    st.leased = kept;
    give_back(agent, st, back)
}

/// Hand every pull lease of `agent` whose time has come at `now_ms` back to
/// the unread queue (its state `st` locked by the caller). Returns whether
/// any went back, so a caller that is not itself about to read can wake the
/// agent.
pub(super) fn expire_pull_leases(agent: &Agent, st: &mut AgentState, now_ms: u64) -> bool {
    let (back, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut st.leased)
        .into_iter()
        .partition(|l| l.expires_ms.is_some_and(|at| at <= now_ms));
    st.leased_bytes = kept.iter().map(|l| l.msg.page_len()).sum();
    st.leased = kept;
    give_back(agent, st, back)
}

/// Put `leased` (already out of `st.leased`) back where it came from. Returns
/// `true` when at least one direct message or live room membership was
/// restored.
fn give_back(agent: &Agent, st: &mut AgentState, leased: Vec<super::state::Leased>) -> bool {
    let mut direct = Vec::new();
    let mut rooms: Vec<(Arc<super::rooms::Room>, u64, Vec<u64>)> = Vec::new();
    for lease in leased {
        match lease.room {
            None => direct.push(lease.msg),
            Some(room) => match rooms
                .iter_mut()
                .find(|(r, gen, _)| Arc::ptr_eq(r, &room) && *gen == lease.member_gen)
            {
                Some((_, _, ids)) => ids.push(lease.msg.id),
                None => rooms.push((room, lease.member_gen, vec![lease.msg.id])),
            },
        }
    }
    let mut restored = !direct.is_empty();
    merge_direct_unread(&mut st.unread, direct);
    for (room, member_gen, mut ids) in rooms {
        ids.sort_unstable();
        restored |= room.rewind(agent, member_gen, &ids);
    }
    restored
}

/// Merge returned direct leases back into `unread` in ascending message-id
/// order. When every returned message precedes the existing front (the common
/// single-owner case), prepend in place without allocating a new deque.
fn merge_direct_unread(
    unread: &mut std::collections::VecDeque<Arc<super::log::Msg>>,
    mut direct: Vec<Arc<super::log::Msg>>,
) {
    if direct.is_empty() {
        return;
    }
    direct.sort_unstable_by_key(|m| m.id);
    if unread
        .front()
        .is_none_or(|front| direct.last().is_some_and(|last| last.id < front.id))
    {
        for msg in direct.into_iter().rev() {
            unread.push_front(msg);
        }
        return;
    }
    let existing = std::mem::take(unread);
    let mut merged = std::collections::VecDeque::with_capacity(direct.len() + existing.len());
    let mut left = direct.into_iter();
    let mut right = existing.into_iter();
    let mut a = left.next();
    let mut b = right.next();
    loop {
        match (a.take(), b.take()) {
            (Some(la), Some(rb)) => {
                if la.id <= rb.id {
                    merged.push_back(la);
                    a = left.next();
                    b = Some(rb);
                } else {
                    merged.push_back(rb);
                    a = Some(la);
                    b = right.next();
                }
            }
            (Some(la), None) => {
                merged.push_back(la);
                merged.extend(left);
                break;
            }
            (None, Some(rb)) => {
                merged.push_back(rb);
                merged.extend(right);
                break;
            }
            (None, None) => break,
        }
    }
    *unread = merged;
}

impl State {
    /// Start a stream for `agent` as session `who`, taking the leases of any
    /// stream it had. Returns the new stream's epoch. Nothing changes when
    /// the inbox lease refuses `who` (see [`super::lease`]).
    fn stream_open(
        &self,
        agent: &Agent,
        who: Option<&SessionId>,
        now: u64,
    ) -> Result<u64, OpenErr> {
        let epoch = {
            let mut st = agent.inner.lock();
            if st.removed {
                return Err(OpenErr::Gone);
            }
            st.lease
                .open(who, now, self.lease_timing)
                .map_err(OpenErr::Leased)?;
            release(agent, &mut st, Release::Streams);
            st.stream_epoch += 1;
            st.stream_epoch
        };
        agent.takeover.notify_waiters();
        Ok(epoch)
    }

    /// Lease the next messages for the stream `epoch` of `agent` within what
    /// is left of the in-flight window. `Err(())` when the agent has left.
    fn stream_lease(
        &self,
        agent: &Arc<Agent>,
        epoch: u64,
        now: u64,
    ) -> Result<Option<super::state::Batch>, ()> {
        let mut st = agent.inner.lock();
        if st.removed {
            return Err(());
        }
        expire_pull_leases(agent, &mut st, now);
        let items = MAX_STREAM_IN_FLIGHT.saturating_sub(st.leased.len());
        let bytes = MAX_STREAM_BYTES.saturating_sub(st.leased_bytes);
        if st.stream_epoch != epoch || items == 0 || bytes == 0 {
            return Ok(None);
        }
        st.last_seen_ms = now;
        let hot = agent.signal.take_hot();
        Ok(self.take_merged(agent, &mut st, hot, Take::Lease, Page { items, bytes }))
    }

    /// Acknowledge everything leased to the stream `epoch` with an id up to
    /// `up_to`: direct mail becomes read now. Returns the messages
    /// acknowledged.
    fn stream_ack(
        &self,
        agent: &Arc<Agent>,
        epoch: u64,
        up_to: u64,
        now: u64,
    ) -> Vec<Arc<super::log::Msg>> {
        let mut st = agent.inner.lock();
        if st.removed || st.stream_epoch != epoch {
            return Vec::new();
        }
        st.last_seen_ms = now;
        self.settle_leases(agent, &mut st, up_to, now, false)
    }

    /// End the streams of one agent: take back its leases and invalidate
    /// them, as when it rotates its key and whoever held the old one must
    /// stop receiving its mail.
    pub(super) fn end_streams_of(&self, agent: &Agent) {
        let restored = {
            let mut st = agent.inner.lock();
            let restored = release(agent, &mut st, Release::All);
            st.stream_epoch += 1;
            st.lease.clear();
            restored && !st.removed
        };
        agent.takeover.notify_waiters();
        if restored {
            agent.signal.notify.notify_one();
            agent.signal.ring();
        }
    }

    /// End every stream: take back all leases and invalidate the streams, so a
    /// snapshot written next holds the mail they had in flight.
    pub(super) fn release_all_streams(&self) {
        self.roster.for_each(|agent| {
            let mut st = agent.inner.lock();
            if st.stream_epoch != 0 || !st.leased.is_empty() {
                release(agent, &mut st, Release::All);
                st.stream_epoch += 1;
            }
            st.lease.clear();
            drop(st);
            agent.takeover.notify_waiters();
        });
    }
}

impl Bus {
    /// True once the bus has been closed or shut down.
    pub fn is_closed(&self) -> bool {
        self.state.closed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Fail `unregistered` unless `name` is on the roster: the check a stream
    /// route makes before it upgrades the connection.
    pub fn check_registered(&self, name: &AgentName) -> Result<(), MailErr> {
        let state = self.open()?;
        state
            .agent(name.as_str(), Key::fold(name.as_str()).as_str())
            .map(|_| ())
    }

    /// Fail as [`open_stream_as`](Self::open_stream_as) would for `name` and
    /// `who`, without opening anything: the check a stream route makes before
    /// it upgrades the connection, so a refused session gets a plain error
    /// response. A stream open that follows can still be refused if the lease
    /// changed hands in between.
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`; `inbox_leased`.
    pub fn check_stream_open(
        &self,
        name: &AgentName,
        who: Option<&SessionId>,
    ) -> Result<(), MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let verdict = agent
            .inner
            .lock()
            .lease
            .can_open(who, self.now_ms(), state.lease_timing);
        verdict
            .map(|_| ())
            .map_err(|retry_after_ms| lease::leased(&agent.name, retry_after_ms))
    }

    /// Open a stream for `name`: its sends and pushes go through the returned
    /// session, and a stream it already had is taken over (its leases are
    /// returned first). Counts as a parked pull for as long as it lives.
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`.
    pub fn open_stream(&self, name: &AgentName) -> Result<StreamSession, MailErr> {
        self.open_stream_as(name, None)
    }

    /// [`open_stream`](Self::open_stream) for the session `who` (`None`: no
    /// session named, as every caller before sessions existed). The session
    /// becomes the holder of the agent's inbox lease (see [`SessionId`]).
    ///
    /// # Errors
    ///
    /// As [`open_stream`](Self::open_stream), and `inbox_leased` when another
    /// session holds the lease and took its stream less than
    /// [`TAKEOVER_COOLDOWN_MS`](super::TAKEOVER_COOLDOWN_MS) ago, or the
    /// holder's stream is not live and its grace has not run out for a pull
    /// (a stream open may still take a lapsed-stream lease at once).
    pub fn open_stream_as(
        &self,
        name: &AgentName,
        who: Option<&SessionId>,
    ) -> Result<StreamSession, MailErr> {
        let state = self.open()?;
        let agent = state.agent(name.as_str(), Key::fold(name.as_str()).as_str())?;
        let had_stream = agent.signal.streams() > 0;
        let epoch = state
            .stream_open(&agent, who, self.now_ms())
            .map_err(|e| match e {
                OpenErr::Gone => state.unregistered(name.as_str()),
                OpenErr::Leased(retry_after_ms) => lease::leased(&agent.name, retry_after_ms),
            })?;
        if had_stream {
            agent.signal.note_takeover();
        }
        let parked = ParkGuard::held(agent.signal.clone());
        self.telemetry.record_ws_connect(&agent.name, self.now_ms());
        Ok(StreamSession {
            agent,
            epoch,
            clock: self.clock.clone(),
            _parked: parked,
        })
    }

    /// Lease and return the next messages for `session`, up to the room left
    /// in its in-flight window; `None` when there is nothing to push (or the
    /// window is full, or the session was taken over).
    ///
    /// # Errors
    ///
    /// `shutting_down`; `unregistered` when the agent has left.
    pub fn stream_push(&self, session: &StreamSession) -> Result<Option<Push>, MailErr> {
        let state = self.open()?;
        let now = self.now_ms();
        let leased = state
            .stream_lease(&session.agent, session.epoch, now)
            .map_err(|()| state.unregistered(&session.agent.name))?;
        Ok(leased.map(|batch| {
            self.telemetry.record_deliveries(
                &session.agent.name,
                batch
                    .messages
                    .iter()
                    .map(|m| (m.room.as_deref(), m.created_ms)),
                true,
                now,
            );
            Push {
                messages: batch.messages.iter().map(|m| m.to_wire()).collect(),
                skipped: batch.skipped,
            }
        }))
    }

    /// Like [`stream_push`](Self::stream_push), but the messages come back as
    /// one ready-to-send frame, built from each message's shared, cached JSON.
    ///
    /// # Errors
    ///
    /// As [`stream_push`](Self::stream_push).
    pub fn stream_push_frame(&self, session: &StreamSession) -> Result<Option<PushFrame>, MailErr> {
        self.stream_push_frame_via(session, None)
    }

    /// [`stream_push_frame`](Self::stream_push_frame) for a stream that reads
    /// the shared `ring` (see [`crate::ring`]): each message is written to the
    /// ring unless it is already there and intact, and the frame is
    /// `{"refs":[[pos,len,id],...],"type":"messages_ref"}` instead of the
    /// messages themselves. Should the ring refuse the batch (a message larger
    /// than [`RingWriter::max_payload`](crate::ring::RingWriter::max_payload),
    /// a failed write) the frame carries the messages inline as usual, so a
    /// stream that reads the ring must still accept `messages` frames.
    ///
    /// Leasing, the in-flight window and acknowledgement are exactly those of
    /// an inline push.
    ///
    /// # Errors
    ///
    /// As [`stream_push`](Self::stream_push).
    pub fn stream_push_frame_via(
        &self,
        session: &StreamSession,
        ring: Option<&crate::ring::RingWriter>,
    ) -> Result<Option<PushFrame>, MailErr> {
        let state = self.open()?;
        let now = self.now_ms();
        let leased = state
            .stream_lease(&session.agent, session.epoch, now)
            .map_err(|()| state.unregistered(&session.agent.name))?;
        Ok(leased.map(|batch| {
            self.telemetry.record_deliveries(
                &session.agent.name,
                batch
                    .messages
                    .iter()
                    .map(|m| (m.room.as_deref(), m.created_ms)),
                true,
                now,
            );
            let json = if batch.messages.is_empty() {
                String::new()
            } else {
                ring.and_then(|ring| ring_frame(ring, &batch.messages))
                    .unwrap_or_else(|| inline_frame(&batch.messages))
            };
            PushFrame {
                json,
                count: batch.messages.len(),
                skipped: batch.skipped,
            }
        }))
    }

    /// Like [`stream_ack`](Self::stream_ack), but `Ok(None)` when `session`
    /// was taken over by a newer stream (its epoch is stale), in which case
    /// nothing was applied. The mail it holds is redelivered to the new
    /// holder, so a caller must not report the ack as done.
    ///
    /// # Errors
    ///
    /// `shutting_down`.
    pub fn stream_ack_live(
        &self,
        session: &StreamSession,
        up_to: u64,
    ) -> Result<Option<usize>, MailErr> {
        Ok(self
            .stream_ack_report(session, up_to)?
            .map(|report| report.acked))
    }

    /// Like [`stream_ack_live`](Self::stream_ack_live), and says whether the
    /// acknowledgement was committed: with the journal on `sync=full` a
    /// failed commit sets [`AckReport::uncommitted`], and the WebSocket
    /// `acked` receipt then carries a `warning`.
    ///
    /// # Errors
    ///
    /// `shutting_down`.
    pub fn stream_ack_report(
        &self,
        session: &StreamSession,
        up_to: u64,
    ) -> Result<Option<AckReport>, MailErr> {
        if session.taken_over() {
            return Ok(None);
        }
        let report = self.stream_ack_inner(session, up_to)?;
        // A takeover that landed meanwhile may have discarded the ack.
        Ok((!session.taken_over()).then_some(report))
    }

    /// Acknowledge, cumulatively, every message pushed to `session` with an
    /// id up to `up_to`: direct mail is marked read now, and the window frees
    /// for more. Each acknowledged message is logged as read. Returns how many
    /// messages that acknowledged.
    ///
    /// # Errors
    ///
    /// `shutting_down`.
    pub fn stream_ack(&self, session: &StreamSession, up_to: u64) -> Result<usize, MailErr> {
        self.stream_ack_inner(session, up_to)
            .map(|report| report.acked)
    }

    fn stream_ack_inner(&self, session: &StreamSession, up_to: u64) -> Result<AckReport, MailErr> {
        // Held so close sees this ack in its snapshot (see `Bus::close`).
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        let acked = state.stream_ack(&session.agent, session.epoch, up_to, self.now_ms());
        let uncommitted = self.journal_read(&acked).is_err();
        self.traffic
            .read(&session.agent.name, &acked, self.now_ms());
        Ok(AckReport {
            acked: acked.len(),
            uncommitted,
        })
    }
}

/// What a stream acknowledgement did.
///
/// # Examples
///
/// ```
/// use mentischat::bus::AckReport;
///
/// let report = AckReport { acked: 2, uncommitted: false };
/// assert_eq!(report.acked, 2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AckReport {
    /// How many messages the acknowledgement covered.
    pub acked: usize,
    /// True when the journal is on `sync=full` and the daemon could not
    /// commit the acknowledgement: the mail is read in memory, and a crash
    /// before the next successful commit delivers it again.
    pub uncommitted: bool,
}

/// `{"messages":[...],"type":"messages"}` from each message's cached JSON.
fn inline_frame(messages: &[Arc<Msg>]) -> String {
    let size: usize = messages.iter().map(|m| m.wire_len + 1).sum();
    let mut json = String::with_capacity(size + 40);
    json.push_str("{\"messages\":[");
    for (i, m) in messages.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&m.wire_json());
    }
    json.push_str("],\"type\":\"messages\"}");
    json
}

/// `{"refs":[[pos,len,id],...],"type":"messages_ref"}`, writing to `ring`
/// the messages not already in it; `None` when the ring refuses them.
fn ring_frame(ring: &crate::ring::RingWriter, messages: &[Arc<Msg>]) -> Option<String> {
    use std::fmt::Write as _;
    let wires: Vec<_> = messages.iter().map(|m| m.wire_json()).collect();
    // All records must coexist, including alignment and record headers.
    // Avoid spending the entire ring on a push that cannot fit.
    let required: u64 = wires
        .iter()
        .map(|wire| crate::ring::record_size(wire.len() as u64))
        .sum();
    if required > ring.capacity() {
        return None;
    }
    let mut refs: Vec<Option<crate::ring::RingRef>> = messages
        .iter()
        .zip(&wires)
        .map(|(m, wire)| {
            // Only unread JSON is shared between streams; a read message's
            // differs by its read time, so it is written afresh.
            let pos = m
                .ring_pos()
                .filter(|&pos| m.read_at_ms().is_none() && ring.is_live(pos))?;
            Some(crate::ring::RingRef {
                pos,
                len: u32::try_from(wire.len()).ok()?,
                id: m.id,
            })
        })
        .collect();
    let missing: Vec<(u64, &[u8])> = refs
        .iter()
        .zip(messages.iter().zip(&wires))
        .filter(|(r, _)| r.is_none())
        .map(|(_, (m, wire))| (m.id, wire.as_bytes()))
        .collect();
    if !missing.is_empty() {
        let written = match ring.append(&missing) {
            Ok(written) => written,
            Err(e) => {
                tracing::debug!(error = %e, "push sent inline: the shared ring refused it");
                return None;
            }
        };
        let mut written = written.into_iter();
        for (slot, m) in refs.iter_mut().zip(messages) {
            if slot.is_none() {
                let r = written.next()?;
                if m.read_at_ms().is_none() {
                    m.set_ring_pos(r.pos);
                }
                *slot = Some(r);
            }
        }
    }
    // The append can evict cached entries, or even its own first entry
    // when wrapping wastes the tail. Check once against the final position.
    if let Some(oldest) = refs.iter().flatten().map(|r| r.pos).min() {
        if !ring.is_live(oldest) {
            return None;
        }
    }
    let mut json = String::with_capacity(refs.len() * 40 + 40);
    json.push_str("{\"refs\":[");
    for (i, r) in refs.iter().enumerate() {
        let r = (*r)?;
        if i > 0 {
            json.push(',');
        }
        let _ = write!(json, "[{},{},{}]", r.pos, r.len, r.id);
    }
    json.push_str("],\"type\":\"messages_ref\"}");
    Some(json)
}
