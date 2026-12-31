// Run with node --test tests/dashboard_theme.mjs. The themed page's own code
// (src/dashboard_static/index.html) against in-memory data: the party of
// agents with portraits, the dialogue window, the rooms as save files, the
// party/table switch and the one-time notice of wrong PINs after a sign-in.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import * as roleaction from '../src/dashboard_static/world/roleaction.js';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const theme = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function page(storage = new Map()) {
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), URLSearchParams, MentisAgents,
    localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, String(v)) },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {operator: {name: 'Operator'}}, rooms: [], agentsTotal: 1, messagesSent: 0, unread: 0, read: 0,
    you: {name: 'Operator', direct: 0},
    signaturesRequired: true,
    agents: [
      {name: 'Vega', provider: 'openai', fingerprint: 'aa bb cc', seenSecsAgo: 5, queued: 5, direct: 2, rooms: 1, description: '<b>bold</b>'},
    ],
  };
  return { app, context, state, storage };
}

test('the overview shows the agents as a party, each with its portrait', () => {
  const { app, context } = page();
  context.renderOverview();
  const cards = app.innerHTML.split('<article class="party-member').slice(1);
  assert.equal(cards.length, 1);
  const vega = cards.find(c => c.includes('Vega'));
  assert.match(vega, /<span class="portrait" aria-hidden="true"><svg class="avatar"/);
  assert.match(vega, /data-act="message" data-name="Vega"/);
  assert.match(vega, /&lt;b&gt;bold&lt;\/b&gt;/, 'the description is escaped');
  assert.match(vega, /Unread<\/dt><dd><a class="unread-link" href="#unread\/Vega"[^>]*>5<\/a><\/dd>/, 'a card shows the number alone, a link to what waits');
  vm.runInContext('ACTIONS', context).layout({ dataset: { layout: 'table' } });
  assert.match(app.innerHTML, /<td data-label="Unread" class="n has"><span><a class="unread-link" href="#unread\/Vega"[^>]*>5 <small class="muted">2 direct, 3 in rooms<\/small><\/a><\/span><\/td>/);
});

test('the operator is You: a tile and a line for its direct mail, and no count without it', () => {
  const { app, context, state } = page();
  context.renderOverview();
  assert.match(app.innerHTML, /href="#mail"[^>]*><span class="label">You<\/span><span class="value">0<\/span>/);
  assert.doesNotMatch(app.innerHTML, /for you<\/span>/, 'nothing waits, so nothing needs attention');
  state.overview.you.direct = 3;
  context.renderOverview();
  assert.match(app.innerHTML, /<span class="value">3<\/span><span class="note">direct messages waiting/);
  assert.match(app.innerHTML, /3 direct messages wait for you<\/span><a class="btn btn-sm" href="#mail">Open Mail<\/a>/);
  assert.doesNotMatch(app.innerHTML, /Operator is away/);
  state.overview.you = null;
  context.renderOverview();
  assert.doesNotMatch(app.innerHTML, /<span class="label">You<\/span>/);
});

test('the menu shows unread direct mail as an unread badge beside Mail with an overlay, and nothing at zero', () => {
  const els = new Map();
  const context = vm.createContext({
    document: {getElementById: id => els.get(id) ?? els.set(id, {addEventListener() {}, querySelectorAll() { return []; }}).get(id), addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), URLSearchParams, localStorage: {getItem: () => null, setItem() {}},
  });
  vm.runInContext(script, context);
  context.showTotals({agentsTotal: 1, rooms: [], unread: 0, you: {name: 'Boss', direct: 2}});
  assert.equal(els.get('mail-count').hidden, false);
  assert.match(els.get('mail-count').innerHTML, /aria-hidden="true">2 unread<\/span><span class="visually-hidden">, 2 unread direct messages</);
  assert.equal(els.get('mail-count').dataset.roleTip, '2 unread direct messages');
  context.showTotals({agentsTotal: 1, rooms: [], unread: 0, you: {name: 'Boss', direct: 0}});
  assert.equal(els.get('mail-count').hidden, true);
  assert.equal(els.get('mail-count').innerHTML, '');
  assert.equal(els.get('mail-count').dataset.roleTip, undefined);
});

