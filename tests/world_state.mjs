// Run with node --test tests/world_state.mjs. The World view's event reducer (snapshot,
// message, join, leave, presence, agent, room, resync) and the polling adapter's converters.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createWorld, reduce, drainEffects, perMinute, homeRoom, LOG_CAP } from '../src/dashboard_static/world/state.js';
import { BubbleQueue } from '../src/dashboard_static/world/bubbles.js';
import { Feed, overviewToSnapshot, activityToEvents, messagesToEvents } from '../src/dashboard_static/world/feed.js';

const SNAP = {
  operator: 'Operator',
  rooms: [
    { room: 'lobby', members: ['Vega', 'Rigel', 'Operator'], admins: ['Vega', 'Operator'], private: false, secure: false, paused: false, setAside: false, lastId: 10, perMinute: 6 },
    { room: 'vault', members: ['Altair', 'Cygnus'], admins: ['Altair'], private: true, secure: true, paused: false, setAside: false, lastId: 4, perMinute: 2 },
  ],
  agents: [
    { agent: 'Vega', provider: 'anthropic', harness: 'claude_code', listening: true, operator: false, shared: false },
    { agent: 'Rigel', provider: 'openai', harness: 'codex', listening: false, operator: false, shared: true },
    { agent: 'Operator', provider: 'mentischat', listening: false, operator: true, shared: false },
    { agent: 'Altair', listening: true }, { agent: 'Cygnus', listening: true },
  ],
};
const fresh = (now = 1000) => reduce(createWorld(), { type: 'snapshot', data: structuredClone(SNAP), id: '1' }, now);

test('a snapshot builds rooms, agents, membership and the operator', () => {
  const w = fresh();
  assert.equal(w.operator, 'Operator');
  assert.equal(w.rooms.size, 2);
  assert.equal(w.agents.size, 5);
  assert.deepEqual([...w.agents.get('vega').rooms], ['lobby']);
  assert.equal(w.agents.get('operator').operator, true);
  assert.equal(w.agents.get('rigel').shared, true);
  assert.equal(w.agents.get('rigel').listening, false);
  assert.equal(w.rooms.get('vault').secure, true);
  assert.equal(w.lastEventId, '1');
  // The snapshot's rate counts until live traffic replaces it, then fades.
  assert.equal(perMinute(w.rooms.get('lobby'), 1000), 6);
  assert.equal(perMinute(w.rooms.get('lobby'), 61000), 0);
});

test('a room message is logged, sparks and bubbles; a repeat is kept once and completes a cut body', () => {
  const w = fresh();
  drainEffects(w);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'Lobby', from: 'Vega', id: 11, ts: 't', verified: true, body: 'first line', partial: true } }, 2000);
  const fx = drainEffects(w);
  assert.deepEqual(fx.map(e => e.type), ['spark', 'bubble']);
  assert.equal(fx[1].body, 'first line');
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 11, verified: false, body: 'first line\nand the rest' } }, 2100);
  // The open bubble learns the whole text and the checked signature: no new spark or bubble.
  assert.deepEqual(drainEffects(w), [{ type: 'complete', room: 'lobby', from: 'Vega', id: 11, body: 'first line\nand the rest', verified: false, at: 2100 }]);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 11, verified: false, body: 'first line\nand the rest' } }, 2200);
  assert.equal(drainEffects(w).length, 0, 'nothing new to tell');
  const log = w.rooms.get('lobby').log;
  assert.equal(log.length, 1);
  assert.equal(log[0].body, 'first line\nand the rest');
  assert.equal(log[0].verified, false);
  assert.equal(perMinute(w.rooms.get('lobby'), 2200), 6);
  assert.equal(w.agents.get('vega').lastRoom, 'lobby');
});

test('secure rooms never hold or show a body, whatever the event carries', () => {
  const w = fresh();
  drainEffects(w);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'vault', from: 'Altair', id: 5, ts: 't', body: 'top secret' } }, 2000);
  const vault = w.rooms.get('vault');
  assert.equal(vault.log.length, 1);
  assert.equal('body' in vault.log[0], false);
  const bubble = drainEffects(w).find(e => e.type === 'bubble');
  assert.equal(bubble.body, null);
  assert.equal(bubble.secure, true);
  assert.equal(JSON.stringify([...w.rooms.values()]).includes('top secret'), false);
  // A room that turns secure forgets the bodies it had.
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 12, body: 'plain' } }, 2100);
  reduce(w, { type: 'room', data: { room: 'lobby', change: 'members', secure: true } }, 2200);
  assert.equal(w.rooms.get('lobby').log.some(m => 'body' in m), false);
  // And a secure-room bubble never has text.
  const q = new BubbleQueue();
  const b = q.push({ from: 'Altair', body: 'top secret', secure: true }, 0);
  assert.equal(b.kind, 'sealed');
  assert.equal(b.text.includes('secret'), false);
});

