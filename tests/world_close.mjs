// Run with node --test tests/world_close.mjs. Every floating window in the 3D World has a fixed
// top-right X <button aria-label="Close"> (>= 32px touch target, dashboard theme), returns
// keyboard focus to what opened it, and Esc closes the top-most window.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { buildHud } from '../src/dashboard_static/world/hud.js';
import { RoomPanel } from '../src/dashboard_static/world/roompanel.js';
import { TopicPanel } from '../src/dashboard_static/world/topics.js';
import { bindRoleTips, roleOverlayText } from '../src/dashboard_static/world/roleaction.js';

const read = p => readFileSync(new URL(`../src/dashboard_static/world/${p}`, import.meta.url), 'utf8');
const css = read('world.css');
const viewSource = read('view.js');

/** Minimal DOM implementation supporting attributes, classes, children, focus, click, and queries. */
class FakeNode {
  constructor(doc, tag) {
    this.ownerDocument = doc;
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.attrs = {};
    this.dataset = {};
    this.style = {};
    this.listeners = {};
    this.hidden = false;
    this.open = false;
    this.parentNode = null;
    this.isConnected = true;
    this._text = '';
    this.className = '';
    this.title = '';
    this.offsetWidth = 180;
    this.offsetHeight = 48;
  }
  get textContent() {
    if (!this.children.length) return this._text;
    return this.children.map(c => (typeof c === 'string' ? c : c.textContent)).join('');
  }
  set textContent(v) {
    this._text = String(v ?? '');
    this.children = [];
  }
  get firstChild() { return this.children[0] ?? null; }
  get lastChild() { return this.children.at(-1) ?? null; }
  get parentElement() { return this.parentNode; }
  get classList() {
    const self = this;
    return {
      contains: c => self.className.split(/\s+/).includes(c),
      add: (...cs) => { const s = new Set(self.className.split(/\s+/).filter(Boolean)); cs.forEach(c => s.add(c)); self.className = [...s].join(' '); },
      remove: (...cs) => { const s = new Set(self.className.split(/\s+/).filter(Boolean)); cs.forEach(c => s.delete(c)); self.className = [...s].join(' '); },
      toggle: (c, on) => { const has = self.classList.contains(c); const next = on === undefined ? !has : !!on; if (next) self.classList.add(c); else self.classList.remove(c); },
    };
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n == null) continue;
      if (typeof n === 'string') { this.children.push(n); continue; }
      if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
      n.parentNode = this;
      this.children.push(n);
    }
  }
  appendChild(n) { this.append(n); return n; }
  insertBefore(n, ref) {
    if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
    n.parentNode = this;
    const i = this.children.indexOf(ref);
    if (i < 0) this.children.push(n); else this.children.splice(i, 0, n);
    return n;
  }
  before(n) {
    if (this.parentNode) this.parentNode.insertBefore(n, this);
  }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  remove() {
    if (this.parentNode?.children) this.parentNode.children = this.parentNode.children.filter(c => c !== this);
    this.parentNode = null;
    this.isConnected = false;
  }
  setAttribute(k, v) {
    this.attrs[k] = String(v);
    if (k === 'id') this.id = String(v);
    if (k === 'class') this.className = String(v);
    if (k === 'title') this.title = String(v);
    if (k === 'hidden') this.hidden = true;
    if (k.startsWith('data-')) {
      const camel = k.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase());
      this.dataset[camel] = String(v);
    }
  }
  getAttribute(k) { return Object.hasOwn(this.attrs, k) ? this.attrs[k] : null; }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); }
  click() {
    const ev = { target: this, preventDefault() {}, stopPropagation() {} };
    for (const fn of this.listeners.click || []) fn(ev);
  }
  focus() { this.ownerDocument.activeElement = this; }
  contains(node) { for (let n = node; n; n = n.parentNode) if (n === this) return true; return false; }
  getClientRects() {
    for (let n = this; n; n = n.parentNode) if (n.hidden) return [];
    return [{}];
  }
  getBoundingClientRect() { return { left: 100, top: 100, bottom: 124, width: 24, height: 24 }; }
  showModal() { this.open = true; }
  close() { this.open = false; }
  all() {
    return this.children.flatMap(c => (c instanceof FakeNode ? [c, ...c.all()] : []));
  }
  closest(sel) {
    for (let n = this; n; n = n.parentNode) {
      if (sel === '[data-role-tip]' && n.dataset?.roleTip) return n;
      if (sel === 'dialog[open]' && n.tagName === 'DIALOG' && n.open) return n;
      if (sel.startsWith('.') && n.classList?.contains(sel.slice(1))) return n;
    }
    return null;
  }
  matches(sel) { return this.closest(sel) === this; }
  querySelector(sel) { return this.querySelectorAll(sel)[0] ?? null; }
  querySelectorAll(sel) {
    return this.all().filter(n => {
      if (sel === 'button') return n.tagName === 'BUTTON';
      if (sel === 'button[aria-label="Close"]') return n.tagName === 'BUTTON' && n.getAttribute('aria-label') === 'Close';
      if (sel.startsWith('.')) return n.classList.contains(sel.slice(1));
      return false;
    });
  }
}

