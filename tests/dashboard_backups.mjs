// Run with node --test tests/dashboard_backups.mjs. The Backups page
// (src/dashboard_static/index.html and ui/theme.css) in memory: menu entry,
// list and empty states, create with and without server keys, delete
// confirmation, restore from list or upload with confirmation and /health
// reload polling, plain-sentence errors, escaping, accessibility and mobile CSS.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const theme = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function makeEl(id = '', tagName = 'DIV') {
  const listeners = new Map();
  const attrs = new Map();
  const el = {
    id,
    tagName,
    type: '',
    value: '',
    checked: false,
    disabled: false,
    hidden: false,
    required: false,
    files: [],
    innerHTML: '',
    textContent: '',
    className: '',
    title: '',
    style: {},
    dataset: {},
    focused: false,
    focus() { this.focused = true; },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    removeAttribute(k) { attrs.delete(k); },
    addEventListener(ev, fn) {
      if (!listeners.has(ev)) listeners.set(ev, []);
      listeners.get(ev).push(fn);
    },
    dispatch(ev, event = {}) {
      const e = { target: el, preventDefault() {}, stopPropagation() {}, ...event };
      for (const fn of listeners.get(ev) || []) fn(e);
      return e;
    },
    reset() { el.value = ''; },
    querySelectorAll() { return []; },
    querySelector() { return null; },
    contains() { return false; },
    closest() { return null; },
    classList: { toggle() {}, add() {}, remove() {}, contains() { return false; } },
  };
  return el;
}

function harness({ needsRestart = false } = {}) {
  const els = new Map();
  const getEl = id => {
    if (!els.has(id)) {
      const tag = id.includes('form') ? 'FORM'
        : id.includes('select') ? 'SELECT'
        : id.includes('passphrase') || id.includes('keys') || id.includes('file') ? 'INPUT'
        : 'DIV';
      const el = makeEl(id, tag);
      if (id === 'agent-modal' || id === 'log-modal' || id === 'alerts' || id === 'refresh-note') el.hidden = true;
      els.set(id, el);
    }
    return els.get(id);
  };
  const requests = [];
  const timers = [];
  const logs = [];
  const storage = new Map();
  let reloaded = 0;

  const location = {
    hash: '#backups',
    pathname: '/dashboard',
    search: '',
    origin: 'https://example.com',
    href: 'https://example.com/dashboard#backups',
    reload() { reloaded++; },
  };
  const history = {
    replaceState(_s, _t, url) {
      const u = new URL(String(url), location.origin);
      location.pathname = u.pathname;
      location.search = u.search;
      location.hash = u.hash;
      location.href = u.href;
    },
  };
  const document = {
    hidden: false,
    activeElement: null,
    body: { classList: { toggle() {}, contains() { return false; } } },
    documentElement: { clientWidth: 1200, clientHeight: 800 },
    getElementById: getEl,
    addEventListener() {},
    querySelector: () => null,
    querySelectorAll: () => [],
  };
  const fetchImpl = (url, opts = {}) => new Promise((resolve, reject) => {
    requests.push({ url, opts, resolve, reject });
  });
  const context = vm.createContext({
    document,
    window: { addEventListener() {} },
    location,
    history,
    URL,
    URLSearchParams,
    Blob,
    TextEncoder,
    Uint8Array,
    MentisAgents,
    CSS: { escape: s => String(s) },
    console: { log: (...a) => logs.push(a.join(' ')), warn: (...a) => logs.push(a.join(' ')), error: (...a) => logs.push(a.join(' ')) },
    localStorage: {
      getItem: k => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: k => storage.delete(k),
    },
    setInterval() { return 1; },
    clearInterval() {},
    setTimeout(fn, ms) {
      const id = timers.length + 1;
      timers.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const t = timers.find(x => x.id === id);
      if (t) t.cleared = true;
    },
    fetch: fetchImpl,
  });
  vm.runInContext(script, context);
  requests.length = 0; // discard boot overview/activity requests
  const state = vm.runInContext('state', context);
  const actions = vm.runInContext('ACTIONS', context);
  state.overview = {
    dashboard: { operator: { name: 'Operator' }, version: '0.12.14', previews: false, needsRestart },
    agentsTotal: 1,
    unread: 0,
    you: { name: 'Operator', direct: 0 },
    agents: [],
    rooms: [],
    signaturesRequired: true,
  };
  const toasts = [];
  context.toast = (msg, ok = true) => toasts.push({ msg, ok });

  const nextReq = async (pathOrPredicate) => {
    const match = typeof pathOrPredicate === 'function'
      ? pathOrPredicate
      : r => r.url === pathOrPredicate;
    for (let i = 0; i < 100; i++) {
      const idx = requests.findIndex(match);
      if (idx >= 0) return requests.splice(idx, 1)[0];
      await new Promise(r => setImmediate(r));
    }
    throw new Error(`expected request matching ${pathOrPredicate}, pending: ${requests.map(r => r.url).join(', ')}`);
  };

  const replyJson = (req, status, body) => req.resolve({
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
    text: async () => JSON.stringify(body),
    json: async () => body,
  });

  const runNextTimer = async () => {
    const t = timers.find(x => !x.cleared);
    assert.ok(t, 'expected a pending timer');
    t.cleared = true;
    await t.fn();
  };

  return {
    els, getEl, requests, timers, logs, storage, location, state, actions, toasts,
    context, nextReq, replyJson, runNextTimer,
    reloaded: () => reloaded,
  };
}

