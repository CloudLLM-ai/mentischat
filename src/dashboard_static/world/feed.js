// Where the World's events come from. First choice: the live stream
// `GET /dashboard/api/events` (Server-Sent Events: `snapshot`, `message`, `join`, `leave`,
// `presence`, `agent`, `room`, `resync`). When the browser cannot open it (an older daemon
// without the route, a proxy that buffers, too many streams), the same events are made from
// the dashboard's existing polled APIs: `/overview` for rooms and agents, `/activity` for
// traffic, and `/rooms/{room}/messages` for the full text of the room being watched.
//
// The converters are pure and exported for tests/world_feed.mjs.

export const OVERVIEW_MS = 3000;
export const ACTIVITY_MS = 1200;
export const ROOM_MS = 2000;
/** Stream failures in a row before the feed settles for polling (it tries the stream again later). */
const STREAM_RETRIES = 2;
const STREAM_RETRY_MS = 60000;
const EVENT_NAMES = ['snapshot', 'message', 'join', 'leave', 'presence', 'agent', 'room', 'resync'];

/** A `snapshot` event's data from the body of `GET /dashboard/api/overview`. */
export function overviewToSnapshot(o) {
  const operator = o?.dashboard?.operator?.name ?? null;
  const rooms = (o?.rooms || []).map(r => ({
    room: r.room,
    ...(r.system != null ? { system: r.system } : {}),
    members: (r.members || []).map(m => m.agent),
    admins: (r.members || []).filter(m => m.role === 'admin' || m.role === 'operator').map(m => m.agent),
    private: r.public === false,
    secure: !!r.encrypted,
    paused: !!r.paused,
    setAside: !!r.setAside,
    lastId: 0,
    perMinute: 0,
    lot: r.lot ?? null,
    topics: r.topics ?? [],
  }));
  const agents = (o?.agents || []).map(a => {
    const role = typeof a.role === 'string' && a.role ? a.role.toLowerCase() : 'member';
    return {
      agent: a.name,
      provider: a.provider ?? null,
      harness: a.harnessName ?? null,
      role,
      lead: role === 'lead',
      listening: !!a.presence?.listening,
      awake: !!(a.presence?.listening || a.presence?.recentlyActive),
      activeAgoSecs: a.presence?.activeAgoSecs,
      operator: operator != null && String(a.name).toLowerCase() === String(operator).toLowerCase(),
      shared: (a.presence?.streams ?? 0) > 1,
    };
  });
  return { rooms, agents, operator };
}

/**
 * `message` events from a page of `GET /dashboard/api/activity`: one per sent message. The feed
 * has no signature check, only whether the body is signed; the room view's poll brings the
 * verified flag. `secureRooms` (lowercase names) never get a body.
 */
export function activityToEvents(page, secureRooms = new Set()) {
  const out = [];
  for (const e of page?.events || []) {
    if (e.kind !== 'sent') continue;
    const secure = e.encrypted || (e.room != null && secureRooms.has(String(e.room).toLowerCase()));
    const data = e.room != null
      ? { kind: 'room', room: e.room, from: e.from, id: e.id, ts: e.at, verified: e.signed !== false }
      : { kind: 'direct', from: e.from, to: e.to ?? null, id: e.id, ts: e.at, verified: e.signed !== false };
    if (!secure && e.room != null && typeof e.preview === 'string') { data.body = e.preview; data.partial = true; }
    out.push({ type: 'message', data });
  }
  return out;
}

/** `message` events from a page of `GET /dashboard/api/rooms/{room}/messages`, oldest first. */
export function messagesToEvents(room, page) {
  const list = [...(page?.messages || [])].sort((a, b) => Number(a.id) - Number(b.id));
  return list.map(m => {
    const data = { kind: 'room', room, from: m.from, id: m.id, ts: m.createdAt, verified: !!m.signed && !!m.verified };
    if (!m.encrypted && typeof m.text === 'string') data.body = m.text;
    return { type: 'message', data };
  });
}

/**
 * Runs the stream or the polls and hands every event to `onEvent(event, replay)`; `replay` is
 * true for history that should fill the scrollback without sparks. `onMode('live' | 'polling'
 * | 'offline')` says which source is in use. `api(path)` is the dashboard's JSON fetch.
 */
export class Feed {
  constructor({ api, onEvent, onMode = () => {}, showsLatest = () => true, EventSourceImpl = globalThis.EventSource }) {
    this.api = api;
    this.showsLatest = showsLatest;
    this.onEvent = onEvent;
    this.onMode = onMode;
    this.ES = EventSourceImpl;
    this.timers = new Set();
    this.stopped = false;
    this.mode = null;
    this.failures = 0;
    this.polling = false;
    this.pollGen = 0;
    this.overviewTimer = null;
    this.activityTimer = null;
    this.retryTimer = null;
    this.room = null;
    this.roomGen = 0;
    this.roomTimer = null;
    this.roomSeen = new Map();
    this.roomRead = new Map();
    this.latest = null;
    this.secure = new Set();
  }

