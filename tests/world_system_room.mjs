// Run with node --test tests/world_system_room.mjs. In a system room the daemon refuses every change
// to members, so neither the World nor the dashboard's boxes offer or send one.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import { agentActionSections, confirmCopy, resultText } from '../src/dashboard_static/world/agentmenu.js';
import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import * as commands from '../src/dashboard_static/world/commands.js';
import { roomControls, RoomPanel } from '../src/dashboard_static/world/roompanel.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const read = path => readFileSync(new URL(`../src/dashboard_static/${path}`, import.meta.url), 'utf8');

const NOTE = 'Its members are the Leaders.';
const SYSTEM_ROOMS = { 'leaders-league': { title: 'Leaders-League Stadium', note: NOTE } };

const overview = system => ({
  dashboard: { operator: { name: 'Operator' } },
  agents: [{ name: 'Ada', fingerprint: true, role: 'lead' }, { name: 'Bo', fingerprint: true }],
  rooms: [{ room: 'leaders-league', system, description: 'd', public: false, signed: true, paused: false, invited: [], banned: [],
    members: [{ agent: 'Operator', role: 'operator' }, { agent: 'Ada', role: 'participant' }] }],
});

test('the Manage panel of a system room keeps the chain of command and has no room controls', () => {
  const m = roomControls(overview('leaders-league'), 'leaders-league');
  assert.equal(m.manage, false);
  assert.deepEqual(m.invitees, []);
  assert.deepEqual(m.members.map(x => x.actions), [[], []]);
  assert.ok(m.members[1].chainActions.length);
});

// A small DOM: enough for hud.el and the panel's rows, buttons and status.
class Node {
  children = [];
  value = '';
  className = '';
  on = {};
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(k, v) { this[k] = v; }
  getAttribute(k) { return this[k]; }
  addEventListener(k, fn) { this.on[k] = fn; }
  contains() { return false; }
  focus() {}
  showModal() {}
  close() {}
  get elements() { return []; }
  all() { return this.children.flatMap(c => (c instanceof Node ? [c, ...c.all()] : [])); }
  text() { return [this.textContent ?? '', ...this.children.map(c => (c instanceof Node ? c.text() : String(c)))].join(' '); }
  find(text) { return this.all().find(c => c.textContent === text); }
}

function panel(t, api) {
  globalThis.document = { createElement: () => new Node() };
  t.after(() => { delete globalThis.document; });
  return new RoomPanel(new Node(), api, SYSTEM_ROOMS);
}

test('it shows the chain of command and says why there is nothing else', t => {
  const p = panel(t);
  p.render(roomControls(overview('leaders-league'), 'leaders-league'));
  const text = p.body.text();
  assert.match(text, /Chain of command/);
  assert.match(text, /Its members are the Leaders\./);
  assert.doesNotMatch(text, /Chatroom Management|Pause|Invite|Kick|Ban|Make Admin/);
});