const sampleBackups = [
  {
    name: 'mentischat-1000-aaaa.mentischat',
    time: '2027-01-01T10:00:00Z',
    size: 2048,
    includes_keys: false,
    encrypted: false,
    schema: 4,
    version: '0.12.14',
  },
  {
    name: 'mentischat-2000-bbbb.mentischat',
    time: '2027-01-01T12:30:00Z',
    size: 5 * 1024 * 1024,
    includes_keys: true,
    encrypted: true,
    schema: 4,
    version: '0.12.14',
  },
];

test('left menu has Backups, routing remembers it, and styles support mobile cards', () => {
  assert.match(html, /<a class="link" href="#backups" data-view="backups"[^>]*>Backups<\/a>/);
  const h = harness();
  assert.ok(vm.runInContext('VIEWS', h.context).includes('backups'));
  assert.ok(vm.runInContext('SELF_DRAWN', h.context).includes('backups'));
  assert.equal(vm.runInContext("pageToRemember('#backups')", h.context), 'backups');
  assert.match(theme, /\.backups-table/);
  assert.match(theme, /input\[type="file"\]/);
});

test('list state shows backups newest first with metadata, Keys and Encrypted badges, Download and Delete, and escapes server values', async () => {
  const h = harness();
  h.state.view = 'backups';
  const loading = h.context.loadBackups();
  const req = await h.nextReq('/dashboard/api/backups');
  assert.equal(req.opts.headers['X-MentisChat-Dashboard'], '1');
  h.replyJson(req, 200, {
    backups: [
      ...sampleBackups,
      {
        name: 'mentischat-1500-<img src=x onerror=alert(1)>.mentischat',
        time: '2027-01-01T11:00:00Z',
        size: 1500,
        includes_keys: false,
        encrypted: false,
        schema: 4,
        version: '<script>evil()</script>',
      },
    ],
  });
  await loading;

  const out = h.getEl('app').innerHTML;
  const idxNewest = out.indexOf('mentischat-2000-bbbb.mentischat');
  const idxMiddle = out.indexOf('mentischat-1500-&lt;img');
  const idxOldest = out.indexOf('mentischat-1000-aaaa.mentischat');
  assert.ok(idxNewest > 0 && idxMiddle > idxNewest && idxOldest > idxMiddle, 'backups sorted newest first');

  assert.match(out, /5\.0 MB/);
  assert.match(out, /2\.0 KB/);
  assert.match(out, /Schema 4/);
  assert.match(out, /0\.12\.14/);
  assert.match(out, /badge[^>]*>Keys<\/span>/);
  assert.match(out, /badge[^>]*>Encrypted<\/span>/);
  assert.match(out, /href="\/dashboard\/api\/backups\/mentischat-2000-bbbb\.mentischat"[^>]*download="mentischat-2000-bbbb\.mentischat"/);
  assert.match(out, /aria-label="Download backup mentischat-2000-bbbb\.mentischat"/);
  assert.match(out, /aria-label="Delete backup mentischat-2000-bbbb\.mentischat"/);
  assert.doesNotMatch(out, /<img src=x|<script>evil/, 'server values are escaped');
  assert.match(out, /&lt;script&gt;evil\(\)&lt;\/script&gt;/);
});