function fakeDoc() {
  const doc = {
    activeElement: null,
    documentElement: { clientWidth: 1024, clientHeight: 768 },
    listeners: {},
    createElement: tag => new FakeNode(doc, tag),
    createElementNS: (_ns, tag) => new FakeNode(doc, tag),
    addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); },
    getElementById(id) { return this.body.all().find(n => n.id === id) ?? null; },
  };
  doc.body = new FakeNode(doc, 'body');
  return doc;
}

test('every HUD floating window has a real <button aria-label="Close"> at the top-right', t => {
  const doc = fakeDoc();
  globalThis.document = doc;
  t.after(() => { delete globalThis.document; });

  const calls = [];
  const hud = buildHud(doc.body, {
    goTo() {}, follow() {}, controls() {}, back() {}, topics() {}, speak() {},
    dialog: () => calls.push('dialog'),
    sound() {}, music() {},
    help: on => calls.push(['help', on]),
    send() {}, look() {}, scrub() {}, play() {}, speed() {},
    replies: on => calls.push(['replies', on]),
    tips: on => calls.push(['tips', on]),
    closeCard: () => calls.push('card'),
    closeSay: () => calls.push('say'),
    closeTip: () => calls.push('tip'),
  });

  // 1. Agent card has a top-right X close button inside its sticky header
  const cardHead = hud.card.children[0];
  assert.equal(cardHead.className, 'w3d-card-head');
  const cardClose = cardHead.querySelector('button[aria-label="Close"]');
  assert.ok(cardClose, 'agent card header has a real <button aria-label="Close">');
  assert.equal(cardClose.getAttribute('type'), 'button');
  assert.ok(cardClose.classList.contains('w3d-close'));
  cardClose.click();
  assert.ok(calls.includes('card'), 'clicking agent card X invokes closeCard');

  // 2. Conversation / room panel has a real <button aria-label="Close"> in its header
  const dialogClose = hud.dialog.children[0].querySelector('button[aria-label="Close"]');
  assert.ok(dialogClose, 'conversation panel header has <button aria-label="Close">');
  assert.ok(dialogClose.classList.contains('w3d-close'));
  dialogClose.click();
  assert.ok(calls.includes('dialog'));

  // 3. Replies tray has a real <button aria-label="Close"> in its header
  const trayClose = hud.tray.children[0].querySelector('button[aria-label="Close"]');
  assert.ok(trayClose, 'replies tray header has <button aria-label="Close">');
  assert.ok(trayClose.classList.contains('w3d-close'));
  trayClose.click();
  assert.deepEqual(calls.at(-1), ['replies', false]);

  // 4. Help card has a top-right X close button inside its sticky header
  const helpHead = hud.help.children[0];
  assert.equal(helpHead.className, 'w3d-help-head');
  const helpClose = helpHead.querySelector('button[aria-label="Close"]');
  assert.ok(helpClose, 'help card header has <button aria-label="Close">');
  assert.ok(helpClose.classList.contains('w3d-close'));
  helpClose.click();
  assert.deepEqual(calls.at(-1), ['help', false]);

  // 5. Floating Say box has a top-right X close button
  const sayClose = hud.say.querySelector('button[aria-label="Close"]');
  assert.ok(sayClose, 'floating say box has <button aria-label="Close">');
  assert.ok(sayClose.classList.contains('w3d-close'));
  sayClose.click();
  assert.ok(calls.includes('say'));

  // 6. Rotating tip popup has a real <button aria-label="Close">
  const rotipClose = hud.rotip.querySelector('button[aria-label="Close"]');
  assert.ok(rotipClose, 'rotating tip popup has <button aria-label="Close">');
  assert.ok(rotipClose.classList.contains('w3d-close'));
  rotipClose.click();
  assert.deepEqual(calls.at(-1), ['tips', false]);

  // 7. Hover/tap tip popup has a real <button aria-label="Close">
  const tipClose = hud.tip.querySelector('button[aria-label="Close"]');
  assert.ok(tipClose, 'hover tip popup has <button aria-label="Close">');
  assert.ok(tipClose.classList.contains('w3d-close'));
  tipClose.click();
  assert.ok(calls.includes('tip'));
});