test('a refused change shows in the error colour and closes the row that asked', async t => {
  const p = panel(t, async () => { throw Object.assign(new Error('Nobody can do that here.'), { code: 'system_room' }); });
  p.session = { hall: 'leaders-league', model: roomControls(overview(undefined), 'leaders-league') };
  p.refresh = async () => {};
  p.render(p.session.model);
  p.body.find('Kick').on.click();
  p.body.find('Confirm Kick').on.click();
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(p.status.textContent, 'Nobody can do that here.');
  assert.equal(p.status.className, 'w3d-bad');
  assert.equal(p.body.find('Confirm Kick'), undefined);
  assert.ok(p.body.find('Kick'));
  assert.match(read('world/world.css'), /\.w3d-room \[role=status\]\.w3d-bad \{ color: #ffb0b8; \}/);
});

test('the agent card offers no room change there, and keeps the rest', () => {
  const room = { name: 'leaders-league', members: ['Ada'], admins: [], secure: false, system: 'leaders-league' };
  const ids = agentActionSections({ name: 'Ada', role: 'lead' }, { operator: 'Operator', room }).flatMap(s => s.actions.map(a => a.id));
  for (const gone of ['promote', 'demote', 'kick', 'ban']) assert.ok(!ids.includes(gone), gone);
  for (const kept of ['kick-all', 'member', 'whisper', 'last', 'follow', 'deregister']) assert.ok(ids.includes(kept), kept);
});

test('Kick all says why it left a system room, in words', () => {
  const reply = { agent: 'Ada', kicked: ['ops'], skipped: [{ room: 'leaders-league', reason: 'system_room' }] };
  for (const text of [resultText('kick-all', 'Ada', null, reply), MentisAgents.kickAllResult(reply)]) {
    assert.match(text, /\(a system room, which follows the chain of command\)/);
  }
});

test('no room command works in a system room, and those for anywhere still do', () => {
  const works = commands.COMMANDS.filter(c => commands.commandWorks(c, { admin: true, secure: false, system: true }));
  assert.deepEqual(works, commands.COMMANDS.filter(c => c.scope === 'any'));
});

// view.js imports three.js, so the method is lifted out of its source.
const method = (source, name) => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function('confirmCopy', 'SYSTEM_ROOM_REFUSAL',
  `return class { ${method(read('world/view.js'), 'command')} };`)(confirmCopy, commands.SYSTEM_ROOM_REFUSAL);

test('a room command typed in that hall says why and sends nothing', () => {
  const said = [];
  const view = Object.assign(new View(), {
    toast: (text, ok) => said.push([text, ok]),
    perform: () => assert.fail('sent'), askFirst: () => assert.fail('asked'),
  });
  for (const line of ['/kick Ada', '/ban Ada', '/invite Bo', '/promote Ada', '/pause', '/resume']) {
    view.command(commands.parseInput(line, 'leaders-league'), { name: 'leaders-league', system: 'leaders-league' }, {});
  }
  assert.equal(said.length, 6);
  for (const s of said) assert.deepEqual(s, [commands.SYSTEM_ROOM_REFUSAL, false]);
});

// The dashboard page's own script, in memory.
function page() {
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {}, querySelector: () => null, querySelectorAll: () => [] },
    window: { addEventListener() {} }, location: {}, setInterval() {}, fetch: () => new Promise(() => {}), URLSearchParams, MentisAgents,
    localStorage: { getItem: () => null, setItem() {} }, commands,
  });
  vm.runInContext(read('index.html').split('<script>')[1].split('</script>')[0], context);
  vm.runInContext('CMD = commands', context);
  const state = vm.runInContext('state', context);
  state.overview = overview('leaders-league');
  state.room = 'leaders-league';
  return context;
}

test('the Rooms page box offers no room command there and sends none', async () => {
  const context = page();
  assert.equal(context.paletteContext('chat').system, true);
  const said = [];
  context.toast = (text, ok) => said.push([text, ok]);
  context.roomOp = () => assert.fail('sent');
  context.window.confirm = () => assert.fail('asked');
  assert.equal(await context.runCommand(commands.parseInput('/kick Ada', 'leaders-league'), 'leaders-league'), false);
  assert.deepEqual(said, [[commands.SYSTEM_ROOM_REFUSAL, false]]);
});

test('a system_room answer is a sentence on both pages, and the World gets the shared table', async () => {
  const refused = async () => ({ ok: false, status: 403, text: async () => '{"error":"system_room","room":"leaders-league"}' });
  const context = page();
  context.fetch = refused; // only now, so that the page's own first requests stay unanswered
  await assert.rejects(context.api('/rooms/leaders-league/kick'), e => e.message === commands.SYSTEM_ROOM_REFUSAL && e.code === 'system_room');

  const source = read('world/world.js');
  const api = new Function('fetch', 'SYSTEM_ROOM_REFUSAL', `return ${source.match(/async function api[\s\S]*?\n}\n/)[0]}`)(refused, commands.SYSTEM_ROOM_REFUSAL);
  await assert.rejects(api('/x'), e => e.message === commands.SYSTEM_ROOM_REFUSAL && e.code === 'system_room');
  assert.match(source, /systemRooms: window\.MentisAgents\?\.SYSTEM_ROOMS/);
});

