// Run with node --test tests/dashboard_roster.mjs. Render the real page code
// against an in-memory roster without starting a daemon or a browser.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import * as roleaction from '../src/dashboard_static/world/roleaction.js';
import * as leaders from '../src/dashboard_static/world/leaders.js';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function overview({ withRole = false } = {}) {
  const storage = new Map();
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), MentisAgents,
    localStorage: {getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v)},
  });
  vm.runInContext(script, context);
  if (withRole) {
    context.__role = roleaction;
    context.__leaders = leaders;
    vm.runInContext('ROLE = __role; LEADERS = __leaders;', context);
  }
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {}, rooms: [], agentsTotal: 4,
    agents: [
      {name: 'Alpha', role: 'chief_of_staff', provider: 'anthropic', fingerprint: '00',
       directory: {display: 'Chief-Alpha', id: 'C1A0', project: 'DiarioBitcoin', role: 'director'}},
      {name: 'Vega', role: 'lead', provider: 'openai', fingerprint: 'aa',
       directory: {display: 'GPT-Vega', id: 'F6M2', project: 'DiarioBitcoin', role: 'maintainer'}},
      {name: 'Rigel', role: 'member', provider: 'anthropic', fingerprint: 'bb',
       directory: {display: 'Claude-Rigel', id: 'X4H7', project: 'DiarioBitcoin', role: 'editor'}},
      {name: 'Worker'},
    ],
  };
  return { app, state, context, render(filters) {
    Object.assign(state.roster, filters);
    context.renderOverview();
    return app.innerHTML.split('<h2>Agents</h2>')[1]; // the list, without the message box's names
  }};
}

test('group, intersect filters and preserve action targets', () => {
  const {render, context} = overview();
  const first = render();
  assert.match(first, /DiarioBitcoin · 3/);
  assert.match(first, /Unassigned · 1/);
  assert.match(first, /GPT-Vega \[F6M2\]/);
  assert.match(first, /data-act="message" data-name="Vega"/);
  assert.match(context.agentOptions(), /value="Vega">GPT-Vega/);
  const filtered = render({group:'role', provider:'openai', project:'DiarioBitcoin'});
  assert.match(filtered, /Leader · 1/);
  assert.doesNotMatch(filtered, /Chief-Alpha|Claude-Rigel|Worker/);
  assert.match(render({role:'member'}), /No agents match/, 'the openai agent is a lead');
  assert.match(render({role:'', provider:'', group:'provider'}), /anthropic · 2/);
});

test('the Overview filters and groups by Chief of Staff, Leader and Member in chain-of-command order, keeping directory roles', () => {
  const {render} = overview();
  const byRole = render({group: 'role'});
  const cosIdx = byRole.indexOf('Chief of Staff · 1');
  const leadIdx = byRole.indexOf('Leader · 1');
  const memIdx = byRole.indexOf('Member · 2');
  assert.ok(cosIdx > 0 && leadIdx > cosIdx && memIdx > leadIdx, 'grouped in chain-of-command order');
  assert.doesNotMatch(byRole, /Unassigned · /);
  assert.match(byRole, /<option value="chief_of_staff" >Chief of Staff<\/option>\s*<option value="lead" >Leader<\/option>\s*<option value="member" >Member<\/option>/);
  assert.match(byRole, /DiarioBitcoin · maintainer · openai/, 'a card keeps the directory role');

  const chiefs = render({group: '', role: 'chief_of_staff'});
  assert.match(chiefs, /Chief-Alpha/);
  assert.doesNotMatch(chiefs, /GPT-Vega|Claude-Rigel|aria-label="Worker"/);

  const leads = render({group: '', role: 'lead'});
  assert.match(leads, /GPT-Vega/);
  assert.doesNotMatch(leads, /Chief-Alpha|Claude-Rigel|aria-label="Worker"/);
});

