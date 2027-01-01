// The World's model of the chat: rooms, agents, the recent conversation of each room, and the
// visual effects new traffic asks for. Fed by the live stream (`GET /dashboard/api/events`) or
// by the polling adapter (feed.js), event by event, through `reduce`. Pure: no DOM, no timers;
// the caller passes the clock, so tests/world_state.mjs can replay any sequence.
//
// Secure rooms (end-to-end encrypted) are shown as sealed vaults: the model keeps that they
// exist and how busy they are, never a body, whatever an event carries.
//
// Each room also keeps its active topics (`topics`, as topics.js normalizes them), from the
// snapshot and from `room` events (`created`, and `topics` whenever the list changes).
import { normalizeTopics } from './topics.js';

/** Messages kept per room for the dialogue window's scrollback. */
export const LOG_CAP = 300;
/** Effects waiting for the scene; older ones are dropped if nobody draws them. */
export const EFFECT_CAP = 512;
/** Traffic timestamps kept per room, for the glow and messages per minute. */
const TRAFFIC_CAP = 240;

export const lower = s => String(s ?? '').toLowerCase();

/** An empty model. A room's `title` is what people read and its `name` what commands and addresses
 * use; `systemRooms`, the dashboard's table of system rooms, gives those their own titles. */
export function createWorld(systemRooms = {}) {
  return {
    systemRooms,
    operator: null,
    rooms: new Map(),
    agents: new Map(),
    effects: [],
    /** Bumped whenever rooms or membership change, so the layout knows to run again. */
    shape: 0,
    /** Bumped on every change. */
    version: 0,
    /** Set by `resync`: the feed must fetch a fresh snapshot. */
    stale: false,
    lastEventId: null,
  };
}

function roomRecord(name) {
  return {
    name, title: name, key: lower(name), members: [], admins: [], private: false, secure: false, paused: false,
    setAside: false, lastId: 0, lot: null, basePerMinute: 0, baseAt: 0, traffic: [], log: [], logMonotonic: true, topics: [],
  };
}

function parseTsMs(ts, fallback) {
  if (typeof ts === 'number' && Number.isFinite(ts)) return ts;
  if (typeof ts === 'string' && ts) {
    const parsed = Date.parse(ts);
    if (Number.isFinite(parsed)) return parsed;
  }
  return typeof fallback === 'number' && Number.isFinite(fallback) ? fallback : NaN;
}

function isMonotonicLog(log) {
  for (let i = 1; i < log.length; i++) {
    if (!(log[i].tsMs >= log[i - 1].tsMs)) return false;
  }
  return true;
}

/** The room's place in the island (layout.js), from the dashboard's room record or event. */
const lotOf = data => (Number.isInteger(data.lot) ? data.lot : null);

function agentRecord(name) {
  return { name, key: lower(name), provider: null, harness: null, model: null, listening: false, awake: false, activeAt: null, watchers: 0, operator: false, shared: false, lead: false, role: 'member', rooms: new Set(), lastRoom: null, lastSpoke: 0 };
}

/**
 * Copy the fields of an agent record (the snapshot's agent shape, and the `agent` event's:
 * `{agent, provider, harness, model, listening, awake, activeAgoSecs, watchers, operator, shared, role, lead}`)
 * onto `rec`. `awake` is listening or recently active (the daemon's ACTIVE_WINDOW, 10 minutes); an
 * older daemon without it is awake exactly when listening. `now` (ms) dates `activeAgoSecs`.
 * Only the fields `src` carries change, so an old daemon's minimal event (a name and a
 * provider) leaves what is known alone.
 */
