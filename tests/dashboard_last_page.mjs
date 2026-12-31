// Run with node --test tests/dashboard_last_page.mjs. The dashboard remembers the page it was on
// (a view, and the room, agent or hall it showed) and opens there again when it is opened with no
// page in the address: after the PIN, after the browser was closed, or after a session lapsed. A
// link that names a page still goes to that page.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

/** The dashboard's script in a page at `hash` (with `saved` in this browser's storage). */
function page(hash = '', saved = {}) {
  const app = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, scrollTop: 0, scrollHeight: 0, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const store = new Map(Object.entries(saved));
  const localStorage = { getItem: k => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)), removeItem: k => store.delete(k) };
  const origin = 'http://127.0.0.1:9480';
  const location = { hash, pathname: '/dashboard', search: '', get href() { return origin + this.pathname + this.search + this.hash; } };
  const history = {
    replaceState(_s, _t, url) {
      const u = new URL(String(url), origin);
      location.pathname = u.pathname; location.search = u.search; location.hash = u.hash;
    },
  };
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location, history, localStorage, URL,
    setInterval() {}, setTimeout() {}, clearTimeout() {}, CSS: { escape: s => String(s) },
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  return { store, location, run: code => vm.runInContext(code, context) };
}

test('the page is remembered as its view and room, agent or hall, never a message or an unknown view', () => {
  const { run } = page();
  assert.equal(run("pageToRemember('#rooms/release')"), 'rooms/release');
  assert.equal(run("pageToRemember('#rooms/release/42')"), 'rooms/release', 'not the highlighted message');
  assert.equal(run("pageToRemember('#rooms/Team%20A')"), 'rooms/Team%20A');
  assert.equal(run("pageToRemember('#world/ops')"), 'world/ops');
  assert.equal(run("pageToRemember('#stats')"), 'stats');
  assert.equal(run("pageToRemember('#unread/Instinct')"), 'unread/Instinct');
  assert.equal(run("pageToRemember('#nowhere')"), null);
  assert.equal(run("pageToRemember('')"), null);
  assert.equal(run("pageToRemember('#rooms/%E0%A4%A')"), null, 'an address that does not decode is not kept');
});

test('every page the dashboard shows is saved in this browser', () => {
  const { location, store, run } = page('#rooms/release');
  run('route()');
  assert.equal(store.get('mentis-last-page'), 'rooms/release');
  location.hash = '#world/ops';
  run('route()');
  assert.equal(store.get('mentis-last-page'), 'world/ops');
  location.hash = '#nowhere';
  run('route()');
  assert.equal(store.get('mentis-last-page'), 'world/ops', 'an unknown address leaves it alone');
});

test('opened with no page in the address, the dashboard goes back to the room it was in', () => {
  const { location } = page('', { 'mentis-last-page': 'rooms/release' });
  assert.equal(location.hash, '#rooms/release');
  const hall = page('', { 'mentis-last-page': 'world/ops' });
  assert.equal(hall.location.hash, '#world/ops');
});

test('a link that names a page wins, and nothing saved or something broken opens the Overview', () => {
  assert.equal(page('#stats', { 'mentis-last-page': 'rooms/release' }).location.hash, '#stats');
  assert.equal(page('').location.hash, '');
  assert.equal(page('', { 'mentis-last-page': 'javascript:alert(1)' }).location.hash, '');
  assert.equal(page('', { 'mentis-last-page': 'nowhere/x' }).location.hash, '');
});

test('the sign-in notice keeps the restored page', () => {
  const { location } = page('', { 'mentis-last-page': 'rooms/release' });
  assert.equal(location.pathname, '/dashboard');
  assert.equal(location.hash, '#rooms/release');
});