test('both agent tables show compact role insignia badges (none for plain members) and keep directory roles', () => {
  const {state, context} = overview({ withRole: true });
  state.overview.rooms = [
    { room: 'ops', members: [{ agent: 'Vega', role: 'admin' }, { agent: 'Rigel', role: 'participant' }] },
    { room: 'studio', members: [{ agent: 'Vega', role: 'admin' }, { agent: 'Alpha', role: 'participant' }] },
  ];
  const [chief, lead, member, silent] = state.overview.agents;
  for (const keys of ['OVERVIEW_COLUMNS', 'AGENT_COLUMNS'].map(name => vm.runInContext(name, context))) {
    assert.equal(keys[1], 'role');
    const row = a => context.agentCells(a, keys);
    const cell = a => row(a).match(/<td data-label="Role"[^>]*>([\s\S]*?)<\/td>/)[1];
    assert.match(cell(chief), /role-badge-chief_of_staff[^>]*aria-label="Chief of Staff"[^>]*aria-describedby="role-tip"/);
    assert.match(cell(chief), /<svg class="role-insignia"[^>]*>[\s\S]*<\/svg>/);
    assert.match(cell(chief), /<small[^>]*>director<\/small>/);
    assert.match(cell(lead), /role-badge-lead[^>]*aria-label="Leader"/);
    assert.match(cell(lead), /role-badge-admin[^>]*aria-label="Admin in 2 rooms"[^>]*data-role-tip="Admin of ops, studio/);
    assert.match(cell(lead), /<span class="role-badge-count" aria-hidden="true">2<\/span>/);
    assert.match(cell(lead), /<small[^>]*>maintainer<\/small>/, 'the directory role stays under the badges');
    assert.doesNotMatch(cell(member), /role-badge/, 'plain member has no role badge');
    assert.match(cell(member), /<small[^>]*>editor<\/small>/);
    assert.equal(cell(silent), '', 'plain member with no directory role shows nothing extra');
    assert.match(row(silent), /class="agent-role role-empty"/, 'empty role cell hidden in mobile card layout');
    assert.doesNotMatch(row(chief).split('</td>')[0], /role-badge/, 'no badge in the name cell');
  }
  assert.match(context.agentHeads(vm.runInContext('AGENT_COLUMNS', context), {key: 'role', dir: 'asc'}), /aria-sort="ascending"><button[^>]*data-key="role"/);
});

test('the Overview table folds wake, last read and key, and an open one survives a redraw', () => {
  const {app, state, context} = overview();
  vm.runInContext('ACTIONS', context).layout({dataset: {layout: 'table'}});
  const heads = [...app.innerHTML.matchAll(/<th[^>]*>([^<]+)<\/th>/g)].map(m => m[1]);
  assert.ok(heads.includes('Harness / model') && heads.includes('Details'));
  for (const gone of ['Harness', 'Model', 'Wake', 'Last read', 'Key']) assert.ok(!heads.includes(gone), gone);
  const fold = name => app.innerHTML.match(new RegExp(`<details class="more" data-card="${name}"([^>]*)>([\\s\\S]*?)</details>`));
  assert.equal(fold('Vega')[1], '');
  assert.match(fold('Vega')[0], /<summary aria-label="Details of GPT-Vega/);
  for (const label of ['Last read', 'Wake', 'Key']) assert.match(fold('Vega')[2], new RegExp(`<dt[^>]*>${label}</dt>`));
  state.openCards.add('Vega');
  context.renderOverview();
  assert.equal(fold('Vega')[1], ' open');
  assert.equal(fold('Rigel')[1], '', 'only the one that was opened');
});

test('the Overview table shows two lines of a description, and all of it with the Details open', () => {
  const {context, state} = overview();
  const text = 'Plans, reviews and hands out work. '.repeat(6).trim();
  const cell = context.agentCells({...state.overview.agents[1], description: text}, ['about']);
  assert.ok(cell.includes(`<small class="about muted">${text}</small>`), 'the whole text is in the page');
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /\.overview-table \.about \{[^}]*-webkit-line-clamp: 2/);
  assert.match(css, /\.overview-table tr:has\(details\.more\[open\]\) \.about \{ display: block/);
});

test('a column hidden on a narrow screen is told under the name', () => {
  const {context, state} = overview();
  const cell = context.agentCells({...state.overview.agents[1], rooms: 1}, vm.runInContext('OVERVIEW_COLUMNS', context)).split('</td>')[0];
  assert.match(cell, /<span class="under-name">DiarioBitcoin · openai · 1 room<\/span>/);
});

test('the cards, Overview table and Agents page share one Manage menu with Chain of command, Chatroom Management and plain actions', () => {
  const {app, state, context} = overview({ withRole: true });
  const [chief, lead, member] = state.overview.agents;

  const titles = html => [...html.matchAll(/<div class="menu-title">([^<]+)<\/div>/g)].map(m => m[1]);
  const roleBtns = html => [...html.matchAll(/data-act="agentrole" data-role="([^"]+)" data-name="[^"]+"><strong>([^<]+)<\/strong>/g)].map(m => [m[1], m[2]]);

  const chiefBtns = context.agentButtons(chief);
  assert.deepEqual(titles(chiefBtns), ['Chain of command', 'Chatroom Management']);
  assert.deepEqual(roleBtns(chiefBtns), [['lead', 'Make Leader'], ['member', 'Demote Chief of Staff to Member']]);

  const leadBtns = context.agentButtons(lead);
  assert.deepEqual(titles(leadBtns), ['Chain of command', 'Chatroom Management']);
  assert.deepEqual(roleBtns(leadBtns), [['chief', 'Make Chief of Staff'], ['member', 'Demote Leader to Member']]);
  assert.match(leadBtns, /<summary[^>]*aria-label="[^"]*Vega/);
  assert.deepEqual([...leadBtns.matchAll(/data-act="([a-z]+)"[^>]*data-name="Vega"/g)].map(m => m[1]),
    ['message', 'agentrole', 'agentrole', 'agentkick', 'watch', 'agentdisconnect', 'agentderegister', 'agentdelete']);

  const memberBtns = context.agentButtons(member);
  assert.deepEqual(roleBtns(memberBtns), [['chief', 'Make Chief of Staff'], ['lead', 'Make Leader']]);

  assert.ok(context.partyMember(lead).includes(leadBtns), 'a card');
  assert.ok(vm.runInContext('agentRow', context)(lead).includes(leadBtns), 'a row of the Agents page');
  vm.runInContext('ACTIONS', context).layout({dataset: {layout: 'table'}});
  assert.ok(app.innerHTML.includes(leadBtns), 'a row of the Overview table');
});

