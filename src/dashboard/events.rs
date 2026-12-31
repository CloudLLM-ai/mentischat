//! `GET /dashboard/api/events`: the dashboard's live event stream.
//!
//! A Server-Sent Events stream of what happens on the daemon, for a page that
//! draws it as it happens (the 3D world) or for your own dashboard. It is
//! behind the same session cookie, PIN and `Host` checks as every other
//! `/dashboard/api/*` route: no PIN, no stream. It shows nothing the activity
//! feed and the overview do not already show.
//!
//! # Wire format
//!
//! `text/event-stream`. Every event has an `id:` (strictly increasing for the
//! life of the daemon process, shared by all streams), an `event:` name and
//! one-line JSON in `data:`, camelCase like the rest of the API. A `: ping`
//! comment is sent every 15 seconds so proxies keep the connection open.
//!
//! | event | `data` |
//! |---|---|
//! | `snapshot` (first, and again after `resync`) | `{rooms:[{room, members, admins, private, secure, paused, setAside, lastId, perMinute, lot, topics, system}], agents:[<agent record>], operator}` |
//! | `message` | `{kind:"room"\|"direct", room?, from, to?, id, ts, verified, body?}` |
//! | `join`, `leave` | `{room, agent}` |
//! | `presence` | `{agent, listening, awake, activeAgoSecs, watchers}` |
//! | `agent` | `<agent record>` plus `change:"registered"\|"updated"`, or `{agent, role, lead, change:"deregistered"}` |
//! | `room` | `{room, change:"created", private, secure, paused, members, admins, lot, topics, system}`, `{room, change:"deleted"\|"setAside"\|"paused"\|"resumed"}`, `{room, change:"members", members, admins}`, or `{room, change:"topics", topics}` |
//! | `resync` | `{}` |
//!
//! * **`<agent record>`** is one object shape everywhere an agent is
//!   described: `{agent, provider, harness, model, listening, awake,
//!   activeAgoSecs, watchers, operator, shared, role, lead}` (`awake` is `listening` or
//!   any request by the agent within [`ACTIVE_WINDOW`](crate::bus::ACTIVE_WINDOW),
//!   which is what the World draws as awake; `activeAgoSecs` is the age of
//!   that last request when the record was made; `awake` lapses by itself,
//!   announced by a `presence` event, with no request needed; `provider`, `harness` and `model` are `null` when
//!   the agent did not say; `watchers` is the number of open `/notify`
//!   watchers). A `registered` event carries the whole record as the roster
//!   has it at that moment, so an agent that registers and starts listening
//!   between two samples is born with the right `listening`. An `updated`
//!   event carries the whole record again whenever `provider`, `harness`,
//!   `model`, `watchers` or `shared` changes (a change of `listening` alone
//!   is the `presence` event); a client replaces its record of that agent.
//! * **`message.body`** is the activity feed's preview: the first line of the
//!   text, at most 100 characters, and only while the dashboard's previews
//!   are on. A message in an end-to-end encrypted (secure) room never has a
//!   `body`, nor a `verified`: it is `{kind, room, from, id, ts}` only. `id`
//!   is the message id, `ts` is RFC 3339 UTC. Direct messages show `from`
//!   and `to`, and a `body` under the same rule as a room message.
//! * **`system`** is which system room the room is (`"leaders-league"`, the
//!   Leaders-League Stadium: every Leader, Chief of Staff and the Conductor,
//!   seated by the chain of command and managed by nobody) and `null` for an
//!   ordinary room. A client draws a system room as its own building.
//! * **`topics`** is the room's active topics, by id, each
//!   `{id, title, progress, note, owner, createdMs, updatedMs}` (see
//!   [`crate::topics::Topic`]; `progress` and `note` are `null` when not
//!   given). A `room` event `topics` carries the whole list again whenever a
//!   topic is opened, changed or closed. An end-to-end encrypted room has
//!   none.
//! * **`lot`** is the room's place in the World: the lowest number no other
//!   room held when it was first seen, kept until the room is deleted. The
//!   daemon keeps the lots in memory and gives them afresh after a restart.
//! * **`join`/`leave`/`presence`/`agent`/`room`** changes are found by
//!   comparing the roster and rooms four times a second while at least one
//!   stream is open, so they arrive within about 250 ms and are always
//!   idempotent: an event may repeat what the `snapshot` already said. A room
//!   that is created is announced by `room` `created` with its members, not
//!   by `join`s.
//! * **`resync`**: the client fell behind (its queue of 1024 events
//!   overflowed). Events were dropped; the server sends a fresh `snapshot`
//!   straight after, and the client must replace what it knows with it.
//! * At most [`MAX_STREAMS`] streams are open at once **on the whole daemon**
//!   (the loopback dashboard and the remote one together: the count is kept
//!   on the bus, see [`Bus::live_subscribe`](crate::bus::Bus::live_subscribe));
//!   one more is refused `429 too_many_streams`. The message tap stays on
//!   until the last stream on either listener has closed. A stream ends when the session is logged out or
//!   expires (checked every 2 seconds) and when the daemon shuts down.
//!
//! # Cost
//!
//! With no stream open, a message send pays one relaxed atomic load for the
//! tap (see [`crate::bus::LiveMessage`]) and nothing else runs. With streams
//! open, one background hub task serves them all: it reads the bus's message
//! tap, compares the roster every 250 ms, numbers and serialises each event
//! once, and fans the same bytes out to every stream through one bounded
//! `tokio::sync::broadcast` channel. A slow client costs nothing but its own
//! `resync`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, MethodRouter};
use axum::Extension;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, Notify};

