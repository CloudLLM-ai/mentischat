// Run with node --test tests/world_feed.mjs. Covers Activity pagination and
// watched-room polling in src/dashboard_static/world/feed.js and index.html.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { Feed, overviewToSnapshot } from '../src/dashboard_static/world/feed.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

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

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((r, j) => { resolve = r; reject = j; });
  return { promise, resolve, reject };
}

test('focusRoom keeps polling B when A resolves late and never duplicates loops on rapid switches', async () => {
  const scheduled = [];
  const events = [];
  const roomCalls = { a: 0, b: 0 };
  const pendingA = [];
  let bMessages = [{ id: '1', from: 'Vega', createdAt: '2026-12-26T00:00:00.000Z', signed: true, verified: true, encrypted: false, text: 'b-initial' }];

  const api = path => {
    if (path === '/rooms/A/messages') {
      roomCalls.a++;
      if (roomCalls.a === 1) return Promise.resolve({ messages: [] }); // initial history for A
      const d = deferred();
      pendingA.push(d);
      return d.promise;
    }
    if (path === '/rooms/B/messages') {
      roomCalls.b++;
      return Promise.resolve({ messages: bMessages });
    }
    throw new Error(`unexpected path: ${path}`);
  };

  const feed = new Feed({
    api,
    onEvent: (e, replay) => events.push({ e, replay }),
    EventSourceImpl: undefined,
  });
  let nextId = 1;
  feed.later = (fn, ms) => {
    const entry = { id: nextId++, fn, ms, cleared: false };
    scheduled.push(entry);
    return entry;
  };
  feed.cancel = entry => {
    if (entry) entry.cleared = true;
  };

  // 1. Focus A: history resolves, pollRoom(A) starts and hangs on pendingA[0].
  feed.focusRoom('A');
  await new Promise(r => setImmediate(r));
  assert.equal(pendingA.length, 1, 'A poll is in flight');

  // 2. While A's poll is still pending, switch to B. B resolves immediately.
  feed.focusRoom('B');
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));

  // 3. Now resolve A's stale poll late with a new message.
  pendingA[0].resolve({
    messages: [{ id: '99', from: 'Ghost', createdAt: '2026-12-26T00:00:01.000Z', signed: true, verified: true, encrypted: false, text: 'stale-a' }],
  });
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));

  // Stale A message must NOT be emitted while watching B.
  assert.equal(
    events.some(({ e }) => e.data?.room === 'A' && e.data?.body === 'stale-a'),
    false,
    'stale A response must be ignored',
  );

  // Exactly one active timer must exist for B.
  const activeTimers = () => scheduled.filter(t => !t.cleared && !t.fired);
  assert.equal(activeTimers().length, 1, 'B must have exactly one scheduled poll timer');

  // Firing B's timer delivers new messages posted to B.
  bMessages = [
    ...bMessages,
    { id: '2', from: 'Orion', createdAt: '2026-12-26T00:00:02.000Z', signed: true, verified: true, encrypted: false, text: 'b-live' },
  ];
  const bTimer = activeTimers()[0];
  bTimer.fired = true;
  bTimer.fn();
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));
  assert.ok(
    events.some(({ e, replay }) => !replay && e.data?.room === 'B' && e.data?.body === 'b-live'),
    'B polling loop must deliver subsequent messages',
  );

  // 4. Switch B -> A -> B: earlier B timer must not duplicate the new B loop.
  const beforeSwitch = activeTimers().length;
  assert.equal(beforeSwitch, 1);
  const oldBTimer = activeTimers()[0];
  feed.focusRoom('A');
  feed.focusRoom('B');
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));

  // Even if an old timer callback somehow ran, it must not poll B again.
  const callsBeforeOld = roomCalls.b;
  if (!oldBTimer.cleared) {
    oldBTimer.fired = true;
    oldBTimer.fn();
    await new Promise(r => setImmediate(r));
  }
  assert.equal(roomCalls.b, callsBeforeOld, 'obsolete timer must not trigger duplicate polling');
  assert.equal(activeTimers().length, 1, 'still exactly one active poll timer for B');

  feed.stop();
});

