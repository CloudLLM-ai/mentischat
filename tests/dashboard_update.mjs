// Run with node --test tests/dashboard_update.mjs. The dashboard's "update
// available" notice: the pure parts and the poller of ui/update.js with fake
// requests and timers, then its wiring into index.html (the pill beside the
// version, the Settings row, the themed confirmation, the CSRF header) in a vm.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const require = createRequire(import.meta.url);
const MentisUpdate = require('../src/dashboard_static/ui/update.js');
const MentisAgents = require('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const theme = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

const STATUS = {
  current: '0.12.14',
  latest: '0.13.15',
  available: true,
  checkedAt: '2027-01-01T17:00:00Z',
  canUpdate: true,
  unavailable: null,
  state: 'idle',
  error: null,
};
const status = over => ({ ...STATUS, ...over });

// ── Pure parts ──────────────────────────────────────────────────────────────

test('normalize accepts only a status with a current version and cleans every field', () => {
  assert.equal(MentisUpdate.normalize(null), null);
  assert.equal(MentisUpdate.normalize({}), null);
  assert.equal(MentisUpdate.normalize('0.13.15'), null);
  assert.deepEqual(MentisUpdate.normalize(STATUS), STATUS);
  const odd = MentisUpdate.normalize({ current: '0.12.14', latest: null, available: true, state: 'exploding', canUpdate: 'yes', error: '' });
  assert.equal(odd.available, false, 'nothing is available without a latest version');
  assert.equal(odd.state, 'idle', 'an unknown state reads as idle');
  assert.equal(odd.canUpdate, false, 'only a real true lets the page offer the update');
  assert.equal(odd.error, null);
  assert.equal(odd.checkedAt, null);
});

test('the pill is empty when nothing is available, when the server is older, or before a status', () => {
  assert.equal(MentisUpdate.pillHtml(null), '');
  assert.equal(MentisUpdate.pillHtml(status({ available: false, latest: '0.12.14' })), '');
  assert.equal(MentisUpdate.pillHtml(status({ available: false, latest: null })), '');
});

test('the operator gets a pill button that opens the update; anyone else a plain badge', () => {
  const pill = MentisUpdate.pillHtml(STATUS);
  assert.match(pill, /<button class="pill-btn pill-update" type="button" data-act="updateopen"[^>]*>0\.13\.15 available<\/button>/);
  assert.match(pill, /title="[^"]*0\.13\.15[^"]*0\.12\.14[^"]*"/, 'the tooltip names both versions');
  const plain = MentisUpdate.pillHtml(status({ canUpdate: false }));
  assert.doesNotMatch(plain, /<button|data-act/);
  assert.match(plain, /class="badge badge-yellow pill-update"[^>]*>0\.13\.15 available<\/span>/);
  assert.match(plain, /mentischat update/, 'says how to update by hand');
});

test('a server that cannot update itself says so and why, with no button', () => {
  const why = 'cargo is not on the daemon\'s PATH';
  const s = MentisUpdate.normalize(status({ canUpdate: false, unavailable: why }));
  assert.equal(s.unavailable, why);
  const pill = MentisUpdate.pillHtml(s);
  assert.doesNotMatch(pill, /<button|data-act/);
  assert.match(pill, /cannot update itself: cargo is not on the daemon&#39;s PATH/);
  assert.doesNotMatch(pill, /mentischat update/, 'that command would fail too');
  const row = MentisUpdate.settingsHtml(s, Date.parse(STATUS.checkedAt));
  assert.match(row, /Updates are not available here: cargo is not on the daemon&#39;s PATH/);
  assert.doesNotMatch(row, /Update and restart/);
  assert.match(row, /Check now/);
  // Said when there is nothing newer too.
  const current = MentisUpdate.normalize(status({ available: false, canUpdate: false, unavailable: '<b>' }));
  assert.match(MentisUpdate.settingsHtml(current, Date.parse(STATUS.checkedAt)), /not available here: &lt;b&gt;/);
});

test('the pill escapes what the server says', () => {
  const pill = MentisUpdate.pillHtml(status({ latest: '<img src=x onerror=alert(1)>', current: '"><script>' }));
  assert.doesNotMatch(pill, /<img|<script/);
  assert.match(pill, /&lt;img src=x/);
});

test('the pill shows installing, restarting, failed and a server that is not back', () => {
  assert.match(MentisUpdate.pillHtml(status({ state: 'installing' })), /pill-busy[^>]*>Installing 0\.13\.15…<\/span>/);
  assert.match(MentisUpdate.pillHtml(status({ state: 'restarting' })), /pill-busy[^>]*>Restarting…<\/span>/);
  assert.match(MentisUpdate.pillHtml(status({ state: 'idle' }), { from: '0.12.14', sawDown: true }), /Restarting…/, 'a server that went away while updating is restarting');
  const failed = MentisUpdate.pillHtml(status({ state: 'failed', error: 'cargo not found' }));
  assert.match(failed, /<button class="pill-btn pill-update pill-failed" type="button" data-act="updateopen"[^>]*>Update failed<\/button>/);
  assert.match(MentisUpdate.pillHtml(status(), { from: '0.12.14', stalled: true }), /data-act="updatereload"[^>]*>Server not back: reload<\/button>/);
  // Checking keeps the offer on screen.
  assert.match(MentisUpdate.pillHtml(status({ state: 'checking' })), /0\.13\.15 available/);
});

test('the confirmation says what happens: backup, install, restart, brief disconnect, and a failure keeps serving', () => {
  const copy = MentisUpdate.confirmCopy(STATUS);
  assert.equal(copy.title, 'Update MentisChat to 0.13.15?');
  assert.equal(copy.button, 'Update and restart');
  const text = copy.paragraphs.join(' ');
  assert.match(text, /0\.12\.14/);
  assert.match(text, /backs up its data automatically/);
  assert.match(text, /installs 0\.13\.15/);
  assert.match(text, /restarts/);
  assert.match(text, /disconnected/);
  assert.match(text, /reloads automatically/);
  assert.match(text, /keeps running 0\.12\.14/);
});

test('the failure dialog shows the error and that the server kept running', () => {
  const copy = MentisUpdate.failureCopy(status({ state: 'failed', error: 'cargo install exited with status 101' }));
  assert.equal(copy.title, 'The update to 0.13.15 failed');
  assert.equal(copy.button, 'Try again');
  const text = copy.paragraphs.join(' ');
  assert.match(text, /cargo install exited with status 101/);
  assert.match(text, /kept running 0\.12\.14/);
});

test('the Settings row says up to date or available, when it was checked, and offers Check now', () => {
  const now = Date.parse('2027-01-01T17:05:00Z');
  assert.equal(MentisUpdate.settingsHtml(null, now), '', 'an older server shows nothing');
  const upToDate = MentisUpdate.settingsHtml(status({ available: false, latest: '0.12.14' }), now);
  assert.match(upToDate, /Up to date/);
  assert.match(upToDate, /checked 5 min ago/);
  assert.match(upToDate, /<button class="btn btn-sm" type="button" data-act="updatecheck">Check now<\/button>/);
  assert.doesNotMatch(upToDate, /Update and restart/);
  const available = MentisUpdate.settingsHtml(STATUS, now);
  assert.match(available, /0\.13\.15 available/);
  assert.match(available, /data-act="updateopen">Update and restart<\/button>/);
  assert.doesNotMatch(MentisUpdate.settingsHtml(status({ canUpdate: false }), now), /Update and restart/, 'operator only');
  assert.match(MentisUpdate.settingsHtml(status({ checkedAt: null, available: false }), now), /not checked yet/);
  const checking = MentisUpdate.settingsHtml(status({ state: 'checking' }), now);
  assert.match(checking, /data-act="updatecheck" disabled>Checking…<\/button>/);
  const failed = MentisUpdate.settingsHtml(status({ state: 'failed', error: '<b>boom</b>' }), now);
  assert.match(failed, /&lt;b&gt;boom&lt;\/b&gt;/);
  assert.match(failed, /kept running 0\.12\.14/);
});

// ── The poller, with fake requests and timers ───────────────────────────────

function fakeDeps() {
  const requests = [];
  const healths = [];
  const timers = [];
  const asked = [];
  const toasts = [];
  const out = { pill: '', settings: '' };
  let reloaded = 0;
  const deps = {
    request: (method, path) => new Promise((resolve, reject) => requests.push({ method, path, resolve, reject })),
    health: () => new Promise((resolve, reject) => healths.push({ resolve, reject })),
    pill: h => { out.pill = h; },
    settings: h => { out.settings = h; },
    ask: (copy, act) => asked.push({ copy, act }),
    toast: (msg, ok = true) => toasts.push({ msg, ok }),
    reload: () => { reloaded++; },
    setTimeout: (fn, ms) => { const t = { id: timers.length + 1, fn, ms, cleared: false }; timers.push(t); return t.id; },
    clearTimeout: id => { const t = timers.find(x => x.id === id); if (t) t.cleared = true; },
    now: () => Date.parse('2027-01-01T17:05:00Z'),
  };
  const flush = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
  const next = async (method, path) => {
    await flush();
    const i = requests.findIndex(r => r.method === method && r.path === path);
    assert.ok(i >= 0, `expected ${method} ${path}, pending: ${requests.map(r => r.method + ' ' + r.path).join(', ')}`);
    return requests.splice(i, 1)[0];
  };
  const answer = async (req, code, body) => { req.resolve({ status: code, body }); await flush(); };
  const nextHealth = async () => { await flush(); assert.ok(healths.length, 'expected a /health poll'); return healths.shift(); };
  const pending = () => timers.filter(t => !t.cleared);
  const fire = async () => {
    const t = pending()[0];
    assert.ok(t, 'expected a pending timer');
    t.cleared = true;
    t.fn();
    await flush();
    return t.ms;
  };
  return { deps, requests, healths, timers, asked, toasts, out, reloaded: () => reloaded, next, answer, nextHealth, pending, fire, flush };
}

test('start asks for the status, shows the pill, and polls again every 60 s', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  assert.match(f.out.pill, /0\.13\.15 available/);
  assert.match(f.out.settings, /0\.13\.15 available/);
  assert.equal(f.pending().length, 1);
  assert.equal(f.pending()[0].ms, MentisUpdate.POLL_IDLE_MS);
  assert.equal(MentisUpdate.POLL_IDLE_MS, 60000);
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ available: false, latest: '0.12.14' }));
  assert.equal(f.out.pill, '', 'the pill goes once nothing is available');
});