test('empty state explains no backups exist and mentions pinned clients when keys are omitted', async () => {
  const h = harness();
  h.state.view = 'backups';
  const loading = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await loading;

  const out = h.getEl('app').innerHTML;
  assert.match(out, /No backups/i);
  assert.match(out, /pinned clients/i);
  assert.match(out, /refuse the server/i);
});

test('create backup without keys posts {} and refreshes the list', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;

  h.getEl('backup-include-keys').checked = false;
  const submit = h.getEl('backup-create-form').dispatch('submit');
  assert.ok(submit);
  const req = await h.nextReq('/dashboard/api/backups');
  assert.equal(req.opts.method, 'POST');
  assert.equal(req.opts.headers['X-MentisChat-Dashboard'], '1');
  assert.deepEqual(JSON.parse(req.opts.body), {});
  h.replyJson(req, 200, sampleBackups[0]);

  const reload = await h.nextReq('/dashboard/api/backups');
  h.replyJson(reload, 200, { backups: [sampleBackups[0]] });
  await new Promise(r => setImmediate(r));

  assert.match(h.getEl('app').innerHTML, /mentischat-1000-aaaa\.mentischat/);
});

test('create backup with server keys validates confirmation, sends passphrase, never persists it, and clears fields after use', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;

  // Toggle Include server keys on
  const cb = h.getEl('backup-include-keys');
  cb.checked = true;
  cb.dispatch('change');
  assert.equal(h.getEl('backup-keys-fields').hidden, false);
  assert.match(h.getEl('app').innerHTML, /type="password"[^>]*id="backup-passphrase"/);
  assert.match(h.getEl('app').innerHTML, /type="password"[^>]*id="backup-passphrase-confirm"/);

  // Mismatched passphrases rejected client-side without calling server
  const passEl = h.getEl('backup-passphrase');
  const confEl = h.getEl('backup-passphrase-confirm');
  passEl.value = 'correct-horse-battery';
  confEl.value = 'different-passphrase';
  h.getEl('backup-create-form').dispatch('submit');
  await new Promise(r => setImmediate(r));
  assert.equal(h.requests.length, 0);
  assert.match(h.getEl('backup-create-status').innerHTML, /do not match/i);

  // Matching passphrases send include_keys: true and passphrase, then clear immediately
  const secret = 'correct-horse-battery-staple';
  passEl.value = secret;
  confEl.value = secret;
  h.getEl('backup-create-form').dispatch('submit');
  const req = await h.nextReq('/dashboard/api/backups');
  assert.equal(req.opts.method, 'POST');
  assert.deepEqual(JSON.parse(req.opts.body), { include_keys: true, passphrase: secret });
  assert.equal(passEl.value, '', 'passphrase input cleared after use');
  assert.equal(confEl.value, '', 'confirmation input cleared after use');
  assert.equal(JSON.stringify([...h.storage.entries()]).includes(secret), false, 'never in localStorage');
  assert.equal(h.location.href.includes(secret), false, 'never in URL');
  assert.equal(h.logs.join('\n').includes(secret), false, 'never in logs');
  assert.equal(JSON.stringify(h.state.backups).includes(secret), false, 'never in state');

  h.replyJson(req, 200, sampleBackups[1]);
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [sampleBackups[1]] });
  await new Promise(r => setImmediate(r));
  assert.match(h.getEl('app').innerHTML, /mentischat-2000-bbbb\.mentischat/);
});

