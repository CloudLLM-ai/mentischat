// Run with node --test tests/dashboard_activity.mjs. The Activity feed's message reader: every
// row is a button that opens the whole message in a panel of its own, the panel survives the
// feed redrawing under it, and the text goes in as text, never as markup.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

/** The page's script over stub elements, one per id; `fetch` answers with `reply`. */
function page(reply = () => new Promise(() => {})) {
  const nodes = new Map();
  const node = id => {
    if (!nodes.has(id)) {
      nodes.set(id, {
        id, hidden: false, innerHTML: '', textContent: '', value: '', dataset: {}, draws: 0,
        addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; },
        replaceChildren() { this.innerHTML = ''; }, contains() { return false; }, focus() {},
        setAttribute() {}, classList: { toggle() {} },
      });
    }
    return nodes.get(id);
  };
  const context = vm.createContext({
    document: { getElementById: node, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location: { hash: '' }, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) },
    fetch: async (url) => {
      const out = await reply(url);
      return { status: out.status ?? 200, ok: (out.status ?? 200) < 400, statusText: '', text: async () => JSON.stringify(out.body) };
    },
  });
  vm.runInContext(script, context);
  return { context, state: vm.runInContext('state', context), node, run: code => vm.runInContext(code, context) };
}

const SENT = { seq: 7, kind: 'sent', at: '2026-12-27T10:00:00.000Z', from: 'Vega', room: 'lobby', id: 41, bytes: 90, signed: true, encrypted: false, preview: 'first <line>…' };

test('every feed row is a button that names whether it is open', () => {
  const { context, state } = page();
  state.previews = true;
  let row = context.eventRow(SENT, false);
  assert.match(row, /<button type="button" class="feed-row" data-act="openmsg" data-seq="7" aria-expanded="false"/);
  assert.match(row, /first &lt;line&gt;…/, 'the preview is escaped');
  state.openMsg = { seq: 7, event: SENT };
  row = context.eventRow(SENT, false);
  assert.match(row, /<li class=" open">/);
  assert.match(row, /aria-expanded="true"/);
});

test('the first-line setting still decides what a row shows', () => {
  const { context, state } = page();
  state.previews = false;
  const row = context.eventRow({ ...SENT, preview: undefined }, false);
  assert.match(row, /text hidden/);
});

test('the whole text is handed over as text, with every line and space, and names are escaped', () => {
  const { context } = page();
  const body = 'line one\n\n  <b>indented</b> & more  \nlast';
  const v = context.messageView({
    event: SENT,
    message: { id: '41', from: 'Ve<ga', room: 'lobby', createdAt: SENT.at, text: body, signed: true, verified: true, encrypted: false, hidden: false },
  }, 'Operator');
  assert.equal(v.text, body);
  assert.equal(v.note, '');
  assert.doesNotMatch(v.head, /<b>indented/, 'the body is not in the markup');
  assert.match(v.head, /Ve&lt;ga/);
  assert.match(v.head, /<span class="room">lobby<\/span>/);
  assert.match(v.head, /#41/);
  assert.match(v.head, /signed, verified/);
  assert.match(v.head, /data-act="closemsg"/);
});

test('an encrypted message, hidden text, loading and a gone message each say why there is no text', () => {
  const { context } = page();
  const sealed = context.messageView({ event: { ...SENT, encrypted: true }, message: { id: '41', from: 'Vega', room: 'vault', encrypted: true, signed: true, verified: true, text: null } });
  assert.equal(sealed.text, null);
  assert.match(sealed.note, /End-to-end encrypted/);
  assert.match(sealed.head, /end-to-end encrypted/);
  const hidden = context.messageView({ event: SENT, message: { id: '41', from: 'Vega', room: 'lobby', text: null, hidden: true, signed: true, verified: false } });
  assert.equal(hidden.text, null);
  assert.match(hidden.note, /previews are off/);
  assert.match(hidden.head, /signed, not verified/);
  const loading = context.messageView({ event: SENT, loading: true });
  assert.match(loading.note, /Loading/);
  assert.match(loading.head, /Vega/);
  const gone = context.messageView({ event: SENT, error: 'This message is no longer held by the daemon.' });
  assert.match(gone.note, /no longer held/);
});

test('a row opens its message, keeps it open while the feed redraws, and a second click closes it', async () => {
  const body = 'all\nof it';
  const asked = [];
  const { state, node, run } = page(url => {
    if (!url.includes('/messages/')) return new Promise(() => {});
    asked.push(url);
    return { body: { id: '41', from: 'Vega', room: 'lobby', createdAt: SENT.at, text: body, signed: true, verified: true, encrypted: false, hidden: false } };
  });
  state.view = 'activity';
  state.feed = [SENT];
  run('ACTIONS.openmsg({ dataset: { seq: "7" } })');
  assert.equal(state.openMsg.seq, 7);
  assert.equal(state.openMsg.loading, true);
  for (let i = 0; i < 5 && state.openMsg.loading; i++) await new Promise(r => setImmediate(r));
  assert.deepEqual(asked, ['/dashboard/api/messages/41?room=lobby']);
  assert.equal(state.openMsg.message.text, body);
  assert.equal(node('msg-detail').hidden, false);
  assert.equal(node('msg-detail-body').textContent, body, 'set as text');
  assert.doesNotMatch(node('msg-detail').innerHTML, /of it/, 'never as markup');

  // New events arrive: the feed redraws, the open message stays as it was.
  const panel = node('msg-detail').innerHTML;
  state.feed.push({ ...SENT, seq: 8, id: 42 });
  run('drawFeed(8)');
  assert.equal(state.openMsg.seq, 7);
  assert.equal(node('msg-detail').innerHTML, panel);

  run('ACTIONS.openmsg({ dataset: { seq: "7" } })');
  assert.equal(state.openMsg, null);
  assert.equal(node('msg-detail').hidden, true);
});

test('a room is found by its name, with or without a hash', () => {
  const { context, state } = page();
  const shown = filter => {
    state.filter = filter;
    state.kind = 'all';
    return context.matches(SENT);
  };
  for (const filter of ['lobby', '#lobby', 'LOB', '#lob', 'vega']) assert.ok(shown(filter), filter);
  for (const filter of ['ops', '#ops', '#']) assert.ok(!shown(filter), filter);
  state.filter = '#';
  assert.ok(!context.matches({ ...SENT, room: undefined, to: 'Nova' }), 'a hash alone finds no direct message');
});