test('an older server without the endpoint shows nothing and is never asked again', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 404, { error: 'not_found' });
  assert.equal(f.out.pill, '');
  assert.equal(f.out.settings, '');
  assert.equal(f.pending().length, 0, 'no more polls');
  u.open();
  assert.equal(f.asked.length, 0);
});

test('a transient error keeps what was shown and tries again later', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  await f.fire();
  (await f.next('GET', '/dashboard/api/update')).reject(new Error('offline'));
  await f.flush();
  assert.match(f.out.pill, /0\.13\.15 available/);
  assert.equal(f.pending()[0].ms, 60000);
  assert.equal(f.healths.length, 0, 'no restart watch without an update running');
});

test('open asks first with the confirmation, and only the operator is offered it', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ canUpdate: false }));
  u.open();
  assert.equal(f.asked.length, 0, 'not the operator: nothing to confirm');
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.open();
  assert.equal(f.asked.length, 1);
  assert.equal(f.asked[0].copy.button, 'Update and restart');
  assert.equal(f.requests.filter(r => r.method === 'POST').length, 0, 'nothing starts before the confirmation');
});

test('update and restart: installing, then restarting while the server is away, then reload on the new version', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.open();
  f.asked[0].act();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 202, status({ state: 'installing' }));
  assert.match(f.out.pill, /Installing 0\.13\.15…/);
  assert.match(f.out.settings, /Installing 0\.13\.15…/);
  assert.ok(f.toasts.some(t => t.ok && /0\.13\.15/.test(t.msg)));
  assert.equal(f.pending().length, 1);
  assert.equal(f.pending()[0].ms, MentisUpdate.POLL_BUSY_MS);
  assert.equal(MentisUpdate.POLL_BUSY_MS, 2000);

  // A second click while it runs starts nothing.
  u.apply();
  await f.flush();
  assert.equal(f.requests.filter(r => r.method === 'POST').length, 0);

  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ state: 'restarting' }));
  assert.match(f.out.pill, /Restarting…/);
  assert.equal(u.restarting(), false, 'the server still answers');

  // The daemon goes away: the page watches /health, which needs no session.
  await f.fire();
  (await f.next('GET', '/dashboard/api/update')).reject(new Error('connection refused'));
  (await f.nextHealth()).reject(new Error('connection refused'));
  await f.flush();
  assert.match(f.out.pill, /Restarting…/);
  assert.equal(u.restarting(), true);
  assert.equal(f.pending()[0].ms, 2000);
  assert.equal(f.reloaded(), 0);

  // Back, but the session did not survive: /health tells the version.
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 401, { error: 'login_required' });
  (await f.nextHealth()).resolve({ ok: true, version: '0.13.15' });
  await f.flush();
  assert.equal(f.reloaded(), 1, 'the page reloads onto the new version');
});