test('delete asks for confirmation naming the backup before sending DELETE', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups });
  await p;

  h.actions.backupdelete({ dataset: { name: 'mentischat-2000-bbbb.mentischat' } });
  assert.equal(h.requests.length, 0, 'no DELETE before confirmation');
  assert.equal(h.getEl('agent-modal').hidden, false);
  assert.match(h.getEl('agent-modal-title').textContent, /mentischat-2000-bbbb\.mentischat/);
  assert.match(h.getEl('agent-modal-body').innerHTML, /mentischat-2000-bbbb\.mentischat/);

  // Cancelling sends nothing
  h.actions.agentcancel({ id: 'agent-modal-cancel' });
  assert.equal(h.requests.length, 0);
  assert.equal(h.getEl('agent-modal').hidden, true);

  // Confirming sends DELETE with CSRF header
  h.actions.backupdelete({ dataset: { name: 'mentischat-2000-bbbb.mentischat' } });
  h.actions.agentconfirm();
  const delReq = await h.nextReq('/dashboard/api/backups/mentischat-2000-bbbb.mentischat');
  assert.equal(delReq.opts.method, 'DELETE');
  assert.equal(delReq.opts.headers['X-MentisChat-Dashboard'], '1');
  h.replyJson(delReq, 200, { deleted: 'mentischat-2000-bbbb.mentischat' });
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [sampleBackups[0]] });
  await new Promise(r => setImmediate(r));
  assert.doesNotMatch(h.getEl('app').innerHTML, /mentischat-2000-bbbb\.mentischat/);
});

test('a restore that did not install is shown with its cause until it is dismissed', async () => {
  const h = harness();
  h.state.view = 'backups';
  const failed = { time: '2027-01-01T12:45:00Z', cause: 'no space left <b>on device</b>' };
  const loading = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups, failed_restore: failed });
  await loading;

  let out = h.getEl('app').innerHTML;
  assert.match(out, /role="alert"[\s\S]*The last restore did not complete/);
  assert.match(out, /no space left &lt;b&gt;on device&lt;\/b&gt;/, 'the cause is escaped');
  assert.match(out, /data-act="restoredismiss"[^>]*>Dismiss</);

  // A refused dismissal keeps the notice and says why.
  h.actions.restoredismiss({});
  let del = await h.nextReq('/dashboard/api/backups/failed-restore');
  assert.equal(del.opts.method, 'DELETE');
  h.replyJson(del, 403, { error: 'local_only' });
  await new Promise(r => setImmediate(r));
  assert.match(h.getEl('app').innerHTML, /The last restore did not complete/);
  assert.match(h.toasts.at(-1).msg, /on the machine that runs the daemon/);

  h.actions.restoredismiss({});
  del = await h.nextReq('/dashboard/api/backups/failed-restore');
  h.replyJson(del, 200, { dismissed: true });
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups, failed_restore: null });
  await new Promise(r => setImmediate(r));
  assert.doesNotMatch(h.getEl('app').innerHTML, /The last restore did not complete/);
});

test('restore from list asks plain confirmation, clears passphrase, enters waiting state, polls /health, and reloads', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups });
  await p;

  // Select encrypted backup from list
  h.actions.backupselect({ dataset: { name: 'mentischat-2000-bbbb.mentischat' } });
  assert.equal(h.state.backups.restoreMode, 'list');
  assert.equal(h.state.backups.restoreName, 'mentischat-2000-bbbb.mentischat');
  assert.equal(h.getEl('restore-pass-wrap').hidden, false, 'passphrase revealed for encrypted backup');

  const restorePass = h.getEl('restore-passphrase');
  const secret = 'restore-secret-phrase';
  restorePass.value = secret;

  h.getEl('backup-restore-form').dispatch('submit');
  assert.equal(h.requests.length, 0, 'waits for confirmation');
  assert.equal(h.getEl('agent-modal').hidden, false);
  const modalBody = h.getEl('agent-modal-body').innerHTML;
  assert.match(modalBody, /backed up|backs up its current data/i);
  assert.match(modalBody, /restarts onto the restored data/i);
  assert.match(modalBody, /disconnected.*reconnects/i);

  h.actions.agentconfirm();
  const restoreReq = await h.nextReq('/dashboard/api/backups/restore');
  assert.equal(restoreReq.opts.method, 'POST');
  assert.equal(restoreReq.opts.headers['X-MentisChat-Dashboard'], '1');
  assert.deepEqual(JSON.parse(restoreReq.opts.body), {
    name: 'mentischat-2000-bbbb.mentischat',
    passphrase: secret,
  });
  assert.equal(restorePass.value, '', 'restore passphrase cleared after use');
  assert.equal(JSON.stringify(h.state.backups).includes(secret), false);

  h.replyJson(restoreReq, 200, {
    restarting: true,
    before: { name: 'mentischat-safety-copy.mentischat' },
  });
  await new Promise(r => setImmediate(r));

  const waitingHtml = h.getEl('app').innerHTML;
  assert.match(waitingHtml, /Restoring|Restarting/i);
  assert.match(waitingHtml, /mentischat-safety-copy\.mentischat/);
  assert.match(waitingHtml, /\/health/);
  assert.equal(h.reloaded(), 0);

  // First /health poll fails while daemon is down -> stays waiting
  const poll1 = h.runNextTimer();
  const health1 = await h.nextReq('/health');
  health1.reject(new Error('connection refused'));
  await poll1;
  assert.equal(h.reloaded(), 0);

  // Second /health poll gets 503 -> stays waiting
  const poll2 = h.runNextTimer();
  const health2 = await h.nextReq('/health');
  h.replyJson(health2, 503, { ok: false, ready: false });
  await poll2;
  assert.equal(h.reloaded(), 0);

  // Third /health poll gets 200 ready -> reloads the page
  const poll3 = h.runNextTimer();
  const health3 = await h.nextReq('/health');
  h.replyJson(health3, 200, { ok: true, ready: true });
  await poll3;
  assert.equal(h.reloaded(), 1, 'reloads once daemon is back');
});

