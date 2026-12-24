// Run with node --test tests/world_commands.mjs. What the Operator types in the World's text
// box and the existing dashboard request it becomes.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { parseInput, requestFor } from '../src/dashboard_static/world/commands.js';

test('plain text in a room is a send through the room send endpoint', () => {
  const cmd = parseInput('hello #lobby', 'lobby');
  assert.deepEqual(cmd, { kind: 'send', text: 'hello #lobby' });
  assert.deepEqual(requestFor(cmd, 'lobby'), { path: '/rooms/lobby/send', body: { text: 'hello #lobby' } });
  assert.deepEqual(requestFor(parseInput('x', 'war room'), 'war room').path, '/rooms/war%20room/send');
  assert.equal(parseInput('   ', 'lobby').kind, 'none');
  assert.equal(parseInput('hi', null).kind, 'error', 'the overworld has no room to talk in');
});

test('/broadcast goes through the same send, from a room or from the overworld', () => {
  const cmd = parseInput('/broadcast  maintenance at noon ', null);
  assert.deepEqual(cmd, { kind: 'broadcast', text: 'maintenance at noon' });
  assert.deepEqual(requestFor(cmd, null, 'lobby'), { path: '/rooms/lobby/send', body: { text: '/broadcast maintenance at noon' } });
  assert.equal(requestFor(cmd, null, null), null);
  assert.equal(parseInput('/BROADCAST hi', 'ops').kind, 'broadcast');
  assert.equal(parseInput('/broadcast', 'ops').kind, 'error');
});

test('/kick, /pause and the other room commands call the room page actions', () => {
  assert.deepEqual(parseInput('/kick Mallory', 'lobby'), { kind: 'op', op: 'kick', agent: 'Mallory' });
  assert.deepEqual(requestFor(parseInput('/kick Mallory', 'lobby'), 'lobby'), { path: '/rooms/lobby/kick', body: { agent: 'Mallory' } });
  assert.deepEqual(requestFor(parseInput('/pause', 'lobby'), 'lobby'), { path: '/rooms/lobby/pause', body: {} });
  assert.deepEqual(requestFor(parseInput('/pause back at noon', 'lobby'), 'lobby'), { path: '/rooms/lobby/pause', body: { reason: 'back at noon' } });
  assert.deepEqual(requestFor(parseInput('/resume', 'lobby'), 'lobby'), { path: '/rooms/lobby/resume', body: {} });
  for (const op of ['ban', 'unban', 'invite', 'promote', 'demote']) assert.equal(parseInput(`/${op} Vega`, 'r').op, op);
  assert.equal(parseInput('/kick', 'lobby').kind, 'error');
  assert.equal(parseInput('/kick two names', 'lobby').kind, 'error');
  assert.equal(parseInput('/kick ../x', 'lobby').kind, 'error');
  assert.equal(parseInput('/kick Vega', null).kind, 'error', 'room commands need a room');
  assert.equal(parseInput('/delete', 'lobby').kind, 'error', 'deleting a room stays on the Rooms page');
  assert.equal(parseInput('/help', 'lobby').kind, 'help');
});

test('// sends a leading slash, but never one the daemon would read as a broadcast', () => {
  assert.deepEqual(parseInput('//shrug', 'lobby'), { kind: 'send', text: '/shrug' });
  assert.equal(parseInput('//broadcast x', 'lobby').kind, 'error');
});
