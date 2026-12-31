// Run with node --test tests/world_replaybar.mjs. The replay bar says whether the conversation is
// live, and shows what that state needs (world/view.js, hud.js, world.css).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = name => readFileSync(new URL(`../src/dashboard_static/world/${name}`, import.meta.url), 'utf8');
const source = read('view.js');
// view.js imports three.js, so its methods are lifted out of its source.
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))?.[0] ?? '';
const METHODS = ['setScrubAt', 'scrub', 'showPlace', 'keepPlace'];

const element = () => ({
  value: '', textContent: '', title: '', marks: new Set(),
  toggleAttribute(name, on) { if (on) this.marks.add(name); else this.marks.delete(name); },
  focus() { page.activeElement = this; },
});
const page = { activeElement: null };

function view(count = 8) {
  const View = new Function('document', 'clock', 'lower', 'replayPlace', 'performance', `return class { ${METHODS.map(method).join(' ')} };`)(
    page, ts => ts, s => s.toLowerCase(), () => 2, { now: () => 0 });
  const log = Array.from({ length: count }, (_, i) => ({ from: 'Red', body: `m${i}`, ts: `2026-12-30 21:01:0${i}` }));
  const later = [{ classList: { remove: () => later.splice(0, 1) } }];
  const dom = {
    scrub: element(), scrubRange: element(), scrubWhen: element(), scrubPlay: element(),
    scrubLive: element(), scrubSpeed: element(), dialog: { hidden: true }, dLog: { querySelectorAll: () => [...later] },
  };
  page.activeElement = null;
  return Object.assign(new View(), {
    dom, later, scrubAt: null, world: { operator: 'Operator' }, log: () => log, stopPlay() {},
    bubbles: { clear() {}, push: () => ({}) }, drawDialog() {},
  });
}

test('the bar is marked live until a message in the past is shown, and again after', () => {
  const v = view();
  v.setScrubAt(null);
  assert.ok(v.dom.scrub.marks.has('data-live'));
  v.scrub(4);
  assert.ok(!v.dom.scrub.marks.has('data-live'));
  assert.equal(v.dom.scrubWhen.textContent, 'Message 5 of 8 · 21:01:04');
  assert.equal(v.dom.scrubWhen.title, '2026-12-30 21:01:04', 'the full date stays in the tooltip');
  v.scrub(null);
  assert.ok(v.dom.scrub.marks.has('data-live'));
});

test('the last message dragged to is still the past: only null is live', () => {
  const v = view();
  v.scrub(7);
  assert.ok(!v.dom.scrub.marks.has('data-live'));
});

test('an empty room stays live', () => {
  const v = view(0);
  v.scrub(0);
  assert.equal(v.scrubAt, null);
  assert.ok(v.dom.scrub.marks.has('data-live'));
});

test('a focus on a control that going live hides moves to Play, and no other focus moves', () => {
  for (const name of ['scrubLive', 'scrubSpeed']) {
    const v = view();
    v.scrub(2);
    page.activeElement = v.dom[name];
    v.scrub(null);
    assert.equal(page.activeElement, v.dom.scrubPlay, name);
  }
  const v = view();
  v.scrub(2);
  page.activeElement = v.dom.scrubRange;
  v.scrub(null);
  assert.equal(page.activeElement, v.dom.scrubRange);
});

test('going back to live undims the later messages', () => {
  const v = view();
  v.scrub(2);
  v.scrub(null);
  assert.equal(v.later.length, 0);
});

test('a log that moves under the replay keeps the past state', () => {
  const v = view();
  v.scrub(4);
  v.scrubMsg = {};
  v.keepPlace();
  assert.equal(v.scrubAt, 2);
  assert.ok(!v.dom.scrub.marks.has('data-live'));
  assert.match(v.dom.scrubWhen.textContent, /^Message 3 of 8 /);
});

test('the replay place is set in one method, so the mark cannot disagree with it', () => {
  assert.equal(source.match(/this\.scrubAt = /g).length, 2, 'the constructor and setScrubAt');
});

test('Live is said once, there is no visible Replay word, and the slider keeps its name', () => {
  const hud = read('hud.js');
  assert.equal(hud.match(/text: 'Live'/g).length, 1);
  assert.doesNotMatch(hud, /text: 'Replay'/);
  assert.match(hud, /'aria-label': 'Replay the conversation: drag to a message'/);
  assert.match(hud, /el\('span', \{ class: 'w3d-scrub-mark', text: 'Live' \}\)/, 'the mark is not a button');
});

test('the line about a past message comes before the slider, so Play does not move when it shows', () => {
  const hud = read('hud.js');
  const at = name => hud.indexOf(`d.${name} = `);
  assert.ok(at('scrubWhen') < at('scrubSpeed') && at('scrubSpeed') < at('scrubPlay') && at('scrubPlay') < at('scrubRange') && at('scrubRange') < at('scrubLive'));
});

test('the mark chooses what the bar shows', () => {
  const css = read('world.css');
  assert.match(css, /\.w3d-scrub:not\(\[data-live\]\) > \.w3d-scrub-mark,/);
  assert.match(css, /\.w3d-scrub\[data-live\] > :is\(\.w3d-scrub-back, \.w3d-scrub-when, \.w3d-scrub-speed\) \{ display: none; \}/);
});