test('escape all local directory labels in headers, options and rows', () => {
  const {state, render, context} = overview();
  const entry = state.overview.agents[1].directory;
  for (const key of Object.keys(entry)) entry[key] = '"><img>';
  for (const markup of [render(), context.agentOptions()]) {
    assert.doesNotMatch(markup, /<img>/);
    assert.match(markup, /&quot;&gt;&lt;img&gt;/);
  }
});

test('a room declared secure is labelled as declared, and plaintext in it is shown as plaintext', () => {
  const {state, context} = overview();
  const room = {
    room: 'vault', signed: true, encrypted: true, public: false, messages: 1,
    members: [{agent: 'Vega', role: 'admin'}], invited: [], banned: [], standing: 'member',
  };
  state.overview.rooms = [room];
  state.room = 'vault';
  const badges = context.roomBadges(room);
  assert.match(badges, /declared secure/);
  assert.doesNotMatch(badges, />encrypted</);
  const plaintext = {from: 'Vega', room: 'vault', text: 'hello in the clear', signed: true, verified: true, encrypted: false, createdAt: 0};
  assert.match(context.chatMessage(plaintext), /hello in the clear/);
  const sealed = {...plaintext, text: 'secret', encrypted: true};
  assert.doesNotMatch(context.chatMessage(sealed), /secret/);
  assert.match(context.chatMessage(sealed), /ciphertext/);
});