  start() {
    if (this.ES) this.openStream(); else this.startPolling();
  }

  stop() {
    this.stopped = true;
    this.stopPolling();
    this.roomGen++;
    this.clearRoomTimer();
    this.closeStream();
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
  }

  setMode(mode) {
    if (mode !== this.mode) { this.mode = mode; this.onMode(mode); }
  }

  later(fn, ms) {
    if (this.stopped) return null;
    const t = setTimeout(() => { this.timers.delete(t); if (!this.stopped) fn(); }, ms);
    this.timers.add(t);
    return t;
  }

  cancel(t) {
    if (t == null) return;
    clearTimeout(t);
    this.timers.delete(t);
  }

  clearRoomTimer() {
    if (this.roomTimer !== null) {
      this.cancel(this.roomTimer);
      this.roomTimer = null;
    }
  }

  clearPollTimers() {
    if (this.overviewTimer !== null) { this.cancel(this.overviewTimer); this.overviewTimer = null; }
    if (this.activityTimer !== null) { this.cancel(this.activityTimer); this.activityTimer = null; }
    if (this.retryTimer !== null) { this.cancel(this.retryTimer); this.retryTimer = null; }
  }

  scheduleStreamRetry(gen) {
    this.cancel(this.retryTimer);
    this.retryTimer = this.later(() => {
      this.retryTimer = null;
      if (!this.stopped && this.polling && this.pollGen === gen && !this.source) {
        this.openStream();
      }
    }, STREAM_RETRY_MS);
  }

  // ── Live stream ─────────────────────────────────────────────────────────

  openStream() {
    if (this.stopped) return;
    this.cancel(this.retryTimer);
    this.retryTimer = null;
    let opened = false;
    let source;
    try {
      source = new this.ES('/dashboard/api/events', { withCredentials: true });
    } catch {
      this.startPolling();
      return;
    }
    this.source = source;
    source.onopen = () => {
      if (this.stopped || this.source !== source) return;
      opened = true;
      this.failures = 0;
      this.stopPolling();
      this.setMode('live');
    };
    for (const name of EVENT_NAMES) {
      source.addEventListener(name, ev => {
        if (this.stopped || this.source !== source) return;
        let data = {};
        try { data = JSON.parse(ev.data || '{}'); } catch { return; }
        if (name === 'snapshot') this.noteSecure(data.rooms || []);
        // The stream's body is the Activity preview (the first line, cut): the watched
        // room's poll completes it.
        if (name === 'message' && typeof data.body === 'string') data.partial = true;
        this.onEvent({ type: name, data, id: ev.lastEventId || null }, false);
      });
    }
    source.onerror = () => {
      if (this.stopped || this.source !== source) return;
      // EventSource retries by itself while it was open; a stream that never opened, or a
      // closed one, falls back to polling and tries the stream again later.
      if (opened && source.readyState !== 2) return;
      this.closeStream();
      this.failures++;
      if (this.failures >= STREAM_RETRIES) {
        this.startPolling();
        this.scheduleStreamRetry(this.pollGen);
      } else {
        this.retryTimer = this.later(() => {
          this.retryTimer = null;
          if (!this.stopped && !this.source) this.openStream();
        }, 1500);
      }
    };
  }

  closeStream() {
    if (this.source) {
      this.source.onopen = null;
      this.source.onerror = null;
      this.source.close();
      this.source = null;
    }
  }

  noteSecure(rooms) {
    this.secure = new Set(rooms.filter(r => r.secure).map(r => String(r.room).toLowerCase()));
  }

  // ── Polling ─────────────────────────────────────────────────────────────

  startPolling() {
    if (this.polling || this.stopped) return;
    this.polling = true;
    const gen = ++this.pollGen;
    this.clearPollTimers();
    this.setMode('polling');
    this.pollOverview(gen);
    this.pollActivity(gen);
  }

  stopPolling() {
    this.polling = false;
    this.pollGen++;
    this.clearPollTimers();
  }

  pollActive(gen) {
    return !this.stopped && this.polling && this.pollGen === gen;
  }