test('a status that already names the new version reloads at once', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.apply();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 202, {});
  assert.match(f.out.pill, /Installing 0\.13\.15…/, 'a reply without a status still shows installing');
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ current: '0.13.15', latest: '0.13.15', available: false }));
  assert.equal(f.reloaded(), 1);
});

test('a failed install shows the error, says the server kept running, and offers to try again', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.apply();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 202, status({ state: 'installing' }));
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ state: 'failed', error: 'cargo was not found on the server' }));
  assert.match(f.out.pill, /Update failed/);
  const t = f.toasts.find(x => !x.ok);
  assert.ok(t, 'a failure toast');
  assert.match(t.msg, /cargo was not found on the server/);
  assert.match(t.msg, /kept running 0\.12\.14/);
  assert.equal(f.pending()[0].ms, 60000, 'back to the slow poll');
  assert.equal(u.restarting(), false);
  u.open();
  assert.equal(f.asked.at(-1).copy.title, 'The update to 0.13.15 failed');
  f.asked.at(-1).act();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 202, status({ state: 'installing' }));
  assert.match(f.out.pill, /Installing/);
});

test('a refused start says so and changes nothing', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.apply();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 403, { error: 'forbidden' });
  assert.match(f.toasts.at(-1).msg, /Only the operator/);
  assert.equal(f.toasts.at(-1).ok, false);
  assert.match(f.out.pill, /0\.13\.15 available/);
  u.apply();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 409, { error: 'busy', message: 'An update is already running.' });
  assert.match(f.toasts.at(-1).msg, /An update is already running\./);
  assert.equal(u.restarting(), false);
});