function applyAgentFields(world, rec, src, now = Date.now()) {
  const look = lookOf(rec);
  if (src.provider !== undefined) rec.provider = src.provider ?? null;
  if (src.harness !== undefined) rec.harness = src.harness ?? null;
  if (src.model !== undefined) rec.model = src.model ?? null;
  if (src.listening !== undefined) rec.listening = !!src.listening;
  if (src.awake !== undefined) rec.awake = !!src.awake;
  else if (src.listening !== undefined) rec.awake = !!src.listening;
  if (src.activeAgoSecs !== undefined) rec.activeAt = now - (Number(src.activeAgoSecs) || 0) * 1000;
  if (src.watchers !== undefined) rec.watchers = Number(src.watchers) || 0;
  if (src.shared !== undefined) rec.shared = !!src.shared;
  if (typeof src.role === 'string' && src.role) {
    rec.role = lower(src.role);
    rec.lead = rec.role === 'lead';
  } else if (src.lead !== undefined) {
    rec.lead = !!src.lead;
    rec.role = rec.lead ? 'lead' : 'member';
  }
  if (src.operator !== undefined) rec.operator = !!src.operator;
  if (world.operator != null && rec.key === lower(world.operator)) rec.operator = true;
  if (lookOf(rec) !== look) world.shape++;
}

/** Whether an agent is drawn awake: listening, or active within the daemon's window. */
export function isAwake(a) {
  return !!(a.listening || a.awake);
}

/** What the sprite shows of an agent: awake or asleep, shared, the operator, leader or chief. */
function lookOf(a) {
  return (isAwake(a) ? 1 : 0) | (a.shared ? 2 : 0) | (a.operator ? 4 : 0) | (a.lead ? 8 : 0) | (a.role === 'chief_of_staff' ? 16 : 0);
}

function ensureAgent(world, name) {
  const key = lower(name);
  let a = world.agents.get(key);
  if (!a) { a = agentRecord(name); world.agents.set(key, a); world.shape++; }
  return a;
}

function effect(world, e) {
  world.effects.push(e);
  if (world.effects.length > EFFECT_CAP) world.effects.splice(0, world.effects.length - EFFECT_CAP);
}

/** Make `room` the system room `system`, or none, with the title that goes with it. */
function setSystem(world, room, system) {
  room.system = system ?? null;
  room.title = world.systemRooms?.[room.system]?.title ?? room.name;
}

function setMembers(world, room, members, admins) {
  for (const a of world.agents.values()) a.rooms.delete(room.key);
  room.members = [...new Set((members || []).map(String))];
  if (admins) room.admins = [...new Set(admins.map(String))];
  for (const m of room.members) ensureAgent(world, m).rooms.add(room.key);
  world.shape++;
}

function applySnapshot(world, data, now) {
  const oldRooms = world.rooms;
  world.rooms = new Map();
  world.operator = data.operator ?? world.operator;
  const oldAgents = world.agents;
  world.agents = new Map();
  for (const a of data.agents || []) {
    const name = String(a.agent);
    const prev = oldAgents.get(lower(name));
    const rec = agentRecord(name);
    applyAgentFields(world, rec, a, now);
    rec.lastRoom = prev?.lastRoom ?? null;
    rec.lastSpoke = prev?.lastSpoke ?? 0;
    world.agents.set(rec.key, rec);
  }
  if (world.operator != null) ensureAgent(world, world.operator).operator = true;
  for (const r of data.rooms || []) {
    const name = String(r.room);
    const prev = oldRooms.get(lower(name));
    const room = roomRecord(name);
    Object.assign(room, {
      private: !!r.private, secure: !!r.secure, paused: !!r.paused, setAside: !!r.setAside,
      lastId: Number(r.lastId) || 0, lot: lotOf(r), basePerMinute: Number(r.perMinute) || 0, baseAt: now,
      traffic: prev ? prev.traffic : [], log: prev ? prev.log : [], logMonotonic: prev ? prev.logMonotonic : true, topics: normalizeTopics(r.topics),
    });
    setSystem(world, room, r.system);
    // A room that turned secure forgets every body it had.
    if (room.secure) room.log = room.log.map(seal);
    world.rooms.set(room.key, room);
    setMembers(world, room, r.members, r.admins || []);
  }
  world.stale = false;
  world.shape++;
}

function seal(entry) {
  const { body, ...rest } = entry;
  return rest;
}

/** Messages per minute in `room` at `now`: what was counted lately, or the snapshot's rate while it fades. */
export function perMinute(room, now) {
  let recent = 0;
  for (let i = room.traffic.length - 1; i >= 0 && now - room.traffic[i] < 60000; i--) recent++;
  const fading = room.basePerMinute * Math.max(0, 1 - (now - room.baseAt) / 60000);
  return Math.max(recent, Math.round(fading));
}