test('direct messages make paper planes and broadcasts a town crier', () => {
  const w = fresh();
  drainEffects(w);
  reduce(w, { type: 'message', data: { kind: 'direct', from: 'Vega', to: 'Rigel', id: 20 } }, 2000);
  reduce(w, { type: 'message', data: { kind: 'broadcast', from: 'Operator', id: 21, body: 'maintenance at noon' } }, 2000);
  const fx = drainEffects(w);
  assert.deepEqual(fx.map(e => e.type), ['plane', 'crier']);
  assert.deepEqual([fx[0].from, fx[0].to], ['Vega', 'Rigel']);
  assert.equal(fx[1].body, 'maintenance at noon');
});

test('replayed history fills the scrollback in id order without sparks', () => {
  const w = fresh();
  drainEffects(w);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 9, body: 'new' } }, 2000);
  drainEffects(w);
  for (const id of [3, 4]) reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Rigel', id, body: `old ${id}` } }, 2100, true);
  assert.equal(drainEffects(w).length, 0);
  assert.deepEqual(w.rooms.get('lobby').log.map(m => m.id), [3, 4, 9]);
});

test('join, leave, presence, agent and room events change the world', () => {
  const w = fresh();
  const shape = w.shape;
  reduce(w, { type: 'join', data: { room: 'lobby', agent: 'Newbie' } }, 2000);
  assert.ok(w.rooms.get('lobby').members.includes('Newbie'));
  assert.ok(w.agents.get('newbie').rooms.has('lobby'));
  assert.ok(w.shape > shape);
  reduce(w, { type: 'leave', data: { room: 'lobby', agent: 'newbie' } }, 2000);
  assert.ok(!w.rooms.get('lobby').members.includes('Newbie'));
  assert.equal(w.agents.get('newbie').rooms.size, 0);
  reduce(w, { type: 'presence', data: { agent: 'Rigel', listening: true } }, 2000);
  assert.equal(w.agents.get('rigel').listening, true);
  reduce(w, { type: 'agent', data: { agent: 'Rigel', change: 'deregistered' } }, 2000);
  assert.equal(w.agents.has('rigel'), false);
  assert.ok(!w.rooms.get('lobby').members.includes('Rigel'));
  reduce(w, { type: 'room', data: { room: 'lobby', change: 'paused' } }, 2000);
  assert.equal(w.rooms.get('lobby').paused, true);
  reduce(w, { type: 'room', data: { room: 'lobby', change: 'resumed' } }, 2000);
  assert.equal(w.rooms.get('lobby').paused, false);
  reduce(w, { type: 'room', data: { room: 'garden', change: 'created', members: ['Vega'] } }, 2000);
  assert.ok(w.agents.get('vega').rooms.has('garden'));
  reduce(w, { type: 'room', data: { room: 'garden', change: 'deleted' } }, 2000);
  assert.equal(w.rooms.has('garden'), false);
  assert.equal(w.agents.get('vega').rooms.has('garden'), false);
  reduce(w, { type: 'something-new', data: {} }, 2000);
});

test('resync marks the world stale until the next snapshot, which keeps the scrollback', () => {
  const w = fresh();
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 11, body: 'hi' } }, 2000);
  reduce(w, { type: 'resync', data: {} }, 2000);
  assert.equal(w.stale, true);
  reduce(w, { type: 'snapshot', data: structuredClone(SNAP) }, 3000);
  assert.equal(w.stale, false);
  assert.equal(w.rooms.get('lobby').log.length, 1);
  assert.equal(w.agents.get('vega').lastRoom, 'lobby');
});

test('the scrollback and the effect queue are bounded', () => {
  const w = fresh();
  for (let i = 0; i < LOG_CAP + 50; i++) reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Vega', id: 100 + i, body: 'x' } }, 2000 + i);
  assert.equal(w.rooms.get('lobby').log.length, LOG_CAP);
  assert.ok(w.effects.length <= 512);
});

test('an agent is drawn at the room it last spoke in, else its first room by name', () => {
  const w = fresh();
  reduce(w, { type: 'join', data: { room: 'vault', agent: 'Vega' } }, 2000);
  assert.equal(homeRoom(w.agents.get('vega')), 'lobby');
  reduce(w, { type: 'message', data: { kind: 'room', room: 'vault', from: 'Vega', id: 6 } }, 2100);
  assert.equal(homeRoom(w.agents.get('vega')), 'vault');
});


