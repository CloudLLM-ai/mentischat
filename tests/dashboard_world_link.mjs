// Run with node --test tests/dashboard_world_link.mjs. From a room's chat page into the World:
// the room page's "View in World" link is `#world/ROOM`, the address world.js opens a hall by,
// and a new `#world/ROOM` while the World is already open walks into that room.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];
const worldJs = readFileSync(new URL('../src/dashboard_static/world/world.js', import.meta.url), 'utf8');
const viewJs = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');

function page() {
  const stub = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const context = vm.createContext({
    document: { getElementById: () => stub, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location: { hash: '' }, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  return context;
}

test('the World link names the room, encoded, as world.js reads it', () => {
  const context = page();
  assert.equal(context.worldHref('lobby'), '#world/lobby');
  assert.equal(context.worldHref('ops team/2'), '#world/ops%20team%2F2');
  // world.js takes the room back out of the same address.
  const m = /^#world\/(.+)$/.exec(context.worldHref('ops team/2'));
  assert.equal(decodeURIComponent(m[1]), 'ops team/2');
});

test('the room page offers it beside its other actions', () => {
  assert.match(script, /<a class="btn" href="\$\{esc\(worldHref\(r\.room\)\)\}"[^>]*>View in World<\/a>/);
});

test('an open World follows a new room in the address', () => {
  assert.match(worldJs, /if \(room && room !== shown\) current\.visit\(room\);/);
  assert.match(viewJs, /\n  visit\(room\) \{\n/);
});