/** Seconds since the room last spoke, Infinity if never seen. */
export function quietFor(room, now) {
  return room.traffic.length ? (now - room.traffic[room.traffic.length - 1]) / 1000 : Infinity;
}

function roomMessage(world, data, now, broadcast, replay) {
  const room = world.rooms.get(lower(data.room));
  const from = String(data.from ?? '');
  // A message never adds to the roster: history can name agents that have left, and only
  // the snapshot and the roster events (agent, join, presence, room members) say who is here.
  // The room's log keeps who spoke.
  const speaker = world.agents.get(lower(from));
  if (speaker && !replay) { speaker.lastRoom = lower(data.room); speaker.lastSpoke = now; }
  if (!room) return;
  room.lastId = Math.max(room.lastId, Number(data.id) || 0);
  const body = !room.secure && typeof data.body === 'string' ? data.body : undefined;
  const fromKey = lower(from);
  // The same message twice (a resync, or a preview first and the full text later) is kept
  // once; a later copy only completes a cut body and brings the checked signature.
  const known = data.id == null ? null : room.log.find(m => String(m.id) === String(data.id) && (m.fromKey ?? lower(m.from)) === fromKey);
  if (known) {
    let changed = false;
    if (body !== undefined && (known.body === undefined || known.partial) && !data.partial) {
      changed = known.body !== body || !!known.partial;
      known.body = body;
      delete known.partial;
    }
    if (!data.partial && known.verified !== (data.verified !== false)) { known.verified = data.verified !== false; changed = true; }
    // An open bubble showing the preview learns the whole text (never for a secure room).
    if (changed && !replay && !room.secure) {
      effect(world, { type: 'complete', room: room.key, from, id: known.id, body: known.body ?? null, verified: known.verified, at: now });
    }
    return;
  }
  const tsMs = parseTsMs(data.ts, now);
  const entry = { id: data.id ?? null, from, fromKey, ts: data.ts ?? null, tsMs, verified: data.verified !== false, at: now };
  if (body !== undefined) { entry.body = body; if (data.partial) entry.partial = true; }
  if (broadcast) entry.broadcast = true;
  room.log.push(entry);
  const n = room.log.length;
  if (n > 1 && entry.id != null && room.log[n - 2].id != null && Number(room.log[n - 2].id) > Number(entry.id)) {
    room.log.sort((a, b) => Number(a.id ?? Infinity) - Number(b.id ?? Infinity));
    if (n > LOG_CAP) room.log.splice(0, n - LOG_CAP);
    room.logMonotonic = isMonotonicLog(room.log);
  } else {
    if (n > 1 && room.logMonotonic && !(entry.tsMs >= room.log[n - 2].tsMs)) room.logMonotonic = false;
    if (n > LOG_CAP) {
      room.log.splice(0, n - LOG_CAP);
      if (!room.logMonotonic) room.logMonotonic = isMonotonicLog(room.log);
    }
  }
  if (replay) return;
  room.traffic.push(now);
  if (room.traffic.length > TRAFFIC_CAP) room.traffic.splice(0, room.traffic.length - TRAFFIC_CAP);
  effect(world, { type: 'spark', room: room.key, from, at: now });
  effect(world, { type: 'bubble', room: room.key, from, at: now, id: entry.id, verified: entry.verified, body: room.secure ? null : (entry.body ?? null), secure: room.secure });
}

/**
 * Apply one event (`{ type, data, id }`) at time `now` (ms). Returns `world`, changed in place.
 * With `replay` (history fetched to fill a hall's scrollback) messages are kept without sparks
 * or bubbles. Unknown event types are ignored, so a newer daemon can add some.
 */