test('the overview becomes a snapshot of the stream contract', () => {
  const o = {
    dashboard: { operator: { name: 'Operator' } },
    rooms: [
      { room: 'lobby', public: true, encrypted: false, paused: false, members: [{ agent: 'Vega', role: 'admin' }, { agent: 'Operator', role: 'operator' }, { agent: 'Rigel', role: 'participant' }] },
      { room: 'vault', public: false, encrypted: true, paused: true, members: [{ agent: 'Altair', role: 'admin' }] },
    ],
    agents: [{ name: 'Vega', provider: 'anthropic', harnessName: 'claude_code', presence: { listening: true, streams: 2 } }, { name: 'Operator', presence: {} }],
  };
  const s = overviewToSnapshot(o);
  assert.equal(s.operator, 'Operator');
  assert.deepEqual(s.rooms[0].admins, ['Vega', 'Operator']);
  assert.deepEqual([s.rooms[1].private, s.rooms[1].secure, s.rooms[1].paused], [true, true, true]);
  assert.deepEqual(s.agents[0], { agent: 'Vega', provider: 'anthropic', harness: 'claude_code', role: 'member', lead: false, listening: true, awake: true, activeAgoSecs: undefined, operator: false, shared: true });
  assert.equal(s.agents[1].operator, true);
  assert.deepEqual(overviewToSnapshot({}), { rooms: [], agents: [], operator: null });
  // Role values (chief_of_staff, lead, member) carry through with lead true for lead only.
  const roles = overviewToSnapshot({ agents: [
    { name: 'Chief', role: 'chief_of_staff' },
    { name: 'Boss', role: 'lead' },
    { name: 'Plain', role: 'member' },
  ] }).agents;
  assert.deepEqual(roles.map(a => [a.role, a.lead]), [['chief_of_staff', false], ['lead', true], ['member', false]]);
});

test('activity becomes message events, reads are skipped and secure rooms get no body', () => {
  const page = { latest: 4, events: [
    { seq: 1, kind: 'sent', at: 't1', from: 'Vega', room: 'lobby', id: 1, signed: true, encrypted: false, preview: 'hi' },
    { seq: 2, kind: 'read', at: 't2', from: 'Vega', room: 'lobby', reader: 'Rigel', id: 1, signed: true, encrypted: false },
    { seq: 3, kind: 'sent', at: 't3', from: 'Altair', room: 'vault', id: 2, signed: true, encrypted: false, preview: 'leak?' },
    { seq: 4, kind: 'sent', at: 't4', from: 'Vega', to: 'Rigel', id: 3, signed: true, encrypted: false, preview: 'dm' },
  ] };
  const ev = activityToEvents(page, new Set(['vault']));
  assert.equal(ev.length, 3);
  assert.deepEqual(ev[0].data, { kind: 'room', room: 'lobby', from: 'Vega', id: 1, ts: 't1', verified: true, body: 'hi', partial: true });
  assert.equal('body' in ev[1].data, false);
  assert.deepEqual(ev[2].data, { kind: 'direct', from: 'Vega', to: 'Rigel', id: 3, ts: 't4', verified: true });
});

test('a room page becomes message events in id order with the checked signature', () => {
  const ev = messagesToEvents('lobby', { messages: [
    { id: 7, from: 'Rigel', createdAt: 't7', text: 'later', signed: true, verified: false, encrypted: false },
    { id: 5, from: 'Vega', createdAt: 't5', text: 'first', signed: true, verified: true, encrypted: false },
    { id: 6, from: 'Altair', createdAt: 't6', text: null, signed: true, verified: true, encrypted: true },
  ] });
  assert.deepEqual(ev.map(e => e.data.id), [5, 6, 7]);
  assert.equal(ev[0].data.verified, true);
  assert.equal(ev[2].data.verified, false);
  assert.equal('body' in ev[1].data, false);
});

// A stand-in EventSource: `fail` makes it error before opening, else it opens and can emit.
function fakeSource(fail) {
  const made = [];
  class FakeES {
    constructor(url) { this.url = url; this.readyState = 0; this.listeners = {}; made.push(this); setTimeout(() => fail ? (this.readyState = 2, this.onerror?.()) : (this.readyState = 1, this.onopen?.()), 0); }
    addEventListener(name, fn) { this.listeners[name] = fn; }
    emit(name, data, id) { this.listeners[name]?.({ data: JSON.stringify(data), lastEventId: id }); }
    close() { this.readyState = 2; }
  }
  return { FakeES, made };
}
const tick = ms => new Promise(r => setTimeout(r, ms));