test('Hall Manage dialog (RoomPanel) has <button aria-label="Close"> and returns focus to its opener', t => {
  const doc = fakeDoc();
  globalThis.document = doc;
  t.after(() => { delete globalThis.document; });

  const opener = doc.createElement('button');
  doc.body.append(opener);
  opener.focus();

  const panel = new RoomPanel(doc.body, () => new Promise(() => {}));
  const closeBtn = panel.dialog.children[0].querySelector('button[aria-label="Close"]');
  assert.ok(closeBtn, 'RoomPanel header has <button aria-label="Close">');
  assert.ok(closeBtn.classList.contains('w3d-close'));

  panel.open('lobby');
  assert.equal(panel.dialog.open, true);
  closeBtn.focus();
  closeBtn.click();
  assert.equal(panel.dialog.open, false);
  assert.equal(doc.activeElement, opener, 'focus returns to what opened Hall Manage');
});

test('Topic board (TopicPanel) has <button aria-label="Close"> and returns focus to its opener', t => {
  const doc = fakeDoc();
  globalThis.document = doc;
  t.after(() => { delete globalThis.document; });

  const root = doc.createElement('div');
  const toast = doc.createElement('div');
  const opener = doc.createElement('button');
  root.append(opener, toast);
  doc.body.append(root);
  opener.focus();

  const panel = new TopicPanel(toast, { home: root, onToggle() {} });
  assert.equal(panel.closer.tagName, 'BUTTON');
  assert.equal(panel.closer.getAttribute('aria-label'), 'Close');
  assert.ok(panel.closer.classList.contains('w3d-close'));

  panel.open([]);
  assert.equal(panel.isOpen, true);
  assert.equal(doc.activeElement, panel.closer);
  panel.closer.click();
  assert.equal(panel.isOpen, false);
  assert.equal(doc.activeElement, opener);
});

test('Role badge popup (#role-tip) has <button aria-label="Close">, keeps clean textContent, and returns focus to badge', t => {
  const doc = fakeDoc();
  globalThis.document = doc;
  t.after(() => { delete globalThis.document; });

  const tip = doc.createElement('div');
  tip.setAttribute('id', 'role-tip');
  tip.setAttribute('class', 'role-tip w3d-role-tip');
  tip.setAttribute('role', 'tooltip');
  tip.hidden = true;
  doc.body.append(tip);

  const badge = doc.createElement('span');
  badge.setAttribute('data-role-tip', roleOverlayText('lead'));
  badge.setAttribute('tabindex', '0');
  doc.body.append(badge);

  bindRoleTips(doc, tip);
  badge.focus();
  for (const fn of doc.listeners.focusin || []) fn({ target: badge });

  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, roleOverlayText('lead'), 'close icon does not pollute tip textContent');
  const closeBtn = tip.querySelector('button[aria-label="Close"]');
  assert.ok(closeBtn, '#role-tip contains a real <button aria-label="Close">');
  assert.ok(closeBtn.classList.contains('w3d-close'));

  closeBtn.focus();
  closeBtn.click();
  assert.equal(tip.hidden, true);
  assert.equal(doc.activeElement, badge, 'focus returns to the role badge that opened the popup');
});

