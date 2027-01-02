// Run with node --test tests/world_commands.mjs. What the Operator types in the World's text
// box and the existing dashboard request it becomes.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { COMMANDS, HELP, commandWorks, formatAction, parseInput, requestFor } from '../src/dashboard_static/world/commands.js';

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

test('/chief, /lead, /member and /unlead (synonym) work in a room or on the island and use the role endpoint', () => {
  const byName = Object.fromEntries(COMMANDS.map(c => [c.name, c]));
  assert.equal(byName.chief.desc, 'Make Chief of Staff');
  assert.equal(byName.lead.desc, 'Make Leader');
  assert.equal(byName.member.desc, 'Demote to Member');
  assert.equal(byName.promote.desc, 'Make Admin');
  assert.equal(byName.demote.desc, 'Demote Admin to Participant');
  assert.match(HELP, /\/chief NAME, \/lead NAME, \/member NAME/);

  for (const where of ['lobby', null]) {
    const c = parseInput('/chief Alpha', where);
    assert.deepEqual(c, { kind: 'role', id: 'chief', agent: 'Alpha' });
    assert.deepEqual(requestFor(c, where), { path: '/agents/Alpha/role', body: { role: 'chief_of_staff' } });

    const l = parseInput('/lead Heron', where);
    assert.deepEqual(l, { kind: 'role', id: 'lead', agent: 'Heron' });
    assert.deepEqual(requestFor(l, where), { path: '/agents/Heron/role', body: { role: 'lead' } });

    const m = parseInput('/member Heron', where);
    assert.deepEqual(m, { kind: 'role', id: 'member', agent: 'Heron' });
    assert.deepEqual(requestFor(m, where), { path: '/agents/Heron/role', body: { role: 'member' } });

    const u = parseInput('/unlead Heron', where);
    assert.deepEqual(u, { kind: 'role', id: 'member', agent: 'Heron' });
    assert.deepEqual(requestFor(u, where), { path: '/agents/Heron/role', body: { role: 'member' } });
  }
  for (const bad of ['/chief', '/chief a b', '/lead ../x', '/member', '/unlead']) {
    assert.equal(parseInput(bad, 'lobby').kind, 'error', bad);
  }
});

test('// sends a leading slash, but never one the daemon would read as a broadcast', () => {
  assert.deepEqual(parseInput('//shrug', 'lobby'), { kind: 'send', text: '/shrug' });
  assert.equal(parseInput('//broadcast x', 'lobby').kind, 'error');
});

test('in a box that writes to one agent, plain text is for that agent and commands act on the room', () => {
  const direct = text => ({ kind: 'direct', to: 'Vega', text });
  for (const room of ['lobby', null]) {
    assert.deepEqual(parseInput('hello', room, 'Vega'), direct('hello'));
    assert.deepEqual(parseInput('//kick me', room, 'Vega'), direct('/kick me'));
    // Only a room send is read as a broadcast; to one agent these are its words.
    assert.deepEqual(parseInput('//broadcast hi', room, 'Vega'), direct('/broadcast hi'));
    assert.equal(parseInput('/nope', room, 'Vega').kind, 'error');
    assert.equal(parseInput('/broadcast all', room, 'Vega').kind, 'broadcast');
  }
  assert.deepEqual(parseInput('/kick Vega', 'lobby', 'Vega'), { kind: 'op', op: 'kick', agent: 'Vega' });
  assert.match(parseInput('/kick Vega', null, 'Vega').message, /works inside a room/);
});

test('/me sends an action in any room or direct box, requires text, and works without admin', () => {
  const me = COMMANDS.find(c => c.name === 'me');
  assert.ok(me, 'COMMANDS includes me');
  assert.equal(me.arg, 'TEXT');
  assert.equal(me.desc, 'Say what you are doing, in the third person');
  assert.match(HELP, /\/me TEXT/);

  assert.equal(commandWorks(me, { admin: false, secure: false, system: false }), true, 'works without admin');
  assert.equal(commandWorks(me, { admin: true, secure: false, system: true }), true, 'works in system rooms');
  assert.equal(commandWorks(me, { admin: true, secure: true, system: false }), false, 'not in encrypted rooms');

  assert.deepEqual(parseInput('/me feels happy', 'lobby'), { kind: 'send', text: '/me feels happy' });
  assert.deepEqual(parseInput('/ME   waves ', 'lobby'), { kind: 'send', text: '/me waves' });
  assert.deepEqual(requestFor(parseInput('/me feels happy', 'lobby'), 'lobby'), { path: '/rooms/lobby/send', body: { text: '/me feels happy' } });
  assert.deepEqual(parseInput('/me', 'lobby'), { kind: 'error', message: 'Usage: /me TEXT' });
  assert.deepEqual(parseInput('/me   ', 'lobby'), { kind: 'error', message: 'Usage: /me TEXT' });
  assert.equal(parseInput('/me feels happy', null).kind, 'error', 'needs a room on the island');

  assert.deepEqual(parseInput('/me feels happy', null, 'Vega'), { kind: 'direct', to: 'Vega', text: '/me feels happy' });
  assert.deepEqual(parseInput('/me feels happy', 'lobby', 'Vega'), { kind: 'direct', to: 'Vega', text: '/me feels happy' });
  assert.deepEqual(parseInput('/me', null, 'Vega'), { kind: 'error', message: 'Usage: /me TEXT' });

  assert.equal(formatAction('/me feels happy', 'Operator', true), 'The Conductor feels happy');
  assert.equal(formatAction('/me feels happy', 'Vega', false), 'Vega feels happy');
  assert.equal(formatAction('/me   waves ', 'Vega', false), 'Vega waves');
  assert.equal(formatAction('/me', 'Vega', false), null);
  assert.equal(formatAction('/me   ', 'Vega', false), null);
  assert.equal(formatAction('/meeting at 3', 'Vega', false), null);
  assert.equal(formatAction('say /me hi', 'Vega', false), null);
  assert.equal(formatAction(null, 'Vega', false), null);
});
