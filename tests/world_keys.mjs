// Run with node --test tests/world_keys.mjs. Enter and Space on the World's own controls (view.js
// key, controls.js worldKeys): a focused button, link or summary takes them, a mouse or touch click
// hands the keys back, and a held Enter presses once.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { worldKeys } from '../src/dashboard_static/world/controls.js';

const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const key = viewSource.match(/\n  key\(e\) \{[\s\S]*?\n  \}\n/)[0];
class Input {}
const View = new Function('HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement',
  `return class { ${key} };`)(Input, class {}, class {});

function press(over) {
  const done = [];
  const view = Object.assign(new View(), {
    mode: 'island', focus: 0, plots: [{ key: 'lab' }], held: new Set(), followed: null,
    world: { agents: new Map() }, trayOpen: false, card: null,
    openSay: () => done.push('say'), enterRoom: () => done.push('enter'),
    dom: { dialog: { hidden: true, contains: () => false }, tray: { contains: () => false } },
  });
  const e = { target: {}, prevented: false, preventDefault() { this.prevented = true; }, ...over };
  view.key(e);
  return { done, prevented: e.prevented };
}

test('Enter speaks and Space enters on the World itself', () => {
  assert.deepEqual(press({ key: 'Enter' }).done, ['say']);
  assert.deepEqual(press({ key: ' ' }).done, ['enter']);
});

test('a held Enter or Space does not reach the World again', () => {
  for (const k of ['Enter', ' ']) {
    assert.deepEqual(press({ key: k, repeat: true }), { done: [], prevented: true }, `held "${k}"`);
  }
});

// Elements with the few things the rule asks of them: `is` lists the selectors an element answers.
function page() {
  const doc = { activeElement: null, body: null };
  const el = (is = [], parent = null) => ({
    is, parent, ownerDocument: doc, isConnected: true, field: null,
    closest(selector) {
      const wanted = selector.split(', ');
      for (let n = this; n; n = n.parent) if (n.is.some(x => wanted.includes(x))) return n;
      return null;
    },
    querySelector() { return this.field; },
    focus() { doc.activeElement = this; },
  });
  doc.body = el();
  const root = el(), listeners = [];
  const keys = [];
  root.addEventListener = (type, fn, opts) => listeners.push({ type, fn, capture: !!opts?.capture });
  const dialog = el(['.w3d-dialog'], root), live = el(['button'], dialog), play = el(['button'], dialog);
  worldKeys(root, { signal: new AbortController().signal, moves: [live, play], onKey: e => keys.push(e.key) });
  const fire = (type, props) => {
    const e = { prevented: false, preventDefault() { this.prevented = true; }, ...props };
    for (const l of listeners) if (l.type === type) l.fn(e);
    return e;
  };
  // A click on `b`, which had the focus, after whose own handler the focus is on `after`.
  const click = (b, { after = b, detail = 1 } = {}) => {
    doc.activeElement = after;
    fire('click', { target: b, detail });
    return doc.activeElement;
  };
  return { doc, el, root, dialog, live, play, listeners, keys, fire, click };
}

test('a focused control takes Enter and Space itself, and the World does not hear them', () => {
  const { el, root, dialog, keys, fire } = page();
  for (const is of ['button', 'a[href]', 'summary']) {
    const target = el([is], dialog);
    for (const key of ['Enter', ' ']) assert.equal(fire('keydown', { key, target }).prevented, false);
    assert.deepEqual(keys, [], `${is} keeps Enter and Space`);
  }
  fire('keydown', { key: 't', target: el(['button'], root) });
  fire('keydown', { key: 'Enter', target: root });
  fire('keydown', { key: ' ', target: el([], root) });
  assert.deepEqual(keys, ['t', 'Enter', ' '], 'the rest reaches the World');
});

test('a mouse or touch click hands the keys back, to the conversation from a control in it', () => {
  const { el, root, dialog, play, click } = page();
  const bar = el(['button'], root), link = el(['a[href]'], root), more = el(['summary'], root);
  for (const b of [bar, link, more]) assert.equal(click(b), root);
  assert.equal(click(play), dialog, 'the arrows still scroll the conversation');
});