test('CSS enforces >= 32px touch target, dashboard theme, and sticky headers while scrolling', () => {
  const closeRule = css.match(/\.w3d-close\s*\{[^}]*\}/)?.[0] || '';
  assert.match(closeRule, /min-width:\s*32px/);
  assert.match(closeRule, /min-height:\s*32px/);

  // Rotating tip close button must not shrink below 32px
  const rotipRule = css.match(/\.w3d-rotip-hide\s*\{[^}]*\}/)?.[0] || '';
  assert.doesNotMatch(rotipRule, /min-(?:width|height):\s*(?:[0-9]|1[0-9]|2[0-9]|3[01])px/, 'rotip close button >= 32px');

  // Sticky top headers so X stays visible while scrolling
  assert.match(css, /\.w3d-card-head\s*\{[^}]*position:\s*sticky[^}]*top:\s*0/);
  assert.match(css, /\.w3d-help-head\s*\{[^}]*position:\s*sticky[^}]*top:\s*0/);
  assert.match(css, /\.w3d-room header\s*\{[^}]*position:\s*sticky[^}]*top:\s*0/);

  // Role tip allows clicking its close button
  assert.match(css, /\.w3d-role-tip\s*\{[^}]*pointer-events:\s*auto/);
});

test('Esc closes the top-most floating window one at a time and returns focus to each opener', () => {
  const method = name => {
    const m = viewSource.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`));
    assert.ok(m, `expected method ${name}() in view.js`);
    return m[0];
  };
  const doc = fakeDoc();
  const View = new Function(
    'document', 'HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement',
    `return class { ${['key', 'returnFocus', 'pushOverlayHistory', 'popOverlayHistory', 'unwindOverlayHistory', 'openCard', 'closeCard', 'cardBack', 'cardKey', 'toggleHelp', 'toggleTray', 'openSay', 'closeSay', 'closeDialog'].map(method).join('\n')} };`
  )(doc, class {}, class {}, class {});

  const root = doc.createElement('div');
  const cardBtn = doc.createElement('button');
  const helpBtn = doc.createElement('button');
  const trayBtn = doc.createElement('button');
  const cardEl = doc.createElement('section'); cardEl.hidden = true;
  const helpEl = doc.createElement('section'); helpEl.hidden = true;
  const helpCloseTop = doc.createElement('button'); helpEl.append(helpCloseTop);
  const trayEl = doc.createElement('section'); trayEl.hidden = true;
  const trayList = doc.createElement('ol'); const trayRead = doc.createElement('div'); trayRead.hidden = true; trayEl.append(trayList, trayRead);
  const dialogEl = doc.createElement('section'); dialogEl.hidden = false;
  const logBtn = doc.createElement('button'); logBtn.hidden = true;
  const sayEl = doc.createElement('form'); sayEl.hidden = true;
  const sayInput = doc.createElement('input');
  const tipEl = doc.createElement('div'); tipEl.hidden = true;
  root.append(cardBtn, helpBtn, trayBtn, cardEl, helpEl, trayEl, dialogEl, logBtn, sayEl, tipEl);
  doc.body.append(root);

  let leftRoom = 0;
  const view = Object.assign(new View(), {
    mode: 'hall',
    hall: 'lobby',
    world: { agents: new Map([['vega', { key: 'vega', name: 'Vega' }]]), rooms: new Map([['lobby', { key: 'lobby', name: 'lobby', title: 'lobby' }]]) },
    card: null,
    trayOpen: false,
    trayReading: null,
    followed: null,
    toastHeld: false,
    overlayStack: [],
    topicPanel: { isOpen: false, close() { this.isOpen = false; } },
    palette: { close() {} },
    dom: {
      root, card: cardEl, help: helpEl, helpCloseTop, helpClose: helpCloseTop, tray: trayEl, trayList, trayRead,
      repliesBtn: trayBtn, dialog: dialogEl, log: logBtn, say: sayEl, sayInput, tip: tipEl,
    },
    drawCard() {},
    drawTray() {},
    dropAsk() {},
    labelSay() {},
    frameHall() {},
    markFree() {},
    agentInfo: async () => null,
    leaveRoom() { leftRoom++; },
  });

  // Open Agent Card (from cardBtn), then open Help on top of it (from helpBtn):
  cardBtn.focus();
  view.openCard('vega');
  assert.ok(view.card);

  helpBtn.focus();
  view.toggleHelp(true);
  assert.equal(helpEl.hidden, false);

  const pressEsc = () => view.key({ key: 'Escape', target: doc.activeElement || root, preventDefault() {}, stopPropagation() {} });

  // First Esc closes Help (top window), NOT the card underneath, and returns focus to helpBtn.
  pressEsc();
  assert.equal(helpEl.hidden, true, 'Esc closes Help first');
  assert.ok(view.card, 'Agent card stays open underneath');
  assert.equal(doc.activeElement, helpBtn, 'focus returns to helpBtn');

  // Second Esc closes Agent Card and returns focus to cardBtn.
  pressEsc();
  assert.equal(view.card, null, 'second Esc closes Agent Card');
  assert.equal(cardEl.hidden, true);
  assert.equal(doc.activeElement, cardBtn, 'focus returns to cardBtn');

  // Third Esc closes the Conversation dialog.
  pressEsc();
  assert.equal(dialogEl.hidden, true, 'third Esc closes Conversation');
  assert.equal(leftRoom, 0);

  // Fourth Esc leaves the hall.
  pressEsc();
  assert.equal(leftRoom, 1, 'fourth Esc leaves the hall');
});

test('focus returns to the opener for Replies tray, floating Say box, and Conversation panel', () => {
  const method = name => {
    const m = viewSource.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`));
    assert.ok(m, `expected method ${name}() in view.js`);
    return m[0];
  };
  const doc = fakeDoc();
  const View = new Function(
    'document',
    `return class { ${['returnFocus', 'pushOverlayHistory', 'popOverlayHistory', 'unwindOverlayHistory', 'toggleTray', 'openSay', 'closeSay', 'openDialog', 'closeDialog'].map(method).join('\n')} };`
  )(doc);

  const root = doc.createElement('div');
  const repliesBtn = doc.createElement('button');
  const speakBtn = doc.createElement('button');
  const logBtn = doc.createElement('button');
  const tray = doc.createElement('section'); tray.hidden = true;
  const trayList = doc.createElement('ol');
  const trayRead = doc.createElement('div'); trayRead.hidden = true;
  tray.append(trayList, trayRead);
  const say = doc.createElement('form'); say.hidden = true;
  const sayInput = doc.createElement('input');
  const dialog = doc.createElement('section'); dialog.hidden = true;
  root.append(repliesBtn, speakBtn, logBtn, tray, say, dialog);
  doc.body.append(root);

  const view = Object.assign(new View(), {
    mode: 'island',
    hall: null,
    world: { rooms: new Map([['lobby', { key: 'lobby', name: 'lobby', title: 'lobby' }]]) },
    trayOpen: false,
    trayReading: null,
    overlayStack: [],
    topicPanel: { isOpen: false, close() {} },
    palette: { close() {} },
    dom: { root, repliesBtn, tray, trayList, trayRead, say, sayInput, dialog, log: logBtn },
    drawTray() {},
    drawDialog() {},
    dropAsk() {},
    labelSay() {},
    frameHall() {},
    markFree() {},
    log: () => [{ id: 1 }],
  });

  // Replies tray returns focus to repliesBtn
  repliesBtn.focus();
  view.toggleTray(true);
  view.toggleTray(false);
  assert.equal(doc.activeElement, repliesBtn, 'closing Replies tray returns focus to Replies button');

  // Floating Say box on island returns focus to speakBtn
  speakBtn.focus();
  view.openSay();
  assert.equal(say.hidden, false);
  view.closeSay();
  assert.equal(say.hidden, true);
  assert.equal(doc.activeElement, speakBtn, 'closing floating Say box returns focus to Speak button');

  // Conversation panel opened via Open chat button returns focus to Open chat button
  view.mode = 'hall';
  view.hall = 'lobby';
  logBtn.hidden = false;
  logBtn.focus();
  view.openDialog();
  assert.equal(dialog.hidden, false);
  assert.equal(logBtn.hidden, true);
  view.closeDialog();
  assert.equal(dialog.hidden, true);
  assert.equal(logBtn.hidden, false);
  assert.equal(doc.activeElement, logBtn, 'closing Conversation returns focus to Open chat button');
});

