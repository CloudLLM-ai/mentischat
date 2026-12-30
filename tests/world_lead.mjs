// Run with node --test tests/world_lead.mjs. Chain of command (Chief of Staff, Leader, Member):
// who the World draws as a leader, the one definition of chain-of-command actions in roleaction.js,
// and every place the dashboard offers sectioned Chain of command and Chatroom Management controls.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { adminKeys, leadKeys, leaderKeys } from '../src/dashboard_static/world/leaders.js';
import {
  CHAIN_SECTION_TITLE,
  ROOM_SECTION_TITLE,
  ROLE_ACTIONS,
  ROLE_LABELS,
  ROOM_ROLE_LABELS,
  agentRole,
  isRoleAction,
  roleActionIds,
  roleActionLabel,
  roleFailureText,
  roleRequest,
  roleResultText,
} from '../src/dashboard_static/world/roleaction.js';
import {
  ACTIONS,
  actionRequest,
  agentActionSections,
  agentActions,
  describeAgent,
  failureText,
  resultText,
} from '../src/dashboard_static/world/agentmenu.js';
import { HELP, parseInput, requestFor } from '../src/dashboard_static/world/commands.js';
import { overviewToSnapshot } from '../src/dashboard_static/world/feed.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');

function world() {
  const w = createWorld();
  reduce(w, { type: 'snapshot', data: {
    operator: 'Operator',
    agents: [
      { agent: 'Vega', listening: true },
      { agent: 'Heron', listening: true, lead: true },
      { agent: 'Rigel', listening: true },
      { agent: 'Drifter', listening: true, lead: true },
      { agent: 'Operator', listening: true, lead: true },
    ],
    rooms: [
      { room: 'lobby', lot: 0, members: ['Vega', 'Heron', 'Rigel', 'Operator'], admins: ['Vega', 'Operator'] },
      { room: 'lab', lot: 1, members: ['Rigel'], admins: [] },
    ],
  } }, 0);
  return w;
}

test('a lead that is a member of the room leads it (the hat) though it is not an admin; an admin wears the badge', () => {
  const w = world();
  assert.deepEqual([...leaderKeys(w, 'lobby')].sort(), ['heron', 'vega']);
  assert.deepEqual([...leadKeys(w, 'lobby')], ['heron']);
  assert.deepEqual([...adminKeys(w, 'lobby')], ['vega']);
});

test('a lead that is not in the room leads nothing there, and the Operator is never one', () => {
  const w = world();
  assert.deepEqual([...leaderKeys(w, 'lab')], [], 'Heron is in the lobby, Drifter in no room');
  assert.ok(!leaderKeys(w, 'lobby').has('operator'));
  assert.ok(!leaderKeys(w, null).has('operator'));
  assert.ok(!leaderKeys(w, null).has('drifter'), 'a lead with no room has nobody to lead');
  assert.ok(!leadKeys(w, 'lobby').has('operator') && !adminKeys(w, 'lobby').has('operator'), 'neither hat nor badge');
});

test('on the island a lead leads if it is in any room', () => {
  assert.deepEqual([...leaderKeys(world(), null)].sort(), ['heron', 'vega']);
});

test('the world learns a role live: an agent event that carries lead changes the leaders and the shape', () => {
  const w = world();
  const before = w.shape;
  reduce(w, { type: 'agent', data: { agent: 'Rigel', lead: true, change: 'updated' } }, 1);
  assert.ok(w.shape > before, 'the sprite is drawn again');
  assert.ok(leaderKeys(w, 'lobby').has('rigel') && leadKeys(w, 'lobby').has('rigel'));
  reduce(w, { type: 'agent', data: { agent: 'Rigel', lead: false, change: 'updated' } }, 2);
  assert.ok(!leaderKeys(w, 'lobby').has('rigel') && !leadKeys(w, 'lobby').has('rigel'));
});

test('the polled overview carries the role too', () => {
  const s = overviewToSnapshot({ dashboard: { operator: { name: 'Operator' } }, rooms: [], agents: [{ name: 'Heron', role: 'lead' }, { name: 'Vega' }] });
  assert.deepEqual(s.agents.map(a => a.lead), [true, false]);
});