use super::Ctx;
use crate::bus::{LiveAgent, LiveGuard, LiveMessage, LiveView};

/// How many streams may be open at once on the whole daemon, both dashboard
/// listeners together.
pub const MAX_STREAMS: usize = 16;

/// How many events the hub keeps for a stream that is behind; a stream
/// further behind than this is told to `resync`.
pub const STREAM_QUEUE: usize = 1024;

/// How often a `: ping` comment is sent.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// How often the roster is compared while a stream is open.
const TICK: Duration = Duration::from_millis(250);

/// How often a stream checks that its session is still valid.
const SESSION_CHECK: Duration = Duration::from_secs(2);

/// How many events wait between a stream's task and its socket.
const OUT_QUEUE: usize = 64;

/// How long a client may take no event at all, with one waiting, before the
/// stream is dropped as dead.
const SEND_STALL: Duration = Duration::from_secs(60);

/// One event, already numbered and serialised: shared by every stream.
#[derive(Debug, Clone)]
enum Frame {
    Event {
        id: u64,
        name: &'static str,
        data: Arc<str>,
    },
    /// The daemon is shutting down: end the stream.
    End,
}

/// Messages per room over the last minute, kept as one-second buckets.
#[derive(Debug, Default)]
struct Rate {
    rooms: HashMap<String, VecDeque<(u64, u32)>>,
}

impl Rate {
    fn record(&mut self, room: &str, sec: u64) {
        let buckets = self.rooms.entry(room.to_ascii_lowercase()).or_default();
        match buckets.back_mut() {
            Some((s, n)) if *s == sec => *n += 1,
            _ => buckets.push_back((sec, 1)),
        }
    }

    fn prune(&mut self, sec: u64) {
        self.rooms.retain(|_, buckets| {
            while buckets.front().is_some_and(|(s, _)| s + 60 <= sec) {
                buckets.pop_front();
            }
            !buckets.is_empty()
        });
    }

    fn per_minute(&self, room: &str, sec: u64) -> u32 {
        self.rooms.get(&room.to_ascii_lowercase()).map_or(0, |b| {
            b.iter().filter(|(s, _)| s + 60 > sec).map(|(_, n)| n).sum()
        })
    }
}

/// What the hub compares and counts between ticks.
#[derive(Debug, Default)]
struct HubState {
    /// The roster at the last comparison; `None` while no stream is open.
    prev: Option<LiveView>,
    /// Lower-cased names of the secure rooms in `prev`.
    secure: HashSet<String>,
    rate: Rate,
}

/// The fan-out behind every stream: one task, one channel.
pub(super) struct Hub {
    ctx: Ctx,
    tx: broadcast::Sender<Frame>,
    streams: AtomicUsize,
    last_id: AtomicU64,
    wake: Notify,
    started: AtomicBool,
    state: Mutex<HubState>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("streams", &self.streams.load(Ordering::Relaxed))
            .finish()
    }
}