test('the feed uses the live stream when it opens and hands its events on', async () => {
  const { FakeES, made } = fakeSource(false);
  const events = [], modes = [];
  const feed = new Feed({ api: async () => { throw new Error('no polling expected'); }, onEvent: e => events.push(e), onMode: m => modes.push(m), EventSourceImpl: FakeES });
  feed.start();
  await tick(5);
  assert.equal(made[0].url, '/dashboard/api/events');
  made[0].emit('snapshot', { rooms: [{ room: 'vault', secure: true }], agents: [], operator: 'Operator' }, '1');
  made[0].emit('message', { kind: 'room', room: 'lobby', from: 'Vega', id: 3 }, '2');
  assert.deepEqual(modes, ['live']);
  made[0].emit('message', { kind: 'room', room: 'lobby', from: 'Vega', id: 4, body: 'a first line' }, '3');
  assert.equal(events.at(-1).data.partial, true, 'the stream body is a preview, completed by the room poll');
  assert.deepEqual(events.map(e => [e.type, e.id]), [['snapshot', '1'], ['message', '2'], ['message', '3']]);
  assert.ok(feed.secure.has('vault'));
  feed.stop();
});

test('the feed falls back to polling the dashboard when the stream cannot open', async () => {
  const { FakeES } = fakeSource(true);
  const asked = [], events = [], modes = [];
  const api = async path => {
    asked.push(path);
    if (path === '/overview') return { dashboard: { operator: { name: 'Operator' } }, rooms: [{ room: 'lobby', public: true, members: [] }], agents: [] };
    if (path.startsWith('/activity')) return { latest: 0, events: [] };
    return {};
  };
  const feed = new Feed({ api, onEvent: e => events.push(e), onMode: m => modes.push(m), EventSourceImpl: FakeES });
  feed.start();
  await tick(1700);
  feed.stop();
  assert.equal(modes.at(-1), 'polling');
  assert.ok(asked.includes('/overview'));
  assert.ok(asked.some(p => p.startsWith('/activity?after=')));
  assert.equal(events[0].type, 'snapshot');
  assert.equal(events[0].data.rooms[0].room, 'lobby');
});

test('without EventSource at all the feed polls from the start', async () => {
  const modes = [];
  const feed = new Feed({ api: async () => ({ latest: 0, events: [] }), onEvent: () => {}, onMode: m => modes.push(m), EventSourceImpl: undefined });
  feed.start();
  await tick(5);
  feed.stop();
  assert.deepEqual(modes, ['polling']);
});

test('an agent that leaves a room or the roster leaves an effect, so its sprite can fade out', () => {
  const w = fresh();
  drainEffects(w);
  reduce(w, { type: 'leave', data: { room: 'Lobby', agent: 'Rigel' } }, 2000);
  assert.deepEqual(drainEffects(w).filter(e => e.type === 'leave'), [{ type: 'leave', room: 'lobby', agent: 'Rigel', at: 2000 }]);
  reduce(w, { type: 'leave', data: { room: 'lobby', agent: 'Rigel' } }, 2100);
  assert.equal(drainEffects(w).length, 0, 'a repeat changes nothing and says nothing');
  reduce(w, { type: 'agent', data: { agent: 'Vega', change: 'deregistered' } }, 2200);
  assert.deepEqual(drainEffects(w).filter(e => e.type === 'gone'), [{ type: 'gone', agent: 'Vega', at: 2200 }]);
  reduce(w, { type: 'agent', data: { agent: 'Vega', change: 'deregistered' } }, 2300);
  assert.equal(drainEffects(w).length, 0);
});

test('replaying history never brings a departed speaker back to the roster', () => {
  const w = fresh();
  reduce(w, { type: 'agent', data: { agent: 'Rigel', change: 'deregistered' } }, 2000);
  drainEffects(w);
  const shape = w.shape;
  // The room's history, as the hall loads it: Rigel and someone who left long ago spoke.
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Rigel', id: 3, body: 'old words' } }, 2100, true);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Ghost', id: 4, body: 'older words' } }, 2100, true);
  assert.equal(w.agents.has('rigel'), false, 'Rigel stays gone');
  assert.equal(w.agents.has('ghost'), false);
  assert.equal(w.shape, shape, 'the roster did not change');
  assert.deepEqual(w.rooms.get('lobby').log.map(m => m.from), ['Rigel', 'Ghost'], 'the history keeps who spoke');
  // Live messages and direct mail do not create roster entries either: only the snapshot and
  // roster events (register, join, presence) do.
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lobby', from: 'Stranger', id: 12, body: 'hi' } }, 2200);
  reduce(w, { type: 'message', data: { kind: 'direct', from: 'Stranger', to: 'Nobody', id: 13 } }, 2200);
  assert.equal(w.agents.has('stranger'), false);
  assert.equal(w.agents.has('nobody'), false);
});