test('an update started elsewhere (TUI or CLI) is followed at the fast rate', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ state: 'installing' }));
  assert.match(f.out.pill, /Installing/);
  assert.equal(f.pending()[0].ms, 2000);
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ current: '0.13.15', available: false }));
  assert.equal(f.reloaded(), 1);
});

test('a server that does not come back is reported, with a reload button, and the poll slows down', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  u.apply();
  await f.answer(await f.next('POST', '/dashboard/api/update'), 202, status({ state: 'installing' }));
  for (let i = 0; i < MentisUpdate.BACK_MAX; i++) {
    await f.fire();
    (await f.next('GET', '/dashboard/api/update')).reject(new Error('down'));
    (await f.nextHealth()).reject(new Error('down'));
    await f.flush();
  }
  assert.match(f.out.pill, /Server not back: reload/);
  assert.equal(f.pending()[0].ms, 60000);
  assert.equal(f.reloaded(), 0);
});

test('Check now asks the server, shows checking, and says the result', async () => {
  const f = fakeDeps();
  const u = MentisUpdate.create(f.deps);
  u.start();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, status({ available: false, latest: '0.12.14' }));
  u.check();
  await f.answer(await f.next('POST', '/dashboard/api/update/check'), 202, status({ available: false, latest: '0.12.14', state: 'checking' }));
  assert.match(f.out.settings, /Checking…/);
  assert.equal(f.pending()[0].ms, 2000);
  await f.fire();
  await f.answer(await f.next('GET', '/dashboard/api/update'), 200, STATUS);
  assert.match(f.toasts.at(-1).msg, /MentisChat 0\.13\.15 is available/);
  assert.match(f.out.pill, /0\.13\.15 available/);

  u.check();
  await f.answer(await f.next('POST', '/dashboard/api/update/check'), 200, status({ available: false, latest: '0.12.14' }));
  assert.match(f.toasts.at(-1).msg, /MentisChat 0\.12\.14 is up to date/);

  u.check();
  await f.answer(await f.next('POST', '/dashboard/api/update/check'), 200, status({ available: false, latest: null, error: 'crates.io did not answer' }));
  assert.match(f.toasts.at(-1).msg, /crates\.io did not answer/);
  assert.equal(f.toasts.at(-1).ok, false);
});

// ── Wiring into index.html ──────────────────────────────────────────────────

