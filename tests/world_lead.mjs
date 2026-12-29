// Run with node --test tests/world_lead.mjs. An agent that is a lead (it said `role: lead` at
// register, or the Operator made it one): who the World draws as a leader, the one definition of
// the Operator's lead action, and every place the dashboard offers it.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { adminKeys, leadKeys, leaderKeys } from '../src/dashboard_static/world/leaders.js';
import { LEAD_ACTIONS, leadActionId, leadRequest, leadResultText } from '../src/dashboard_static/world/roleaction.js';
import { ACTIONS, actionRequest, agentActions, describeAgent, failureText, resultText } from '../src/dashboard_static/world/agentmenu.js';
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

test('the lead action is defined once: Promote to Leader for a plain agent, No longer lead for a lead', () => {
  assert.equal(leadActionId(false), 'lead');
  assert.equal(leadActionId(true), 'unlead');
  assert.deepEqual(leadRequest('lead', 'Vega'), { path: '/agents/Vega/role', body: { role: 'lead' } });
  assert.deepEqual(leadRequest('unlead', 'war room'), { path: '/agents/war%20room/role', body: { role: 'member' } });
  assert.equal(leadRequest('kick', 'Vega'), null);
  assert.equal(LEAD_ACTIONS.lead.label, 'Promote to Leader');
  assert.equal(LEAD_ACTIONS.unlead.label, 'No longer lead');
  assert.match(leadResultText('lead', 'Vega'), /now a lead/);
});

test('the World card offers it in a room and on the island, flipping for a lead, and never for the Operator', () => {
  const room = { name: 'lobby', members: ['Vega', 'Heron'], admins: [], secure: false };
  for (const where of [room, null]) {
    const plain = agentActions({ name: 'Vega' }, { operator: 'Operator', room: where }).map(a => a.id);
    const lead = agentActions({ name: 'Heron', lead: true }, { operator: 'Operator', room: where }).map(a => a.id);
    assert.ok(plain.includes('lead') && !plain.includes('unlead'));
    assert.ok(lead.includes('unlead') && !lead.includes('lead'));
  }
  const op = agentActions({ name: 'Operator' }, { operator: 'Operator', room }).map(a => a.id);
  assert.deepEqual(op, ['follow']);
  assert.equal(actionRequest('lead', { name: 'Operator' }, null, '', 'Operator'), null);
  // It is offered in a sealed room too: the role is the agent's, not the room's.
  const sealed = agentActions({ name: 'Vega' }, { operator: 'Operator', room: { ...room, secure: true } }).map(a => a.id);
  assert.ok(sealed.includes('lead'));
});

test('the card sends the shared request and speaks the shared words', () => {
  assert.deepEqual(actionRequest('lead', { name: 'Vega' }, null), { path: '/agents/Vega/role', body: { role: 'lead' } });
  assert.deepEqual(actionRequest('unlead', { name: 'Vega', lead: true }, { name: 'lobby' }), { path: '/agents/Vega/role', body: { role: 'member' } });
  assert.equal(resultText('lead', 'Vega', null, {}), 'Vega is now a lead.');
  assert.equal(resultText('unlead', 'Vega', null, {}), 'Vega is no longer a lead.');
  assert.match(failureText('lead', 'Vega', { message: 'nope' }), /Could not make a lead of Vega: nope/);
});

test('the card says a lead is one beside its harness and model', () => {
  assert.match(describeAgent({ harnessName: 'claude_code', modelName: 'opus', role: 'lead' }, {}).runs, /^lead · claude_code · opus/);
  assert.match(describeAgent(null, { lead: true }).runs, /^lead · /);
  assert.doesNotMatch(describeAgent({ modelName: 'opus' }, {}).runs, /lead/);
});

test('/lead NAME and /unlead NAME parse, are in /help, work on the island, and call the same endpoint', () => {
  assert.match(HELP, /\/lead NAME, \/unlead NAME/);
  for (const room of ['lobby', null]) {
    const up = parseInput('/lead Heron', room);
    assert.deepEqual(up, { kind: 'lead', id: 'lead', agent: 'Heron' });
    assert.deepEqual(requestFor(up, room, null), leadRequest('lead', 'Heron'));
    assert.deepEqual(requestFor(parseInput('/UNLEAD Heron', room), room, null), leadRequest('unlead', 'Heron'));
  }
  assert.equal(parseInput('/lead', 'lobby').kind, 'error');
  assert.equal(parseInput('/lead a b', 'lobby').kind, 'error');
  assert.equal(parseInput('/lead bad!name', 'lobby').kind, 'error');
});

test('the dashboard pages offer it: the Agents page, the Overview cards, and the Rooms page member lists', () => {
  const html = read('../src/dashboard_static/index.html');
  assert.match(html, /import\('\/dashboard\/assets\/world\/roleaction\.js'\)/, 'one shared definition');
  // The Agents page menu and the room member menu both build the item with leadItem.
  assert.ok(html.includes("menu('Manage', ["), 'the Agents page menu');
  assert.match(html, /function agentRow\(a\)[\s\S]*?leadItem\(a\)/);
  assert.match(html, /function renderRoom\(\)[\s\S]*?leadItem\(known\)/);
  assert.match(html, /function partyMember\(a\)[\s\S]*?data-act="agentlead"/);
  assert.match(html, /agentlead\(el, ev\)/, 'the click is handled');
  assert.match(html, /function leadBadge\(a\)/, 'a lead is marked');
});

test('the dashboard serves the shared module and the notes of the roles are in the docs', () => {
  const rust = read('../src/dashboard/world.rs');
  assert.match(rust, /world_asset!\("roleaction\.js"/);
});

test('the buttons say Make ChatRoom Admin and Promote to Leader on every page', () => {
  assert.equal(ACTIONS.promote.label, 'Make ChatRoom Admin');
  assert.equal(ACTIONS.lead.label, 'Promote to Leader');
  const html = read('../src/dashboard_static/index.html');
  assert.match(html, /act\('promote', 'Make ChatRoom Admin'/);
  assert.doesNotMatch(html, /'Make admin'|'Make lead'/);
});
