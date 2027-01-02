// Run with node --test tests/dashboard_invite.mjs. An invite token leaves the
// page only once the daemon says it is revoked.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];
const settle = () => new Promise(r => setImmediate(r));

// The page's script over a small document, whose revokes get `replies` in turn.
function page(replies) {
  const els = new Map();
  const el = id => {
    if (!els.has(id)) {
      const on = {};
      els.set(id, { id, style: {}, dataset: {}, hidden: false, innerHTML: '', textContent: '', on, addEventListener: (kind, fn) => { on[kind] = fn; }, querySelectorAll: () => [], contains: () => false });
    }
    return els.get(id);
  };
  const asked = [];
  const context = vm.createContext({
    document: { getElementById: el, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location: { hash: '' }, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    fetch: async (url, opts) => {
      if (!String(url).endsWith('/revoke_invite')) return new Promise(() => {});
      asked.push({ url: String(url), body: opts.body });
      const { status, body } = replies.shift();
      return { status, ok: status === 200, statusText: '', text: async () => JSON.stringify(body) };
    },
  });
  vm.runInContext(script, context);
  const toasts = [];
  context.toast = (msg, ok = true) => toasts.push({ msg, ok });
  context.refreshOverview = async () => {};
  context.loadChat = () => {};
  const run = code => vm.runInContext(code, context);
  const revoke = async () => { el('token-revoke').on.click(); await settle(); await settle(); };
  return { el, asked, toasts, run, revoke };
}

const TOKEN = "{ id: 'a1', room: 'ops', server: 'https://example.com', token: 'tok-1' }";

test('a revoke that fails keeps the token and says why; one that works removes it', async () => {
  const { el, asked, toasts, run, revoke } = page([{ status: 503, body: { error: 'unavailable', message: 'the disk is full' } }, { status: 200, body: { ok: true } }]);
  run(`state.room = 'ops'; showToken(${TOKEN})`);

  await revoke();
  assert.deepEqual(asked.map(a => a.body), ['{"id":"a1"}']);
  assert.match(el('token-out').innerHTML, /tok-1/, 'still there to revoke again');
  assert.equal(run('state.token?.id'), 'a1');
  assert.deepEqual(toasts.at(-1), { msg: 'the disk is full', ok: false });

  await revoke();
  assert.equal(el('token-out').innerHTML, '');
  assert.equal(run('state.token'), null);
});

// The daemon accepts a revoke for any id, so one sent to another room reports success and
// leaves the invite valid.
test('a token that arrives after its room was left is shown and revoked only in its own room', async () => {
  const { el, asked, run, revoke } = page([{ status: 200, body: { ok: true } }]);
  run(`state.room = 'lab'; showToken(${TOKEN})`);
  assert.equal(el('token-out').innerHTML, '', 'not on the page of another room');
  assert.equal(run('state.token?.id'), 'a1', 'kept for its own room');

  run("state.room = 'ops'; showToken(state.token); state.room = 'lab'");
  await revoke();
  assert.match(asked[0].url, /\/rooms\/ops\/revoke_invite$/);
});