export function reduce(world, event, now = Date.now(), replay = false) {
  const data = event.data || {};
  if (event.id != null) world.lastEventId = event.id;
  world.version++;
  switch (event.type) {
    case 'snapshot':
      applySnapshot(world, data, now);
      break;
    case 'message': {
      if (data.kind === 'room') roomMessage(world, data, now, false, replay);
      else if (data.kind === 'direct') {
        if (!replay) effect(world, { type: 'plane', from: String(data.from), to: data.to == null ? null : String(data.to), at: now });
      } else if (data.kind === 'broadcast') {
        if (!replay) effect(world, { type: 'crier', from: String(data.from ?? ''), body: typeof data.body === 'string' ? data.body : null, at: now });
        if (data.room) roomMessage(world, data, now, true, replay);
      }
      break;
    }
    case 'join': {
      const room = world.rooms.get(lower(data.room));
      if (room && !room.members.some(m => lower(m) === lower(data.agent))) {
        room.members.push(String(data.agent));
        ensureAgent(world, data.agent).rooms.add(room.key);
        world.shape++;
        effect(world, { type: 'join', room: room.key, agent: String(data.agent), at: now });
      }
      break;
    }
    case 'leave': {
      const room = world.rooms.get(lower(data.room));
      if (room) {
        const was = room.members.find(m => lower(m) === lower(data.agent));
        room.members = room.members.filter(m => lower(m) !== lower(data.agent));
        room.admins = room.admins.filter(m => lower(m) !== lower(data.agent));
        world.agents.get(lower(data.agent))?.rooms.delete(room.key);
        world.shape++;
        // Its seat empties: the view lets the sprite fade out where it sat.
        if (was !== undefined) effect(world, { type: 'leave', room: room.key, agent: was, at: now });
      }
      break;
    }
    case 'presence': {
      const a = ensureAgent(world, data.agent);
      applyAgentFields(world, a, { listening: !!data.listening, awake: data.awake, activeAgoSecs: data.activeAgoSecs, watchers: data.watchers ?? undefined, shared: data.shared ?? undefined }, now);
      break;
    }
    case 'agent': {
      if (data.change === 'registered' || data.change === 'updated') {
        // The whole record (from 0.6.1), or an older daemon's name and provider.
        const rec = data.record && typeof data.record === 'object' ? data.record : data;
        const name = data.agent ?? rec.agent;
        if (name == null || name === '') break;
        applyAgentFields(world, ensureAgent(world, String(name)), rec, now);
      } else if (data.change === 'deregistered') {
        const key = lower(data.agent);
        const gone = world.agents.get(key);
        if (world.agents.delete(key)) {
          effect(world, { type: 'gone', agent: gone.name, at: now });
          for (const room of world.rooms.values()) room.members = room.members.filter(m => lower(m) !== key);
          world.shape++;
        }
      }
      break;
    }
    case 'room': {
      const key = lower(data.room);
      if (data.change === 'created') {
        if (!world.rooms.has(key)) {
          const room = roomRecord(String(data.room));
          setSystem(world, room, data.system);
          room.private = !!data.private; room.secure = !!data.secure; room.lot = lotOf(data); room.baseAt = now;
          room.topics = normalizeTopics(data.topics);
          world.rooms.set(key, room);
          setMembers(world, room, data.members || [], data.admins || []);
        }
      } else if (data.change === 'deleted') {
        if (world.rooms.delete(key)) {
          for (const a of world.agents.values()) { a.rooms.delete(key); if (a.lastRoom === key) a.lastRoom = null; }
          world.shape++;
        }
      } else {
        const room = world.rooms.get(key);
        if (!room) break;
        // A new list of topics changes the big screen only, not where anything stands.
        if (data.change === 'topics') { room.topics = normalizeTopics(data.topics); break; }
        if (data.change === 'paused') room.paused = true;
        else if (data.change === 'resumed') room.paused = false;
        else if (data.change === 'setAside') room.setAside = true;
        else if (data.change === 'members') setMembers(world, room, data.members || room.members, data.admins);
        for (const flag of ['private', 'secure', 'paused', 'setAside']) if (typeof data[flag] === 'boolean') room[flag] = data[flag];
        if (room.secure) room.log = room.log.map(seal);
        world.shape++;
      }
      break;
    }
    case 'resync':
      world.stale = true;
      break;
    default:
      world.version--;
  }
  return world;
}

/** Take the effects the scene has not drawn yet. */
export function drainEffects(world) {
  const out = world.effects;
  world.effects = [];
  return out;
}

/** The room an agent is drawn at: where it last spoke if still a member, else its first room by name. */
export function homeRoom(agent) {
  if (agent.lastRoom && agent.rooms.has(agent.lastRoom)) return agent.lastRoom;
  let best = null;
  for (const r of agent.rooms) if (best === null || r < best) best = r;
  return best;
}
