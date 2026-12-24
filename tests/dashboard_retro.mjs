// Run with node --test tests/dashboard_retro.mjs. The display switches (CRT,
// Motion) and the menu keys of src/dashboard_static/ui/retro.js, run against a
// small fake document: no browser, no daemon.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const source = readFileSync(new URL('../src/dashboard_static/ui/retro.js', import.meta.url), 'utf8');

class Element {
  constructor(tag, classes = [], attrs = {}) {
    this.tagName = tag.toUpperCase();
    this.classes = new Set(classes);
    this.attrs = { ...attrs };
    this.dataset = {};
    this.children = [];
    this.parentElement = null;
    this.listeners = {};
    this.clicks = 0;
  }
  append(...kids) { for (const k of kids) { k.parentElement = this; this.children.push(k); } return this; }
  setAttribute(name, value) { this.attrs[name] = String(value); }
  getAttribute(name) { return this.attrs[name] ?? null; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  click() { this.clicks++; for (const fn of this.listeners.click || []) fn({}); }
  focus() { this.doc.activeElement = this; }
  // Only the selectors retro.js uses.
  matches(selector) {
    return selector.split(',').map(s => s.trim()).some(s => {
      if (s === '.nav-links a') return this.tagName === 'A' && this.parentElement?.classes.has('nav-links');
      if (s === 'tr.clickable') return this.tagName === 'TR' && this.classes.has('clickable');
      if (s === '.log-list li[tabindex]') return this.tagName === 'LI' && 'tabindex' in this.attrs && this.parentElement?.classes.has('log-list');
      return false;
    });
  }
}

function page({ stored = {}, reduced = false, storageThrows = false, readyState = 'complete' } = {}) {
  const store = new Map(Object.entries(stored));
  const doc = {
    documentElement: { dataset: {} },
    readyState,
    activeElement: null,
    listeners: {},
    buttons: [],
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); },
    querySelectorAll(selector) { assert.equal(selector, '[data-display]'); return this.buttons; },
  };
  const el = (...args) => { const e = new Element(...args); e.doc = doc; return e; };
  const localStorage = {
    getItem(k) { if (storageThrows) throw new Error('denied'); return store.has(k) ? store.get(k) : null; },
    setItem(k, v) { if (storageThrows) throw new Error('denied'); store.set(k, String(v)); },
  };
  const context = vm.createContext({
    document: doc, localStorage,
    matchMedia: q => ({ matches: reduced && q === '(prefers-reduced-motion: reduce)' }),
  });
  const run = () => vm.runInContext(source, context);
  const key = (k, extra = {}) => {
    let prevented = false;
    const event = { key: k, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, ...extra, preventDefault() { prevented = true; } };
    for (const fn of doc.listeners.keydown || []) fn(event);
    return prevented;
  };
  return { doc, store, el, run, key, root: doc.documentElement };
}

test('CRT on and Motion on with nothing stored', () => {
  const p = page();
  p.run();
  assert.equal(p.root.dataset.crt, 'on');
  assert.equal(p.root.dataset.motion, 'on');
});

test('stored choices win, under the keys mentisdb.com uses', () => {
  const p = page({ stored: { 'mentis-crt': 'off', 'mentis-motion': 'off' } });
  p.run();
  assert.equal(p.root.dataset.crt, 'off');
  assert.equal(p.root.dataset.motion, 'off');
});

test('reduced motion turns Motion off unless the user chose', () => {
  const p = page({ reduced: true });
  p.run();
  assert.equal(p.root.dataset.motion, 'off');
  assert.equal(p.root.dataset.crt, 'on', 'the CRT is not motion');
  const chosen = page({ reduced: true, stored: { 'mentis-motion': 'on' } });
  chosen.run();
  assert.equal(chosen.root.dataset.motion, 'on');
});

test('a stored value that is not on or off is ignored', () => {
  const p = page({ stored: { 'mentis-crt': '"><script>', 'mentis-motion': 'maybe' } });
  p.run();
  assert.equal(p.root.dataset.crt, 'on');
  assert.equal(p.root.dataset.motion, 'on');
});

test('storage that throws (private mode, blocked) leaves the defaults and the switches working', () => {
  const p = page({ storageThrows: true });
  const crt = p.el('button'); crt.dataset.display = 'crt';
  p.doc.buttons = [crt];
  p.run();
  assert.equal(p.root.dataset.crt, 'on');
  crt.click();
  assert.equal(p.root.dataset.crt, 'off');
  assert.equal(crt.getAttribute('aria-pressed'), 'false');
});