test('the keyboard keeps its place, and a focus that a handler moved stays where it went', () => {
  const { el, root, click } = page();
  const bar = el(['button'], root), panel = el(['button'], root);
  assert.equal(click(bar, { detail: 0 }), bar);
  assert.equal(click(bar, { after: panel }), panel);
  const canvas = el([], root);
  assert.equal(click(canvas), canvas, 'what is not a control is left alone');
});

test('a control that a redraw replaces does not leave the focus on the page', () => {
  const { doc, el, root, click } = page();
  const card = el(['button'], root);
  assert.equal(click(card, { after: doc.body }), root);
});

test('a control that its own keyboard press removes hands the keys back too', () => {
  const { doc, el, root, click } = page();
  // Kick in the question under the message box: its handler takes the question away.
  const kick = el(['button'], root);
  assert.equal(click(kick, { after: doc.body, detail: 0 }), root);
  const modal = el(['dialog'], root);
  assert.equal(click(el(['button'], modal), { after: doc.body, detail: 0 }), doc.body, 'the room controls keep their own');
});

test('Back to live by mouse hands the keys back although its focus moved to Play', () => {
  const { dialog, live, play, click } = page();
  assert.equal(click(live, { after: play }), dialog);
  assert.equal(click(live, { after: play, detail: 0 }), play, 'the keyboard lands on Play');
});

test('Send hands the keys to its text box, and the room controls keep their own', () => {
  const { el, root, click } = page();
  const form = el(['form'], root), box = el([], form), send = el(['button'], form);
  form.field = box;
  assert.equal(click(send), box);
  const modal = el(['dialog'], root), kick = el(['button'], modal);
  assert.equal(click(kick), kick);
});

test('a held Enter presses once, in the panels too', () => {
  const { root, listeners, fire } = page();
  assert.ok(listeners.find(l => l.type === 'keydown' && l.capture), 'before a panel stops the key');
  assert.equal(fire('keydown', { key: 'Enter', repeat: true, target: root }).prevented, true);
  assert.equal(fire('keydown', { key: 'Enter', repeat: false, target: root }).prevented, false);
  assert.equal(fire('keydown', { key: ' ', repeat: true, target: root }).prevented, false, 'Space presses on release');
});

test('the bar moves its controls without dropping their focus', () => {
  const fitBar = viewSource.match(/\n  fitBar\(\) \{[\s\S]*?\n  \}\n/)[0];
  const Bar = new Function(`return class { ${fitBar} };`)();
  const doc = { activeElement: null };
  const node = () => ({ shown: true, contains(n) { return n === this; }, focus() { doc.activeElement = this; }, getClientRects() { return this.shown ? [{}] : []; } });
  const picks = node(), topics = node();
  let room = true;
  // As in the browser, re-inserting the focused control leaves the focus on the page.
  const move = (...nodes) => { if (nodes.includes(doc.activeElement)) doc.activeElement = null; };
  const root = Object.assign(node(), { ownerDocument: doc, clientWidth: 800, classList: { add() {}, remove() {} } });
  const view = Object.assign(new Bar(), { dom: {
    root, picks, topics, menu: { prepend: (...nodes) => { move(...nodes); nodes.forEach(n => { n.shown = false; }); } },
    bar: { insertBefore: n => move(n), get scrollWidth() { return room ? 0 : 2; }, clientWidth: 1 }, controls: { hidden: false },
    place: { textContent: 'lab', scrollWidth: 0, clientWidth: 0 }, mode: { textContent: '' }, counts: { textContent: '1' }, back: { hidden: false },
  } });
  doc.activeElement = picks;
  view.fitBar();
  assert.equal(doc.activeElement, picks, 'it keeps it');
  room = false;
  view.dom.counts.textContent = '2';
  view.fitBar();
  assert.equal(doc.activeElement, root, 'behind the closed menu, the World has the keys');
});