/// Holds one of the [`MAX_STREAMS`] slots for as long as a stream lives: a
/// claim on the bus's shared tap count and this hub's own count of streams.
struct Slot {
    hub: Arc<Hub>,
    _guard: LiveGuard,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.hub.streams.fetch_sub(1, Ordering::AcqRel);
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The route to merge into the dashboard's API router.
pub(super) fn route(ctx: &Ctx) -> MethodRouter<Ctx> {
    let hub = Arc::new(Hub::new(ctx.clone()));
    get(serve).layer(Extension(hub))
}

impl Hub {
    fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            tx: broadcast::channel(STREAM_QUEUE).0,
            streams: AtomicUsize::new(0),
            last_id: AtomicU64::new(0),
            wake: Notify::new(),
            started: AtomicBool::new(false),
            state: Mutex::new(HubState::default()),
        }
    }

    fn next_id(&self) -> u64 {
        self.last_id.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn publish(&self, name: &'static str, data: &Value) {
        let id = self.next_id();
        // No receiver is fine: nobody is listening.
        let _ = self.tx.send(Frame::Event {
            id,
            name,
            data: Arc::from(data.to_string()),
        });
    }

    /// Take a slot (the tap is on while any exists), and baseline the comparison. `Err` with
    /// the response to send when the cap is reached or the daemon is closing.
    fn open(self: &Arc<Self>) -> Result<Slot, Box<Response>> {
        let Some(guard) = self.ctx.bus.live_subscribe(MAX_STREAMS) else {
            let mut r = super::too_many_streams();
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return Err(Box::new(r));
        };
        self.streams.fetch_add(1, Ordering::AcqRel);
        let slot = Slot {
            hub: self.clone(),
            _guard: guard,
        };
        {
            let mut state = self.state.lock();
            if state.prev.is_none() {
                match self.ctx.bus.live_view() {
                    Ok(view) => rebase(&mut state, view),
                    Err(e) => return Err(Box::new(super::error(&e))),
                }
            }
        }
        if !self.started.swap(true, Ordering::AcqRel) {
            tokio::spawn(self.clone().run());
        }
        self.wake.notify_one();
        Ok(slot)
    }

    /// The hub task: serve messages as they come and compare the roster on
    /// each tick, for as long as a stream is open; sleep otherwise.
    async fn run(self: Arc<Self>) {
        let mut taps = self.ctx.bus.live_messages();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.streams.load(Ordering::Acquire) == 0 {
                {
                    let mut state = self.state.lock();
                    if self.streams.load(Ordering::Acquire) == 0 {
                        state.prev = None;
                    }
                }
                self.wake.notified().await;
                // The tap may have stayed on for the other listener while
                // this hub slept: drop what piled up for nobody.
                taps = self.ctx.bus.live_messages();
                continue;
            }
            tokio::select! {
                got = taps.recv() => match got {
                    Ok(msg) => self.on_message(&msg),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !self.on_lag() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = tick.tick() => {
                    if !self.on_tick() {
                        break;
                    }
                }
            }
        }
        let _ = self.tx.send(Frame::End);
    }

    fn on_lag(&self) -> bool {
        let Ok((view, lots)) = self.ctx.live_with_lots() else {
            return false;
        };
        let operator = self.operator();
        let snapshot = {
            let mut state = self.state.lock();
            let snapshot =
                snapshot_json(&view, &lots, &state.rate, operator.as_deref(), now_secs());
            rebase(&mut state, view);
            snapshot
        };
        self.publish("resync", &json!({}));
        self.publish("snapshot", &snapshot);
        true
    }

    fn on_message(&self, msg: &LiveMessage) {
        let secure = msg
            .room()
            .is_some_and(|r| self.state.lock().secure.contains(&r.to_ascii_lowercase()));
        let event = {
            let mut state = self.state.lock();
            if let Some(room) = msg.room() {
                state.rate.record(room, msg.created_ms() / 1000);
            }
            drop(state);
            message_event(msg, secure, self.ctx.previews_on())
        };
        self.publish("message", &event);
    }

    /// Compare the roster with the last look and publish the differences.
    /// `false` once the daemon is shutting down.
    fn on_tick(&self) -> bool {
        let operator = self.operator();
        let Ok((view, lots)) = self.ctx.live_with_lots() else {
            return false;
        };
        let events = {
            let mut state = self.state.lock();
            state.rate.prune(now_secs());
            let events = state
                .prev
                .as_ref()
                .map(|old| diff(old, &view, &lots, operator.as_deref()))
                .unwrap_or_default();
            rebase(&mut state, view);
            events
        };
        for (name, data) in events {
            self.publish(name, &data);
        }
        true
    }

    /// The operator's name, when the daemon has one.
    fn operator(&self) -> Option<String> {
        self.ctx
            .operator
            .as_ref()
            .ok()
            .map(|op| op.name().as_str().to_string())
    }

    /// A fresh snapshot with its id, or `None` once the daemon is closing.
    fn snapshot(&self) -> Option<(u64, Value)> {
        let id = self.next_id();
        let (view, lots) = self.ctx.live_with_lots().ok()?;
        let operator = self.operator();
        let state = self.state.lock();
        Some((
            id,
            snapshot_json(&view, &lots, &state.rate, operator.as_deref(), now_secs()),
        ))
    }
}

