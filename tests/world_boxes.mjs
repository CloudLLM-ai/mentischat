// Run with node --test tests/world_boxes.mjs. The World's two message boxes (the say box and the
// card's whisper box): what a typed line does. view.js imports three.js, so its methods are lifted
// out of its source.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { actionRequest, confirmCopy, failureText, holdsResult, resultText } from '../src/dashboard_static/world/agentmenu.js';
import { HELP, parseInput, requestFor } from '../src/dashboard_static/world/commands.js';
import { roleResultText } from '../src/dashboard_static/world/roleaction.js';

const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  (async )?${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];

// A stand-in for hud.js `el`: enough of an element to find and press its buttons.
function el(tag, props = {}, ...children) {
  const node = { tag, ...props, children: children.filter(Boolean), parent: null, listeners: {}, value: props.value ?? '', focused: false };
  node.append = child => { child.parent = node; node.children.push(child); };
  node.remove = () => { if (node.parent) node.parent.children = node.parent.children.filter(c => c !== node); };
  node.focus = () => { node.focused = true; };
  node.addEventListener = (type, run) => { node.listeners[type] = run; };
  const all = n => [n, ...(n.children ?? []).flatMap(all)];
  node.querySelector = sel => all(node).find(n => n.tag === sel) ?? null;
  node.button = text => all(node).find(n => n.tag === 'button' && n.text === text);
  node.children.forEach(c => { c.parent = node; });
  return node;
}

const View = new Function('el', 'parseInput', 'requestFor', 'HELP', 'confirmCopy', 'roleResultText', 'lower',
  `return class { ${['send', 'perform', 'command', 'whisper', 'askFirst', 'dropAsk', 'closeSay'].map(method).join('')} };`,
)(el, parseInput, requestFor, HELP, confirmCopy, roleResultText, s => String(s ?? '').toLowerCase());

const lobby = { key: 'lobby', name: 'lobby', title: 'lobby', members: ['Operator', 'Vega'], admins: ['Operator'], secure: false };

// A view in `lobby` (or on the island) with a card open on Vega; `fail` makes the daemon refuse.
function view({ hall = 'lobby', fail = false } = {}) {
  const sent = [], toasts = [], whispered = [];
  const v = Object.assign(new View(), {
    hall, mode: hall ? 'hall' : 'island', sending: false, echoes: [], time: 0, ask: null,
    card: { name: 'Vega' }, blips: { on: false }, bubbles: { push() {} }, crier() {},
    replies: { noteBroadcast: () => ({}) }, operatorRooms: () => ['lobby'],
    world: { operator: 'Operator', rooms: new Map([['lobby', lobby]]) },
    dom: { say: el('form'), sayInput: el('input'), root: el('div') },
    api: async (path, request) => { sent.push({ path, ...JSON.parse(request.body) }); if (fail) throw new Error('no such room'); return {}; },
    toast: (text, ok) => toasts.push([text, ok !== false]),
    cardRoom() { return this.hall ? lobby : null; },
    closeCard() { this.card = null; },
    runAction(id, text) { whispered.push([id, text]); },
  });
  const form = el('form'), input = el('input');
  return {
    v, sent, toasts, whispered, form, input,
    say: async text => { v.dom.sayInput.value = text; await v.send(text); },
    whisper: async text => { input.value = text; await v.whisper(text, form, input); },
  };
}
const press = async (anchor, text) => { anchor.button(text).onclick(); for (let i = 0; i < 20; i++) await null; };