test('restore by upload detects encrypted header and sends JSON options line + LF + raw archive bytes', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;

  h.actions.restoremode({ dataset: { mode: 'upload' } });
  assert.equal(h.state.backups.restoreMode, 'upload');

  const rawBytes = new TextEncoder().encode('MCBACK02payload-bytes');
  const fakeFile = new Blob([rawBytes], { type: 'application/octet-stream' });
  fakeFile.name = 'external-full.mentischat';
  const fileInput = h.getEl('restore-file');
  fileInput.files = [fakeFile];
  await fileInput.dispatch('change');
  await new Promise(r => setImmediate(r));

  assert.equal(h.state.backups.uploadEncrypted, true, 'detected MCBACK02 encrypted header');
  assert.equal(h.getEl('restore-pass-wrap').hidden, false);

  h.getEl('restore-passphrase').value = 'upload-secret';
  h.getEl('backup-restore-form').dispatch('submit');
  assert.equal(h.getEl('agent-modal').hidden, false);
  h.actions.agentconfirm();

  const req = await h.nextReq('/dashboard/api/backups/restore');
  assert.equal(req.opts.method, 'POST');
  assert.equal(req.opts.headers['Content-Type'], 'application/octet-stream');
  assert.equal(req.opts.headers['X-MentisChat-Dashboard'], '1');
  const sentText = await req.opts.body.text();
  assert.equal(sentText, '{"passphrase":"upload-secret"}\nMCBACK02payload-bytes');
  assert.equal(h.getEl('restore-passphrase').value, '');
});

test('restore errors are shown as plain sentences for wrong passphrase, tampered archive, newer schema, and pending restart', async () => {
  const cases = [
    {
      label: 'wrong passphrase (explicit code)',
      status: 400,
      body: { error: 'wrong_passphrase' },
      encrypted: true,
      needsRestart: false,
      expect: /passphrase is wrong/i,
    },
    {
      label: 'wrong passphrase (encrypted backup_invalid)',
      status: 400,
      body: { error: 'backup_invalid' },
      encrypted: true,
      needsRestart: false,
      expect: /passphrase may be wrong/i,
    },
    {
      label: 'tampered archive (explicit code)',
      status: 400,
      body: { error: 'tampered_archive' },
      encrypted: false,
      needsRestart: false,
      expect: /damaged or has been tampered with/i,
    },
    {
      label: 'tampered archive (unencrypted backup_invalid)',
      status: 400,
      body: { error: 'backup_invalid' },
      encrypted: false,
      needsRestart: false,
      expect: /damaged or tampered with/i,
    },
    {
      label: 'newer schema (explicit code)',
      status: 400,
      body: { error: 'newer_schema' },
      encrypted: false,
      needsRestart: false,
      expect: /newer store schema.*upgrade mentischat/i,
    },
    {
      label: 'restart already pending (explicit code)',
      status: 409,
      body: { error: 'restart_pending' },
      encrypted: false,
      needsRestart: false,
      expect: /restart is already pending/i,
    },
    {
      label: 'restart already pending (backup_unavailable with needsRestart)',
      status: 503,
      body: { error: 'backup_unavailable' },
      encrypted: false,
      needsRestart: true,
      expect: /restart is already pending/i,
    },
  ];

  for (const tc of cases) {
    const h = harness({ needsRestart: tc.needsRestart });
    h.state.view = 'backups';
    const p = h.context.loadBackups();
    h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups });
    await p;

    const chosen = tc.encrypted ? sampleBackups[1].name : sampleBackups[0].name;
    h.actions.backupselect({ dataset: { name: chosen } });
    if (tc.encrypted) h.getEl('restore-passphrase').value = 'some-pass';
    h.getEl('backup-restore-form').dispatch('submit');
    h.actions.agentconfirm();

    const req = await h.nextReq('/dashboard/api/backups/restore');
    h.replyJson(req, tc.status, tc.body);
    await new Promise(r => setImmediate(r));

    const errHtml = h.getEl('backup-restore-status').innerHTML;
    assert.match(errHtml, tc.expect, tc.label);
    assert.doesNotMatch(errHtml, /backup_invalid|backup_unavailable|wrong_passphrase|tampered_archive|newer_schema|restart_pending/, `${tc.label}: no raw code`);
    assert.equal(h.state.backups.waiting, null, `${tc.label}: does not enter waiting state on error`);
  }
});