test('a switch flips, shows its state and is remembered', () => {
  const p = page();
  const crt = p.el('button'); crt.dataset.display = 'crt';
  const motion = p.el('button'); motion.dataset.display = 'motion';
  const odd = p.el('button'); odd.dataset.display = 'colour';
  p.doc.buttons = [crt, motion, odd];
  p.run();
  assert.equal(crt.getAttribute('aria-pressed'), 'true');
  assert.equal(motion.getAttribute('aria-pressed'), 'true');
  assert.equal(odd.getAttribute('aria-pressed'), null, 'an unknown switch is left alone');
  crt.click();
  assert.equal(p.root.dataset.crt, 'off');
  assert.equal(crt.getAttribute('aria-pressed'), 'false');
  assert.equal(p.store.get('mentis-crt'), 'off');
  crt.click();
  assert.equal(p.store.get('mentis-crt'), 'on');
  motion.click();
  assert.equal(p.store.get('mentis-motion'), 'off');
  assert.equal(p.root.dataset.motion, 'off');
  // The next page reads it back.
  const next = page({ stored: Object.fromEntries(p.store) });
  next.run();
  assert.equal(next.root.dataset.motion, 'off');
});

test('while the page loads, the switches are wired on DOMContentLoaded', () => {
  const p = page({ readyState: 'loading' });
  const crt = p.el('button'); crt.dataset.display = 'crt';
  p.doc.buttons = [crt];
  p.run();
  assert.equal(crt.getAttribute('aria-pressed'), null);
  for (const fn of p.doc.listeners.DOMContentLoaded) fn();
  assert.equal(crt.getAttribute('aria-pressed'), 'true');
});

test('arrow keys move through a list and wrap; Home and End jump', () => {
  const p = page();
  p.run();
  const tbody = p.el('tbody');
  const rows = [0, 1, 2].map(() => p.el('tr', ['clickable'], { tabindex: '0' }));
  const header = p.el('tr');
  tbody.append(header, ...rows);
  rows[0].focus();
  assert.ok(p.key('ArrowDown'));
  assert.equal(p.doc.activeElement, rows[1]);
  p.key('ArrowDown'); p.key('ArrowDown');
  assert.equal(p.doc.activeElement, rows[0], 'wraps past the end, skipping rows that open nothing');
  p.key('ArrowUp');
  assert.equal(p.doc.activeElement, rows[2], 'wraps before the start');
  p.key('Home');
  assert.equal(p.doc.activeElement, rows[0]);
  p.key('End');
  assert.equal(p.doc.activeElement, rows[2]);
});

test('Enter opens a row, but a link keeps its own Enter', () => {
  const p = page();
  p.run();
  const tbody = p.el('tbody');
  const row = p.el('tr', ['clickable'], { tabindex: '0' });
  tbody.append(row);
  row.focus();
  assert.ok(p.key('Enter'));
  assert.equal(row.clicks, 1);
  const menu = p.el('div', ['nav-links']);
  const links = [p.el('a'), p.el('a')];
  menu.append(...links);
  links[0].focus();
  assert.equal(p.key('Enter'), false);
  assert.equal(links[0].clicks, 0);
  p.key('ArrowDown');
  assert.equal(p.doc.activeElement, links[1]);
});

test('keys are left alone outside lists and with modifiers', () => {
  const p = page();
  p.run();
  const field = p.el('textarea');
  field.focus();
  assert.equal(p.key('ArrowDown'), false);
  assert.equal(p.key('Enter'), false);
  const tbody = p.el('tbody');
  const rows = [p.el('tr', ['clickable']), p.el('tr', ['clickable'])];
  tbody.append(...rows);
  rows[0].focus();
  assert.equal(p.key('ArrowDown', { shiftKey: true }), false);
  assert.equal(p.key('Enter', { ctrlKey: true }), false);
  assert.equal(rows[0].clicks, 0);
  assert.equal(p.key('x'), false);
  assert.equal(p.doc.activeElement, rows[0]);
});

test('log lines are a list too', () => {
  const p = page();
  p.run();
  const ul = p.el('ul', ['log-list']);
  const lines = [p.el('li', [], { tabindex: '0' }), p.el('li', [], { tabindex: '0' }), p.el('li', ['empty'])];
  ul.append(...lines);
  lines[1].focus();
  p.key('ArrowDown');
  assert.equal(p.doc.activeElement, lines[0], 'a line without tabindex is not a stop');
  p.key('Enter');
  assert.equal(lines[0].clicks, 1);
});
