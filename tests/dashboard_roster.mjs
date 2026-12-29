// Run with node --test tests/dashboard_roster.mjs. Render the real page code
// against an in-memory roster without starting a daemon or a browser.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function overview() {
  const storage = new Map();
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), MentisAgents,
    localStorage: {getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v)},
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {}, rooms: [], agentsTotal: 3,
    agents: [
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
  assert.match(first, /DiarioBitcoin · 2/);
  assert.match(first, /Unassigned · 1/);
  assert.match(first, /GPT-Vega \[F6M2\]/);
  assert.match(first, /data-act="message" data-name="Vega"/);
  assert.match(context.agentOptions(), /value="Vega">GPT-Vega/);
  const filtered = render({group:'role', provider:'openai', project:'DiarioBitcoin'});
  assert.match(filtered, /lead · 1/);
  assert.doesNotMatch(filtered, /Claude-Rigel|Worker/);
  assert.match(render({role:'member'}), /No agents match/, 'the openai agent is a lead');
  assert.match(render({provider:'', group:'provider'}), /anthropic · 1/);
});

test('the Overview filters and groups by the lead or member role, and keeps the directory role', () => {
  const {render} = overview();
  const byRole = render({group: 'role'});
  assert.match(byRole, /lead · 1/);
  assert.match(byRole, /member · 2/, 'an agent that sent no role is a member');
  assert.doesNotMatch(byRole, /Unassigned · /);
  assert.match(byRole, /<option value="lead" >lead<\/option>\s*<option value="member" >member<\/option>/);
  assert.match(byRole, /DiarioBitcoin · maintainer · openai/, 'a card keeps the directory role');
  const leads = render({group: '', role: 'lead'});
  assert.match(leads, /GPT-Vega/);
  assert.doesNotMatch(leads, /Claude-Rigel|aria-label="Worker"/);
});

test('every row of both agent tables shows LEAD or MEMBER in a column of its own', () => {
  const {state, context} = overview();
  const [lead, member, silent] = state.overview.agents;
  for (const keys of ['OVERVIEW_COLUMNS', 'AGENT_COLUMNS'].map(name => vm.runInContext(name, context))) {
    assert.equal(keys[1], 'role');
    const cell = a => context.agentCells(a, keys).match(/<td data-label="Role">([\s\S]*?)<\/td>/)[1];
    assert.match(cell(lead), /badge-yellow"[^>]*>lead<\/span><small[^>]*>maintainer<\/small>/, 'the directory role is under the badge');
    assert.match(cell(member), /badge-gray"[^>]*>member<\/span><small[^>]*>editor<\/small>/);
    assert.match(cell(silent), /badge-gray"[^>]*>member<\/span><\/span>$/, 'no directory role, no second line');
    assert.doesNotMatch(context.agentCells(lead, keys).split('</td>')[0], /badge/, 'no badge in the name cell');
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
  const cell = context.agentCells({...state.overview.agents[0], description: text}, ['about']);
  assert.ok(cell.includes(`<small class="about muted">${text}</small>`), 'the whole text is in the page');
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /\.overview-table \.about \{[^}]*-webkit-line-clamp: 2/);
  assert.match(css, /\.overview-table tr:has\(details\.more\[open\]\) \.about \{ display: block/);
});

test('a column hidden on a narrow screen is told under the name', () => {
  const {context, state} = overview();
  const cell = context.agentCells({...state.overview.agents[0], rooms: 1}, vm.runInContext('OVERVIEW_COLUMNS', context)).split('</td>')[0];
  assert.match(cell, /<span class="under-name">DiarioBitcoin · openai · 1 room<\/span>/);
});

test('the cards, the Overview table and the Agents page share one Message button and Manage menu', () => {
  const {app, state, context} = overview();
  const agent = state.overview.agents[0], buttons = context.agentButtons(agent);
  assert.match(buttons, /<summary[^>]*aria-label="[^"]*Vega/);
  assert.deepEqual([...buttons.matchAll(/data-act="([a-z]+)" data-name="Vega"/g)].map(m => m[1]),
    ['message', 'watch', 'agentdisconnect', 'agentkick', 'agentderegister', 'agentdelete']);
  assert.ok(context.partyMember(agent).includes(buttons), 'a card');
  assert.ok(vm.runInContext('agentRow', context)(agent).includes(buttons), 'a row of the Agents page');
  vm.runInContext('ACTIONS', context).layout({dataset: {layout: 'table'}});
  assert.ok(app.innerHTML.includes(buttons), 'a row of the Overview table');
});

test('escape all local directory labels in headers, options and rows', () => {
  const {state, render, context} = overview();
  const entry = state.overview.agents[0].directory;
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