  async pollOverview(gen = this.pollGen) {
    if (!this.pollActive(gen)) return;
    try {
      const snap = overviewToSnapshot(await this.api('/overview'));
      if (!this.pollActive(gen)) return;
      this.noteSecure(snap.rooms);
      this.onEvent({ type: 'snapshot', data: snap }, false);
      if (this.mode === 'offline') this.setMode('polling');
    } catch {
      if (!this.pollActive(gen)) return;
      this.setMode('offline');
    }
    if (this.pollActive(gen)) {
      this.cancel(this.overviewTimer);
      this.overviewTimer = this.later(() => {
        this.overviewTimer = null;
        this.pollOverview(gen);
      }, globalThis.document?.hidden ? OVERVIEW_MS * 4 : OVERVIEW_MS);
    }
  }

  async pollActivity(gen = this.pollGen) {
    if (!this.pollActive(gen)) return;
    try {
      for (let pageCount = 0; pageCount < 8 && this.pollActive(gen); pageCount++) {
        const after = this.latest ?? 0;
        const page = await this.api('/activity?after=' + after);
        if (!this.pollActive(gen)) return;
        const latest = Number(page?.latest) || 0;
        // The first page is history from before the World opened, and a lower
        // `latest` means the daemon restarted: advance to the head with no sparks.
        if (this.latest === null || latest < this.latest) {
          this.latest = latest;
          break;
        }
        const events = page?.events || [];
        for (const e of activityToEvents(page, this.secure)) this.onEvent(e, false);
        if (!events.length) {
          this.latest = latest;
          break;
        }
        const lastSeq = Number(events[events.length - 1].seq) || 0;
        if (lastSeq <= after) {
          this.latest = Math.max(this.latest, latest);
          break;
        }
        this.latest = lastSeq;
        if (lastSeq >= latest) {
          this.latest = latest;
          break;
        }
      }
    } catch { /* the overview poll reports it */ }
    if (this.pollActive(gen)) {
      this.cancel(this.activityTimer);
      this.activityTimer = this.later(() => {
        this.activityTimer = null;
        this.pollActivity(gen);
      }, globalThis.document?.hidden ? ACTIVITY_MS * 4 : ACTIVITY_MS);
    }
  }

  /**
   * Watch `room` closely (its hall is open): its history, then its page every ROOM_MS for the
   * full texts and the checked signatures, whichever source the rest comes from. Null stops.
   */
  focusRoom(room) {
    this.room = room;
    const gen = ++this.roomGen;
    this.clearRoomTimer();
    if (!room || this.stopped) return;
    this.loadHistory(room, gen).then(() => {
      if (!this.stopped && this.roomGen === gen) this.pollRoom(room, gen);
    });
  }

  /**
   * Tell the daemon the open hall has shown `room` up to message `upTo`: only with the page in
   * view and the hall at its newest message (`showsLatest`), and only when the id rises.
   */
  markShown(room, upTo) {
    const key = room.toLowerCase(), before = this.roomRead.get(key) ?? 0;
    if (globalThis.document?.hidden || !this.showsLatest() || upTo <= before) return;
    this.roomRead.set(key, upTo);
    Promise.resolve(this.api(`/rooms/${encodeURIComponent(room)}/read`, { method: 'POST', body: JSON.stringify({ upTo }) }))
      // A mark the daemon read but could not save is asked again, which retries the save.
      .then(reply => { if (reply?.warnings?.length) this.roomRead.set(key, before); })
      .catch(() => this.roomRead.set(key, before));
  }

  async loadHistory(room, gen = this.roomGen) {
    try {
      const page = await this.api(`/rooms/${encodeURIComponent(room)}/messages`);
      if (this.stopped || this.roomGen !== gen) return;
      const events = messagesToEvents(room, page);
      for (const e of events) this.onEvent(e, true);
      const top = Math.max(0, ...events.map(e => Number(e.data.id) || 0));
      this.roomSeen.set(room.toLowerCase(), top);
      this.markShown(room, top);
    } catch { /* not a member, or a secure room: the hall shows what it can */ }
  }

  async pollRoom(room = this.room, gen = this.roomGen) {
    if (!room || this.stopped || this.roomGen !== gen) return;
    this.clearRoomTimer();
    try {
      const page = await this.api(`/rooms/${encodeURIComponent(room)}/messages`);
      if (this.stopped || this.roomGen !== gen) return;
      const seen = this.roomSeen.get(room.toLowerCase()) ?? 0;
      let top = seen;
      for (const e of messagesToEvents(room, page)) {
        const id = Number(e.data.id) || 0;
        if (id > seen) this.onEvent(e, false);
        top = Math.max(top, id);
      }
      this.roomSeen.set(room.toLowerCase(), top);
      this.markShown(room, top);
    } catch { /* shown elsewhere */ }
    if (!this.stopped && this.roomGen === gen) {
      this.roomTimer = this.later(() => {
        this.roomTimer = null;
        this.pollRoom(room, gen);
      }, ROOM_MS);
    }
  }
}
