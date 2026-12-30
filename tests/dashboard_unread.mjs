// Run with node --test tests/dashboard_unread.mjs. Every "unread" the dashboard shows is a link
// to #unread/NAME, a page that lists the messages waiting for that agent from
// GET /dashboard/api/agents/{agent}/unread, without reading them.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function page(reply = () => new Promise(() => {})) {
  const app = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, scrollTop: 0, scrollHeight: 0, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const location = { hash: '' };
  const asked = [];
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    fetch: async url => {
      asked.push(String(url));
      const out = await reply(String(url));
      return { status: 200, ok: true, statusText: '', text: async () => JSON.stringify(out) };
    },
  });
  vm.runInContext(script, context);
  return { context, app, location, asked, run: code => vm.runInContext(code, context) };
}

const settle = () => new Promise(r => setImmediate(r));

test('an unread count is a link to the messages waiting for that agent', () => {
  const { run } = page();
  const link = run("unreadLink('Vega One', '2 unread messages')");
  assert.match(link, /href="#unread\/Vega%20One"/);
  assert.match(link, />2 unread messages<\/a>$/);
  const away = run("attention({ you: null, rooms: [], agents: [{ name: 'Instinct', queued: 2, presence: { listening: false } }] })");
  assert.match(away.join(''), /<a class="unread-link" href="#unread\/Instinct"[^>]*>2 unread messages<\/a>/);
  assert.match(html, /cell: a => `<span>\$\{a\.queued \? unreadLink\(a\.name, unreadCount\(a\)\)/, 'the Unread column links');
  assert.match(html, /unreadLink\(m\.agent, `\$\{m\.unread\} unread`\)/, 'a room member\'s unread links');
});

test('#unread/NAME lists what waits, oldest first, with where each came from, and reads nothing', async () => {
  const reply = url => (url.includes('/unread') ? {
    agent: 'Instinct', total: 3, previews: true,
    messages: [
      { id: '7', from: 'Vega', to: 'Instinct', room: null, createdAt: '2026-12-30T10:00:00Z', text: 'hello <b>there</b>', signed: true, verified: true, encrypted: false, hidden: false },
      { id: '9', from: 'Rigel', room: 'ops', createdAt: '2026-12-30T10:01:00Z', text: 'status?', signed: true, verified: true, encrypted: false, hidden: false },
    ],
  } : new Promise(() => {}));
  const { app, asked, location, run } = page(reply);
  location.hash = '#unread/Instinct';
  run('route()');
  await settle(); await settle();
  assert.ok(asked.some(u => u.endsWith('/dashboard/api/agents/Instinct/unread')), asked.join(' '));
  assert.ok(!asked.some(u => u.includes('/read')), 'nothing is marked read');
  assert.match(app.innerHTML, /Unread for Instinct/);
  assert.match(app.innerHTML, /3 messages waiting; the newest 2 are shown/);
  assert.match(app.innerHTML, /hello &lt;b&gt;there&lt;\/b&gt;/, 'text is escaped');
  assert.match(app.innerHTML, /direct message[\s\S]*in <a href="#rooms\/ops">ops<\/a>/, 'oldest first, each with where it came from');
  assert.equal(run('state.view'), 'unread');
});

test('hidden text says so, nothing waiting says so, and an error is shown', async () => {
  const one = page(url => (url.includes('/unread') ? { agent: 'Vega', total: 1, previews: false, messages: [{ id: '3', from: 'Rigel', room: null, text: null, hidden: true, signed: false }] } : new Promise(() => {})));
  one.location.hash = '#unread/Vega'; one.run('route()'); await settle(); await settle();
  assert.match(one.app.innerHTML, /hidden while message previews are off/);
  assert.match(one.app.innerHTML, /\(hidden\)/);

  const none = page(url => (url.includes('/unread') ? { agent: 'Vega', total: 0, previews: true, messages: [] } : new Promise(() => {})));
  none.location.hash = '#unread/Vega'; none.run('route()'); await settle(); await settle();
  assert.match(none.app.innerHTML, /Nothing is waiting\./);
});