test('opening an agent card keeps the focus in the card, never passing through the World root', () => {
  const method = name => {
    const m = viewSource.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`));
    assert.ok(m, `expected method ${name}() in view.js`);
    return m[0];
  };
  const doc = fakeDoc();
  const View = new Function(
    'document',
    `return class { ${['returnFocus', 'pushOverlayHistory', 'popOverlayHistory', 'unwindOverlayHistory', 'openCard', 'closeCard', 'openSay', 'closeSay'].map(method).join('\n')} };`
  )(doc);

  const root = doc.createElement('div');
  let rootFocused = 0;
  root.focus = function () { rootFocused++; doc.activeElement = this; };
  const agentBtn = doc.createElement('button');
  const speakBtn = doc.createElement('button');
  const cardEl = doc.createElement('section'); cardEl.hidden = true;
  const cardClose = doc.createElement('button'); cardClose.setAttribute('aria-label', 'Close');
  const cardBody = doc.createElement('div');
  cardEl.append(cardClose, cardBody);
  const say = doc.createElement('form'); say.hidden = true;
  const sayInput = doc.createElement('input');
  const tip = doc.createElement('div');
  root.append(agentBtn, speakBtn, cardEl, say, sayInput, tip);
  doc.body.append(root);

  for (const mode of ['island', 'hall']) {
    const view = Object.assign(new View(), {
      mode,
      hall: mode === 'hall' ? 'lobby' : null,
      world: { agents: new Map([['vega', { key: 'vega', name: 'Vega' }]]), rooms: new Map([['lobby', { key: 'lobby', name: 'lobby', title: 'lobby' }]]) },
      card: null,
      overlayStack: [],
      topicPanel: { isOpen: false, close() {} },
      palette: { close() {} },
      dom: { root, card: cardEl, cardClose, cardBody, say, sayInput, tip, dialog: doc.createElement('section') },
      drawCard() {},
      dropAsk() {},
      labelSay() {},
      agentInfo: async () => null,
    });
    rootFocused = 0;
    agentBtn.focus();
    view.openCard('vega');
    assert.equal(rootFocused, 0, `${mode}: the World root never takes the focus on the way`);
    assert.ok(cardEl.contains(doc.activeElement), `${mode}: the focus is in the card`);
    view.closeCard();
    assert.equal(doc.activeElement, agentBtn, `${mode}: closing gives the focus back to the opener`);
  }

  // With the floating text box open on the island, the card still takes the focus.
  const view = Object.assign(new View(), {
    mode: 'island', hall: null,
    world: { agents: new Map([['vega', { key: 'vega', name: 'Vega' }]]), rooms: new Map() },
    card: null, overlayStack: [],
    topicPanel: { isOpen: false, close() {} }, palette: { close() {} },
    dom: { root, card: cardEl, cardClose, cardBody, say, sayInput, tip, dialog: doc.createElement('section') },
    drawCard() {}, dropAsk() {}, labelSay() {}, agentInfo: async () => null,
  });
  speakBtn.focus();
  view.openSay();
  assert.equal(say.hidden, false);
  rootFocused = 0;
  view.openCard('vega');
  assert.equal(say.hidden, true, 'the text box closes');
  assert.equal(rootFocused, 0);
  assert.ok(cardEl.contains(doc.activeElement), 'the focus is in the card');
});
