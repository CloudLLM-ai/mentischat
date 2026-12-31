// Exercise the shipped Stats functions in a browser time zone with DST.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

process.env.TZ = 'America/Denver';
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const app = { addEventListener() {}, querySelectorAll: () => [] };
const page = vm.createContext({
  document: { getElementById: () => app, addEventListener() {} },
  window: { addEventListener() {} }, location: {}, setInterval() {},
  fetch: () => new Promise(() => {}), localStorage: { getItem: () => null },
});
vm.runInContext(html.split('<script>')[1].split('</script>')[0], page);
const hour = 3600000;
const local = (month, day, h = 0) => +new Date(2025, month - 1, day, h);

test('scales unlock in order as the retained history grows', () => {
  const first = local(1, 31);
  for (const [days, count] of [[20/24, 0], [3, 1], [10, 2], [40, 3], [400, 4]]) {
    assert.deepEqual([...page.historyScales(first, first + days * 24 * hour)],
      ['Day', 'Week', 'Month', 'Year'].slice(0, count));
  }
  assert.equal(page.historyScales(first, local(2, 28, 1)).length, 3);
});

test('local midnight, Monday, month and year boundaries survive short and long days', () => {
  const hours = [local(2,28,23), local(3,1), local(3,9,1), local(3,9,3), local(3,9,23), local(3,10)]
    .map(ms => [ms, 1, 1, 0]);
  const totals = scale => Array.from(page.historyPeriods(hours, local(3,10), scale), p => p.sent);
  assert.deepEqual(totals('Day'), [1,1,0,0,0,0,0,0,0,3,1]);
  assert.deepEqual(totals('Week'), [2,3,1]);
  assert.deepEqual(totals('Month'), [1,5]);
  assert.deepEqual(totals('Year'), [6]);
  const fall = local(11,2,1);
  const repeated = [fall, fall + hour, local(11,3)].map(ms => [ms,2,1,1]);
  assert.deepEqual(Array.from(page.historyPeriods(repeated, local(11,3), 'Day'), p => p.sent), [4,2]);
  assert.deepEqual(Array.from(page.historyPeriods(hours, +new Date(2026,0,1), 'Year'), p => p.sent), [6,0]);
});

test('latest comparison labels partial totals and avoids division by zero', () => {
  const nowMs = local(3,10,12);
  const chart = (days, prev, current, scale) => page.renderHistory({ scale, history: {
    persistent: true, firstMs: nowMs - days*24*hour, nowMs,
    hours: [[nowMs-days*24*hour,1,1,0],[local(3,9),prev,prev,0],[local(3,10),current,0,current]],
  }});
  assert.match(chart(3,100,118), /\+18% on yesterday/);
  assert.match(chart(10,100,95,'Week'), /−5% on last week/);
  assert.match(chart(3,0,2), /0 yesterday/);
  assert.doesNotMatch(chart(3,0,0), /NaN|Infinity/);
  assert.match(chart(3,100,0), /so far/);
  assert.match(chart(20/24,0,0), /20 hours/);
  assert.doesNotMatch(chart(20/24,0,0), /aria-pressed/);
  assert.match(chart(400,1,2), /aria-pressed="true">Day/);
  assert.match(chart(400,1,2), />Year</);
  assert.match(page.renderHistory({history:{persistent:false}}), /memory/);
});

test('browse older days, return to the latest, and switch to years without refetching', () => {
  const stats = vm.runInContext('state.stats', page);
  const actions = vm.runInContext('ACTIONS', page);
  stats.data = { totals: {}, timeline: [] };
  const nowMs = local(3,10,12);
  const firstMs = nowMs - 400 * 24 * hour;
  stats.history = { persistent: true, firstMs, nowMs, hours: [[firstMs,1,1,0],[nowMs,7,2,5]] };
  actions.statsolder();
  assert.doesNotMatch(app.innerHTML, /7 sent · 2 direct/);
  actions.statsnewer();
  assert.match(app.innerHTML, /7 sent · 2 direct · 5 in rooms/);
  actions.statsolder();
  actions.statsscale({dataset: {scale: 'Year'}});
  assert.match(app.innerHTML, /This year so far · 7 sent/);
  assert.match(app.innerHTML, /aria-pressed="true">Year/);
});