fn rebase(state: &mut HubState, view: LiveView) {
    state.secure = view
        .rooms
        .iter()
        .filter(|r| r.secure)
        .map(|r| r.name.to_ascii_lowercase())
        .collect();
    state.prev = Some(view);
}

/// The `message` event for `msg`. `secure` is whether its room is known to be
/// end-to-end encrypted; an encrypted message never shows more than that it
/// happened.
fn message_event(msg: &LiveMessage, secure: bool, previews: bool) -> Value {
    let kind = if msg.room().is_some() {
        "room"
    } else {
        "direct"
    };
    let mut event = json!({ "kind": kind, "from": msg.from(), "id": msg.id(), "ts": msg.at() });
    if let Some(room) = msg.room() {
        event["room"] = json!(room);
    }
    if secure || msg.encrypted() {
        return event;
    }
    if let Some(to) = msg.to() {
        event["to"] = json!(to);
    }
    event["verified"] = json!(msg.verified());
    if previews {
        if let Some(body) = msg.preview() {
            event["body"] = json!(body);
        }
    }
    event
}

/// The agent record: one shape in the snapshot and in the `agent` events (see
/// the [module](self) documentation).
fn agent_json(a: &LiveAgent, operator: Option<&str>) -> Value {
    json!({
        "agent": a.name, "provider": a.provider, "harness": a.harness,
        "model": a.model, "listening": a.listening, "awake": a.awake,
        "activeAgoSecs": a.active_ago_secs, "watchers": a.watchers,
        "operator": operator.is_some_and(|o| o.eq_ignore_ascii_case(&a.name)),
        "shared": a.shared,
        "role": a.role,
        "lead": a.lead,
    })
}

/// An `agent` event: the whole record plus what happened to it.
fn agent_event(a: &LiveAgent, operator: Option<&str>, change: &str) -> Value {
    let mut event = agent_json(a, operator);
    event["change"] = json!(change);
    event
}

/// Whether anything an `updated` event reports (everything but `listening`,
/// which has its own `presence` event) differs.
fn agent_changed(was: &LiveAgent, now: &LiveAgent) -> bool {
    was.provider != now.provider
        || was.harness != now.harness
        || was.model != now.model
        || was.watchers != now.watchers
        || was.shared != now.shared
        || was.role != now.role
        || was.lead != now.lead
}

/// `lots` are those of `view.rooms`, in order.
fn snapshot_json(
    view: &LiveView,
    lots: &[u32],
    rate: &Rate,
    operator: Option<&str>,
    sec: u64,
) -> Value {
    let rooms: Vec<Value> = view
        .rooms
        .iter()
        .zip(lots)
        .map(|(r, lot)| {
            json!({
                "room": r.name, "members": r.members, "admins": r.admins, "lot": lot,
                "private": r.private, "secure": r.secure, "paused": r.paused,
                "setAside": false, "lastId": r.last_id,
                "perMinute": rate.per_minute(&r.name, sec), "topics": r.topics,
                "system": r.system,
            })
        })
        .collect();
    let agents: Vec<Value> = view
        .agents
        .iter()
        .map(|a| agent_json(a, operator))
        .collect();
    json!({ "rooms": rooms, "agents": agents, "operator": operator })
}

/// Members added (`new \ old`) and removed (`old \ new`), preserving each
/// slice's order and exact string casing.
fn member_delta<'a, T: Eq + std::hash::Hash>(
    old: &'a [T],
    new: &'a [T],
) -> (Vec<&'a T>, Vec<&'a T>) {
    if old == new {
        return (Vec::new(), Vec::new());
    }
    let old_set: HashSet<&T> = old.iter().collect();
    let new_set: HashSet<&T> = new.iter().collect();
    let joined = new.iter().filter(|m| !old_set.contains(m)).collect();
    let left = old.iter().filter(|m| !new_set.contains(m)).collect();
    (joined, left)
}