// The page against a daemon in memory whose answers the test hands out, in any
// order: each room holds message ids and the operator's read position, and a
// read moves that position to `upTo` or the room's newest, whichever is less,
// as `Room::mark_read` does.
function roomsPage(rooms) {
  const els = new Map(), asked = [], said = [];
  const el = id => els.get(id) ?? els.set(id, {addEventListener() {}, querySelectorAll() { return []; }}).get(id);
  const daemon = new Map(Object.entries(rooms).map(([name, ids]) => [name, {ids: [...ids], read: 0}]));
  const entry = (name, r) => ({
    room: name, signed: true, public: true, messages: r.ids.length, invited: [], banned: [],
    newest: Math.max(0, ...r.ids),
    members: [{agent: 'Vega', role: 'admin', unread: 7}, {agent: 'Boss', role: 'operator', unread: r.ids.filter(id => id > r.read).length}],
  });
  const overview = () => ({
    dashboard: {operator: {name: 'Boss'}, version: '0', previews: false}, agentsTotal: 1, unread: 0, you: {name: 'Boss', direct: 0},
    agents: [], signaturesRequired: true, rooms: [...daemon].map(([name, r]) => entry(name, r)),
  });
  const document = {getElementById: el, addEventListener() {}, querySelector: () => null, querySelectorAll: () => []};
  const context = vm.createContext({
    document, window: {addEventListener() {}}, location: {}, setInterval() {}, URLSearchParams,
    localStorage: {getItem: () => null, setItem() {}}, MentisAgents,
    fetch: (path, opts) => new Promise(resolve => asked.push({path, upTo: opts.body && JSON.parse(opts.body).upTo, resolve})),
  });
  vm.runInContext(script, context);
  asked.length = 0; // what the page asks for as it loads is never answered
  context.toast = (...args) => said.push(args);
  const state = vm.runInContext('state', context);
  state.view = 'rooms';
  state.overview = overview();
  context.renderRooms(); // the Rooms page is on screen
  const reply = (req, status, body) => req.resolve({ok: status === 200, status, text: async () => JSON.stringify(body)});
  // The request for `path` the page has made and not had answered, once it is made.
  const next = async path => {
    for (let i = 0; i < 100; i++) {
      const at = asked.findIndex(r => r.path === '/dashboard/api' + path);
      if (at >= 0) return asked.splice(at, 1)[0];
      await new Promise(r => setImmediate(r));
    }
    throw new Error(`no request for ${path}; waiting: ${asked.map(r => r.path)}`);
  };
  // The daemon answers a read now, against what its rooms hold now.
  const read = (req, fail, warnings) => {
    if (fail) return reply(req, 409, {message: fail});
    const r = daemon.get(decodeURIComponent(req.path.split('/')[4]));
    r.read = Math.max(r.read, Math.min(req.upTo, Math.max(0, ...r.ids)));
    reply(req, 200, warnings ? {ok: true, warnings} : {ok: true});
  };
  const shown = () => ({count: el('rooms-count'), page: el('app').innerHTML, note: el('refresh-note')});
  // The operator types into a field of the page (or stops), so a poll does not redraw it.
  const typeInto = (on = true) => {
    el('app').contains = () => on;
    document.activeElement = on ? {tagName: 'INPUT', type: 'text', id: 'room-name', getAttribute: () => null, closest: () => null} : null;
  };
  const waiting = () => asked.map(r => r.path);
  return {context, state, daemon, overview, reply, next, read, said, shown, typeInto, waiting, actions: vm.runInContext('ACTIONS', context)};
}

test('unread room posts are counted for the operator as an unread badge, and nothing at zero', () => {
  const {context, state, daemon, overview, shown} = roomsPage({lobby: [1, 2, 3], ops: [4], quiet: []});
  context.showTotals(state.overview);
  assert.equal(shown().count.hidden, false);
  assert.match(shown().count.innerHTML, /aria-hidden="true">4 unread<\/span><span class="visually-hidden">, 4 unread room posts</);
  assert.equal(shown().count.dataset.roleTip, '4 unread room posts');
  context.renderRooms();
  assert.match(shown().page, />lobby<\/span> <span class="badge badge-yellow">3 unread<\/span>/);
  assert.match(shown().page, /Mark all read/);
  assert.doesNotMatch(shown().page, /7 unread|0 unread/, "another member's count is not the operator's");

  for (const r of daemon.values()) r.read = 9;
  state.overview = overview();
  context.showTotals(state.overview);
  assert.equal(shown().count.hidden, true);
  assert.equal(shown().count.dataset.roleTip, undefined);
  context.renderRooms();
  assert.doesNotMatch(shown().page, /Mark all read|unread/);
});

test('Mark all read stops at the newest post shown: a later one, or a room made again, stays unread', async () => {
  const {state, daemon, overview, next, read, said, actions} = roomsPage({lobby: [28, 29, 30], ops: [41]});
  const click = actions.readrooms();
  const lobby = await next('/rooms/lobby/read'), ops = await next('/rooms/ops/read');
  assert.deepEqual([lobby.upTo, ops.upTo], [30, 41], 'the newest id each room showed');

  // While the requests are on their way, lobby gets a post, and ops is
  // deleted and made again under its name with a post of its own.
  daemon.get('lobby').ids.push(42);
  daemon.set('ops', {ids: [43], read: 0});
  read(lobby);
  read(ops);
  (await next('/overview')).resolve({ok: true, status: 200, text: async () => JSON.stringify(overview())});
  await click;
  assert.deepEqual(said, [['All rooms marked read']]);
  const unread = Object.fromEntries(state.overview.rooms.map(r => [r.room, r.members[1].unread]));
  assert.deepEqual(unread, {lobby: 1, ops: 1}, 'what came after the click is still unread');
});

