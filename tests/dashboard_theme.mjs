// Run with node --test tests/dashboard_theme.mjs. The themed page's own code
// (src/dashboard_static/index.html) against in-memory data: the party of
// agents with portraits, the dialogue window, the rooms as save files, the
// party/table switch and the one-time notice of wrong PINs after a sign-in.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function page(storage = new Map()) {
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), URLSearchParams,
    localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, String(v)) },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {operator: {name: 'Operator'}}, rooms: [], agentsTotal: 2, messagesSent: 0, unread: 0, read: 0,
    signaturesRequired: true,
    agents: [
      {name: 'Vega', provider: 'openai', fingerprint: 'aa bb cc', seenSecsAgo: 5, queued: 2, rooms: 1, description: '<b>bold</b>'},
      {name: 'Operator', fingerprint: 'dd ee', seenSecsAgo: 1, queued: 0, rooms: 3},
    ],
  };
  return { app, context, state, storage };
}

test('the overview shows the agents as a party, each with its portrait', () => {
  const { app, context } = page();
  context.renderOverview();
  const cards = app.innerHTML.split('<article class="party-member').slice(1);
  assert.equal(cards.length, 2);
  const vega = cards.find(c => c.includes('Vega'));
  assert.match(vega, /<span class="portrait" aria-hidden="true"><svg class="avatar"/);
  assert.match(vega, /data-act="message" data-name="Vega"/);
  assert.match(vega, /&lt;b&gt;bold&lt;\/b&gt;/, 'the description is escaped');
  const op = cards.find(c => c.includes('Operator'));
  assert.match(op, /^ op"/, 'the operator stands out');
  assert.match(op, /fill="#ffd24a"/, 'and wears the gold crown');
  assert.doesNotMatch(op, /data-act="message"/, 'nobody messages itself');
});

test('the party or the table, remembered by the browser', () => {
  const { app, context, storage } = page();
  context.renderOverview();
  assert.match(app.innerHTML, /data-layout="party" aria-pressed="true"/);
  assert.doesNotMatch(app.innerHTML, /<th>Status<\/th>/);
  vm.runInContext('ACTIONS', context).layout({ dataset: { layout: 'table' } });
  assert.equal(storage.get('mentischat-party-layout'), 'table');
  assert.match(app.innerHTML, /<th>Status<\/th>/);
  assert.match(app.innerHTML, /data-layout="table" aria-pressed="true"/);
  assert.match(app.innerHTML, /<span class="who"><svg class="avatar"/, 'the table keeps the portraits');
  storage.set('mentischat-party-layout', 'nonsense');
  context.renderOverview();
  assert.match(app.innerHTML, /<article class="party-member/);
});

test('a message is a line of a dialogue window: portrait, speaker in its colour, text', () => {
  const { context } = page();
  const msg = from => ({from, room: 'lobby', text: 'hi <there>', signed: true, verified: true, encrypted: false, createdAt: 0});
  const vega = context.chatMessage(msg('Vega'));
  const colour = context.avatarFor('Vega', false).rgb.toString(16).padStart(6, '0');
  assert.match(vega, new RegExp(`^<div class="msg" style="--who:#${colour}"><span class="portrait" aria-hidden="true"><svg`));
  assert.match(vega, /<div class="body">hi &lt;there&gt;<\/div>/);
  const op = context.chatMessage(msg('Operator'));
  assert.match(op, /^<div class="msg mine op" style="--who:#ffd24a">/);
  const forged = context.chatMessage({...msg('Vega'), verified: false});
  assert.match(forged, /bad signature/);
});

test('rooms are save files that the keyboard can open', () => {
  const { app, context, state } = page();
  state.overview.rooms = [
    {room: 'lobby', public: true, signed: true, members: [], invited: [], banned: [], messages: 1, description: 'x'},
    {room: 'vault', public: false, signed: true, encrypted: true, members: [], invited: [], banned: [], messages: 0},
  ];
  context.renderRooms();
  assert.match(app.innerHTML, /<tr class="clickable" tabindex="0" data-act="room" data-room="lobby"/);
  assert.match(app.innerHTML, /<span class="save-file">#lobby<\/span>/);
  assert.match(app.innerHTML, /<span class="save-file private">#vault<\/span>/);
  assert.match(app.innerHTML, /declared secure/, 'the declared-secure label stays');
});

test('wrong PINs since the last visit are told once, in words', () => {
  const { context } = page();
  assert.equal(context.failedAttemptsNotice('?failedAttempts=1'), '1 wrong PIN was tried since your last visit. If that was not you, change the PIN under Settings.');
  assert.match(context.failedAttemptsNotice('?x=1&failedAttempts=1234'), /^1,234 wrong PINs were tried/);
  for (const bad of ['', '?failedAttempts=0', '?failedAttempts=-3', '?failedAttempts=2e3', '?failedAttempts=<b>', '?failedAttempts=99999999999']) {
    assert.equal(context.failedAttemptsNotice(bad), '', bad);
  }
});

test('the notice is shown and the parameter leaves the address bar', () => {
  const els = {};
  const el = id => (els[id] ||= { id, hidden: true, textContent: '', addEventListener() {}, querySelectorAll() { return []; } });
  let replaced = null;
  const context = vm.createContext({
    document: {getElementById: el, addEventListener() {}},
    window: {addEventListener() {}}, setInterval() {}, fetch: () => new Promise(() => {}), URLSearchParams,
    location: { search: '?failedAttempts=3', pathname: '/dashboard', hash: '#rooms' },
    history: { replaceState: (_s, _t, url) => { replaced = url; } },
  });
  vm.runInContext(script, context);
  assert.equal(els.alerts.hidden, false);
  assert.match(els['alerts-text'].textContent, /^3 wrong PINs were tried/);
  assert.equal(replaced, '/dashboard#rooms');
});

test('the World view loads its module once, keeps its slot, and is never redrawn by the poll', () => {
  const els = {};
  const appended = [];
  const app = { id: 'app', innerHTML: '', addEventListener() {}, querySelectorAll() { return []; } };
  const make = id => ({ id, hidden: true, textContent: '', innerHTML: '', addEventListener() {}, querySelectorAll() { return []; } });
  const document = {
    getElementById: id => (id === 'app' ? app : id === 'world-slot' ? (app.innerHTML.includes('id="world-slot"') ? make(id) : null)
      : id === 'world-module' ? (appended.length ? appended[0] : null) : (els[id] ||= make(id))),
    addEventListener() {}, querySelectorAll: () => [],
    createElement: tag => ({ tag, listeners: {}, addEventListener(t, fn) { this.listeners[t] = fn; }, remove() { appended.splice(appended.indexOf(this), 1); } }),
    head: { appendChild: el => appended.push(el) },
  };
  const location = { hash: '#world/lobby', search: '', pathname: '/dashboard' };
  const context = vm.createContext({ document, window: {addEventListener() {}}, location, setInterval() {}, fetch: () => new Promise(() => {}), URLSearchParams });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  context.route();
  assert.equal(state.view, 'world', '#world/<room> is the world view');
  assert.match(app.innerHTML, /<div id="world-slot" class="world-slot"><\/div>/);
  assert.equal(appended.length, 1);
  assert.equal(appended[0].type, 'module');
  assert.equal(appended[0].src, '/dashboard/assets/world/world.js');
  app.innerHTML += '<!-- the world drew here -->';
  context.route();
  assert.equal(appended.length, 1, 'loaded once');
  assert.match(app.innerHTML, /the world drew here/, 'the slot is kept');
  assert.ok(vm.runInContext('SELF_DRAWN', context).includes('world'));
  assert.match(html, /<a class="link" href="#world" data-view="world"/);
  // A daemon without the World files says so instead of an empty screen.
  appended[0].listeners.error();
  assert.equal(appended.length, 0);
});

test('the overview lists what needs the operator, escaped', () => {
  const { app, context, state } = page();
  context.renderOverview();
  assert.match(app.innerHTML, /Nothing needs you now\./);
  assert.match(app.innerHTML, /<a href="#agents" class="stat stat-link">/, 'the Agents total opens the page');
  state.overview.agents[0].presence = { listening: false, takeovers: 0 };
  state.overview.agents.push({ name: '<i>Two</i>', seenSecsAgo: 1, queued: 0, rooms: 0, presence: { listening: true, takeovers: 2 } });
  state.takeovers.set('<i>Two</i>', { count: 2, until: Date.now() + 1000 });
  state.overview.rooms = [{ room: 'hush', paused: true, public: true, members: [] }];
  context.renderOverview();
  const list = app.innerHTML.split('<ul class="todo">')[1].split('</ul>')[0];
  assert.equal(list.split('<li>').length - 1, 3);
  assert.match(list, /<strong>Vega<\/strong> is away with 2 unread messages/);
  assert.match(list, /A second session connected as <strong>&lt;i&gt;Two&lt;\/i&gt;<\/strong>/);
  assert.match(list, /#hush<\/strong> is paused/);
  assert.doesNotMatch(list, /<i>/);
});

test('a refresh keeps what was typed and not sent, and still draws the page', () => {
  const { app, context } = page();
  const field = (value) => ({ tagName: 'INPUT', form: { id: 'invite' }, name: 'agent', value, defaultValue: '' });
  let shown = field('Ve'), draws = 0;
  app.querySelectorAll = selector => selector === 'form[id] [name]' ? [shown] : [];
  app.elements = { get agent() { return shown; } };
  context.render = () => { draws++; shown = field(''); };
  context.redraw();
  assert.equal(draws, 1);
  assert.equal(shown.value, 'Ve');
});

test('byte counts name the unit that fits', () => {
  const { context } = page();
  assert.equal(context.bytes(512), '512 B');
  assert.equal(context.bytes(2048), '2.0 KB');
  assert.equal(context.bytes(1843200), '1.8 MB');
});

test('a log line splits only when it has the shape of one', () => {
  const { context } = page();
  const parts = line => ({ ...context.logParts(line) });
  const timed = parts('2026-12-26T12:00:00.000-07:00  WARN webhook failed');
  assert.match(timed.time, /^\d\d:\d\d:\d\d$/);
  assert.equal(timed.level, 'Warning');
  assert.equal(timed.text, 'webhook failed');
  assert.deepEqual(parts(' INFO listening'), { time: '', level: 'Info', text: 'listening' });
  assert.equal(context.logLevel('ERROR no time'), 'error');
  for (const line of ["thread 'main' panicked at src/x.rs:1:5:", '    at mentischat::bus', 'note: run with INFO set']) {
    assert.deepEqual(parts(line), { time: '', level: '', text: line });
  }
});

test('the chart keeps the shorter bar in front and draws nothing for zero', () => {
  const { context } = page();
  const day = 86400000;
  const svg = context.renderTimelineSvg([{ bucketMs: 0, msgsSent: 8, msgsDelivered: 2 }, { bucketMs: 3 * day, msgsSent: 4, msgsDelivered: 0 }]);
  const [first, second] = [...svg.matchAll(/<g>.*?<\/g>/g)].map(m => m[0]);
  assert.ok(first.indexOf('<rect x=') < first.indexOf('<rect class="got"'));
  assert.equal(second.split('<rect').length - 1, 1);
  assert.match(svg, /from 1 Jan \d\d:\d\d to 4 Jan|from 31 Dec \d\d:\d\d to 3 Jan/);
  assert.equal(context.roomChanges({ invites: 0, kicks: 1, bans: 2 }), '<div class="save-desc">1 kick, 2 bans</div>');
  assert.equal(context.roomChanges({ invites: 0, kicks: 0, bans: 0 }), '');
});
