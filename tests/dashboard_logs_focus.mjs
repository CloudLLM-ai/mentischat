// Run with node --test tests/dashboard_logs_focus.mjs. The Logs page reads the daemon's log again
// every two seconds; the line that had the keyboard focus still has it afterwards.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

// The page on Logs, and as much DOM as focus needs: writing the list makes new lines, and the focus
// leaves with the old ones.
function page(lines) {
  const body = { tagName: 'BODY' };
  const document = { activeElement: body, addEventListener() {}, getElementById: id => ({ 'log-list': list, 'log-count': count })[id] ?? app };
  let written = '';
  const count = { textContent: '' };
  const line = text => {
    const attrs = Object.fromEntries([...text.matchAll(/([a-z][\w-]*)="([^"]*)"/g)].map(m => [m[1], m[2]]));
    return {
      tagName: 'LI', id: '', attrs,
      dataset: Object.fromEntries(Object.entries(attrs).filter(([k]) => k.startsWith('data-')).map(([k, v]) => [k.slice(5), v])),
      getAttribute: name => attrs[name] ?? null,
      closest: () => null,
      focus() { if ('tabindex' in attrs) document.activeElement = this; },
    };
  };
  const list = {
    writes: 0, children: [],
    get innerHTML() { return written; },
    set innerHTML(value) {
      written = value;
      this.writes++;
      if (this.children.includes(document.activeElement)) document.activeElement = body;
      this.children = [...value.matchAll(/<li\b[^>]*>/g)].map(([tag]) => line(tag));
    },
    contains(el) { return this.children.includes(el); },
  };
  const app = { addEventListener() {}, querySelectorAll: () => list.children, contains: el => list.contains(el) };
  const context = vm.createContext({
    document, window: { addEventListener() {} }, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.view = 'logs';
  Object.assign(state.logs, { lines, level: 'all', filter: '', error: null });
  const draw = (next = state.logs.lines) => { state.logs.lines = next; vm.runInContext('drawLogs()', context); };
  draw();
  // The words of the line that has the focus and how many lines are older than it.
  const focused = () => {
    const at = list.children.indexOf(document.activeElement);
    return at < 0 ? null : [state.logs.shown[at], list.children.length - 1 - at];
  };
  return { document, body, list, state, draw, focused, focus: at => list.children[at].focus() };
}

const log = (n, what = `message ${n}`) => `2026-12-31T10:00:0${n}.000Z  INFO ${what}`;

test('the focused line keeps the focus while lines arrive above it', () => {
  const p = page([log(3), log(2), log(1)]);
  p.focus(1);
  p.draw([log(5), log(4), log(3), log(2), log(1)]);
  assert.deepEqual(p.focused(), [log(2), 1]);
});

test('identical lines are told apart', () => {
  const twin = log(2, 'mcp tool tool="register"');
  const p = page([twin, twin, log(1)]);
  p.focus(1);
  p.draw([twin, twin, twin, log(1)]);
  assert.deepEqual(p.focused(), [twin, 1], 'the older of the first two, not the one now second');
  p.focus(0);
  p.draw([log(3), ...p.state.logs.lines]);
  assert.deepEqual(p.focused(), [twin, 3]);
});

test('a list with nothing new is not written again, so the line is not read out again', () => {
  const p = page([log(2), log(1)]);
  p.focus(0);
  const writes = p.list.writes;
  p.draw([log(2), log(1)]);
  assert.equal(p.list.writes, writes);
});

test('a line that has left the list passes the focus to the one in its place', () => {
  const p = page([log(3), log(2), log(1)]);
  p.focus(2);
  p.draw([log(4), log(3), log(2)]);
  assert.deepEqual(p.focused(), [log(2), 0], 'the buffer dropped the oldest line: the one now last');
  p.draw([log(5)]);
  assert.deepEqual(p.focused(), [log(5), 0], 'a shorter list: its last line');
  p.document.activeElement = p.body;
  p.draw([log(6), log(5)]);
  assert.equal(p.focused(), null, 'a focus that was not on a line is not taken');
});

test('the list comes back after an error, even when its lines are the same', () => {
  const p = page([log(1)]);
  p.state.logs.error = 'the daemon did not answer';
  p.draw();
  assert.match(p.list.innerHTML, /did not answer/);
  p.state.logs.error = null;
  p.draw();
  assert.equal(p.list.children.length, 1);
  assert.match(p.list.innerHTML, /message 1/);
});