test('an overview poll that answers after the refresh following Mark all read is dropped', async () => {
  const {context, state, overview, reply, next, read, shown, actions} = roomsPage({lobby: [1, 2, 3], ops: [4]});
  const before = overview();
  const poll = context.refreshOverview();
  const old = await next('/overview');
  const click = actions.readrooms();
  read(await next('/rooms/lobby/read'));
  read(await next('/rooms/ops/read'));
  reply(await next('/overview'), 200, overview());
  await click;
  assert.equal(shown().count.hidden, true);
  reply(old, 200, before);
  await poll;
  assert.equal(shown().count.hidden, true, 'the older poll does not bring the count back');
  assert.ok(state.overview.rooms.every(r => r.members[1].unread === 0));
  assert.doesNotMatch(shown().page, /unread|Mark all read/);

  const failing = context.refreshOverview(), fresh = context.refreshOverview();
  const [first, second] = [await next('/overview'), await next('/overview')];
  reply(second, 200, overview());
  reply(first, 500, {message: 'daemon busy'});
  await Promise.all([failing, fresh]);
  assert.doesNotMatch(shown().page, /daemon busy/, 'nor does its error');
  assert.equal(shown().note.hidden, true, 'not even as a note');
  assert.equal(shown().note.innerHTML, '');
});

test('a partial failure names the rooms and the count marked, and a retry sends only the rooms still unread', async () => {
  const {context, state, overview, reply, next, read, said, shown, actions} = roomsPage({alpha: [1], beta: [2], gamma: [3]});
  const click = actions.readrooms();
  const [alpha, beta, gamma] = [await next('/rooms/alpha/read'), await next('/rooms/beta/read'), await next('/rooms/gamma/read')];
  read(alpha, 'room is paused');
  read(beta);
  read(gamma, 'room is paused');
  const refresh = await next('/overview');
  // The refresh fails: the page must still know beta is done.
  refresh.resolve({ok: false, status: 500, text: async () => '{"message":"down"}'});
  await click;
  assert.deepEqual(said, [['Not marked read: alpha, gamma (room is paused). 1 room marked.', false, true]]);
  // The failed refresh leaves the list, and its button, on the page, and says so quietly.
  assert.match(shown().page, /data-act="readrooms"[^>]*>Mark all read</, 'the button to retry is still there');
  assert.doesNotMatch(shown().page, /notice-err/);
  assert.equal(shown().note.hidden, false);
  assert.match(shown().note.innerHTML, /Could not refresh: down\./);

  const again = actions.readrooms();
  const sent = [await next('/rooms/alpha/read'), await next('/rooms/gamma/read')];
  assert.deepEqual(sent.map(r => r.upTo), [1, 3]);
  read(sent[0]);
  read(sent[1], 'Failed to fetch');
  (await next('/overview')).resolve({ok: false, status: 500, text: async () => '{}'});
  await again;
  assert.deepEqual(said[1], ['Not marked read: gamma (Failed to fetch). 1 room marked.', false, true]);
  assert.equal(state.markingRead, false);

  // A second click while the first is under way sends nothing more.
  const one = actions.readrooms(), two = actions.readrooms();
  read(await next('/rooms/gamma/read'));
  (await next('/overview')).resolve({ok: false, status: 500, text: async () => '{}'});
  await Promise.all([one, two]);
  assert.deepEqual(said[2], ['All rooms marked read']);

  // A refresh that works takes the warning away.
  const poll = context.refreshOverview();
  reply(await next('/overview'), 200, overview());
  await poll;
  assert.equal(shown().note.hidden, true);
  assert.equal(shown().note.innerHTML, '');
});