test('fallback polling invalidates in-flight overview/activity on live recovery and stop, and retries SSE across offline', async () => {
  const scheduled = [];
  let nextId = 1;
  const makeFeed = (api, EventSourceImpl) => {
    const events = [];
    const modes = [];
    const feed = new Feed({
      api,
      onEvent: (e, replay) => events.push({ e, replay }),
      onMode: m => modes.push(m),
      EventSourceImpl,
    });
    feed.later = (fn, ms) => {
      if (feed.stopped) return null;
      const entry = { id: nextId++, fn, ms, cleared: false, fired: false };
      scheduled.push(entry);
      return entry;
    };
    feed.cancel = entry => {
      if (entry) entry.cleared = true;
    };
    return { feed, events, modes };
  };
  const activeTimers = () => scheduled.filter(t => !t.cleared && !t.fired);

  // 1 & 2: Pending /overview (both resolve and reject) must be ignored after SSE recovers to live.
  {
    scheduled.length = 0;
    const sources = [];
    class FakeES {
      constructor(url) {
        this.url = url;
        this.listeners = new Map();
        this.closed = false;
        this.readyState = 0;
        sources.push(this);
      }
      addEventListener(name, fn) { this.listeners.set(name, fn); }
      close() { this.closed = true; this.readyState = 2; }
    }
    const overviews = [];
    const api = path => {
      if (path === '/overview') {
        const d = deferred();
        overviews.push(d);
        return d.promise;
      }
      return Promise.resolve({ events: [], latest: 0 });
    };
    const { feed, events, modes } = makeFeed(api, FakeES);
    feed.startPolling();
    assert.equal(overviews.length, 1);

    // SSE opens and transitions feed to live while /overview is still pending.
    feed.openStream();
    sources[0].onopen();
    sources[0].listeners.get('snapshot')({
      data: JSON.stringify({ rooms: [{ room: 'fresh', members: [], admins: [], secure: false }], agents: [], operator: null }),
    });
    assert.equal(feed.mode, 'live');

    // Resolving the stale /overview must NOT overwrite the live snapshot or schedule a poll timer.
    overviews[0].resolve({
      rooms: [{ room: 'stale', members: [], admins: [], private: false, secure: false, paused: false, lastId: 0 }],
      agents: [],
      operator: null,
    });
    await new Promise(r => setImmediate(r));
    assert.deepEqual(
      events.map(({ e }) => e.data.rooms.map(r => r.room)),
      [['fresh']],
      'stale overview resolve must not emit a snapshot after live recovery',
    );
    assert.equal(activeTimers().length, 0, 'no polling timers scheduled after live recovery');

    // Now test stale /overview rejection after live recovery.
    feed.closeStream();
    feed.startPolling();
    assert.equal(overviews.length, 2);
    feed.openStream();
    sources[1].onopen();
    assert.equal(feed.mode, 'live');
    overviews[1].reject(new Error('network blip'));
    await new Promise(r => setImmediate(r));
    assert.equal(feed.mode, 'live', 'stale overview rejection must not flip live feed to offline');
    assert.equal(modes[modes.length - 1], 'live');
    assert.equal(activeTimers().length, 0, 'stale overview rejection must not schedule a poll timer');
    feed.stop();
  }

  // 3: In-flight /activity and /overview after stop() must not emit events, fetch more pages, or schedule timers.
  {
    scheduled.length = 0;
    const actDeferred = deferred();
    const ovDeferred = deferred();
    let activityCalls = 0;
    const api = path => {
      if (path === '/overview') return ovDeferred.promise;
      if (path.startsWith('/activity')) {
        activityCalls++;
        return actDeferred.promise;
      }
      throw new Error(`unexpected path: ${path}`);
    };
    const { feed, events, modes } = makeFeed(api, undefined);
    feed.latest = 0; // baseline already established so activity would emit & paginate
    feed.startPolling();
    assert.equal(activityCalls, 1);

    feed.stop();
    // Resolve both in-flight calls after stop() — activity has 500 of 600 events (would loop page 2).
    actDeferred.resolve({ events: makeEvents(1, 500), latest: 600, previews: true });
    ovDeferred.resolve({ rooms: [], agents: [], operator: null });
    await new Promise(r => setImmediate(r));
    await new Promise(r => setImmediate(r));

    assert.equal(events.length, 0, 'stopped feed must emit no events from late responses');
    assert.equal(activityCalls, 1, 'stopped feed must not fetch a second activity page');
    assert.equal(activeTimers().length, 0, 'stopped feed must schedule no new timers');
    assert.deepEqual(modes, ['polling']);
  }

  // 4: SSE retry timer must still attempt openStream() even if fallback mode became offline.
  {
    scheduled.length = 0;
    const sources = [];
    class FakeES {
      constructor(url) {
        this.url = url;
        this.listeners = new Map();
        this.closed = false;
        this.readyState = 0;
        sources.push(this);
      }
      addEventListener(name, fn) { this.listeners.set(name, fn); }
      close() { this.closed = true; this.readyState = 2; }
    }
    const api = path => {
      if (path === '/overview') return Promise.reject(new Error('temporarily unreachable'));
      return Promise.resolve({ events: [], latest: 0 });
    };
    const { feed } = makeFeed(api, FakeES);
    feed.start();
    assert.equal(sources.length, 1);
    // First failure -> quick 1500ms retry
    sources[0].onerror();
    const quickRetry = activeTimers().find(t => t.ms === 1500);
    assert.ok(quickRetry, 'first failure schedules quick retry');
    quickRetry.fired = true;
    quickRetry.fn();
    assert.equal(sources.length, 2);

    // Second failure -> enters fallback polling and schedules STREAM_RETRY_MS retry
    sources[1].onerror();
    await new Promise(r => setImmediate(r));
    await new Promise(r => setImmediate(r));
    assert.equal(feed.mode, 'offline', 'failed overview sets mode to offline');

    const streamRetry = activeTimers().find(t => t.ms === 60_000);
    assert.ok(streamRetry, 'fallback must schedule a 60s SSE retry timer');
    streamRetry.fired = true;
    streamRetry.fn();
    assert.equal(sources.length, 3, 'SSE retry must openStream even while mode is offline');

    // When the retried stream opens, mode returns to live and polling stops.
    sources[2].onopen();
    assert.equal(feed.mode, 'live');
    assert.equal(feed.polling, false);
    feed.stop();
  }
});

