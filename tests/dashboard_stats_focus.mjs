// Run with node --test tests/dashboard_stats_focus.mjs. The Stats page draws itself again every two
// seconds; the control that had the keyboard focus still has it afterwards.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];
const hour = 3600000;

// The page on Stats, with 20 days of history, and as much DOM as focus needs: writing the page
// makes new controls, the focus leaves with the old ones, and a disabled control takes none.
function page() {
  const body = { tagName: 'BODY' };
  const document = { activeElement: body, addEventListener() {}, getElementById: () => app };
  let controls = [], written = '';
  const control = (tag, text) => {
    const attrs = Object.fromEntries([...text.matchAll(/([a-z][\w-]*)(?:="([^"]*)")?/g)].map(m => [m[1], m[2] ?? '']));
    return {
      tagName: tag.toUpperCase(), id: attrs.id ?? '', attrs,
      dataset: Object.fromEntries(Object.entries(attrs).filter(([k]) => k.startsWith('data-')).map(([k, v]) => [k.slice(5), v])),
      getAttribute: name => attrs[name] ?? null,
      closest: () => null,
      focus() { if (!('disabled' in attrs)) document.activeElement = this; },
    };
  };
  const app = {
    addEventListener() {},
    get innerHTML() { return written; },
    set innerHTML(value) {
      written = value;
      if (controls.includes(document.activeElement)) document.activeElement = body;
      controls = [...value.matchAll(/<(button|a|div)\b([^>]*)>/g)]
        .filter(([, tag, rest]) => tag === 'button' || /\s(href|tabindex)=/.test(rest))
        .map(([, tag, rest]) => control(tag, rest));
    },
    querySelectorAll: () => controls,
    contains: el => controls.includes(el),
  };
  const context = vm.createContext({
    document, window: { addEventListener() {} }, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  const actions = vm.runInContext('ACTIONS', context);
  const nowMs = +new Date(2026, 2, 21, 12);
  state.view = 'stats';
  state.stats = {
    window: '24h', scale: 'Day', page: 0, error: null,
    data: {
      persistent: true, dbBytes: 4096, daemonStarts: 1, timeline: [], topAgents: [], recentEvents: [],
      totals: { msgsSent: 3, roomSent: 2, directSent: 1, msgsDelivered: 3, wsPushes: 1, bytesSent: 90, peakMsgsPerMin: 2 },
      topRooms: [{ room: 'ops', msgsSent: 1, msgsDelivered: 1, bytesSent: 9, joins: 0 }],
    },
    history: {
      persistent: true, firstMs: nowMs - 19 * 24 * hour, nowMs,
      hours: Array.from({ length: 20 }, (_, i) => [nowMs - (19 - i) * 24 * hour, 1, 1, 0]),
    },
  };
  context.renderStats();
  const find = act => controls.find(c => c.dataset.act === act);
  // As the page's click listener does.
  const press = act => actions[act](find(act), {});
  return { context, document, state, controls: () => controls, find, press };
}

const same = c => [c.tagName, JSON.stringify(c.attrs)];

test('every control on Stats still has the focus after a redraw', () => {
  const p = page();
  assert.ok(p.controls().length >= 9, 'time spans, Refresh, groupings, Older, Newer and the tables');
  for (let i = 0; i < p.controls().length; i++) {
    const before = p.controls()[i];
    before.focus();
    assert.equal(p.document.activeElement, before, same(before));
    p.context.renderStats();
    assert.notEqual(p.document.activeElement, before, 'the page was drawn again');
    assert.equal(p.document.activeElement, p.controls()[i], same(before));
  }
});

test('Older and Newer keep the focus when there is nothing further, say so, and do nothing', () => {
  const p = page();
  p.find('statsolder').focus();
  p.press('statsolder');
  assert.equal(p.state.stats.page, 1);
  assert.equal(p.document.activeElement, p.find('statsolder'), 'Older keeps the focus at the oldest page');
  assert.equal(p.find('statsolder').getAttribute('aria-disabled'), 'true');
  p.press('statsolder');
  assert.equal(p.state.stats.page, 1, 'no page past the oldest');

  p.find('statsnewer').focus();
  p.press('statsnewer');
  assert.equal(p.state.stats.page, 0);
  assert.equal(p.document.activeElement, p.find('statsnewer'), 'Newer keeps the focus at the newest page');
  assert.equal(p.find('statsnewer').getAttribute('aria-disabled'), 'true');
  p.press('statsnewer');
  assert.equal(p.state.stats.page, 0);
});

test('a control that cannot act looks disabled', () => {
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /\.btn:disabled, \.btn\[aria-disabled="true"\] \{ opacity: 0\.5; cursor: not-allowed; \}/);
  assert.match(css, /\.btn:hover:not\(:disabled, \[aria-disabled="true"\]\)/);
  assert.match(css, /\.btn:active:not\(:disabled, \[aria-disabled="true"\]\)/);
});