test('a failed refresh shows the error in place of the page only when there is no page to show', async () => {
  assert.match(html, /<div id="refresh-note"[^>]*role="status"/, 'the warning is announced politely');
  const {context, state, next, reply, shown} = roomsPage({lobby: [1]});
  state.overview = null;
  const poll = context.refreshOverview();
  reply(await next('/overview'), 500, {message: 'daemon down'});
  await poll;
  assert.match(shown().page, /notice-err">✗ daemon down</);
  assert.notEqual(shown().note.hidden, false, 'and no warning beside it');
});

test('Mark all read clears only the rooms and the posts the Rooms table showed', async () => {
  const {context, state, daemon, overview, reply, next, read, said, shown, typeInto, waiting, actions} = roomsPage({lobby: [1, 2, 3], ops: [4], quiet: []});
  // The operator is typing a new room's name, so a poll takes in new posts and
  // a new room without drawing the table again.
  typeInto();
  daemon.get('lobby').ids.push(5);
  daemon.get('quiet').ids.push(6);
  daemon.set('fresh', {ids: [7], read: 0});
  const poll = context.refreshOverview();
  reply(await next('/overview'), 200, overview());
  await poll;
  assert.equal(state.overview.rooms.length, 4, 'the poll was taken in');
  assert.doesNotMatch(shown().page, /fresh|quiet<\/span> <span class="badge/, 'but the table was not drawn again');

  typeInto(false);
  const click = actions.readrooms();
  const lobby = await next('/rooms/lobby/read'), ops = await next('/rooms/ops/read');
  assert.deepEqual([lobby.upTo, ops.upTo], [3, 4], 'the newest ids the table showed');
  read(lobby);
  read(ops);
  const refresh = await next('/overview');
  assert.deepEqual(waiting(), [], 'nothing for a room the table showed without unread posts, or did not show');
  reply(refresh, 200, overview());
  await click;
  assert.deepEqual(said, [['All rooms marked read']]);
  const unread = Object.fromEntries(state.overview.rooms.map(r => [r.room, r.members[1].unread]));
  assert.deepEqual(unread, {lobby: 1, ops: 0, quiet: 1, fresh: 1});
  assert.match(shown().page, />fresh<\/span> <span class="badge badge-yellow">1 unread</, 'the refresh after it draws them');
});

test('a room whose automatic read is still on its way is not taken as read', async () => {
  const {context, daemon, overview, reply, next, read, said, actions} = roomsPage({lobby: [1, 2, 3], ops: [4]});
  // The operator opened lobby, which told the daemon it was shown, and came
  // back to Rooms before the daemon answered.
  context.markShown('lobby', [{id: 1}, {id: 2}, {id: 3}]);
  const opened = await next('/rooms/lobby/read');
  const click = actions.readrooms();
  const lobby = await next('/rooms/lobby/read'), ops = await next('/rooms/ops/read');
  assert.equal(lobby.upTo, 3);
  // The automatic read fails late, and so does this one for lobby.
  read(opened, 'Failed to fetch');
  read(ops);
  read(lobby, 'room is paused');
  reply(await next('/overview'), 200, overview());
  await click;
  assert.deepEqual(said, [['Not marked read: lobby (room is paused). 1 room marked.', false, true]]);

  const again = actions.readrooms();
  read(await next('/rooms/lobby/read'));
  reply(await next('/overview'), 200, overview());
  await again;
  assert.deepEqual(said[1], ['All rooms marked read']);
  assert.equal(daemon.get('lobby').read, 3);
});

test('a read the daemon could not save is said so and asked again, which retries the save', async () => {
  const {daemon, overview, reply, next, read, said, actions} = roomsPage({lobby: [1, 2, 3], ops: [4]});
  const click = actions.readrooms();
  const lobby = await next('/rooms/lobby/read'), ops = await next('/rooms/ops/read');
  read(lobby, null, ['ack_not_committed: the acknowledgement could not be saved to disk']);
  read(ops);
  reply(await next('/overview'), 200, overview());
  await click;
  assert.equal(said.length, 1);
  assert.match(said[0][0], /^Marked read, but not saved to disk: lobby\./);
  assert.equal(said[0][1], false);

  // Not taken as done: the next click asks for lobby again (ops is done) and the save works.
  const again = actions.readrooms();
  read(await next('/rooms/lobby/read'));
  reply(await next('/overview'), 200, overview());
  await again;
  assert.deepEqual(said[1], ['All rooms marked read']);
  assert.equal(daemon.get('lobby').read, 3);
});

test('a room the automatic read marked is not said to have failed when the click\'s own read fails', async () => {
  const {context, daemon, overview, reply, next, read, said, actions} = roomsPage({lobby: [1, 2, 3], ops: [4]});
  context.markShown('lobby', [{id: 1}, {id: 2}, {id: 3}]);
  const opened = await next('/rooms/lobby/read');
  const click = actions.readrooms();
  const lobby = await next('/rooms/lobby/read'), ops = await next('/rooms/ops/read');
  // The automatic read works; then the click's own read of lobby fails.
  read(opened);
  await new Promise(r => setImmediate(r));
  read(lobby, 'Failed to fetch');
  read(ops);
  reply(await next('/overview'), 200, overview());
  await click;
  assert.equal(daemon.get('lobby').read, 3);
  assert.deepEqual(said, [['All rooms marked read']], 'lobby is read up to what the table showed');
});

test('a room lists the operator first as You, without a count, and does not count it', () => {
  const { app, context, state } = page();
  const member = (agent, role, unread) => ({agent, role, unread});
  state.overview.rooms = [{
    room: 'lobby', signed: true, encrypted: false, public: true, messages: 1, invited: [], banned: [],
    members: [member('Vega', 'participant', 4), member('Operator', 'operator', 19)],
  }];
  state.room = 'lobby';
  // The stub answers every element with the page, so keep what was drawn first.
  const drawn = [];
  Object.defineProperty(app, 'innerHTML', {get: () => drawn[0] ?? '', set: html => drawn.push(html), configurable: true});
  context.renderRoom();
  assert.match(app.innerHTML, /Members <span class="count">1<\/span>/);
  const you = app.innerHTML.indexOf('<strong>You (Operator)</strong>');
  assert.ok(you > 0 && you < app.innerHTML.indexOf('<strong>Vega</strong>'));
  assert.match(app.innerHTML, /4 unread/);
  assert.doesNotMatch(app.innerHTML, /19 unread/);
});

test('a room marks Chief of Staff, Leader, Admin and Operator with compact insignia badges, none for plain members, and sections each member Manage menu', async () => {
  const leaders = await import('../src/dashboard_static/world/leaders.js');
  const { app, context, state } = page();
  context.__role = roleaction;
  context.__leaders = leaders;
  vm.runInContext('ROLE = __role; LEADERS = __leaders;', context);
  state.overview.agents.push(
    {name: 'Alpha', role: 'chief_of_staff', queued: 0, rooms: 1},
    {name: 'Heron', role: 'lead', queued: 0, rooms: 1},
    {name: 'Rigel', role: 'member', queued: 0, rooms: 1},
  );
  state.overview.rooms = [{
    room: 'lobby', signed: true, encrypted: false, public: true, messages: 1, invited: [], banned: [],
    members: [
      {agent: 'Operator', role: 'operator'},
      {agent: 'Alpha', role: 'participant'},
      {agent: 'Heron', role: 'participant'},
      {agent: 'Rigel', role: 'admin'},
      {agent: 'Gone', role: 'participant'},
    ],
  }];
  state.room = 'lobby';
  const drawn = [];
  Object.defineProperty(app, 'innerHTML', {get: () => drawn[0] ?? '', set: html => drawn.push(html), configurable: true});
  context.renderRoom();
  const row = name => app.innerHTML.split('<li>').find(li => li.includes(`<strong>${name}</strong>`)).split('</li>')[0];
  const titles = html => [...html.matchAll(/<div class="menu-title">([^<]+)<\/div>/g)].map(m => m[1]);
  const labels = html => [...html.matchAll(/<button[^>]*class="menu-item[^"]*"[^>]*><strong>([^<]+)<\/strong>/g)].map(m => m[1]);

  assert.match(row('You (Operator)'), /role-badge-operator[^>]*aria-label="Operator \(Conductor\)"/);
  assert.match(row('Alpha'), /role-badge-chief_of_staff[^>]*aria-label="Chief of Staff"/);
  assert.match(row('Heron'), /role-badge-lead[^>]*aria-label="Leader"/);
  assert.match(row('Rigel'), /role-badge-admin[^>]*aria-label="Admin of lobby"/);
  assert.doesNotMatch(row('Gone'), /role-badge/, 'plain participant has no badge');
  assert.doesNotMatch(row('Gone').split('<details')[0], /Participant|Admin|Operator/, 'no redundant role label text');

  assert.deepEqual(titles(row('Alpha')), ['Chain of command', 'Chatroom Management']);
  assert.deepEqual(labels(row('Alpha')), ['Make Leader', 'Demote Chief of Staff to Member', 'Make Admin', 'Kick', 'Ban']);
  assert.deepEqual(titles(row('Heron')), ['Chain of command', 'Chatroom Management']);
  assert.deepEqual(labels(row('Heron')), ['Make Chief of Staff', 'Demote Leader to Member', 'Make Admin', 'Kick', 'Ban']);
  assert.deepEqual(titles(row('Rigel')), ['Chain of command', 'Chatroom Management']);
  assert.deepEqual(labels(row('Rigel')), ['Make Chief of Staff', 'Make Leader', 'Demote Admin to Participant', 'Kick', 'Ban']);
  assert.doesNotMatch(row('You (Operator)'), /<details class="menu"/, 'operator has no Manage menu');
  const asks = op => row('Alpha').match(new RegExp(`data-op="${op}"[^>]*data-confirm="([^"]*)"`))?.[1];
  assert.equal(asks('kick'), 'Kick Alpha from the room lobby? Alpha leaves the room and the room is told. It can join again unless the room is private.');
  assert.match(asks('ban'), /^Ban Alpha from the room lobby\?/);
  assert.match(app.innerHTML, /<div class="menu-title">Chatroom Management<\/div><button[^>]*data-op="pause"/, 'room Manage menu is under Chatroom Management');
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
  assert.match(app.innerHTML, /<span class="save-file">lobby<\/span>/);
  assert.match(app.innerHTML, /<span class="save-file private">vault<\/span>/);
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
    window: {addEventListener() {}}, setInterval() {}, fetch: () => new Promise(() => {}), URLSearchParams, MentisAgents,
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
  assert.match(list, /<strong>Vega<\/strong> is away with <a class="unread-link" href="#unread\/Vega"[^>]*>5 unread messages<\/a>/);
  assert.match(list, /A second session connected as <strong>&lt;i&gt;Two&lt;\/i&gt;<\/strong>/);
  assert.match(list, /The room <strong>hush<\/strong> is paused/);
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
  assert.equal(context.roomChanges({ invites: 0, kicks: 1, bans: 2 }), '<br><small class="muted">1 kick, 2 bans</small>');
  assert.equal(context.roomChanges({ invites: 0, kicks: 0, bans: 0 }), '');
});

// The page with one element per id, a tab that can be hidden and the posts it made.
function readingPage() {
  const els = new Map(), posts = [];
  const element = () => ({innerHTML: '', scrollHeight: 100, scrollTop: 100, clientHeight: 0, addEventListener() {}, querySelectorAll() { return []; }});
  const document = {hidden: false, getElementById: id => els.get(id) ?? els.set(id, element()).get(id), addEventListener() {}};
  const context = vm.createContext({
    document, window: {addEventListener() {}}, location: {}, setInterval() {}, URLSearchParams,
    fetch: (url, opts) => { if (opts?.method === 'POST') posts.push([url, JSON.parse(opts.body)]); return new Promise(() => {}); },
    localStorage: {getItem: () => null, setItem() {}},
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {dashboard: {operator: {name: 'Operator'}}, rooms: []};
  state.room = 'lobby';
  const show = ids => {
    state.chat = {room: 'lobby', error: null, messages: ids.map(id => ({id: String(id), from: 'Vega', room: 'lobby', text: 'hi', signed: true, verified: true, createdAt: 0}))};
    context.drawChat({room: 'lobby'}, 'member');
  };
  return {context, state, document, els, posts, show};
}

test('a room on screen is marked read up to its newest message, once', () => {
  const {document, els, posts, show} = readingPage();
  show([3, 7]);
  show([3, 7]);
  assert.deepEqual(posts, [['/dashboard/api/rooms/lobby/read', {upTo: 7}]]);
  // A hidden tab has shown nothing, and neither has a log scrolled away from its end.
  document.hidden = true;
  show([3, 7, 8]);
  document.hidden = false;
  const log = els.get('chat-log');
  log.scrollHeight = 500;
  log.scrollTop = 0;
  show([3, 7, 8]);
  assert.equal(posts.length, 1);
  log.scrollTop = 500;
  show([3, 7, 8]);
  assert.deepEqual(posts[1], ['/dashboard/api/rooms/lobby/read', {upTo: 8}]);
});

test('a room is not marked read while its linked message is still to be scrolled to', () => {
  const {state, els, posts, show} = readingPage();
  const link = (status, scrolled, key = 'lobby') => { state.highlight = {view: 'rooms', key, id: '3', status, scrolled}; show([3, 7]); };
  link('seeking', false);
  link('found', false);
  assert.deepEqual(posts, []);
  // Scrolled to it, away from the end: the newest message is not on screen.
  const log = els.get('chat-log');
  log.scrollHeight = 500;
  log.scrollTop = 0;
  link('found', true);
  assert.deepEqual(posts, []);
  log.scrollTop = 500;
  link('found', true);
  assert.deepEqual(posts, [['/dashboard/api/rooms/lobby/read', {upTo: 7}]]);
  // A link into another room, or to a message that is gone, holds nothing back.
  for (const [status, key] of [['seeking', 'other'], ['missing', 'lobby']]) {
    const fresh = readingPage();
    fresh.state.highlight = {view: 'rooms', key, id: '3', status, scrolled: false};
    fresh.show([3, 7]);
    assert.equal(fresh.posts.length, 1, status);
  }
});

test('opening Mail refreshes the counts once it has loaded, and a poll does not', async () => {
  const calls = [];
  const element = () => ({innerHTML: '', addEventListener() {}, querySelectorAll() { return []; }});
  const context = vm.createContext({
    document: {hidden: false, getElementById: element, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {}, URLSearchParams,
    fetch: url => {
      calls.push(url);
      if (!url.endsWith('/mail')) return new Promise(() => {});
      return Promise.resolve({ok: true, status: 200, text: async () => '{"messages":[]}'});
    },
    localStorage: {getItem: () => null, setItem() {}},
  });
  vm.runInContext(script, context);
  calls.length = 0;
  await context.loadMail(false);
  assert.deepEqual(calls, ['/dashboard/api/mail']);
  await context.loadMail(true);
  assert.deepEqual(calls.slice(1), ['/dashboard/api/mail', '/dashboard/api/overview']);
});

// A page whose logs are new elements each time it is drawn, as in a browser.
function redrawnPage() {
  const logs = {}, posts = [];
  const stub = () => ({innerHTML: '', textContent: '', hidden: false, dataset: {}, elements: {}, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}});
  // Setting a container's HTML drops the logs it held and makes the ones it names.
  const container = holds => {
    let html = '';
    return {...stub(), get innerHTML() { return html; }, set innerHTML(v) {
      html = v;
      for (const id of holds) delete logs[id];
      for (const [, id, of] of v.matchAll(/class="log" id="([a-z-]+)" data-of="([^"]*)"/g)) logs[id] = {...stub(), dataset: {of}, scrollHeight: 500, scrollTop: 0, clientHeight: 100};
    }};
  };
  const app = container(['chat-log', 'mail-log']), slot = container(['chat-log']), stubs = new Map();
  const find = id => id === 'app' ? app : id === 'chat-slot' ? slot : id === 'chat-log' || id === 'mail-log' ? logs[id] ?? null : stubs.get(id) ?? stubs.set(id, stub()).get(id);
  const context = vm.createContext({
    document: {hidden: false, getElementById: find, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {}, URLSearchParams,
    fetch: (url, opts) => { if (opts?.method === 'POST') posts.push(url); return new Promise(() => {}); },
    localStorage: {getItem: () => null, setItem() {}},
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  const room = name => ({room: name, signed: true, public: true, encrypted: false, members: [{agent: 'Operator', role: 'operator'}], invited: [], banned: [], messages: 1});
  state.overview = {dashboard: {operator: {name: 'Operator'}}, agents: [], rooms: [room('lobby'), room('den')]};
  const open = name => {
    state.view = 'rooms';
    state.room = name;
    state.chat = {room: name, error: null, messages: [{id: '7', from: 'Vega', room: name, text: 'hi', signed: true, verified: true, createdAt: 0}]};
  };
  return {context, state, logs, posts, open};
}

test('a page drawn again keeps a log where its reader left it, and only that room\'s', () => {
  const {context, state, logs, posts, open} = redrawnPage();
  open('lobby');
  context.renderRoom();
  assert.equal(logs['chat-log'].scrollTop, 500, 'a room opens at its end');
  logs['chat-log'].scrollTop = 40;
  posts.length = 0;
  state.readUpTo.clear();
  context.renderRoom();
  assert.equal(logs['chat-log'].scrollTop, 40);
  assert.deepEqual(posts, [], 'the newest message is not on screen');
  open('den');
  context.renderRoom();
  assert.equal(logs['chat-log'].scrollTop, 500);

  state.view = 'mail';
  context.renderMail();
  logs['mail-log'].scrollTop = 40;
  context.renderMail();
  assert.equal(logs['mail-log'].scrollTop, 40);
});

test('table columns are on the left; only buttons and a phone card\'s values are on the right', () => {
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  const right = [...css.matchAll(/([^{}\n][^{}]*)\{([^{}]*)\}/g)]
    .filter(([, , body]) => /text-align:\s*(right|end)/.test(body))
    .map(([, selector]) => selector.trim());
  assert.deepEqual(right, [
    '.plot .y', // a chart's axis, not a table
    '.actions',
    '.agents-table td[data-label]',
    '.rooms-table td[data-label]',
  ]);
  assert.doesNotMatch(html, /text-align:\s*(right|end)|align="right"/);
});

test('a room\'s name in Stats does not break inside the word', () => {
  const { app, context, state } = page();
  state.stats.data = {
    totals: {}, persistent: false,
    topRooms: [{room: 'app-team', private: true, msgsSent: 1, msgsDelivered: 1, bytesSent: 1, joins: 1}],
  };
  context.renderStats();
  assert.match(app.innerHTML, /<span class="who"><a class="save-file private" href="#rooms\/app-team">app-team<\/a><span class="badge badge-purple">Private<\/span><\/span>/);
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /\.who \{[^}]*white-space: nowrap/);
});

test('a card row has one value beside its label, so a number stays with its detail', () => {
  const { app, context, state } = page();
  assert.match(context.agentCells(state.overview.agents[0], ['unread']), /^<td data-label="Unread"[^>]*><span><a class="unread-link" href="#unread\/Vega"[^>]*>5 <small[^>]*>2 direct, 3 in rooms<\/small><\/a><\/span><\/td>$/);
  state.overview.rooms = [{room: 'app-team', public: true, signed: true, members: [{agent: 'Vega', role: 'admin'}], invited: ['Orion'], banned: [], messages: 0}];
  context.renderRooms();
  assert.match(app.innerHTML, /data-label="Members" class="n"><span>1 <span class="muted">\+1 invited<\/span><\/span><\/td>/);
});

test('the header shows the MentisChat version from an overview, and hides it before one', async () => {
  const nav = html.slice(html.indexOf('<nav'), html.indexOf('</nav>'));
  const brand = nav.slice(nav.indexOf('<span class="brand">'), nav.indexOf('nav-toggle'));
  assert.match(brand, /<span class="brand-text"><span>Mentis<b>Chat<\/b><\/span><small id="version" class="muted" hidden title="MentisChat version"><\/small><\/span><\/span>/, 'the label sits under the wordmark');
  assert.ok(nav.indexOf('id="version"') < nav.indexOf('id="nav-links"'), 'the label comes before the nav links');
  assert.equal(nav.indexOf('id="version"'), nav.lastIndexOf('id="version"'));
  assert.match(theme, /\.brand-text \{[^}]*flex-direction: column/, 'the label stacks under the wordmark, from the shared theme');
  assert.match(theme, /#version \{[^}]*white-space: nowrap/, 'the label never wraps, from the shared theme');
  assert.doesNotMatch(html, /<style/, 'the page keeps the shared theme');
  assert.doesNotMatch(script, /\$\('version'\)\.innerHTML/);

  const els = new Map();
  const stub = () => ({hidden: true, textContent: '', innerHTML: '', addEventListener() {}, querySelectorAll() { return []; }});
  const el = id => els.get(id) ?? els.set(id, stub()).get(id);
  let serveOverview = false;
  const context = vm.createContext({
    document: {getElementById: el, addEventListener() {}, querySelector() { return null; }, querySelectorAll() { return []; }},
    window: {addEventListener() {}}, location: {hash: '', search: ''}, setInterval() {},
    fetch: async (url) => {
      if (serveOverview && String(url).includes('/overview')) {
        return {ok: true, status: 200, text: async () => JSON.stringify({
          dashboard: {version: '0.6.1', previews: false, needsRestart: false},
          rooms: [], agents: [], agentsTotal: 0, unread: 0,
          you: {name: 'Operator', direct: 0}, signaturesRequired: true,
        })};
      }
      return new Promise(() => {});
    },
    URLSearchParams, localStorage: {getItem: () => null, setItem() {}},
    MentisAgents,
    history: {replaceState() {}},
  });
  vm.runInContext(script, context);
  const version = el('version');
  version.hidden = true;
  version.textContent = '';
  assert.equal(version.hidden, true);
  assert.equal(version.textContent, '');
  vm.runInContext('state', context).view = 'world';
  serveOverview = true;
  await context.refreshOverview(true);
  assert.equal(version.hidden, false);
  assert.equal(version.textContent, 'v0.6.1');
  assert.equal(version.innerHTML, '', 'the version is text, not HTML');
});

test('Log out is the last control in the sidebar, with a pixel exit door left of its words', () => {
  const nav = html.slice(html.indexOf('<nav'), html.indexOf('</nav>'));
  const logout = nav.indexOf('<form id="logout"');
  assert.ok(logout > nav.indexOf('class="retro-dock"'), 'Log out comes after CRT and Motion');
  assert.ok(logout > nav.indexOf('id="signing"'), 'Log out comes after the signing badge');
  const tail = nav.slice(logout);
  assert.match(tail, /^<form id="logout" method="POST" action="\/dashboard\/logout" hidden>/, 'the same POST form, hidden until signed in');
  assert.doesNotMatch(tail.slice(tail.indexOf('</form>') + 7), /<(button|form|a|input|select|div)\b/, 'nothing follows it');
  const button = tail.slice(tail.indexOf('<button'), tail.indexOf('</button>'));
  assert.match(button, /type="submit"/);
  assert.match(button, /^<button[^>]*><svg class="exit-door"[^>]*aria-hidden="true"[^>]*>.*<\/svg>Log out$/s, 'the door is drawn left of the words and hidden from readers');
  const svg = button.slice(button.indexOf('<svg'), button.indexOf('>', button.indexOf('<svg')));
  assert.match(svg, /shape-rendering="crispEdges"/, 'drawn on a pixel grid');
  assert.match(svg, /fill="currentColor"/, 'the door follows the button colour');
  assert.doesNotMatch(nav, /\sstyle="/, 'the sidebar takes its look from the shared theme');
  assert.match(theme, /#logout\[hidden\] \{ display: none; \}/);
});

test('each figure of a Stats table is named, for the rows a phone shows as blocks', () => {
  const { app, context, state } = page();
  state.stats.data = {
    totals: {}, persistent: false,
    topRooms: [{ room: 'app-team', msgsSent: 1, msgsDelivered: 2, bytesSent: 3, joins: 4 }],
    topAgents: [{ agent: 'Vega', msgsSent: 1, msgsReceived: 2, wsConnects: 3, bytesSent: 4 }],
  };
  context.renderStats();
  assert.deepEqual([...app.innerHTML.matchAll(/data-label="(\w+)"/g)].map(m => m[1]),
    ['Sent', 'Delivered', 'Bytes', 'Joins', 'Sent', 'Received', 'Connects', 'Bytes']);
});
