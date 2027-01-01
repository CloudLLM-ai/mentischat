// Run with node --test tests/dashboard_system_room.mjs. The Rooms list and the room page for a
// system room (the Leaders-League Stadium): the "System" badge, its title, the Conductor's
// message box, and no Manage / Chatroom Management controls. The real page code, in memory.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

const member = (agent, role, unread = 0) => ({ agent, role, unread, fingerprint: 'aa bb cc dd' });
const room = (name, extra = {}) => ({
  room: name, signed: true, encrypted: false, public: false, messages: 3, invited: [], banned: [], paused: false,
  members: [member('Operator', 'operator'), member('Ada', 'participant', 2)], ...extra,
});

// The page with a league and an ordinary room the operator administers. Every element is the page
// itself, so what a page draws is the first thing written to it.
function page() {
  const drawn = [];
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  Object.defineProperty(app, 'innerHTML', { get: () => drawn[0] ?? '', set: v => drawn.push(v), configurable: true });
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {}, querySelector: () => null, querySelectorAll: () => [] },
    window: { addEventListener() {} }, location: {}, setInterval() {}, fetch: () => new Promise(() => {}),
    URLSearchParams, MentisAgents, localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: { operator: { name: 'Operator' } }, agentsTotal: 1, messagesSent: 0, unread: 0, read: 0,
    you: { name: 'Operator', direct: 0 }, signaturesRequired: true,
    agents: [{ name: 'Ada', role: 'lead', queued: 0, rooms: 1 }],
    rooms: [room('leaders-league', { system: 'leaders-league', description: 'System room: Leaders.' }), room('ops', { public: true })],
  };
  return { app, context, state };
}

test('the Rooms list badges the league System, titles it, and offers no Manage menu for it', () => {
  const { app, context } = page();
  context.renderRooms();
  const rows = app.innerHTML.split('<tr class="clickable"').slice(1);
  const league = rows.find(r => r.includes('data-room="leaders-league"'));
  const ops = rows.find(r => r.includes('data-room="ops"'));
  assert.match(league, />Leaders-League Stadium<\/span>/);
  assert.match(league, /<span class="badge badge-gold"[^>]*>System<\/span>/);
  assert.match(league, /<span class="badge badge-purple">private<\/span>/);
  assert.doesNotMatch(league, /Manage|Chatroom Management/);
  assert.doesNotMatch(ops, /badge-gold[^>]*>System/);
  assert.match(ops, /Manage/, 'an ordinary room the operator administers keeps its menu');
});

test('the league page shows its title and note and the Conductor can post, with no management controls', () => {
  const { app, context, state } = page();
  state.room = 'leaders-league';
  context.renderRoom();
  const out = app.innerHTML;
  assert.match(out, /<h1>Leaders-League Stadium<\/h1>/);
  assert.match(out, /<span class="badge badge-gold"[^>]*>System<\/span>/);
  assert.match(out, /id="system-note"[^>]*><strong>System room\.<\/strong>/);
  assert.match(out, /Its name is <code>leaders-league<\/code>/);
  assert.doesNotMatch(out, /Manage|Chatroom Management/);
  assert.doesNotMatch(out, /id="invite"|id="ban"|id="token-form"|Banned|copy-join-prompt|data-op="leave"|data-op="join"|data-op="delete"|data-op="pause"/);
  assert.match(out, /<strong>You \(Operator\)<\/strong>/);
  assert.match(out, /<strong>Ada<\/strong>/);
});

test('the league page opens the message box as the Conductor', () => {
  const { context, state } = page();
  state.room = 'leaders-league';
  state.chat = { room: 'leaders-league', messages: [], error: null };
  // The log exists once the slot is drawn.
  let html = '';
  const slot = { get innerHTML() { return html; }, set innerHTML(v) { html = v; }, addEventListener() {} };
  const field = { addEventListener() {}, scrollTop: 0, scrollHeight: 0, focus() {} };
  context.document.getElementById = id => (id === 'chat-slot' ? slot : id === 'chat-log' && !html ? null : field);
  context.drawChat(state.overview.rooms[0], 'admin');
  assert.match(html, /id="chat-form"/);
  assert.match(html, /placeholder="Message Leaders-League Stadium as Operator \(the Conductor\)"/);
});

test('an ordinary room page is unchanged: no System badge, its menus and invite form', () => {
  const { app, context, state } = page();
  state.room = 'ops';
  context.renderRoom();
  const out = app.innerHTML;
  assert.doesNotMatch(out, /System room|badge-gold[^>]*>System/);
  assert.match(out, /Chatroom Management/);
  assert.match(out, /id="invite"/);
  assert.match(out, /copy-join-prompt/);
});

test('the mansion identifies its audience and has no manual controls', () => {
  const { app, context, state } = page();
  state.room = 'chiefs-mansion';
  state.overview.rooms.push(room(state.room, { system: state.room }));
  context.renderRoom();
  assert.match(app.innerHTML, /<h1>Chiefs-Mansion<\/h1>/);
  assert.match(app.innerHTML, /id="system-note".*Chiefs of Staff/s);
  assert.doesNotMatch(app.innerHTML, /Manage|Chatroom Management/);
});
