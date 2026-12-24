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
//! | `snapshot` (first, and again after `resync`) | `{rooms:[{room, members, admins, private, secure, paused, setAside, lastId, perMinute}], agents:[{agent, provider, harness, listening, operator, shared}], operator}` |
//! | `message` | `{kind:"room"\|"direct", room?, from, to?, id, ts, verified, body?}` |
//! | `join`, `leave` | `{room, agent}` |
//! | `presence` | `{agent, listening}` |
//! | `agent` | `{agent, change:"registered"\|"deregistered", provider?}` |
//! | `room` | `{room, change:"created", private, secure, paused, members, admins}`, `{room, change:"deleted"\|"setAside"\|"paused"\|"resumed"}`, or `{room, change:"members", members, admins}` |
//! | `resync` | `{}` |
//!
//! * **`message.body`** is the activity feed's preview: the first line of the
//!   text, at most 100 characters, and only while the dashboard's previews
//!   are on. A message in an end-to-end encrypted (secure) room never has a
//!   `body`, nor a `verified`: it is `{kind, room, from, id, ts}` only. `id`
//!   is the message id, `ts` is RFC 3339 UTC. Direct messages show `from`
//!   and `to`, and a `body` under the same rule as a room message.
//! * **`join`/`leave`/`presence`/`agent`/`room`** changes are found by
//!   comparing the roster and rooms four times a second while at least one
//!   stream is open, so they arrive within about 250 ms and are always
//!   idempotent: an event may repeat what the `snapshot` already said. A room
//!   that is created is announced by `room` `created` with its members, not
//!   by `join`s.
//! * **`resync`**: the client fell behind (its queue of 1024 events
//!   overflowed). Events were dropped; the server sends a fresh `snapshot`
//!   straight after, and the client must replace what it knows with it.
//! * At most [`MAX_STREAMS`] streams are open at once; one more is refused
//!   `429 too_many_streams`. A stream ends when the session is logged out or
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
use crate::bus::{LiveMessage, LiveView};

/// How many streams may be open at once.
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

