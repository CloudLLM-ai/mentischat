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
  const chart = (days, prev, current, scale, prevAt = local(3,9)) => page.renderHistory({ scale, history: {
    persistent: true, firstMs: nowMs - days*24*hour, nowMs,
    hours: [[nowMs-days*24*hour,1,1,0],[prevAt,prev,prev,0],[local(3,10),current,0,current]],
  }});
  assert.match(chart(3,100,118), /\+18% on yesterday up to 12:00/);
  assert.match(chart(10,100,95,'Week',local(3,3)), /−5% on last week up to Mon 12:00/);
  assert.match(chart(3,0,2), /none yesterday up to 12:00/);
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

test('a period in progress is compared with the previous one up to the same point', () => {
  // Noon: yesterday had 10 by noon and 90 after; today has 11 so far.
  const nowMs = local(3,10,12);
  const html = page.renderHistory({ history: { persistent: true, firstMs: local(3,8), nowMs, hours: [
    [local(3,8),5,5,0], [local(3,9,9),10,10,0], [local(3,9,18),90,90,0], [local(3,10,8),11,0,11],
  ]}});
  assert.match(html, /Today so far · 11 sent · \+10% on yesterday up to 12:00/);
  assert.doesNotMatch(html, /−89%/);
});

test('the comparison uses completed hours matched by local clock time', () => {
  const view = (nowMs, firstMs, hours, scale) =>
    page.renderHistory({ scale, history: { persistent: true, firstMs, nowMs, hours } });
  // A daylight-saving morning (March 9, 2025 is 23 hours long): yesterday's noon is 12:00, not 13:00.
  const dst = view(local(3,10,12), local(3,7), [
    [local(3,7),1,1,0], [local(3,9,9),10,10,0], [local(3,9,12),90,90,0], [local(3,10,8),11,0,11],
  ]);
  assert.match(dst, /\+10% on yesterday up to 12:00/);
  // A minute past the hour: the hour in progress is left out on both sides.
  const partial = view(local(3,20,9) + 60000, local(3,17), [
    [local(3,17),1,1,0], [local(3,19,8),10,10,0], [local(3,19,9),90,90,0], [local(3,20,8),11,0,11],
  ]);
  assert.match(partial, /\+10% on yesterday up to 09:00/);
  // March 31 has no February counterpart: the whole of February is the comparison.
  const monthEnd = view(local(3,31,12), local(1,5), [
    [local(1,5),1,1,0], [local(2,10),10,10,0], [local(3,1),10,0,10],
  ], 'Month');
  assert.match(monthEnd, /0% on last month up to/);
  assert.doesNotMatch(monthEnd, /−50%/);
  // The first hour of a day has nothing completed yet to compare.
  const early = view(local(3,20,0) + 600000, local(3,17), [[local(3,17),1,1,0], [local(3,20,0),4,0,4]]);
  assert.match(early, /Today so far · 4 sent/);
  assert.doesNotMatch(early, /% on|none yesterday/);
});

test('rows from a clock that once ran decades behind do not stall the page', () => {
  const nowMs = local(3,10,12);
  const t0 = Date.now();
  const html = page.renderHistory({ history: { persistent: true, firstMs: 0, nowMs,
    hours: [[0,1,1,0], [local(3,8),2,2,0], [local(3,10,8),3,0,3]] } });
  assert.ok(Date.now() - t0 < 500, 'rendered in under half a second');
  assert.match(html, /Today so far · 3 sent/);
});

test('local intervals, minute deliveries and legend explain exact counts', () => {
  const start = local(12,31,14);
  assert.match(page.intervalTip(start, hour, 1234, 34, 1200, true),
    /Wed,? 31 Dec 2025, 14:00–15:00 · still counting · 1,234 sent · 34 direct · 1,200 in rooms/);
  const svg = page.renderTimelineSvg([{bucketMs: start, msgsSent: 9, directSent: 7, roomSent: 2, msgsDelivered: 15}]);
  assert.match(svg, /14:00–14:01 · 9 sent · 7 direct · 2 in rooms · 15 delivered/);
  assert.match(svg, /Deliveries to individual recipients/);
});

test('day bars and comparison distinguish live totals from completed hours', () => {
  const chart = page.renderHistory({history: {persistent: true, firstMs: local(3,8), nowMs: local(3,10,12)+60000,
    hours: [[local(3,8),5,5,0],[local(3,9),10,10,0],[local(3,10),11,0,11],[local(3,10,12),2,1,1]]}});
  assert.match(chart, /9 Mar 2025 · 10 sent · 10 direct · 0 in rooms/);
  assert.match(chart, /10 Mar 2025 · still counting · 13 sent · 1 direct · 12 in rooms/);
  assert.match(chart, /11 vs 10.*yesterday.*12:00.*same local clock point/i);
  assert.match(chart, /Direct messages sent to one agent/);
  assert.match(chart, /<g tabindex="0" aria-describedby="stats-tip"/);
});

test('overlay clears the pointer and clamps to both edges and the top', () => {
  const place = (x,y) => page.statsTipPosition(x,y,200,60,320,480);
  assert.equal(place(0,0).left, 8);
  assert.equal(place(320,0).left, 112);
  assert.ok(place(160,5).top > 5);
  assert.ok(place(160,480).top + 60 < 480);
});

test('focus shows a description, Escape dismisses it and tapping elsewhere closes it', () => {
  const handlers = {};
  const tip = {hidden: true, style: {}, offsetWidth: 120, offsetHeight: 50};
  const mark = {dataset: {statsTip: 'Room messages'}, closest: () => mark,
    getBoundingClientRect: () => ({left: 20, width: 40, top: 100, bottom: 130})};
  page.document.getElementById = id => id === 'stats-tip' ? tip : app;
  Object.assign(page.window, {innerWidth: 320, innerHeight: 480});
  page.document.documentElement = {clientWidth: 305, clientHeight: 480};
  page.bindStatsTips({addEventListener: (name, fn) => { handlers[name] = fn; }});
  handlers.focusin({target: mark});
  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, 'Room messages');
  handlers.keydown({key: 'Escape'});
  assert.equal(tip.hidden, true);
  handlers.pointerdown({target: mark, pointerType: 'touch', clientX: 300, clientY: 100});
  assert.equal(tip.style.left, '177px', 'clear the scrollbar and the gutter');
  assert.equal(tip.hidden, false);
  handlers.pointerdown({target: {closest: () => null}});
  assert.equal(tip.hidden, true);
});

test('tiles, rankings and gauges describe unrounded values and escape names', () => {
  const stats = vm.runInContext('state.stats', page);
  stats.data = {totals: {bytesSent: 4321, latency: {samples: 3, buckets: [2,1]}},
    topRooms: [{room: 'A&B', msgsSent: 1234, msgsDelivered: 2345, bytesSent: 3456, joins: 5}]};
  page.renderStats();
  assert.match(app.innerHTML, /id="stats-tip" role="tooltip" hidden/);
  assert.match(app.innerHTML, /4,321 bytes sent/);
  assert.match(app.innerHTML, /Room A&amp;B · 1,234 sent · 2,345 delivered · 3,456 bytes · 5 joins/);
  assert.match(app.innerHTML, /Delivery time &lt;1ms · 2 of 3 deliveries/);
});
