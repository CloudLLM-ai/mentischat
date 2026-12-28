// Run with node --test tests/world_awake.mjs. An agent that talks through one-shot calls holds
// nothing open, so it is not listening; the World draws it awake while the daemon says it made a
// request within its window (10 minutes), and asleep when that lapses. The card says which.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createWorld, reduce, isAwake } from '../src/dashboard_static/world/state.js';
import { overviewToSnapshot } from '../src/dashboard_static/world/feed.js';
import { describeAgent, presenceText } from '../src/dashboard_static/world/agentmenu.js';

const snap = agents => ({ operator: null, rooms: [], agents });
const world = agents => reduce(createWorld(), { type: 'snapshot', data: snap(agents), id: '1' }, 1000);

test('an agent active 2 minutes ago is awake though it is not listening; 20 minutes ago it is asleep', () => {
  const w = world([
    { agent: 'Busy', listening: false, awake: true, activeAgoSecs: 120 },
    { agent: 'Idle', listening: false, awake: false, activeAgoSecs: 1200 },
    { agent: 'Open', listening: true, awake: true, activeAgoSecs: 5000 },
  ]);
  assert.equal(isAwake(w.agents.get('busy')), true);
  assert.equal(w.agents.get('busy').listening, false);
  assert.equal(isAwake(w.agents.get('idle')), false);
  assert.equal(isAwake(w.agents.get('open')), true);
});

test('a presence event makes it awake, and the lapse event puts it back to sleep', () => {
  const w = world([{ agent: 'Busy', listening: false, awake: false, activeAgoSecs: 900 }]);
  const shape = w.shape;
  reduce(w, { type: 'presence', data: { agent: 'Busy', listening: false, awake: true, activeAgoSecs: 3 } }, 2000);
  assert.equal(isAwake(w.agents.get('busy')), true);
  assert.ok(w.shape > shape, 'the look changed, so the sprites are rebuilt');
  reduce(w, { type: 'presence', data: { agent: 'Busy', listening: false, awake: false, activeAgoSecs: 601 } }, 3000);
  assert.equal(isAwake(w.agents.get('busy')), false);
});

test('an older daemon without awake: awake exactly when listening', () => {
  const w = world([{ agent: 'Old', listening: false }]);
  assert.equal(isAwake(w.agents.get('old')), false);
  reduce(w, { type: 'presence', data: { agent: 'Old', listening: true } }, 2000);
  assert.equal(isAwake(w.agents.get('old')), true);
  reduce(w, { type: 'presence', data: { agent: 'Old', listening: false } }, 3000);
  assert.equal(isAwake(w.agents.get('old')), false);
});

test('the polled overview carries the same rule', () => {
  const o = { agents: [
    { name: 'A', presence: { listening: false, recentlyActive: true, activeAgoSecs: 90 } },
    { name: 'B', presence: { listening: false, recentlyActive: false, activeAgoSecs: 4000 } },
  ] };
  const [a, b] = overviewToSnapshot(o).agents;
  assert.deepEqual([a.awake, a.activeAgoSecs], [true, 90]);
  assert.equal(b.awake, false);
});

test('the card says listening, active N min ago or away (asleep); the Conductor is never asleep', () => {
  assert.equal(presenceText({ listening: true, awake: true, ago: 9999 }), 'listening');
  assert.equal(presenceText({ listening: false, awake: true, ago: 125 }), 'active 2 min ago');
  assert.equal(presenceText({ listening: false, awake: true, ago: 20 }), 'active just now');
  assert.equal(presenceText({ listening: false, awake: false, ago: 1200 }), 'away (asleep)');
  assert.equal(presenceText({ listening: false, awake: false, ago: null }, true), 'listening');
  const busy = { presence: { listening: false, recentlyActive: true, activeAgoSecs: 130 } };
  assert.equal(describeAgent(busy, {}).status, 'active 2 min ago');
  const idle = { presence: { listening: false, recentlyActive: false, activeAgoSecs: 1300 } };
  assert.equal(describeAgent(idle, {}).status, 'away (asleep)');
  assert.equal(describeAgent(null, { listening: false, awake: true, activeAt: Date.now() - 180000 }).status, 'active 3 min ago');
});