test('the open hall marks its room read up to the newest message, and only in view', async () => {
  const posts = [];
  let messages = [{ id: '4', from: 'Vega', createdAt: '2026-12-26T00:00:00.000Z', signed: true, verified: true, encrypted: false, text: 'one' }];
  const api = async (path, opts) => {
    if (opts?.method === 'POST') { posts.push([path, JSON.parse(opts.body)]); return { ok: true }; }
    return { messages };
  };
  let replaying = false;
  const feed = new Feed({ api, onEvent: () => {}, showsLatest: () => !replaying, EventSourceImpl: undefined });
  feed.later = () => null;
  feed.room = 'lobby';
  await feed.loadHistory('lobby');
  await feed.pollRoom('lobby');
  assert.deepEqual(posts, [['/rooms/lobby/read', { upTo: 4 }]]);

  messages = [...messages, { ...messages[0], id: '9' }];
  globalThis.document = { hidden: true };
  try {
    await feed.pollRoom('lobby');
    assert.equal(posts.length, 1, 'a hidden page has shown nothing');
    document.hidden = false;
    await feed.pollRoom('lobby');
  } finally {
    delete globalThis.document;
  }
  assert.deepEqual(posts[1], ['/rooms/lobby/read', { upTo: 9 }]);

  // While the hall replays its history, a new post is not on screen.
  messages = [...messages, { ...messages[0], id: '12' }];
  replaying = true;
  await feed.pollRoom('lobby');
  assert.equal(posts.length, 2);
  replaying = false;
  await feed.pollRoom('lobby');
  assert.deepEqual(posts[2], ['/rooms/lobby/read', { upTo: 12 }]);
});

test('topics are still on the hall screens when the rooms come from the polled overview', () => {
  const topic = { id: 1, title: 'Port the parser', progress: 40, note: null, owner: 'Vega', createdMs: 1, updatedMs: 2 };
  const overview = { rooms: [{ room: 'lab', members: [{ agent: 'Vega', role: 'admin' }], public: true, topics: [topic] }], agents: [] };
  const world = createWorld();
  reduce(world, { type: 'snapshot', data: overviewToSnapshot(overview) }, 0);
  assert.deepEqual(world.rooms.get('lab').topics.map(t => [t.title, t.progress]), [['Port the parser', 40]]);
});