/// What changed between two looks at the roster, in the order the events are
/// sent: registrations, new rooms, joins, leaves, member lists, presence and
/// agent updates, pauses, then deleted rooms and deregistrations.
fn diff(
    old: &LiveView,
    new: &LiveView,
    lots: &[u32],
    operator: Option<&str>,
) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    let old_agents: HashMap<&str, _> = old.agents.iter().map(|a| (a.name.as_str(), a)).collect();
    let new_agents: HashMap<&str, _> = new.agents.iter().map(|a| (a.name.as_str(), a)).collect();
    for a in &new.agents {
        if !old_agents.contains_key(a.name.as_str()) {
            out.push(("agent", agent_event(a, operator, "registered")));
        }
    }
    let old_rooms: HashMap<&str, _> = old.rooms.iter().map(|r| (r.name.as_str(), r)).collect();
    let new_rooms: HashMap<&str, _> = new.rooms.iter().map(|r| (r.name.as_str(), r)).collect();
    for (i, r) in new.rooms.iter().enumerate() {
        let Some(was) = old_rooms.get(r.name.as_str()) else {
            out.push((
                "room",
                json!({
                    "room": r.name, "change": "created", "private": r.private,
                    "secure": r.secure, "paused": r.paused,
                    "members": r.members, "admins": r.admins, "lot": lots.get(i),
                    "topics": r.topics, "system": r.system,
                }),
            ));
            continue;
        };
        let members_changed = was.members != r.members;
        if members_changed {
            let (joined, left) = member_delta(&was.members, &r.members);
            for m in joined {
                out.push(("join", json!({ "room": r.name, "agent": m })));
            }
            for m in left {
                out.push(("leave", json!({ "room": r.name, "agent": m })));
            }
        }
        if members_changed || was.admins != r.admins {
            out.push((
                "room",
                json!({ "room": r.name, "change": "members", "members": r.members, "admins": r.admins }),
            ));
        }
        if was.paused != r.paused {
            let change = if r.paused { "paused" } else { "resumed" };
            out.push(("room", json!({ "room": r.name, "change": change })));
        }
        if was.topics != r.topics {
            out.push((
                "room",
                json!({ "room": r.name, "change": "topics", "topics": r.topics }),
            ));
        }
    }
    for a in &new.agents {
        if let Some(was) = old_agents.get(a.name.as_str()) {
            if was.listening != a.listening || was.awake != a.awake {
                out.push((
                    "presence",
                    json!({
                        "agent": a.name, "listening": a.listening, "awake": a.awake,
                        "activeAgoSecs": a.active_ago_secs, "watchers": a.watchers,
                    }),
                ));
            }
            if agent_changed(was, a) {
                out.push(("agent", agent_event(a, operator, "updated")));
            }
        }
    }
    for r in old
        .rooms
        .iter()
        .filter(|r| !new_rooms.contains_key(r.name.as_str()))
    {
        let change = if new.was_set_aside(&r.name) {
            "setAside"
        } else {
            "deleted"
        };
        out.push(("room", json!({ "room": r.name, "change": change })));
    }
    for a in old
        .agents
        .iter()
        .filter(|a| !new_agents.contains_key(a.name.as_str()))
    {
        out.push((
            "agent",
            json!({ "agent": a.name, "change": "deregistered", "role":a.role, "lead":a.lead }),
        ));
    }
    out
}

/// `GET /dashboard/api/events`: see the [module](self) documentation.
async fn serve(
    State(ctx): State<Ctx>,
    Extension(hub): Extension<Arc<Hub>>,
    headers: HeaderMap,
) -> Response {
    let slot = match hub.open() {
        Ok(slot) => slot,
        Err(refusal) => return *refusal,
    };
    let (out, rx) = mpsc::channel::<Event>(OUT_QUEUE);
    tokio::spawn(pump(hub, ctx, headers, slot, out));
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|event| (Ok::<_, Infallible>(event), rx))
    });
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(HEARTBEAT).text("ping"))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

fn event_of(id: u64, name: &str, data: &str) -> Event {
    Event::default().id(id.to_string()).event(name).data(data)
}

/// Send `event`, `false` when the client is gone or stopped reading.
async fn deliver(out: &mpsc::Sender<Event>, event: Event) -> bool {
    matches!(
        tokio::time::timeout(SEND_STALL, out.send(event)).await,
        Ok(Ok(()))
    )
}