test('a registration event carries the whole agent record; old minimal events still work', () => {
  const w = fresh();
  // The full record, the same shape as the snapshot's agents: a new agent already listening.
  reduce(w, { type: 'agent', data: { agent: 'Nova', change: 'registered', provider: 'openai', harness: 'codex', model: 'gpt-6', listening: true, shared: false, watchers: 1, operator: false } }, 2000);
  let a = w.agents.get('nova');
  assert.equal(a.listening, true, 'not drawn asleep');
  assert.equal(a.harness, 'codex');
  assert.equal(a.model, 'gpt-6');
  assert.equal(a.watchers, 1);
  // An update changes only what it carries.
  reduce(w, { type: 'agent', data: { agent: 'nova', change: 'updated', shared: true } }, 2100);
  a = w.agents.get('nova');
  assert.equal(a.shared, true);
  assert.equal(a.listening, true, 'kept');
  assert.equal(a.harness, 'codex', 'kept');
  reduce(w, { type: 'agent', data: { agent: 'Nova', change: 'updated', listening: false, harness: 'claude_code' } }, 2200);
  assert.equal(w.agents.get('nova').listening, false);
  assert.equal(w.agents.get('nova').harness, 'claude_code');
  // The old minimal event: a name and a provider, nothing else is reset.
  reduce(w, { type: 'agent', data: { agent: 'Vega', change: 'registered', provider: 'anthropic' } }, 2300);
  assert.equal(w.agents.get('vega').listening, true, 'a known listening agent stays awake');
  reduce(w, { type: 'agent', data: { agent: 'Old', change: 'registered', provider: 'xai' } }, 2300);
  assert.equal(w.agents.get('old').provider, 'xai');
  assert.equal(w.agents.get('old').listening, false);
  // The snapshot keeps the same fields.
  const s = reduce(createWorld(), { type: 'snapshot', data: { operator: 'Operator', rooms: [], agents: [{ agent: 'Nova', harness: 'codex', model: 'gpt-6', listening: true, watchers: 2, shared: false }] } }, 1);
  assert.equal(s.agents.get('nova').model, 'gpt-6');
  assert.equal(s.agents.get('nova').watchers, 2);
});

test('a change of listening, shared or operator redraws the agent; other fields do not', () => {
  const w = fresh();
  let shape = w.shape;
  reduce(w, { type: 'presence', data: { agent: 'Rigel', listening: true } }, 2000);
  assert.notEqual(w.shape, shape, 'Rigel wakes up on screen');
  shape = w.shape;
  reduce(w, { type: 'presence', data: { agent: 'Rigel', listening: true, watchers: 2 } }, 2001);
  assert.equal(w.shape, shape, 'the same look: no rebuild');
  reduce(w, { type: 'agent', data: { agent: 'Rigel', change: 'updated', model: 'gpt-6', watchers: 3 } }, 2002);
  assert.equal(w.shape, shape);
  reduce(w, { type: 'agent', data: { agent: 'Rigel', change: 'updated', shared: false } }, 2003);
  assert.notEqual(w.shape, shape, 'no longer shared');
  shape = w.shape;
  reduce(w, { type: 'agent', data: { agent: 'Rigel', change: 'updated', role: 'chief_of_staff' } }, 2004);
  assert.notEqual(w.shape, shape, 'Chief of Staff redraws the agent');
  assert.equal(w.agents.get('rigel').role, 'chief_of_staff');
  assert.equal(w.agents.get('rigel').lead, false);
});

test('a room keeps the lot the dashboard gives it, by snapshot, event or polling', () => {
  const data = structuredClone(SNAP);
  data.rooms[0].lot = 0;
  const w = reduce(createWorld(), { type: 'snapshot', data, id: '1' }, 1000);
  assert.equal(w.rooms.get('lobby').lot, 0);
  // A record without one has none: the plan places it after the others.
  assert.equal(w.rooms.get('vault').lot, null);
  reduce(w, { type: 'room', data: { room: 'attic', change: 'created', members: [], admins: [], lot: 2 }, id: '2' }, 1001);
  assert.equal(w.rooms.get('attic').lot, 2);
  const polled = overviewToSnapshot({ rooms: [{ room: 'a', public: true, lot: 3 }, { room: 'b', public: true }] });
  assert.deepEqual(polled.rooms.map(r => r.lot), [3, null]);
});