// Kick all asks only about the rooms it can leave: the daemon refuses the system room, so the
// question takes it out of the count and names it, as it does an end-to-end encrypted one.
const asked = paragraphs => paragraphs.join(' ');

test('the Agents page Kick all question leaves the system room out of the count and names it', () => {
  const member = [{ agent: 'ada' }];
  const rooms = [
    { room: 'ops', encrypted: false, members: member },
    { room: 'vault', encrypted: true, members: member },
    { room: 'leaders-league', encrypted: false, system: 'leaders-league', members: member },
  ];
  const said = asked(MentisAgents.confirmCopy('kick-all', { name: 'Ada', rooms: 3 }, rooms).paragraphs);
  assert.match(said, /removed from 1 of its 3 rooms/);
  assert.match(said, /The room vault is end-to-end encrypted: the operator is not an admin there, so Ada stays\./);
  assert.match(said, /The room Leaders-League Stadium is a system room, which follows the chain of command, so Ada stays\./);
  assert.match(said, /Any other room the kick fails in is listed afterwards\./);
});

test('the World card Kick all question does the same, from the rooms the World knows', () => {
  const said = asked(confirmCopy('kick-all', { name: 'Ada', rooms: 2, encrypted: [], system: ['leaders-league'] }).body);
  assert.match(said, /removed from 1 of its 2 rooms/);
  assert.match(said, /The room leaders-league is a system room, which follows the chain of command, so Ada stays\./);
  assert.doesNotMatch(said, /encrypted/);
  assert.match(read('world/view.js'), /confirmCopy\(c\.pending, \{.*\bsystem \}, room\)/);
});

// One title, written once, wherever a person reads the room's name. Commands and addresses keep
// the real name.
const TITLE = 'Leaders-League Stadium';

test('the title is written in one file, and both pages read it from there', () => {
  const root = new URL('../src/dashboard_static/', import.meta.url);
  const written = readdirSync(root, { recursive: true })
    .filter(f => /\.(js|html)$/.test(f) && !f.includes('vendor') && readFileSync(new URL(f, root), 'utf8').includes(TITLE));
  assert.deepEqual(written, ['ui/agents.js']);
  assert.equal(MentisAgents.SYSTEM_ROOMS['leaders-league'].title, TITLE);
  assert.match(read('index.html'), /const systemOf = r => \(r\.system && MentisAgents\.SYSTEM_ROOMS\[r\.system\]\) \|\| null;/);
});

const viewSource = read('world/view.js');
const Hall = new Function('el', 'lower', 'CONDUCTOR', 'logState', 'actionRequest', 'resultText', 'holdsResult',
  `return class { ${['labelSay', 'fillRoomList', 'indoors', 'drawDialog'].map(n => method(viewSource, n)).join('')}
    async ${method(viewSource.replace('  async runAction(', '  runAction('), 'runAction').trimStart()} };`)(
  (tag, props = {}, ...children) => ({ tag, ...props, children }), name => String(name).toLowerCase(), 'Conductor', () => '',
  () => ({ path: '/agents/Ada/kick-all', body: {} }), resultText, () => true);

// The World's own model of a league and an ordinary room, as the feed's snapshot makes it.
function world() {
  const w = createWorld(MentisAgents.SYSTEM_ROOMS);
  reduce(w, { type: 'snapshot', data: { rooms: [{ room: 'leaders-league', system: 'leaders-league', private: true }, { room: 'ops' }] } });
  return w;
}