test('unchecking Include server keys clears passphrase inputs and hides fields; empty passphrase is rejected', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;

  const cb = h.getEl('backup-include-keys');
  const passEl = h.getEl('backup-passphrase');
  const confEl = h.getEl('backup-passphrase-confirm');

  cb.checked = true;
  cb.dispatch('change');
  assert.equal(cb.getAttribute('aria-expanded'), 'true');
  assert.equal(h.getEl('backup-keys-fields').hidden, false);

  // Empty passphrase rejected client-side
  passEl.value = '';
  confEl.value = '';
  h.getEl('backup-create-form').dispatch('submit');
  await new Promise(r => setImmediate(r));
  assert.equal(h.requests.length, 0);
  assert.match(h.getEl('backup-create-status').innerHTML, /enter a passphrase/i);

  // Typing then unchecking clears both fields
  passEl.value = 'temp-secret';
  confEl.value = 'temp-secret';
  cb.checked = false;
  cb.dispatch('change');
  assert.equal(cb.getAttribute('aria-expanded'), 'false');
  assert.equal(h.getEl('backup-keys-fields').hidden, true);
  assert.equal(passEl.value, '');
  assert.equal(confEl.value, '');
});

test('uploading an unencrypted ZIP keeps passphrase hidden and sends {}\n + raw bytes', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;

  h.actions.restoremode({ dataset: { mode: 'upload' } });
  const zipBytes = new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x41, 0x42, 0x43]);
  const fakeZip = new Blob([zipBytes], { type: 'application/octet-stream' });
  fakeZip.name = 'plain-data.mentischat';
  const fileInput = h.getEl('restore-file');
  fileInput.files = [fakeZip];
  await fileInput.dispatch('change');
  await new Promise(r => setImmediate(r));

  assert.equal(h.state.backups.uploadEncrypted, false);
  assert.equal(h.getEl('restore-pass-wrap').hidden, true);

  h.getEl('backup-restore-form').dispatch('submit');
  assert.equal(h.getEl('agent-modal').hidden, false);
  h.actions.agentconfirm();

  const req = await h.nextReq('/dashboard/api/backups/restore');
  assert.equal(req.opts.headers['Content-Type'], 'application/octet-stream');
  const sentBytes = new Uint8Array(await req.opts.body.arrayBuffer());
  const expectedPrefix = new TextEncoder().encode('{}\n');
  assert.deepEqual([...sentBytes.slice(0, expectedPrefix.length)], [...expectedPrefix]);
  assert.deepEqual([...sentBytes.slice(expectedPrefix.length)], [...zipBytes]);
});

test('list load error and waiting-state background refresh isolation behave cleanly', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 503, { error: 'backup_unavailable' });
  await p;

  const out = h.getEl('app').innerHTML;
  assert.match(out, /role="alert"/);
  assert.match(out, /persistence enabled/i);
  assert.doesNotMatch(out, /backup_unavailable/);

  // While waiting for a restore restart, refreshOverview does not fire or overwrite waiting view
  h.state.backups.waiting = { target: 'snap.mentischat', before: null, startedAt: Date.now(), sawDown: true, attempts: 2, timedOut: false };
  h.context.renderBackups();
  await h.context.refreshOverview(true);
  assert.equal(h.requests.length, 0, 'no overview poll while waiting on restore');
  assert.match(h.getEl('app').innerHTML, /Restoring backup and restarting/);
});