/// Holds one of the [`MAX_STREAMS`] slots for as long as a stream lives.
struct Slot(Arc<Hub>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, Ordering::AcqRel);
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

    /// Take a slot, turn the tap on and baseline the comparison. `Err` with
    /// the response to send when the cap is reached or the daemon is closing.
    fn open(self: &Arc<Self>) -> Result<Slot, Box<Response>> {
        let mut open = self.streams.load(Ordering::Acquire);
        loop {
            if open >= MAX_STREAMS {
                let mut r = super::too_many_streams();
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return Err(Box::new(r));
            }
            match self.streams.compare_exchange_weak(
                open,
                open + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => open = now,
            }
        }
        let slot = Slot(self.clone());
        {
            let mut state = self.state.lock();
            if state.prev.is_none() {
                match self.ctx.bus.live_view() {
                    Ok(view) => rebase(&mut state, view),
                    Err(e) => return Err(Box::new(super::error(&e))),
                }
            }
            self.ctx.bus.set_live_wanted(true);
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
                        self.ctx.bus.set_live_wanted(false);
                        while taps.try_recv().is_ok() {}
                    }
                }
                self.wake.notified().await;
                continue;
            }
            tokio::select! {
                got = taps.recv() => match got {
                    Ok(msg) => self.on_message(&msg),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        self.publish("resync", &json!({}));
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
        let Ok(view) = self.ctx.bus.live_view() else {
            return false;
        };
        let events = {
            let mut state = self.state.lock();
            state.rate.prune(now_secs());
            let events = state
                .prev
                .as_ref()
                .map(|old| diff(old, &view))
                .unwrap_or_default();
            rebase(&mut state, view);
            events
        };
        for (name, data) in events {
            self.publish(name, &data);
        }
        true
    }

    /// A fresh snapshot with its id, or `None` once the daemon is closing.
    fn snapshot(&self) -> Option<(u64, Value)> {
        let id = self.next_id();
        let view = self.ctx.bus.live_view().ok()?;
        let operator = self
            .ctx
            .operator
            .as_ref()
            .ok()
            .map(|op| op.name().as_str().to_string());
        let state = self.state.lock();
        Some((
            id,
            snapshot_json(&view, &state.rate, operator.as_deref(), now_secs()),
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

fn snapshot_json(view: &LiveView, rate: &Rate, operator: Option<&str>, sec: u64) -> Value {
    let rooms: Vec<Value> = view
        .rooms
        .iter()
        .map(|r| {
            json!({
                "room": r.name, "members": r.members, "admins": r.admins,
                "private": r.private, "secure": r.secure, "paused": r.paused,
                "setAside": false, "lastId": r.last_id,
                "perMinute": rate.per_minute(&r.name, sec),
            })
        })
        .collect();
    let agents: Vec<Value> = view
        .agents
        .iter()
        .map(|a| {
            json!({
                "agent": a.name, "provider": a.provider, "harness": a.harness,
                "listening": a.listening,
                "operator": operator.is_some_and(|o| o.eq_ignore_ascii_case(&a.name)),
                "shared": a.shared,
            })
        })
        .collect();
    json!({ "rooms": rooms, "agents": agents, "operator": operator })
}

/// What changed between two looks at the roster, in the order the events are
/// sent: registrations, new rooms, joins, leaves, member lists, presence,
/// pauses, then deleted rooms and deregistrations.
fn diff(old: &LiveView, new: &LiveView) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    let old_agents: HashMap<&str, _> = old.agents.iter().map(|a| (a.name.as_str(), a)).collect();
    let new_agents: HashMap<&str, _> = new.agents.iter().map(|a| (a.name.as_str(), a)).collect();
    for a in &new.agents {
        if !old_agents.contains_key(a.name.as_str()) {
            out.push((
                "agent",
                json!({ "agent": a.name, "change": "registered", "provider": a.provider }),
            ));
        }
    }
    let old_rooms: HashMap<&str, _> = old.rooms.iter().map(|r| (r.name.as_str(), r)).collect();
    let new_rooms: HashMap<&str, _> = new.rooms.iter().map(|r| (r.name.as_str(), r)).collect();
    for r in &new.rooms {
        let Some(was) = old_rooms.get(r.name.as_str()) else {
            out.push((
                "room",
                json!({
                    "room": r.name, "change": "created", "private": r.private,
                    "secure": r.secure, "paused": r.paused,
                    "members": r.members, "admins": r.admins,
                }),
            ));
            continue;
        };
        for m in r.members.iter().filter(|m| !was.members.contains(m)) {
            out.push(("join", json!({ "room": r.name, "agent": m })));
        }
        for m in was.members.iter().filter(|m| !r.members.contains(m)) {
            out.push(("leave", json!({ "room": r.name, "agent": m })));
        }
        if was.members != r.members || was.admins != r.admins {
            out.push((
                "room",
                json!({ "room": r.name, "change": "members", "members": r.members, "admins": r.admins }),
            ));
        }
        if was.paused != r.paused {
            let change = if r.paused { "paused" } else { "resumed" };
            out.push(("room", json!({ "room": r.name, "change": change })));
        }
    }
    for a in &new.agents {
        if let Some(was) = old_agents.get(a.name.as_str()) {
            if was.listening != a.listening {
                out.push((
                    "presence",
                    json!({ "agent": a.name, "listening": a.listening }),
                ));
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
            json!({ "agent": a.name, "change": "deregistered" }),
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

    fn agent(name: &str, listening: bool) -> LiveAgent {
        LiveAgent {
            name: name.into(),
            provider: None,
            harness: None,
            listening,
            shared: false,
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
        }
    }

    fn names(events: &[(&'static str, Value)]) -> Vec<&'static str> {
        events.iter().map(|(n, _)| *n).collect()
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
        let events = diff(&old, &new);
        assert_eq!(
            names(&events),
            ["agent", "join", "leave", "room", "room", "room", "presence", "room", "agent"]
        );
        assert_eq!(events[3].1["change"], "members");
        assert_eq!(events[5].1["change"], "created");
        assert_eq!(events[7].1["change"], "deleted");
        assert_eq!(events[8].1["change"], "deregistered");
    }

    /// Identical views produce no events.
    #[test]
    fn test_diff_of_equal_views_is_empty() {
        let view = LiveView {
            agents: vec![agent("A", true)],
            rooms: vec![room("r", &["A"], false)],
            set_aside: vec![],
        };
        assert!(diff(&view, &view).is_empty());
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
        assert_eq!(diff(&old, &new)[0].1["change"], "setAside");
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
}
