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

// The Unread page with a log that can be scrolled, and the page's timers to fire by hand.
function reading(replies, overview = () => new Promise(() => {})) {
  const app = { style: {}, hidden: false, innerHTML: '', dataset: {}, addEventListener() {}, querySelectorAll() { return []; }, contains() { return false; } };
  const log = { dataset: { of: 'vega' }, scrollTop: 0, scrollHeight: 1000, clientHeight: 200, getBoundingClientRect: () => ({ top: 50 }) };
  // Each message is 100 high, in the order drawn.
  log.querySelectorAll = () => [...app.innerHTML.matchAll(/data-id="(\d+)"/g)].map(([, id], i) => {
    const top = 50 + i * 100 - log.scrollTop;
    return { dataset: { id }, getBoundingClientRect: () => ({ top, bottom: top + 100 }) };
  });
  const location = { hash: '#unread/Vega' };
  const timers = [];
  const context = vm.createContext({
    document: { getElementById: id => (id === 'unread-log' ? (app.innerHTML.includes('id="unread-log"') ? log : null) : app), addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null, hidden: false },
    window: { addEventListener() {} }, location, setTimeout() {}, clearTimeout() {},
    setInterval: (fn, ms) => timers.push({ fn, ms }),
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    fetch: async url => {
      if (!String(url).includes('/unread')) return overview();
      const { status = 200, body } = replies.shift();
      return { status, ok: status === 200, statusText: '', text: async () => JSON.stringify(body) };
    },
  });
  vm.runInContext(script, context);
  const run = code => vm.runInContext(code, context);
  const open = async () => { run('route()'); await settle(); await settle(); };
  // The fast refresh that rooms and mail use.
  const tick = async () => { for (const t of timers.filter(t => t.ms === 2000)) t.fn(); await settle(); await settle(); };
  return { app, log, run, open, tick };
}

const waiting = (...texts) => ({ body: { agent: 'Vega', total: texts.length, previews: true, messages: texts.map((text, i) => ({ id: String(i + 1), from: 'Rigel', room: null, createdAt: '2027-01-01T10:00:00Z', text, signed: true, verified: true, encrypted: false, hidden: false })) } });

test('new messages arrive while the Unread page is open, and a reader of older ones is not moved', async () => {
  const page = reading([waiting('first', 'second'), waiting('first', 'second', 'third'), waiting('first', 'second', 'third', 'fourth')]);
  await page.open();
  assert.match(page.app.innerHTML, /data-of="vega"/);
  assert.equal(page.log.scrollTop, 1000, 'opens at the newest');

  page.log.scrollTop = 100;
  await page.tick();
  assert.match(page.app.innerHTML, /third/);
  assert.equal(page.log.scrollTop, 100, 'stays where the reader was');

  page.log.scrollTop = 800;
  await page.tick();
  assert.match(page.app.innerHTML, /fourth/);
  assert.equal(page.log.scrollTop, 1000, 'a reader at the end follows it');
  assert.ok(page.run("SELF_DRAWN.includes('unread')"), 'the overview poll does not draw it again');
});

test('a refresh that fails keeps the last messages and says why, until one works', async () => {
  const page = reading([waiting('first'), { status: 503, body: { error: 'unavailable', message: 'try later' } }, waiting('first', 'second')]);
  await page.open();
  await page.tick();
  assert.match(page.app.innerHTML, /first/);
  assert.match(page.app.innerHTML, /Could not refresh: try later/);
  await page.tick();
  assert.match(page.app.innerHTML, /second/);
  assert.doesNotMatch(page.app.innerHTML, /Could not refresh/);
});

test('a reader of older messages stays on the same one when those above it leave the list', async () => {
  const all = waiting('one', 'two', 'three', 'four', 'five', 'six');
  const left = n => ({ body: { ...all.body, messages: all.body.messages.slice(n) } });
  const page = reading([all, left(2), left(5)]);
  await page.open();

  page.log.scrollTop = 330; // 30 into "four"
  await page.tick();
  assert.doesNotMatch(page.app.innerHTML, />two</);
  assert.equal(page.log.scrollTop, 130, 'still 30 into "four", now second');

  await page.tick();
  assert.equal(page.log.scrollTop, 0, '"four" and "five" are gone too: "six" comes where it was read from');
});

test('an overview that cannot be loaded does not take the place of the messages', async () => {
  // The script's own start opens the page too, now that the overview answers.
  const page = reading([waiting('first'), waiting('first')], async () => ({ status: 503, ok: false, statusText: '', text: async () => JSON.stringify({ error: 'unavailable', message: 'try later' }) }));
  await page.open();
  await page.run('refreshOverview()');
  assert.match(page.app.innerHTML, /first/);
});