test('restore reload waits for a different boot id: a healthy first poll from the old process does not reload', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: sampleBackups });
  await p;
  h.actions.backupselect({ dataset: { name: 'mentischat-1000-aaaa.mentischat' } });
  h.getEl('backup-restore-form').dispatch('submit');
  h.actions.agentconfirm();
  const restoreReq = await h.nextReq('/dashboard/api/backups/restore');
  h.replyJson(restoreReq, 200, { restarting: true, before: { name: 'safety.mentischat' }, boot_id: 'boot-old' });
  await new Promise(r => setImmediate(r));
  // The old process still answers healthy with its own boot id: keep waiting.
  const poll1 = h.runNextTimer();
  h.replyJson(await h.nextReq('/health'), 200, { ok: true, ready: true, boot_id: 'boot-old' });
  await poll1;
  assert.equal(h.reloaded(), 0, 'the old process must not trigger the reload');
  // The new process reports a different boot id: reload.
  const poll2 = h.runNextTimer();
  h.replyJson(await h.nextReq('/health'), 200, { ok: true, ready: true, boot_id: 'boot-new' });
  await poll2;
  assert.equal(h.reloaded(), 1);
});

test('restartVerdict reports a server that never restarted after 60 s of the same boot id', () => {
  const h = harness();
  const w = { bootBefore: 'a', sameSince: null, sawDown: false };
  const healthy = id => ({ ok: true, ready: true, boot_id: id });
  assert.equal(h.context.restartVerdict(healthy('a'), w, 1000), 'wait');
  assert.equal(h.context.restartVerdict(healthy('a'), w, 60999), 'wait');
  assert.equal(h.context.restartVerdict(healthy('a'), w, 61000), 'stale');
  assert.equal(h.context.restartVerdict(healthy('b'), w, 61001), 'reload');
  assert.equal(h.context.restartVerdict({ ok: false }, w, 5), 'wait');
  assert.equal(w.sawDown, true);
  // A server without boot ids keeps the old rule: reload on the first healthy answer.
  assert.equal(h.context.restartVerdict({ ok: true, ready: true }, { bootBefore: null }, 1), 'reload');
});

test('stale restart shows "the server did not restart" instead of reloading', async () => {
  const h = harness();
  h.state.view = 'backups';
  h.state.backups.waiting = { target: 'x', before: null, bootBefore: 'a', sameSince: null, stale: true, attempts: 3, sawDown: false, timedOut: false };
  h.context.renderBackups();
  assert.match(h.getEl('app').innerHTML, /did not restart/i);
});

test('backup passphrases under 12 characters are refused before any request, and the rule is shown', async () => {
  const h = harness();
  h.state.view = 'backups';
  const p = h.context.loadBackups();
  h.replyJson(await h.nextReq('/dashboard/api/backups'), 200, { backups: [] });
  await p;
  h.actions.backupincludekeys?.({ checked: true });
  h.getEl('backup-include-keys').checked = true;
  h.state.backups.includeKeys = true;
  h.context.renderBackups();
  assert.match(h.getEl('app').innerHTML, /at least 12 characters/);
  h.getEl('backup-include-keys').checked = true;
  h.getEl('backup-passphrase').value = 'elevenchars';
  h.getEl('backup-passphrase-confirm').value = 'elevenchars';
  h.getEl('backup-create-form').dispatch('submit');
  await new Promise(r => setImmediate(r));
  assert.equal(h.requests.length, 0, 'no request for a short passphrase');
  assert.match(h.state.backups.createError, /at least 12 characters/);
});

test('local-only and rate-limit refusals read as plain sentences', () => {
  const h = harness();
  const text = (code) => h.context.backupErrorText({ code }, {});
  assert.match(text('local_only'), /machine that runs the daemon/);
  assert.match(text('passphrase_too_short'), /at least 12 characters/);
  assert.match(text('backup_rate_limited'), /wait a minute/i);
});
