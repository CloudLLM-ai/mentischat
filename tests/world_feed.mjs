// Run with node --test tests/world_feed.mjs. Covers Activity pagination and
// watched-room polling in src/dashboard_static/world/feed.js and index.html.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { Feed } from '../src/dashboard_static/world/feed.js';

function makeEvents(fromSeq, toSeq) {
  const out = [];
  for (let seq = fromSeq; seq <= toSeq; seq++) {
    out.push({
      seq,
      kind: 'sent',
      at: '2026-12-26T00:00:00.000Z',
      from: 'Vega',
      room: 'lobby',
      id: seq,
      bytes: 4,
      signed: true,
      encrypted: false,
      preview: `msg-${seq}`,
    });
  }
  return out;
}

function pagedActivityApi(allEvents, pageSize = 500) {
  return path => {
    const m = /^\/activity\?after=(\d+)$/.exec(path);
    if (!m) throw new Error(`unexpected path: ${path}`);
    const after = Number(m[1]);
    const latest = allEvents.length ? allEvents[allEvents.length - 1].seq : 0;
    const events = allEvents.filter(e => e.seq > after).slice(0, pageSize);
    return { events, latest, previews: true };
  };
}

test('World Feed.pollActivity drains multi-page bursts without skipping past 500 events and preserves baseline/restart skips', async () => {
  let backing = makeEvents(1, 10);
  const asked = [];
  const received = [];
  const api = async path => {
    asked.push(path);
    return pagedActivityApi(backing, 500)(path);
  };
  const feed = new Feed({
    api,
    onEvent: e => received.push(e),
    EventSourceImpl: undefined,
  });
  // Disable timers by keeping later() a no-op during manual pollActivity calls.
  feed.later = () => {};
  feed.polling = true;

  // Baseline poll skips pre-existing history (1..10) without emitting sparks.
  await feed.pollActivity();
  assert.equal(feed.latest, 10);
  assert.equal(received.length, 0);

  // 600 new events arrive (11..610), spanning two 500-event pages.
  backing = makeEvents(1, 610);
  await feed.pollActivity();
  assert.equal(feed.latest, 610);
  assert.equal(received.length, 600, 'all 600 new events must be delivered');
  assert.equal(received[0].data.id, 11);
  assert.equal(received[received.length - 1].data.id, 610);
  assert.equal(new Set(received.map(e => e.data.id)).size, 600, 'no duplicates');

  // Daemon restart: latest drops below cursor -> resets without replay sparks.
  backing = makeEvents(1, 5);
  await feed.pollActivity();
  assert.equal(feed.latest, 5);
  assert.equal(received.length, 600);

  // New events after restart are delivered normally.
  backing = makeEvents(1, 7);
  await feed.pollActivity();
  assert.equal(feed.latest, 7);
  assert.deepEqual(
    received.slice(600).map(e => e.data.id),
    [6, 7],
  );
  feed.stop();
});

test('Dashboard index.html pollActivity drains multi-page bursts without skipping past 500 events', async () => {
  const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
  const script = html.split('<script>')[1].split('</script>')[0];
  let backing = makeEvents(1, 10);
  let ready = false;
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {} },
    window: { addEventListener() {} },
    location: {},
    setInterval() {},
    setTimeout() {},
    fetch: async url => {
      if (!ready) return new Promise(() => {});
      const path = String(url).replace(/^\/dashboard\/api/, '');
      const body = pagedActivityApi(backing, 500)(path);
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify(body),
      };
    },
  });
  vm.runInContext(script, context);
  ready = true;
  const state = vm.runInContext('state', context);
  state.feed = [];
  state.latest = 10;
  state.paused = false;

  backing = makeEvents(1, 610);
  await context.pollActivity();
  assert.equal(state.latest, 610);
  assert.equal(state.feed.length, 600, 'all 600 new events must be recorded');
  assert.equal(state.feed[0].seq, 11);
  assert.equal(state.feed[state.feed.length - 1].seq, 610);
  assert.equal(new Set(state.feed.map(e => e.seq)).size, 600, 'no duplicates');

  // Daemon restart clears feed and resets cursor.
  backing = makeEvents(1, 4);
  await context.pollActivity();
  assert.equal(state.latest, 4);
  assert.equal(state.feed.length, 0);
});