function hallView() {
  const picks = [], said = [];
  return Object.assign(new Hall(), {
    picks, said,
    world: world(),
    mode: 'island', hall: 'leaders-league', inside: new Map([['ada', { room: 'leaders-league' }]]),
    log: () => [],
    dom: {
      sayLabel: {}, sayInput: {}, chatTitle: {}, chatState: {}, dLog: { replaceChildren() {} },
      rooms: { replaceChildren: (...nodes) => picks.push(...nodes) },
    },
  });
}

test('a system room in the World carries the title and keeps its name, from a snapshot and when founded', () => {
  const league = world().rooms.get('leaders-league');
  assert.deepEqual([league.title, league.name], [TITLE, 'leaders-league']);
  assert.equal(world().rooms.get('ops').title, 'ops');
  const w = createWorld(MentisAgents.SYSTEM_ROOMS);
  reduce(w, { type: 'room', data: { room: 'leaders-league', change: 'created', system: 'leaders-league' } });
  assert.equal(w.rooms.get('leaders-league').title, TITLE);
});

test('the hall, the room list and the box call it by its title, and other rooms by their names', () => {
  const v = hallView();
  v.labelSay(v.world.rooms.get('leaders-league'));
  assert.equal(v.dom.sayLabel.textContent, `Conductor to ${TITLE}`);
  v.fillRoomList();
  assert.deepEqual(v.picks.slice(1).map(o => [o.value, o.text]), [['leaders-league', `${TITLE} (private)`], ['ops', 'ops']]);
  assert.equal(v.indoors('Ada'), TITLE);
  v.drawDialog();
  assert.equal(v.dom.chatTitle.textContent, TITLE);
  assert.match(viewSource, /this\.dom\.place\.textContent = room\.title;/);
  assert.match(viewSource, /history\.replaceState\(null, '', `#world\/\$\{encodeURIComponent\(room\.name\)\}`\)/);
});

test('the World card tells the Kick all result with the title', async () => {
  const v = hallView();
  Object.assign(v, {
    card: { key: 'ada', name: 'Ada' }, cardRoom: () => null, drawCard() {}, closeCard() {}, announce() {},
    toast: text => v.said.push(text),
    api: async () => ({ agent: 'Ada', kicked: [], skipped: [{ room: 'leaders-league', reason: 'system_room' }] }),
  });
  await v.runAction('kick-all');
  assert.match(v.said[0], new RegExp(`skipped ${TITLE} \\(a system room`));
});

test('the Manage panel is titled with it while it loads and once drawn', t => {
  const p = panel(t, () => new Promise(() => {}));
  p.systemRooms = MentisAgents.SYSTEM_ROOMS;
  p.open('leaders-league', TITLE);
  assert.equal(p.title.textContent, TITLE);
  p.render(roomControls(overview('leaders-league'), 'leaders-league'));
  assert.equal(p.title.textContent, TITLE);
});

test('the stadium sign is the title the room carries', () => {
  assert.equal(buildingFor({ name: 'leaders-league', system: 'leaders-league', title: TITLE }).sign, TITLE);
  assert.match(viewSource, /name: r\.name, title: r\.title,/);
});

test('the Agents page asks and answers Kick all with the title, and the World asks with it', () => {
  const league = { room: 'leaders-league', system: 'leaders-league', members: [{ agent: 'ada' }] };
  assert.match(asked(MentisAgents.confirmCopy('kick-all', { name: 'Ada', rooms: 1 }, [league]).paragraphs), /The room Leaders-League Stadium is a system room/);
  const reply = { agent: 'Ada', kicked: [], skipped: [{ room: 'leaders-league', reason: 'system_room' }] };
  assert.match(MentisAgents.kickAllResult(reply), new RegExp(`${TITLE} \\(a system room`));
  assert.match(viewSource, /const system = its\.filter\(r => r\?\.system\)\.map\(r => r\.title\);/);
});