test('chain-of-command actions are defined once for all three roles, with exact labels, requests and toasts', () => {
  assert.equal(CHAIN_SECTION_TITLE, 'Chain of command');
  assert.equal(ROOM_SECTION_TITLE, 'Chatroom Management');
  assert.equal(ROLE_ACTIONS.chief.label, 'Make Chief of Staff');
  assert.equal(ROLE_ACTIONS.lead.label, 'Make Leader');
  assert.equal(ROLE_ACTIONS.member.label, 'Demote to Member');
  // The Member button names the role it takes away; the others keep their own label.
  assert.equal(roleActionLabel('member', { role: 'lead' }), 'Demote Leader to Member');
  assert.equal(roleActionLabel('member', { role: 'chief_of_staff' }), 'Demote Chief of Staff to Member');
  assert.equal(roleActionLabel('unlead', 'lead'), 'Demote Leader to Member');
  assert.equal(roleActionLabel('member', { lead: true }), 'Demote Leader to Member');
  assert.equal(roleActionLabel('member', {}), 'Demote to Member');
  assert.equal(roleActionLabel('lead', { role: 'chief_of_staff' }), 'Make Leader');
  assert.equal(roleActionLabel('chief', { role: 'lead' }), 'Make Chief of Staff');
  assert.equal(roleActionLabel('nonsense', { role: 'lead' }), '');
  assert.equal(ROOM_ROLE_LABELS.promote, 'Make Admin');
  assert.equal(ROOM_ROLE_LABELS.demote, 'Demote Admin to Participant');
  assert.deepEqual(ROLE_LABELS, { chief_of_staff: 'Chief of Staff', lead: 'Leader', member: 'Member' });

  // Reads wire role with fallback to legacy lead boolean.
  assert.equal(agentRole({ role: 'chief_of_staff', lead: false }), 'chief_of_staff');
  assert.equal(agentRole({ role: 'lead' }), 'lead');
  assert.equal(agentRole({ role: 'member', lead: true }), 'member');
  assert.equal(agentRole({ lead: true }), 'lead');
  assert.equal(agentRole({}), 'member');
  assert.equal(agentRole(null), 'member');

  // Offers only the two actions that change something for that agent.
  assert.deepEqual(roleActionIds({ role: 'member' }), ['chief', 'lead']);
  assert.deepEqual(roleActionIds({ role: 'lead' }), ['chief', 'member']);
  assert.deepEqual(roleActionIds({ lead: true }), ['chief', 'member']);
  assert.deepEqual(roleActionIds({ role: 'chief_of_staff' }), ['lead', 'member']);

  assert.equal(isRoleAction('chief'), true);
  assert.equal(isRoleAction('lead'), true);
  assert.equal(isRoleAction('member'), true);
  assert.equal(isRoleAction('unlead'), true);
  assert.equal(isRoleAction('kick'), false);

  assert.deepEqual(roleRequest('chief', 'Vega'), { path: '/agents/Vega/role', body: { role: 'chief_of_staff' } });
  assert.deepEqual(roleRequest('lead', 'Vega'), { path: '/agents/Vega/role', body: { role: 'lead' } });
  assert.deepEqual(roleRequest('member', 'war room'), { path: '/agents/war%20room/role', body: { role: 'member' } });
  assert.deepEqual(roleRequest('unlead', 'war room'), { path: '/agents/war%20room/role', body: { role: 'member' } });
  assert.equal(roleRequest('kick', 'Vega'), null);

  assert.equal(roleResultText('chief', 'Vega'), 'Vega is now Chief of Staff.');
  assert.equal(roleResultText('lead', 'Vega'), 'Vega is now a Leader.');
  assert.equal(roleResultText('member', 'Vega'), 'Vega is now a Member.');
  assert.equal(roleResultText('unlead', 'Vega'), 'Vega is now a Member.');

  assert.equal(roleFailureText('chief', 'Vega', { message: 'nope' }), 'Could not make Vega Chief of Staff: nope');
  assert.equal(roleFailureText('lead', 'Vega', { code: 'denied' }), 'Could not make Vega a Leader: denied');
  assert.equal(roleFailureText('member', 'Vega', {}), 'Could not make Vega a Member: unknown error');
});

test('the World card offers Chain of command in a room and on the island, adapting to each role and never for the Operator', () => {
  const room = { name: 'lobby', members: ['Vega', 'Heron', 'Alpha'], admins: [], secure: false };
  for (const where of [room, null]) {
    const chainIds = a => agentActionSections(a, { operator: 'Operator', room: where }).find(s => s.id === 'chain')?.actions.map(x => x.id);
    assert.deepEqual(chainIds({ name: 'Vega', role: 'member' }), ['chief', 'lead']);
    assert.deepEqual(chainIds({ name: 'Heron', role: 'lead' }), ['chief', 'member']);
    assert.deepEqual(chainIds({ name: 'Heron', lead: true }), ['chief', 'member']);
    assert.deepEqual(chainIds({ name: 'Alpha', role: 'chief_of_staff' }), ['lead', 'member']);
  }
  const op = agentActions({ name: 'Operator' }, { operator: 'Operator', room }).map(a => a.id);
  assert.deepEqual(op, ['follow']);
  assert.equal(actionRequest('chief', { name: 'Operator' }, null, '', 'Operator'), null);
  assert.equal(actionRequest('lead', { name: 'Operator' }, null, '', 'Operator'), null);
  // Offered in a sealed room too: chain of command is the agent's, not the room's.
  const sealed = agentActions({ name: 'Vega' }, { operator: 'Operator', room: { ...room, secure: true } }).map(a => a.id);
  assert.ok(sealed.includes('chief') && sealed.includes('lead'));
});

