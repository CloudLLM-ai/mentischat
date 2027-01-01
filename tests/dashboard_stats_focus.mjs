// Run with node --test tests/dashboard_stats_focus.mjs. The Stats page draws itself again every two
// seconds; the control or described mark that had the keyboard focus still has it afterwards.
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
  const handlers = {};
  // The page's one tooltip: written hidden with each draw.
  let tip;
  const document = {
    activeElement: body, documentElement: { clientWidth: 800, clientHeight: 600 },
    addEventListener: (name, fn) => { (handlers[name] ??= []).push(fn); },
    getElementById: id => (id === 'stats-tip' ? tip : app),
  };
  let controls = [], written = '';
  const control = (tag, text) => {
    const attrs = Object.fromEntries([...text.matchAll(/([a-z][\w-]*)(?:="([^"]*)")?/g)].map(m => [m[1], m[2] ?? '']));
    return {
      tagName: tag.toUpperCase(), id: attrs.id ?? '', attrs,
      dataset: Object.fromEntries(Object.entries(attrs).filter(([k]) => k.startsWith('data-'))
        .map(([k, v]) => [k.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase()), v])),
      getAttribute: name => attrs[name] ?? null,
      closest(selector) { return selector === '[data-stats-tip]' && 'data-stats-tip' in attrs ? this : null; },
      getBoundingClientRect: () => ({ left: 10, top: 100, width: 40, bottom: 130 }),
      focus() {
        if ('disabled' in attrs) return;
        document.activeElement = this;
        for (const fn of handlers.focusin ?? []) fn({ target: this });
      },
    };
  };
  const app = {
    addEventListener() {},
    get innerHTML() { return written; },
    set innerHTML(value) {
      written = value;
      tip = { hidden: true, textContent: '', style: {}, offsetWidth: 100, offsetHeight: 40 };
      if (controls.includes(document.activeElement)) document.activeElement = body;
      controls = [...value.matchAll(/<(button|a|div|g|tr|p|span)\b([^>]*)>/g)]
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
  const scale = name => actions.statsscale({ dataset: { scale: name } });
  return { context, document, state, controls: () => controls, find, press, scale, tip: () => tip };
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

// The minute chart and both rankings, with something in each.
function filled() {
  const p = page(), bucketMs = +new Date(2026, 2, 21, 11);
  const minute = i => ({ bucketMs: bucketMs + i * 60000, msgsSent: i + 1, msgsDelivered: i, directSent: 1, roomSent: i });
  const room = name => ({ room: name, msgsSent: 1, msgsDelivered: 1, bytesSent: 9, joins: 0 });
  p.state.stats.data.timeline = [0, 1, 2].map(minute);
  p.state.stats.data.topRooms = ['ops', 'studio'].map(room);
  p.state.stats.data.topAgents = [{ agent: 'Red', msgsSent: 1, msgsReceived: 1, wsConnects: 1, bytesSent: 9 }];
  p.context.renderStats();
  return p;
}
const described = (p, text) => p.controls().find(c => c.dataset.statsTip?.includes(text));
const holds = (p, text, message) => {
  assert.equal(p.document.activeElement, described(p, text), message);
  assert.equal(p.tip().hidden, false, `${message}: its tip shows`);
  assert.equal(p.tip().textContent, described(p, text).dataset.statsTip);
};

test('a focused bar, tile or row keeps the focus and its tip through a change of scale', () => {
  const p = filled();
  for (const text of ['2 sent · 1 direct · 1 in rooms · 1 delivered', 'bytes sent · peak', 'Room studio', 'Agent Red']) {
    p.state.stats.scale = 'Day';
    p.context.renderStats();
    described(p, text).focus();
    p.scale('Week');
    holds(p, text, text);
  }
});

test('a focused row follows its room when the ranking changes', () => {
  const p = filled();
  described(p, 'Room studio').focus();
  p.state.stats.data.topRooms.reverse();
  p.context.renderStats();
  holds(p, 'Room studio', 'the same room, now first');
});

test('the two-second poll waits for a focused mark, and Refresh redraws and returns to it', async () => {
  const p = filled(), { data, history } = p.state.stats;
  p.context.api = async path => structuredClone(path.startsWith('/stats/history') ? history : data);
  described(p, 'Room studio').focus();
  const row = p.document.activeElement;
  await p.context.loadStats();
  assert.equal(p.document.activeElement, row, 'not drawn again');
  await p.context.loadStats(true);
  assert.notEqual(p.document.activeElement, row, 'drawn again');
  holds(p, 'Room studio', 'Refresh');

  p.find('statsrefresh').focus();
  p.tip().hidden = true;
  const button = p.document.activeElement;
  await p.context.loadStats();
  assert.notEqual(p.document.activeElement, button, 'a focused button does not hold back the poll');
  assert.equal(p.document.activeElement, p.find('statsrefresh'));
});

test('a control that cannot act looks disabled', () => {
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /\.btn:disabled, \.btn\[aria-disabled="true"\] \{ opacity: 0\.5; cursor: not-allowed; \}/);
  assert.match(css, /\.btn:hover:not\(:disabled, \[aria-disabled="true"\]\)/);
  assert.match(css, /\.btn:active:not\(:disabled, \[aria-disabled="true"\]\)/);
});

test('L2: focusKey distinguishes data-win and data-scale so scale-list changes keep focus on the right button', () => {
  const p = page();
  // Distinct keys for every window and scale button.
  const winButtons = p.controls().filter(c => c.dataset.act === 'statswin');
  const scaleButtons = p.controls().filter(c => c.dataset.act === 'statsscale');
  assert.equal(winButtons.length, 4);
  assert.equal(scaleButtons.length, 2);
  assert.equal(new Set(winButtons.map(c => p.context.focusKey(c))).size, 4, 'each time window has its own focusKey');
  assert.equal(new Set(scaleButtons.map(c => p.context.focusKey(c))).size, 2, 'each scale has its own focusKey');

  // If historyScales changes between draws so an earlier scale disappears or shifts position,
  // focus still follows the exact data-scale button rather than DOM index.
  p.context.historyScales = () => ['Day', 'Week', 'Month'];
  p.context.renderStats();
  const weekBtn = p.controls().find(c => c.dataset.act === 'statsscale' && c.dataset.scale === 'Week');
  weekBtn.focus();
  assert.equal(p.document.activeElement, weekBtn);

  // Drop 'Day' from the available scales: 'Week' moves from index 1 to index 0, 'Month' is now index 1.
  p.context.historyScales = () => ['Week', 'Month'];
  p.context.renderStats();
  assert.equal(p.document.activeElement.dataset.scale, 'Week', 'focus stayed on Week despite DOM index shifting');

  // Restore ['Day', 'Week', 'Month']: 'Week' moves back to index 1, focus follows it there.
  p.context.historyScales = () => ['Day', 'Week', 'Month'];
  p.context.renderStats();
  assert.equal(p.document.activeElement.dataset.scale, 'Week', 'focus followed Week back to index 1');
});
