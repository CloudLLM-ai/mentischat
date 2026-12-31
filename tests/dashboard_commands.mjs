// Run with node --test tests/dashboard_commands.mjs. Slash commands typed in the dashboard's
// message boxes (Rooms page, Overview, Mail): the real page code with stand-in fields and daemon.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import * as commands from '../src/dashboard_static/world/commands.js';
import * as roles from '../src/dashboard_static/world/roleaction.js';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

const lobby = () => ({ room: 'lobby', signed: true, encrypted: false, public: true, invited: [], banned: [], members: [{ agent: 'Operator', role: 'operator' }, { agent: 'Vega', role: 'participant' }] });

// The page with one room and one agent. `refuse` names paths the daemon refuses, `answer` is what
// the confirm dialog says; `sent`, `asked` and `toasts` keep what happened.
function page({ refuse = [], answer = true } = {}) {
  const elements = new Map(), sent = [], asked = [], toasts = [];
  const element = id => {
    if (!elements.has(id)) {
      const listeners = {};
      elements.set(id, {
        id, dataset: {}, value: '', innerHTML: '', textContent: '', disabled: false, listeners,
        addEventListener: (type, run) => { listeners[type] = run; }, querySelectorAll: () => [], focus() {}, requestSubmit() {},
        classList: { toggle() {}, add() {}, remove() {}, contains: () => false }, setAttribute() {}, removeAttribute() {},
      });
    }
    return elements.get(id);
  };
  const reply = (body, status = 200) => ({ ok: status < 400, status, headers: new Map(), json: async () => body, text: async () => JSON.stringify(body) });
  const context = vm.createContext({
    document: {
      getElementById: id => (id === 'chat-log' && !element('chat-slot').innerHTML ? null : element(id)),
      querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, documentElement: { dataset: {} }, contains: () => true, hidden: true,
    },
    window: { addEventListener() {}, confirm: q => { asked.push(q); return answer; } },
    location: { hash: '' }, history: {}, MentisAgents, setInterval() {}, setTimeout() {}, clearTimeout() {},
    localStorage: { getItem: () => null, setItem() {} }, URLSearchParams,
    fetch: async (url, request) => {
      if (request?.method !== 'POST') return new Promise(() => {});
      const path = url.replace('/dashboard/api', '');
      sent.push({ path, ...JSON.parse(request.body) });
      return refuse.includes(path) ? reply({ error: 'room_not_found', message: 'no such room' }, 404) : reply({});
    },
  });
  vm.runInContext(script, context);
  context.__commands = commands;
  context.__roles = roles;
  vm.runInContext('CMD = __commands; ROLE = __roles;', context);
  const state = vm.runInContext('state', context);
  const room = lobby();
  Object.assign(state, { room: 'lobby', view: 'rooms' });
  state.overview = { dashboard: { operator: { name: 'Operator' } }, rooms: [room], agents: [{ name: 'Vega' }], agentsTotal: 1, signaturesRequired: true };
  state.chat = { room: 'lobby', messages: [], error: null };
  Object.assign(context, { refreshOverview: async () => {}, loadChat() {}, loadMail() {}, toast: (text, ok) => toasts.push([text, ok !== false]) });
  const settle = async () => { for (let i = 0; i < 60; i++) await null; };
  const submit = id => element(id).listeners.submit({ preventDefault() {} });
  const boxes = {
    // The room page's chat box.
    chat: () => {
      context.drawChat(room, 'admin');
      return { text: element('chat-text'), type(v) { this.text.value = v; this.text.listeners.input(); }, send: async () => { await submit('chat-form'); await settle(); } };
    },
    // The Overview's and Mail's, which write to `Vega`.
    note: () => {
      state.view = 'overview';
      context.renderOverview();
      element('note-to').value = 'Vega';
      element('note-to').listeners.change({ target: element('note-to') });
      return { text: element('note-text'), type(v) { this.text.value = v; this.text.listeners.input({ target: this.text }); }, send: async () => { submit('note-form'); await settle(); } };
    },
    mail: () => {
      state.view = 'mail';
      context.renderMail();
      element('mail-to').value = 'Vega';
      return { text: element('mail-text'), type(v) { this.text.value = v; }, send: async () => { submit('mail-form'); await settle(); } };
    },
  };
  return { boxes, sent, asked, toasts, state };
}

test('a kick typed on the room page asks what the Kick button asks, and waits for the answer', async () => {
  for (const [op, question] of [['kick', /^Kick Vega from the room lobby\?.*can join again/], ['ban', /^Ban Vega from the room lobby\?.*until unbanned/]]) {
    const no = page({ answer: false }), kept = no.boxes.chat();
    kept.type(`/${op} Vega`);
    await kept.send();
    assert.match(no.asked[0], question);
    assert.deepEqual(no.sent, [], 'cancelled: nothing sent');
    assert.equal(kept.text.value, `/${op} Vega`, 'cancelled: the text stays');

    const yes = page(), box = yes.boxes.chat();
    box.type(`/${op} Vega`);
    await box.send();
    assert.deepEqual(yes.sent, [{ path: `/rooms/lobby/${op}`, agent: 'Vega' }]);
    assert.equal(box.text.value, '');
  }
});

test('the room page box sends text as before, // as a leading slash and never an unknown command', async () => {
  const p = page(), box = p.boxes.chat();
  box.type('hello');
  await box.send();
  box.type('//kick is a command');
  await box.send();
  assert.equal(box.text.value, '', 'sent, so emptied');
  box.type('/Users/notes');
  await box.send();
  assert.deepEqual(p.sent, [{ path: '/rooms/lobby/send', text: 'hello' }, { path: '/rooms/lobby/send', text: '/kick is a command' }]);
  assert.match(p.toasts.at(-1)[0], /Unknown command \/Users\/notes\..*Start with \/\//);
  assert.equal(box.text.value, '/Users/notes');
});

test('a command the daemon refuses, its room gone, keeps the text', async () => {
  const p = page({ refuse: ['/rooms/lobby/kick'] }), box = p.boxes.chat();
  box.type('/kick Vega');
  await box.send();
  assert.deepEqual(p.sent.length, 1);
  assert.deepEqual(p.toasts.at(-1), ['no such room', false]);
  assert.equal(box.text.value, '/kick Vega');
});

test('the Overview and Mail boxes write to the agent, and run the commands that need no room', async () => {
  for (const id of ['note', 'mail']) {
    const p = page(), box = p.boxes[id]();
    box.type('//hello');
    await box.send();
    box.type('/lead Vega');
    await box.send();
    box.type('/broadcast all hands');
    await box.send();
    assert.deepEqual(p.sent, [
      { path: '/direct', to: 'Vega', text: '/hello' },
      { path: '/agents/Vega/role', role: 'lead' },
      { path: '/rooms/lobby/send', text: '/broadcast all hands' },
    ], id);
    assert.equal(box.text.value, '', id);
    for (const [typed, why] of [['/kick Vega', /works inside a room/], ['/nope', /Unknown command/]]) {
      box.type(typed);
      await box.send();
      assert.match(p.toasts.at(-1)[0], why, id);
      assert.equal(box.text.value, typed, `${id}: the text stays`);
    }
    assert.equal(p.sent.length, 3, `${id}: neither was sent`);
  }
});