test('the card sends the shared requests and speaks the shared words', () => {
  assert.deepEqual(actionRequest('chief', { name: 'Vega' }, null), { path: '/agents/Vega/role', body: { role: 'chief_of_staff' } });
  assert.deepEqual(actionRequest('lead', { name: 'Vega' }, null), { path: '/agents/Vega/role', body: { role: 'lead' } });
  assert.deepEqual(actionRequest('member', { name: 'Vega', role: 'lead' }, { name: 'lobby' }), { path: '/agents/Vega/role', body: { role: 'member' } });
  assert.deepEqual(actionRequest('unlead', { name: 'Vega', lead: true }, { name: 'lobby' }), { path: '/agents/Vega/role', body: { role: 'member' } });
  assert.equal(resultText('chief', 'Vega', null, {}), 'Vega is now Chief of Staff.');
  assert.equal(resultText('lead', 'Vega', null, {}), 'Vega is now a Leader.');
  assert.equal(resultText('member', 'Vega', null, {}), 'Vega is now a Member.');
  assert.match(failureText('chief', 'Vega', { message: 'nope' }), /Could not make Vega Chief of Staff: nope/);
  assert.match(failureText('lead', 'Vega', { message: 'nope' }), /Could not make Vega a Leader: nope/);
});

test('the card says Chief of Staff or Leader beside harness and model, with fallback to lead boolean', () => {
  assert.match(describeAgent({ harnessName: 'claude_code', modelName: 'opus', role: 'chief_of_staff' }, {}).runs, /^Chief of Staff · claude_code · opus/);
  assert.match(describeAgent({ harnessName: 'claude_code', modelName: 'opus', role: 'lead' }, {}).runs, /^Leader · claude_code · opus/);
  assert.match(describeAgent(null, { role: 'chief_of_staff' }).runs, /^Chief of Staff · /);
  assert.match(describeAgent(null, { lead: true }).runs, /^Leader · /);
  assert.doesNotMatch(describeAgent({ modelName: 'opus' }, {}).runs, /Leader|Chief of Staff/);
  assert.doesNotMatch(describeAgent({ role: 'chief_of_staff', modelName: 'opus' }, { operator: true }).runs, /Chief of Staff/);
});

test('/chief, /lead, /member (and /unlead synonym) parse, are in /help, work on the island, and call the same endpoint', () => {
  assert.match(HELP, /\/chief NAME, \/lead NAME, \/member NAME/);
  for (const room of ['lobby', null]) {
    const chief = parseInput('/chief Alpha', room);
    assert.deepEqual(chief, { kind: 'role', id: 'chief', agent: 'Alpha' });
    assert.deepEqual(requestFor(chief, room, null), roleRequest('chief', 'Alpha'));

    const lead = parseInput('/lead Heron', room);
    assert.deepEqual(lead, { kind: 'role', id: 'lead', agent: 'Heron' });
    assert.deepEqual(requestFor(lead, room, null), roleRequest('lead', 'Heron'));

    const member = parseInput('/member Heron', room);
    assert.deepEqual(member, { kind: 'role', id: 'member', agent: 'Heron' });
    assert.deepEqual(requestFor(member, room, null), roleRequest('member', 'Heron'));

    const unlead = parseInput('/UNLEAD Heron', room);
    assert.deepEqual(unlead, { kind: 'role', id: 'member', agent: 'Heron' });
    assert.deepEqual(requestFor(unlead, room, null), roleRequest('member', 'Heron'));
  }
  assert.equal(parseInput('/chief', 'lobby').kind, 'error');
  assert.equal(parseInput('/lead a b', 'lobby').kind, 'error');
  assert.equal(parseInput('/member bad!name', 'lobby').kind, 'error');
});

test('the dashboard pages offer sectioned Chain of command and Chatroom Management controls', () => {
  const html = read('../src/dashboard_static/index.html');
  assert.match(html, /import\('\/dashboard\/assets\/world\/roleaction\.js'\)/, 'one shared definition');
  assert.match(html, /function agentButtons\(a\)[\s\S]*?roleItems\(a\)/);
  assert.match(html, /function renderRoom\(\)[\s\S]*?roleItems\(known\)/);
  assert.match(html, /agentrole\(el, ev\)/, 'the click is handled');
  assert.match(html, /chief_of_staff:/, 'Chief of Staff badge is defined');
  assert.match(html, /const roleBadge = a =>/, 'role badge helper');
});

test('the dashboard serves the shared module', () => {
  const rust = read('../src/dashboard/world.rs');
  assert.match(rust, /world_asset!\("roleaction\.js"/);
});

test('the buttons use the exact new labels everywhere and drop the old ones', () => {
  assert.equal(ACTIONS.chief.label, 'Make Chief of Staff');
  assert.equal(ACTIONS.lead.label, 'Make Leader');
  assert.equal(ACTIONS.member.label, 'Demote to Member');
  assert.equal(ACTIONS.promote.label, 'Make Admin');
  assert.equal(ACTIONS.demote.label, 'Demote Admin to Participant');
  const html = read('../src/dashboard_static/index.html');
  assert.doesNotMatch(html, /'Make ChatRoom Admin'|'Make lead'|'Make member'|'Make participant'|'Make Member'|'Make Participant'/, 'no old labels remain');
});