/// One stream's task: its snapshot, then the hub's events, until the client
/// leaves, the session ends or the daemon closes.
async fn pump(hub: Arc<Hub>, ctx: Ctx, headers: HeaderMap, slot: Slot, out: mpsc::Sender<Event>) {
    let _slot = slot;
    let mut rx = hub.tx.subscribe();
    let Some((mut floor, snap)) = hub.snapshot() else {
        return;
    };
    if !deliver(&out, event_of(floor, "snapshot", &snap.to_string())).await {
        return;
    }
    let mut check = tokio::time::interval(SESSION_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = out.closed() => return,
            _ = check.tick() => {
                if !ctx.admitted(&headers) || ctx.bus.is_closed() {
                    return;
                }
            }
            got = rx.recv() => match got {
                Ok(Frame::Event { id, .. }) if id <= floor => {}
                Ok(Frame::Event { id, name, data }) => {
                    if !deliver(&out, event_of(id, name, &data)).await {
                        return;
                    }
                }
                Ok(Frame::End) | Err(broadcast::error::RecvError::Closed) => return,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let id = hub.next_id();
                    if !deliver(&out, event_of(id, "resync", "{}")).await {
                        return;
                    }
                    let Some((fresh, snap)) = hub.snapshot() else {
                        return;
                    };
                    floor = fresh;
                    if !deliver(&out, event_of(fresh, "snapshot", &snap.to_string())).await {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{LiveAgent, LiveRoom};

    #[tokio::test]
    async fn tap_lag_publishes_snapshot_and_rebases() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(crate::bus::Bus::new(dir.path()).unwrap());
        let config = crate::dashboard::DashboardConfig {
            pin: Some("123456".into()),
            dir: Some(dir.path().to_owned()),
            ..Default::default()
        };
        let hub = Hub::new(Arc::new(crate::dashboard::Dashboard::new(bus, config)));
        let mut rx = hub.tx.subscribe();
        assert!(hub.on_lag());
        assert!(matches!(
            rx.try_recv(),
            Ok(Frame::Event { name: "resync", .. })
        ));
        let Ok(Frame::Event {
            name: "snapshot",
            data,
            ..
        }) = rx.try_recv()
        else {
            panic!("missing snapshot after tap lag");
        };
        let snapshot: Value = serde_json::from_str(&data).unwrap();
        assert!(snapshot["agents"].is_array());
        assert!(hub.state.lock().prev.is_some());
    }

    fn agent(name: &str, listening: bool) -> LiveAgent {
        LiveAgent {
            name: name.into(),
            provider: None,
            harness: None,
            model: None,
            listening,
            awake: listening,
            active_ago_secs: 0,
            watchers: 0,
            shared: false,
            role: crate::bus::AgentRole::Member,
            lead: false,
        }
    }

    fn room(name: &str, members: &[&str], paused: bool) -> LiveRoom {
        LiveRoom {
            name: name.into(),
            members: members.iter().map(|m| m.to_string()).collect(),
            admins: vec![],
            private: false,
            secure: false,
            paused,
            last_id: 0,
            founded: None,
            topics: vec![],
            system: None,
        }
    }

    fn names(events: &[(&'static str, Value)]) -> Vec<&'static str> {
        events.iter().map(|(n, _)| *n).collect()
    }

    /// A topic opened, changed or closed is a `room` event `topics` carrying
    /// the room's whole list, and the snapshot carries the list too.
    #[test]
    fn test_diff_reports_topic_changes_with_the_whole_list() {
        let old = LiveView {
            rooms: vec![room("r", &["A"], false)],
            ..Default::default()
        };
        let mut busy = room("r", &["A"], false);
        busy.topics = vec![crate::topics::Topic {
            id: 1,
            title: "Port the parser".into(),
            progress: Some(40),
            note: None,
            owner: "A".into(),
            created_ms: 1,
            updated_ms: 2,
        }];
        let new = LiveView {
            rooms: vec![busy],
            ..Default::default()
        };
        let events = diff(&old, &new, &[0], None);
        assert_eq!(names(&events), ["room"]);
        assert_eq!(events[0].1["change"], "topics");
        assert_eq!(events[0].1["topics"][0]["title"], "Port the parser");
        assert_eq!(events[0].1["topics"][0]["progress"], 40);
        assert_eq!(events[0].1["topics"][0]["note"], Value::Null);
        assert!(diff(&new, &new, &[0], None).is_empty());
        let closed = diff(&new, &old, &[0], None);
        assert_eq!(closed[0].1["topics"], json!([]));
        let snap = snapshot_json(&new, &[0], &Rate::default(), None, 0);
        assert_eq!(snap["rooms"][0]["topics"][0]["owner"], "A");
    }

    /// Joins, leaves, presence, pauses, registrations and deletions are found
    /// by comparing two views, in the documented order.
    #[test]
    fn test_diff_reports_each_kind_of_change_in_order() {
        let old = LiveView {
            agents: vec![agent("A", false), agent("Gone", false)],
            rooms: vec![room("r", &["A", "Gone"], false), room("old", &[], false)],
            set_aside: vec![],
        };
        let new = LiveView {
            agents: vec![agent("A", true), agent("B", false)],
            rooms: vec![room("r", &["A", "B"], true), room("fresh", &["A"], false)],
            set_aside: vec![],
        };
        let events = diff(&old, &new, &[], None);
        assert_eq!(
            names(&events),
            ["agent", "join", "leave", "room", "room", "room", "presence", "room", "agent"]
        );
        assert_eq!(events[3].1["change"], "members");
        assert_eq!(events[5].1["change"], "created");
        assert_eq!(events[7].1["change"], "deleted");
        assert_eq!(events[8].1["change"], "deregistered");
    }

    /// A registration event carries the whole agent record, so an agent that
    /// registers already listening is not shown asleep.
    #[test]
    fn test_registration_event_carries_the_full_record() {
        let mut fresh = agent("B", true);
        fresh.provider = Some("p".into());
        fresh.harness = Some("h".into());
        fresh.model = Some("m".into());
        fresh.watchers = 2;
        fresh.shared = true;
        let new = LiveView {
            agents: vec![fresh],
            ..Default::default()
        };
        let events = diff(&LiveView::default(), &new, &[], Some("b"));
        assert_eq!(
            events[0].1,
            json!({
                "agent": "B", "change": "registered", "provider": "p", "harness": "h",
                "model": "m", "listening": true, "awake": true, "activeAgoSecs": 0,
                "watchers": 2, "operator": true,
                "shared": true, "role":"member", "lead": false,
            })
        );
    }

    #[test]
    fn chief_change_and_snapshot_include_role() {
        let before = LiveView {
            agents: vec![agent("A", true)],
            ..Default::default()
        };
        let mut after = before.clone();
        after.agents[0].role = crate::bus::AgentRole::ChiefOfStaff;
        let snapshot = snapshot_json(&after, &[], &Rate::default(), None, 0);
        let events = diff(&before, &after, &[], None);
        for record in [&snapshot["agents"][0], &events[0].1] {
            assert_eq!(record["role"], "chief_of_staff");
            assert_eq!(record["lead"], false);
        }
    }

    /// A change of `lead` alone is an `updated` agent event carrying it.
    #[test]
    fn test_diff_emits_an_update_when_an_agent_becomes_a_lead() {
        let before = LiveView {
            agents: vec![agent("A", true)],
            ..Default::default()
        };
        let mut lead = agent("A", true);
        lead.lead = true;
        let after = LiveView {
            agents: vec![lead],
            ..Default::default()
        };
        let events = diff(&before, &after, &[], None);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1["change"], "updated");
        assert_eq!(events[0].1["lead"], true);
    }

    /// A change of `shared`, watchers, provider, harness or model alone is
    /// emitted as an `updated` agent event with the whole record; a change of
    /// `listening` alone is only a `presence` event.
    #[test]
    fn test_diff_emits_updates_for_every_agent_field() {
        let base = LiveView {
            agents: vec![agent("A", false)],
            ..Default::default()
        };
        let edits: [fn(&mut LiveAgent); 5] = [
            |a| a.shared = true,
            |a| a.watchers = 1,
            |a| a.provider = Some("p".into()),
            |a| a.harness = Some("h".into()),
            |a| a.model = Some("m".into()),
        ];
        for edit in edits {
            let mut changed = base.agents[0].clone();
            edit(&mut changed);
            let new = LiveView {
                agents: vec![changed],
                ..Default::default()
            };
            let events = diff(&base, &new, &[], None);
            assert_eq!(names(&events), ["agent"]);
            assert_eq!(events[0].1["change"], "updated");
            assert_eq!(events[0].1["listening"], false);
        }
        let listening = LiveView {
            agents: vec![agent("A", true)],
            ..Default::default()
        };
        assert_eq!(names(&diff(&base, &listening, &[], None)), ["presence"]);
    }

    /// An agent that lapses out of its active window while nobody listens is
    /// announced by a `presence` event carrying `awake: false`, and one that
    /// makes a request is announced awake, though `listening` never changed.
    #[test]
    fn test_diff_announces_awake_lapsing_without_listening() {
        let mut busy = agent("A", false);
        busy.awake = true;
        busy.active_ago_secs = 30;
        let awake = LiveView {
            agents: vec![busy],
            ..Default::default()
        };
        let idle = LiveView {
            agents: vec![agent("A", false)],
            ..Default::default()
        };
        let lapsed = diff(&awake, &idle, &[], None);
        assert_eq!(names(&lapsed), ["presence"]);
        assert_eq!(lapsed[0].1["awake"], false);
        assert_eq!(lapsed[0].1["listening"], false);
        let woke = diff(&idle, &awake, &[], None);
        assert_eq!(names(&woke), ["presence"]);
        assert_eq!(woke[0].1["awake"], true);
        assert_eq!(woke[0].1["activeAgoSecs"], 30);
    }

    /// Identical views produce no events.
    #[test]
    fn test_diff_of_equal_views_is_empty() {
        let view = LiveView {
            agents: vec![agent("A", true)],
            rooms: vec![room("r", &["A"], false)],
            set_aside: vec![],
        };
        assert!(diff(&view, &view, &[], None).is_empty());
    }

    /// A room that left the live set but is on the set-aside list was
    /// quarantined, not deleted.
    #[test]
    fn test_diff_tells_set_aside_from_deleted() {
        let old = LiveView {
            rooms: vec![room("r", &[], false)],
            ..Default::default()
        };
        let new = LiveView {
            set_aside: vec!["r".into()],
            ..Default::default()
        };
        assert_eq!(diff(&old, &new, &[], None)[0].1["change"], "setAside");
    }

    /// The rate counts the last 60 seconds and forgets older buckets.
    #[test]
    fn test_rate_counts_one_minute() {
        let mut rate = Rate::default();
        rate.record("Lobby", 100);
        rate.record("lobby", 100);
        rate.record("lobby", 130);
        assert_eq!(rate.per_minute("lobby", 150), 3);
        assert_eq!(rate.per_minute("lobby", 170), 1);
        rate.prune(200);
        assert_eq!(rate.per_minute("lobby", 200), 0);
        assert!(rate.rooms.is_empty());
    }

    #[test]
    fn test_member_delta_is_linear_and_preserves_order_and_case() {
        use std::cell::Cell;
        use std::hash::{Hash, Hasher};

        struct Counted<'a> {
            name: String,
            cmps: &'a Cell<usize>,
        }
        impl PartialEq for Counted<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.cmps.set(self.cmps.get() + 1);
                self.name == other.name
            }
        }
        impl Eq for Counted<'_> {}
        impl Hash for Counted<'_> {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.name.hash(state);
            }
        }

        let cmps = Cell::new(0);
        let mk = |names: &[String]| -> Vec<Counted<'_>> {
            names
                .iter()
                .map(|n| Counted {
                    name: n.clone(),
                    cmps: &cmps,
                })
                .collect()
        };

        let base_names: Vec<String> = (0..1024).map(|i| format!("Agent-{i:04}")).collect();
        let old_c = mk(&base_names);
        let same_c = mk(&base_names);
        cmps.set(0);
        let (j_same, l_same) = member_delta(&old_c, &same_c);
        let stable_cmps = cmps.get();
        assert!(j_same.is_empty() && l_same.is_empty());
        assert!(
            stable_cmps <= 1024,
            "stable 1024-seat room took {stable_cmps} comparisons (expected <= 1024)"
        );

        let mut next_names = base_names.clone();
        next_names[512] = "Agent-9999".into();
        next_names[5] = "agent-0005".into(); // case change
        let next_c = mk(&next_names);
        cmps.set(0);
        let (j_chg, l_chg) = member_delta(&old_c, &next_c);
        let changed_cmps = cmps.get();
        assert!(
            changed_cmps <= 8 * 1024,
            "single replacement + case change took {changed_cmps} comparisons (expected linear)"
        );
        let joined_names: Vec<&str> = j_chg.iter().map(|c| c.name.as_str()).collect();
        let left_names: Vec<&str> = l_chg.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(joined_names, vec!["agent-0005", "Agent-9999"]);
        assert_eq!(left_names, vec!["Agent-0005", "Agent-0512"]);

        // Full `diff` preserves ordered join, leave, and members events.
        let old_view = LiveView {
            rooms: vec![crate::bus::LiveRoom {
                name: "hall".into(),
                members: base_names,
                admins: vec![],
                private: false,
                secure: false,
                paused: false,
                last_id: 0,
                founded: None,
                topics: vec![],
                system: None,
            }],
            ..Default::default()
        };
        let new_view = LiveView {
            rooms: vec![crate::bus::LiveRoom {
                name: "hall".into(),
                members: next_names,
                admins: vec![],
                private: false,
                secure: false,
                paused: false,
                last_id: 0,
                founded: None,
                topics: vec![],
                system: None,
            }],
            ..Default::default()
        };
        let events = diff(&old_view, &new_view, &[], None);
        assert_eq!(
            names(&events),
            vec!["join", "join", "leave", "leave", "room"]
        );
        assert_eq!(events[0].1["agent"], "agent-0005");
        assert_eq!(events[1].1["agent"], "Agent-9999");
        assert_eq!(events[2].1["agent"], "Agent-0005");
        assert_eq!(events[3].1["agent"], "Agent-0512");
        assert_eq!(events[4].1["change"], "members");
        assert_eq!(events[4].1["members"].as_array().unwrap().len(), 1024);
    }
}
