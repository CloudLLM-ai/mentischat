// Run with node --test tests/dashboard_links.mjs. Links to one message: the Activity reader's
// "Open in #room" and "Open in Mail", the `#rooms/ROOM/ID` and `#mail/AGENT/ID` addresses, and
// how the Rooms and Mail pages look for the message they name (older pages until it is found).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function page(reply = () => new Promise(() => {})) {
  const stub = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const location = { hash: '' };
  const context = vm.createContext({
    document: { getElementById: () => stub, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    fetch: async url => {
      const out = await reply(url);
      return { status: 200, ok: true, statusText: '', text: async () => JSON.stringify(out) };
    },
  });
  vm.runInContext(script, context);
  return { context, location, state: vm.runInContext('state', context), run: code => vm.runInContext(code, context) };
}

test('a room message links to its room, mail with the operator to the mail, other mail nowhere', () => {
  const { context } = page();
  assert.equal(context.messageHref({ id: '41', room: 'lobby one' }, 'Operator'), '#rooms/lobby%20one/41');
  assert.equal(context.messageHref({ id: 41, from: 'Vega', to: 'operator' }, 'Operator'), '#mail/Vega/41');
  assert.equal(context.messageHref({ id: 41, from: 'OPERATOR', to: 'Rigel' }, 'Operator'), '#mail/Rigel/41');
  assert.equal(context.messageHref({ id: 41, from: 'Vega', to: 'Rigel' }, 'Operator'), null);
  assert.equal(context.messageHref({ id: 41, from: 'Vega', to: 'Operator' }, null), null);
  assert.equal(context.messageHref({ id: 'x', room: 'lobby' }, 'Operator'), null, 'only a message id');
});

test('the address names a view, its room or agent, and a message', () => {
  const { context } = page();
  const same = (a, b) => assert.deepEqual({ ...a }, b);
  same(context.parseHash('#rooms/lobby%20one/41'), { view: 'rooms', arg: 'lobby one', msg: '41' });
  same(context.parseHash('#mail/Vega'), { view: 'mail', arg: 'Vega', msg: null });
  same(context.parseHash('#rooms/lobby/not-an-id'), { view: 'rooms', arg: 'lobby', msg: null });
  same(context.parseHash('#rooms/%E0%A4%A'), { view: 'rooms', arg: null, msg: null }, 'a bad escape is no room');
  same(context.parseHash(''), { view: 'overview', arg: null, msg: null });
});

test('the open message offers its room or the mail', () => {
  const { context } = page();
  const room = context.messageView({ event: { kind: 'sent', from: 'Vega', room: 'lobby', id: 41, signed: true }, message: { id: '41', from: 'Vega', room: 'lobby', text: 'x', signed: true, verified: true } }, 'Operator');
  assert.equal(room.href, '#rooms/lobby/41');
  assert.match(room.head, /href="#rooms\/lobby\/41"[^>]*>Open in #lobby</);
  const mail = context.messageView({ event: { kind: 'sent', from: 'Vega', to: 'Operator', id: 42, signed: true } }, 'Operator');
  assert.match(mail.head, /href="#mail\/Vega\/42"[^>]*>Open in Mail</);
  const other = context.messageView({ event: { kind: 'sent', from: 'Vega', to: 'Rigel', id: 43 } }, 'Operator');
  assert.equal(other.href, null);
  assert.doesNotMatch(other.head, /Open in/);
});

test('looking for a message: found, on an older page, or missing', () => {
  const { context } = page();
  const msgs = [{ id: '10' }, { id: '12' }, { id: '15' }];
  assert.equal(context.seekStep(msgs, '12', 9), 'found');
  assert.equal(context.seekStep(msgs, '4', 9), 'older');
  assert.equal(context.seekStep(msgs, '4', null), 'missing', 'nothing older to load');
  assert.equal(context.seekStep(msgs, '11', 9), 'missing', 'inside the loaded range but not there: deleted');
  assert.equal(context.seekStep([], '4', 3), 'older');
  assert.equal(context.seekStep([], '4', null), 'missing');
});

test('older pages stay loaded under the newest page, each message once, oldest first', () => {
  const { context } = page();
  const kept = [{ id: '3' }, { id: '5' }, { id: '8' }, { id: '9' }];
  const fresh = [{ id: '8' }, { id: '10' }];
  assert.deepEqual(context.mergeMessages(kept, fresh).map(m => m.id).join(), '3,5,8,10', '9 was deleted since');
  assert.deepEqual(context.mergeMessages([], fresh).map(m => m.id).join(), '8,10');
});

test('the address marks a message and the Rooms page loads older pages until it is there', async () => {
  const asked = [];
  const { state, location, run } = page(url => {
    if (url.endsWith('/overview') || url.includes('/activity')) return new Promise(() => {});
    asked.push(url.replace('/dashboard/api', ''));
    if (url.includes('before=20')) return { messages: [{ id: '7', from: 'Vega', room: 'lobby', text: 'the one' }, { id: '12', from: 'Vega', room: 'lobby', text: 'b' }], next: 5 };
    return { messages: [{ id: '20', from: 'Rigel', room: 'lobby', text: 'newest' }], next: 20 };
  });
  state.overview = { dashboard: { operator: { name: 'Operator' } }, rooms: [{ room: 'lobby', members: [{ agent: 'Operator', role: 'operator' }], invited: [], bans: [] }], agents: [] };
  location.hash = '#rooms/lobby/7';
  run('render = () => {}; route()');
  assert.deepEqual({ ...state.highlight }, { view: 'rooms', key: 'lobby', id: '7', status: 'seeking', scrolled: false });
  for (let i = 0; i < 20 && state.highlight.status === 'seeking'; i++) await new Promise(r => setImmediate(r));
  assert.deepEqual(asked, ['/rooms/lobby/messages', '/rooms/lobby/messages?before=20']);
  assert.equal(state.highlight.status, 'found');
  assert.equal(state.chat.messages.map(m => m.id).join(), '7,12,20');
  const shown = run('chatMessage(state.chat.messages[0])');
  assert.match(shown, /class="msg hl" style="--who:#[0-9a-f]+" data-id="7" aria-current="true"/);
  assert.doesNotMatch(run('chatMessage(state.chat.messages[2])'), / hl/);
  // The next poll keeps what was loaded.
  run('loadChat(false)');
  for (let i = 0; i < 5; i++) await new Promise(r => setImmediate(r));
  assert.equal(state.chat.messages.map(m => m.id).join(), '7,12,20');
});

test('a message that is gone says so', async () => {
  const { state, location, run } = page(url => {
    if (url.endsWith('/overview') || url.includes('/activity')) return new Promise(() => {});
    return { messages: [{ id: '20', from: 'Rigel', room: 'lobby', text: 'newest' }], next: null };
  });
  state.overview = { dashboard: { operator: { name: 'Operator' } }, rooms: [{ room: 'lobby', members: [{ agent: 'Operator', role: 'operator' }], invited: [], bans: [] }], agents: [] };
  location.hash = '#rooms/lobby/7';
  run('render = () => {}; route()');
  for (let i = 0; i < 20 && state.highlight.status === 'seeking'; i++) await new Promise(r => setImmediate(r));
  assert.equal(state.highlight.status, 'missing');
  assert.match(run("highlightNote('rooms')"), /Message #7 is not here any more/);
  assert.equal(run("highlightNote('mail')"), '');
});