test('a typed kick or ban asks what its button asks, in both boxes, and sends once on yes', async () => {
  for (const box of ['say', 'whisper']) {
    for (const [op, button] of [['kick', 'Kick'], ['ban', 'Ban']]) {
      const t = view(), anchor = box === 'say' ? t.v.dom.say : t.form;
      await t[box](`/${op} Vega`);
      await t[box](`/${op} Vega`);
      const copy = confirmCopy(op, { name: 'Vega' }, lobby);
      assert.equal(anchor.children.length, 1, 'one question, asked again in its place');
      assert.equal(anchor.children[0].children[0].text, copy.title);
      assert.equal(anchor.button('Cancel').focused, true, 'Cancel has the focus');
      assert.deepEqual(t.sent, [], 'nothing before the answer');
      await press(anchor, button);
      assert.deepEqual(t.sent, [{ path: `/rooms/lobby/${op}`, agent: 'Vega' }], `${box} ${op}`);
      assert.equal(anchor.children.length, 0);
      if (box === 'say') assert.equal(t.v.dom.sayInput.value, '');
      else assert.equal(t.v.card, null, 'the card closes');
    }
  }
});

test('a cancelled, refused or out-of-date kick keeps the typed text', async () => {
  const no = view();
  await no.say('/kick Vega');
  await press(no.v.dom.say, 'Cancel');
  assert.deepEqual(no.sent, []);
  assert.equal(no.v.dom.sayInput.value, '/kick Vega');

  const refused = view({ fail: true });
  await refused.say('/kick Vega');
  await press(refused.v.dom.say, 'Kick');
  assert.equal(refused.sent.length, 1);
  assert.equal(refused.v.dom.sayInput.value, '/kick Vega');
  assert.deepEqual(refused.toasts.at(-1), ['no such room', false]);

  const left = view();
  await left.say('/kick Vega');
  left.v.closeSay();
  assert.equal(left.v.dom.say.children.length, 0, 'leaving the box drops its question');
  assert.equal(left.v.dom.sayInput.value, '/kick Vega');

  const moved = view();
  await moved.say('/kick Vega');
  moved.v.hall = null;
  await press(moved.v.dom.say, 'Kick');
  assert.deepEqual(moved.sent, [], 'the room is not open any more: nothing sent');
  assert.match(moved.toasts.at(-1)[0], /lobby is not open any more/);
  assert.equal(moved.v.dom.sayInput.value, '/kick Vega');
});

test('the whisper box sends text to the agent and runs commands, never a command as text', async () => {
  const t = view();
  await t.whisper('hello');
  await t.whisper('//kick me');
  assert.deepEqual(t.whispered, [['whisper', 'hello'], ['whisper', '/kick me']]);
  await t.whisper('/promote Vega');
  assert.deepEqual(t.sent, [{ path: '/rooms/lobby/promote', agent: 'Vega' }]);
  assert.equal(t.v.card, null, 'done: the card closes');
  t.v.card = { name: 'Vega' };
  for (const [typed, why] of [['/Users/notes', /Unknown command/], ['/help', /Commands:/], ['   ', /Type something/]]) {
    await t.whisper(typed);
    assert.match(t.toasts.at(-1)[0], why);
  }
  assert.equal(t.sent.length, 1);
  assert.equal(t.whispered.length, 2);

  const island = view({ hall: null });
  await island.whisper('/kick Vega');
  assert.match(island.toasts.at(-1)[0], /works inside a room/);
  await island.whisper('/lead Vega');
  assert.deepEqual(island.sent, [{ path: '/agents/Vega/role', role: 'lead' }]);
});

const Acting = new Function('actionRequest', 'resultText', 'failureText', 'holdsResult', 'lower', `return class { ${method('runAction')} };`)(
  actionRequest, resultText, failureText, holdsResult, s => String(s ?? '').toLowerCase());

test('a refused whisper stays in the whisper box, a refused menu action goes back to the menu', async () => {
  for (const [id, back] of [['whisper', 'whisper'], ['disconnect', 'menu']]) {
    const card = { key: 'vega', name: 'Vega', view: id === 'whisper' ? 'whisper' : 'menu', draft: 'hello' };
    const v = Object.assign(new Acting(), {
      card, world: { operator: 'Operator', agents: new Map() }, cardRoom: () => null, drawCard() {}, closeCard() {}, toast() {}, announce() {},
      api: async () => { throw new Error('gone'); },
    });
    await v.runAction(id, 'hello');
    assert.deepEqual([card.view, card.draft], [back, 'hello'], id);
  }
});