test('the page loads ui/update.js, puts the pill beside the version, styles it, and has a Settings row', () => {
  assert.match(html, /<script src="\/dashboard\/assets\/ui\/update\.js"><\/script>/);
  const nav = html.slice(html.indexOf('<nav'), html.indexOf('</nav>'));
  const pillAt = nav.indexOf('id="update-pill"');
  assert.ok(pillAt > nav.indexOf('id="version"') && pillAt < nav.indexOf('nav-toggle'), 'right after the version, before the menu');
  assert.match(nav, /<span id="update-pill" class="update-pill" aria-live="polite"><\/span>/);
  assert.match(script, /<dt>Version<\/dt><dd>\$\{esc\(d\.version\)\} <span id="update-settings" class="update-settings"><\/span><\/dd>/);
  assert.match(theme, /\.update-pill \{[^}]*align-self: flex-start/);
  assert.match(theme, /\.update-pill:empty \{ display: none; \}/);
  assert.match(theme, /\.pill-busy \{/);
  assert.match(theme, /\.pill-failed \{/);
});

test('the update calls go through the one api() helper of the page (one fetch, with the CSRF header)', () => {
  assert.equal(html.split('fetch(').length - 1, 1, 'index.html has exactly one fetch(');
  assert.match(script, /const \{ rawUrl = false, raw = false, \.\.\.fetchOpts \} = opts;/);
  assert.match(script, /if \(raw\) return \{ status: r\.status, body \};/);
});

function makeEl(id = '') {
  const listeners = new Map();
  const attrs = new Map();
  return {
    id, tagName: 'DIV', value: '', hidden: false, disabled: false, innerHTML: '', textContent: '', className: '', style: {}, dataset: {},
    focused: false,
    focus() { this.focused = true; },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    removeAttribute(k) { attrs.delete(k); },
    addEventListener(ev, fn) { if (!listeners.has(ev)) listeners.set(ev, []); listeners.get(ev).push(fn); },
    querySelectorAll() { return []; },
    querySelector() { return null; },
    contains() { return false; },
    closest() { return null; },
    classList: { toggle() {}, add() {}, remove() {}, contains() { return false; } },
  };
}

function page({ withModule = true } = {}) {
  const els = new Map();
  const getEl = id => {
    if (!els.has(id)) {
      const el = makeEl(id);
      if (id === 'agent-modal' || id === 'log-modal' || id === 'alerts' || id === 'refresh-note') el.hidden = true;
      els.set(id, el);
    }
    return els.get(id);
  };
  const requests = [];
  const timers = [];
  let reloaded = 0;
  const location = {
    hash: '#overview', pathname: '/dashboard', search: '', origin: 'https://example.com',
    href: 'https://example.com/dashboard#overview',
    reload() { reloaded++; }, replace() {},
  };
  const storage = new Map();
  const context = vm.createContext({
    document: {
      hidden: false, activeElement: null,
      body: { classList: { toggle() {}, contains() { return false; } } },
      documentElement: { clientWidth: 1200, clientHeight: 800 },
      getElementById: getEl, addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
      contains: () => false,
    },
    window: { addEventListener() {} },
    location,
    history: { replaceState() {} },
    URL, URLSearchParams, Blob, TextEncoder, Uint8Array,
    MentisAgents,
    ...(withModule ? { MentisUpdate } : {}),
    CSS: { escape: s => String(s) },
    console: { log() {}, warn() {}, error() {} },
    localStorage: { getItem: k => (storage.has(k) ? storage.get(k) : null), setItem: (k, v) => storage.set(k, String(v)), removeItem: k => storage.delete(k) },
    setInterval() { return 1; },
    clearInterval() {},
    setTimeout(fn, ms) { const t = { id: timers.length + 1, fn, ms, cleared: false }; timers.push(t); return t.id; },
    clearTimeout(id) { const t = timers.find(x => x.id === id); if (t) t.cleared = true; },
    fetch: (url, opts = {}) => new Promise((resolve, reject) => requests.push({ url, opts, resolve, reject })),
  });
  vm.runInContext(script, context);
  const flush = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
  const next = async (url, method = 'GET') => {
    await flush();
    const i = requests.findIndex(r => r.url === url && (r.opts.method || 'GET') === method);
    assert.ok(i >= 0, `expected ${method} ${url}, pending: ${requests.map(r => (r.opts.method || 'GET') + ' ' + r.url).join(', ')}`);
    return requests.splice(i, 1)[0];
  };
  const reply = async (req, code, body) => {
    req.resolve({ ok: code >= 200 && code < 300, status: code, statusText: '', text: async () => JSON.stringify(body), json: async () => body });
    await flush();
  };
  const toasts = [];
  context.toast = (msg, ok = true) => toasts.push({ msg, ok });
  return { context, getEl, requests, timers, next, reply, flush, toasts, location, reloaded: () => reloaded };
}

test('on load the page asks for the update status with the dashboard header and shows the pill', async () => {
  const p = page();
  const req = await p.next('/dashboard/api/update');
  assert.equal(req.opts.headers['X-MentisChat-Dashboard'], '1');
  assert.equal(req.opts.credentials, 'same-origin');
  await p.reply(req, 200, STATUS);
  assert.match(p.getEl('update-pill').innerHTML, /data-act="updateopen"[^>]*>0\.13\.15 available</);
});

test('the pill opens the themed confirmation, and confirming posts the update with the CSRF header', async () => {
  const p = page();
  await p.reply(await p.next('/dashboard/api/update'), 200, STATUS);
  const actions = vm.runInContext('ACTIONS', p.context);
  actions.updateopen(p.getEl('x'), { stopPropagation() {} });
  assert.equal(p.getEl('agent-modal').hidden, false);
  assert.equal(p.getEl('agent-modal-title').textContent, 'Update MentisChat to 0.13.15?');
  assert.equal(p.getEl('agent-modal-ok').textContent, 'Update and restart');
  assert.match(p.getEl('agent-modal-body').innerHTML, /backs up its data automatically/);
  assert.equal(p.requests.filter(r => r.opts.method === 'POST').length, 0);
  actions.agentconfirm();
  const post = await p.next('/dashboard/api/update', 'POST');
  assert.equal(post.opts.headers['X-MentisChat-Dashboard'], '1');
  assert.equal(post.opts.credentials, 'same-origin');
  await p.reply(post, 202, status({ state: 'installing' }));
  assert.match(p.getEl('update-pill').innerHTML, /Installing 0\.13\.15…/);
});

test('Check now and reload are page actions', async () => {
  const p = page();
  await p.reply(await p.next('/dashboard/api/update'), 200, status({ available: false }));
  const actions = vm.runInContext('ACTIONS', p.context);
  actions.updatecheck(p.getEl('x'), { stopPropagation() {} });
  const req = await p.next('/dashboard/api/update/check', 'POST');
  assert.equal(req.opts.headers['X-MentisChat-Dashboard'], '1');
  actions.updatereload();
  assert.equal(p.reloaded(), 1);
});

test('while the daemon restarts for an update, the overview poll does not bounce to the sign-in page', async () => {
  const p = page();
  await p.reply(await p.next('/dashboard/api/update'), 200, STATUS);
  const u = vm.runInContext('UPDATE', p.context);
  u.apply();
  await p.reply(await p.next('/dashboard/api/update', 'POST'), 202, status({ state: 'installing' }));
  const poll = p.timers.filter(t => !t.cleared).at(-1);
  poll.cleared = true;
  poll.fn();
  (await p.next('/dashboard/api/update')).reject(new Error('down'));
  const health = await p.next('/health');
  assert.equal(health.opts.cache, 'no-store');
  health.reject(new Error('down'));
  await p.flush();
  assert.equal(u.restarting(), true);
  p.requests.length = 0;
  let replaced = 0;
  p.location.replace = () => { replaced++; };
  await vm.runInContext('refreshOverview()', p.context);
  assert.equal(p.requests.filter(r => r.url === '/dashboard/api/overview').length, 0, 'no overview poll while it is away');
});

test('without ui/update.js (not served yet) the page runs and never asks for an update', async () => {
  const p = page({ withModule: false });
  await p.flush();
  assert.equal(p.requests.filter(r => r.url.startsWith('/dashboard/api/update')).length, 0);
  assert.equal(p.getEl('update-pill').innerHTML, '');
  const actions = vm.runInContext('ACTIONS', p.context);
  actions.updateopen(p.getEl('x'), { stopPropagation() {} });
  actions.updatecheck(p.getEl('x'), { stopPropagation() {} });
  assert.equal(p.getEl('agent-modal').hidden, true);
});
