// Run with node --test tests/world_history.mjs. Browser Back/Forward inside the 3D World and
// no-logout on Back: login/setup forms replace their history entry on submit, 401 redirects use
// location.replace, entering/leaving rooms pushes history entries, deep links and reloads keep
// Back inside the dashboard, and Back closes open floating windows first.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const read = p => readFileSync(new URL(`../src/dashboard_static/${p}`, import.meta.url), 'utf8');
const indexHtml = read('index.html');
const indexScript = indexHtml.split('<script>')[1].split('</script>')[0];
const loginHtml = read('login.html');
const setupHtml = read('setup.html');
const worldJs = read('world/world.js');
const viewJs = read('world/view.js');

/** Run an auth page's inline script (login.html or setup.html) with a mock form and fetch. */
function runAuthPage(html, pagePath, fetchImpl) {
  const script = html.split('<script>')[1].split('</script>')[0];
  const listeners = {};
  const submitBtn = { disabled: false };
  const form = {
    action: `https://example.com${pagePath}`,
    submitted: 0,
    addEventListener(type, fn) { (listeners[type] ??= []).push(fn); },
    querySelector(sel) { return sel.includes('submit') ? submitBtn : null; },
    submit() { this.submitted++; },
  };
  const errEl = { hidden: true, textContent: '' };
  const replaced = [];
  const location = {
    origin: 'https://example.com',
    pathname: pagePath,
    search: '',
    href: `https://example.com${pagePath}`,
    replace(url) { replaced.push(String(url)); this.href = String(url); },
  };
  class FakeFormData {
    constructor(f) { this.entries = f === form ? [['pin', '123456']] : []; }
    [Symbol.iterator]() { return this.entries[Symbol.iterator](); }
  }
  const ctx = vm.createContext({
    document: {
      getElementById: id => (id === 'error' ? errEl : null),
      querySelector: sel => (sel === 'form' ? form : null),
    },
    window: { fetch: fetchImpl },
    fetch: fetchImpl,
    location,
    URL,
    URLSearchParams,
    FormData: FakeFormData,
  });
  vm.runInContext(script, ctx);
  return { form, listeners, replaced, submitBtn, location, errEl };
}

test('login.html and setup.html replace their history entry via location.replace on sign-in', async () => {
  for (const [html, path, dest] of [
    [loginHtml, '/dashboard/login', 'https://example.com/dashboard'],
    [loginHtml, '/dashboard/login', 'https://example.com/dashboard?failedAttempts=2'],
    [setupHtml, '/dashboard/setup', 'https://example.com/dashboard'],
  ]) {
    const calls = [];
    const { listeners, replaced } = runAuthPage(html, path, async (url, opts) => {
      calls.push({ url, method: opts.method, credentials: opts.credentials });
      return { redirected: true, url: dest, ok: true };
    });
    assert.ok(listeners.submit?.length, `${path} attaches a submit handler`);
    let prevented = false;
    await listeners.submit[0]({ preventDefault() { prevented = true; } });
    assert.equal(prevented, true, `${path} intercepts submit when fetch is available`);
    assert.deepEqual(calls, [{ url: `https://example.com${path}`, method: 'POST', credentials: 'same-origin' }]);
    assert.deepEqual(replaced, [dest], `${path} uses location.replace so it is never left in browser history`);
  }
});

test('login.html refuses cross-origin redirect targets and reports a network error without re-submitting the PIN', async () => {
  const { form, listeners, replaced, errEl } = runAuthPage(loginHtml, '/dashboard/login', async () => ({
    redirected: true,
    url: 'https://other.example.com/phish',
    ok: true,
  }));
  await listeners.submit[0]({ preventDefault() {} });
  assert.deepEqual(replaced, [], 'never redirects cross-origin');
  assert.equal(form.submitted, 0, 'never re-submits the PIN natively');
  assert.equal(errEl.hidden, false);

  const failing = runAuthPage(loginHtml, '/dashboard/login', async () => { throw new Error('offline'); });
  await failing.listeners.submit[0]({ preventDefault() {} });
  assert.deepEqual(failing.replaced, []);
  assert.equal(failing.submitBtn.disabled, false);
  assert.equal(failing.form.submitted, 0, 'a network error must not re-send the PIN');
  assert.match(failing.errEl.textContent, /Could not reach the server/);
  assert.equal(failing.errEl.hidden, false);
});

test('401 auth redirects in index.html and world/world.js use location.replace (never location.href)', async () => {
  // index.html api()
  const indexReplaced = [];
  let indexHrefSet = 0;
  const stub = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const loc = {
    hash: '#world', pathname: '/dashboard', search: '',
    get href() { return 'https://example.com/dashboard#world'; },
    set href(_v) { indexHrefSet++; },
    replace(u) { indexReplaced.push(u); },
  };
  let authErr = 'login_required';
  const ctx = vm.createContext({
    document: { getElementById: () => stub, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location: loc, history: { replaceState() {}, pushState() {} },
    localStorage: { getItem: () => null, setItem() {} }, URL, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) },
    fetch: async () => ({ status: 401, ok: false, statusText: 'Unauthorized', text: async () => JSON.stringify({ error: authErr }) }),
  });
  vm.runInContext(indexScript, ctx);
  await new Promise(r => setTimeout(r, 0));
  indexReplaced.length = 0;
  await assert.rejects(() => ctx.api('/overview'), /login required/);
  assert.deepEqual(indexReplaced, ['/dashboard/login']);
  indexReplaced.length = 0;
  authErr = 'setup_required';
  await assert.rejects(() => ctx.api('/overview'), /login required/);
  assert.deepEqual(indexReplaced, ['/dashboard/setup']);
  assert.equal(indexHrefSet, 0);

  // world/world.js api()
  assert.match(worldJs, /location\.replace\(/);
  assert.doesNotMatch(worldJs, /location\.href\s*=/);
});

/** Simulate a browser's session history stack (pushState, replaceState, back, forward, popstate, hashchange). */
function fakeBrowser(initialHash = '#world', initialState = null) {
  const origin = 'https://example.com';
  const stack = [{ url: `/dashboard${initialHash}`, state: initialState }];
  let idx = 0;
  const winListeners = { popstate: [], hashchange: [] };
  const location = {
    origin,
    pathname: '/dashboard',
    search: '',
    get hash() {
      const h = new URL(stack[idx].url, origin).hash;
      return h;
    },
    set hash(v) {
      const next = String(v).startsWith('#') ? String(v) : `#${v}`;
      if (next === this.hash) return;
      const old = this.hash;
      stack.splice(idx + 1);
      stack.push({ url: `/dashboard${next}`, state: null });
      idx = stack.length - 1;
      fire('hashchange', { oldURL: origin + '/dashboard' + old, newURL: origin + stack[idx].url });
    },
    get href() { return origin + stack[idx].url; },
  };
  const history = {
    get length() { return stack.length; },
    get state() { return stack[idx].state; },
    pushState(state, _title, url) {
      const u = new URL(String(url), origin + stack[idx].url);
      stack.splice(idx + 1);
      stack.push({ url: u.pathname + u.search + u.hash, state: state == null ? null : structuredClone(state) });
      idx = stack.length - 1;
    },
    replaceState(state, _title, url) {
      const u = new URL(String(url), origin + stack[idx].url);
      stack[idx] = { url: u.pathname + u.search + u.hash, state: state == null ? null : structuredClone(state) };
    },
    back() {
      if (idx <= 0) return false;
      const oldHash = location.hash;
      idx--;
      const newHash = location.hash;
      fire('popstate', { state: stack[idx].state });
      if (oldHash !== newHash) fire('hashchange', {});
      return true;
    },
    go(n) {
      const to = idx + n;
      if (!n || to < 0 || to >= stack.length) return;
      const oldHash = location.hash;
      idx = to;
      fire('popstate', { state: stack[idx].state });
      if (oldHash !== location.hash) fire('hashchange', {});
    },
    forward() {
      if (idx >= stack.length - 1) return false;
      const oldHash = location.hash;
      idx++;
      const newHash = location.hash;
      fire('popstate', { state: stack[idx].state });
      if (oldHash !== newHash) fire('hashchange', {});
      return true;
    },
  };
  const win = {
    addEventListener(type, fn, opts) {
      (winListeners[type] ??= []).push(fn);
      opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn));
    },
    removeEventListener(type, fn) { winListeners[type] = (winListeners[type] || []).filter(f => f !== fn); },
  };
  const browser = { stack, get idx() { return idx; }, location, history, window: win, dropNextPop: false };
  function fire(type, ev) {
    if (type === 'popstate' && browser.dropNextPop) { browser.dropNextPop = false; return; }
    for (const fn of [...(winListeners[type] || [])]) fn(ev);
  }
  return browser;
}

/** Extract WorldView history & navigation methods from view.js and run them against a fake browser. */
function makeWorldView(browser, { stageWidth = 1024, initialRoom = null } = {}) {
  const method = name => {
    const m = viewJs.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`));
    assert.ok(m, `expected method ${name}() in view.js`);
    return m[0];
  };
  const names = [
    'initHistory', 'bindHistory', 'onPopState', 'roomFromLocation', 'pushPlaceHistory',
    'pushOverlayHistory', 'popOverlayHistory', 'hasOpenOverlay', 'closeTopOverlay',
    'stepBack', 'expectPop', 'settlePops', 'unwindOverlayHistory',
    'enterRoom', 'leaveRoom', 'visit', 'openCard', 'closeCard', 'toggleHelp', 'toggleTray',
    'openDialog', 'closeDialog', 'openSay', 'closeSay', 'toggleTopics', 'returnFocus',
    'rebuild',
  ];
  const doc = {
    activeElement: null,
    getElementById: () => null,
    __hideRoleTip() {},
  };
  const View = new Function(
    'window', 'history', 'location', 'document', 'PHONE_WIDTH', 'OPERATOR_START', 'lower', 'el', 'MIN_ISLAND', 'sizeFor', 'buildingFor',
    `return class { ${names.map(method).join('\n')} };`
  )(browser.window, browser.history, browser.location, doc, 640, { x: 0, z: 8 }, s => String(s ?? '').toLowerCase(), () => ({}), 30, () => 1, () => ({ size: 1, height: 1 }));

  const stubNode = (extra = {}) => ({
    hidden: true,
    value: '',
    textContent: '',
    clientWidth: stageWidth,
    focused: 0,
    attrs: {},
    style: {},
    append() {},
    remove() {},
    replaceChildren() {},
    querySelector() { return null; },
    querySelectorAll() { return []; },
    contains() { return false; },
    getClientRects() { return this.hidden ? [] : [{}]; },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    focus() { this.focused++; doc.activeElement = this; },
    ...extra,
  });

  const root = stubNode({ hidden: false, contains: () => true });
  const dom = {
    root,
    stage: stubNode({ hidden: false, clientWidth: stageWidth }),
    dialog: stubNode({ hidden: true }),
    log: stubNode({ hidden: true }),
    say: stubNode({ hidden: true }),
    sayInput: stubNode({ hidden: false }),
    sayLabel: stubNode({ hidden: false }),
    chatFoot: stubNode({ hidden: false }),
    card: stubNode({ hidden: true }),
    help: stubNode({ hidden: true }),
    helpCloseTop: stubNode({ hidden: false }),
    helpClose: stubNode({ hidden: false }),
    tray: stubNode({ hidden: true }),
    trayList: stubNode({ hidden: false }),
    trayRead: stubNode({ hidden: true }),
    repliesBtn: stubNode({ hidden: false }),
    tip: stubNode({ hidden: true }),
    place: stubNode({ hidden: false }),
    back: stubNode({ hidden: true }),
    controls: stubNode({ hidden: true }),
    topics: stubNode({ hidden: true }),
    scrub: stubNode({ hidden: true }),
    hint: stubNode({ hidden: true }),
    follow: stubNode({ hidden: false }),
    toast: stubNode(),
    menu: stubNode({ hidden: false, ownerDocument: doc }),
  };
  const roomPanel = {
    dialog: { open: false },
    open() { this.dialog.open = true; view.pushOverlayHistory('roomPanel'); },
    close() { if (!this.dialog.open) return; this.dialog.open = false; view.popOverlayHistory('roomPanel'); },
  };
  const topicPanel = {
    isOpen: false,
    open() { this.isOpen = true; view.pushOverlayHistory('topics'); },
    close() { if (!this.isOpen) return; this.isOpen = false; view.popOverlayHistory('topics'); },
  };
  const view = Object.assign(new View(), {
    mode: 'island',
    hall: null,
    islandView: null,
    pendingRoom: initialRoom,
    stop: new AbortController(),
    world: {
      operator: 'Operator',
      rooms: new Map([
        ['lobby', { key: 'lobby', name: 'lobby', title: 'lobby', members: ['Vega'], secure: false, topics: [] }],
        ['lab', { key: 'lab', name: 'lab', title: 'lab', members: ['Vega'], secure: false, topics: [] }],
        ['vault', { key: 'vault', name: 'vault', title: 'vault', members: ['Vega'], secure: true, topics: [] }],
      ]),
      agents: new Map([['vega', { key: 'vega', name: 'Vega', rooms: new Set(['lobby']) }]]),
    },
    plots: [{ key: 'lobby', x: 0, z: 0, side: 4 }, { key: 'lab', x: 10, z: 0, side: 4 }],
    plotIndex: new Map([['lobby', 0], ['lab', 1]]),
    spots: new Map(),
    held: new Set(),
    bubbles: { clear() {} },
    bubbleNodes: new Map(),
    labelNodes: [],
    orbit: { goal: { x: 0, z: 0, zoom: 50, yaw: 0, pitch: 0.5, roll: 0 }, level() {}, setBounds() {}, jump() {}, flyTo() {} },
    music: { setPlace() {} },
    footsteps: { reset() {} },
    scene: { clearFx() {} },
    board: { hide() {}, point() {} },
    feed: { focusRoom() {} },
    palette: { close() {} },
    roomPanel,
    topicPanel,
    dom,
    card: null,
    trayOpen: false,
    trayReading: null,
    followed: null,
    overlayStack: [],
    historySeq: 0,
    ignoringPops: 0,
    seating: () => ({ size: { half: 8 } }),
    buildHall() {},
    placeAgents() {},
    pushIsland() {},
    fitIsland() {},
    farthest: () => 120,
    stopPlay() {},
    setScrubAt() {},
    dropAsk() {},
    labelSay() {},
    frameHall() {},
    noteTopics() {},
    announce() {},
    noteTipMode() {},
    said: [],
    toast(text) { this.said.push(text); },
    fillRoomList() {},
    planFor: rooms => ({ plots: new Map(rooms.map((r, i) => [r.key, { x: i * 10, z: 0, side: 4 }])), radius: 20 }),
    drawDialog() {},
    drawCard() {},
    drawTray() {},
    markFree() {},
    log: () => [],
    agentInfo: async () => null,
  });
  view.initHistory(initialRoom);
  view.bindHistory();
  if (initialRoom) {
    view.pendingRoom = null;
    view.enterRoom(initialRoom.toLowerCase(), { fromHistory: true });
  }
  return { view, dom, doc, roomPanel, topicPanel };
}

test('entering a room pushes history; Back returns to island and Forward re-enters room', () => {
  const b = fakeBrowser('#overview');
  // User clicks World tab -> browser pushes #world
  b.location.hash = '#world';
  const { view } = makeWorldView(b, { stageWidth: 1024 });

  view.enterRoom('lobby');
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  assert.equal(b.location.hash, '#world/lobby');
  assert.deepEqual(b.stack.map(s => s.url), ['/dashboard#overview', '/dashboard#world', '/dashboard#world/lobby']);

  // Single Back from desktop hall (even with conversation auto-opened) returns to island!
  assert.equal(view.dom.dialog.hidden, false, 'conversation auto-opened on desktop');
  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(view.hall, null);
  assert.equal(b.location.hash, '#world');

  // Forward re-enters lobby!
  b.history.forward();
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  assert.equal(b.location.hash, '#world/lobby');

  // Back to island, then Back to #overview (stays in dashboard, never logs out).
  b.history.back();
  assert.equal(b.location.hash, '#world');
  b.history.back();
  assert.equal(b.location.hash, '#overview');
});

test('room-to-room transitions push history and Back/Forward walk through each room', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.enterRoom('lobby');
  view.enterRoom('lab');
  assert.deepEqual(b.stack.map(s => s.url), ['/dashboard#world', '/dashboard#world/lobby', '/dashboard#world/lab']);

  b.history.back();
  assert.equal(view.hall, 'lobby');
  assert.equal(b.location.hash, '#world/lobby');

  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');

  b.history.forward();
  assert.equal(view.hall, 'lobby');
  b.history.forward();
  assert.equal(view.hall, 'lab');
});

test('deep link to #world/lobby seeds #world underneath so Back returns to island, and reload does not duplicate', () => {
  // Deep link (no prior World history state):
  const deep = fakeBrowser('#world/lobby', null);
  const { view } = makeWorldView(deep, { initialRoom: 'lobby' });
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  assert.equal(deep.location.hash, '#world/lobby');
  assert.deepEqual(deep.stack.map(s => s.url), ['/dashboard#world', '/dashboard#world/lobby']);

  deep.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(deep.location.hash, '#world');

  deep.history.forward();
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');

  // Reload (history already has [#world, #world/lobby] with mentisWorld state):
  const beforeLen = deep.stack.length;
  const reloaded = makeWorldView(deep, { initialRoom: 'lobby' });
  assert.equal(deep.stack.length, beforeLen, 'reload does not push a duplicate entry');
  assert.equal(reloaded.view.mode, 'hall');
  assert.equal(reloaded.view.hall, 'lobby');
});

test('Back closes an open agent card or other floating window first before leaving the room', () => {
  const b = fakeBrowser('#world');
  const { view, roomPanel, topicPanel } = makeWorldView(b);

  // On island: open agent card -> Back closes card, stays on island.
  view.openCard('vega');
  assert.ok(view.card);
  assert.equal(view.dom.card.hidden, false);
  b.history.back();
  assert.equal(view.card, null);
  assert.equal(view.dom.card.hidden, true);
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');

  // In a hall: open agent card -> Back closes card first, stays in hall -> next Back returns to island.
  view.enterRoom('lobby');
  view.openCard('vega');
  assert.ok(view.card);
  b.history.back();
  assert.equal(view.card, null);
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  assert.equal(b.location.hash, '#world/lobby');

  // Open Help, TopicPanel, RoomPanel, Replies tray in hall: Back closes each before leaving hall.
  view.toggleHelp(true);
  assert.equal(view.dom.help.hidden, false);
  b.history.back();
  assert.equal(view.dom.help.hidden, true);
  assert.equal(view.mode, 'hall');

  view.toggleTopics();
  assert.equal(topicPanel.isOpen, true);
  b.history.back();
  assert.equal(topicPanel.isOpen, false);
  assert.equal(view.mode, 'hall');

  roomPanel.open();
  assert.equal(roomPanel.dialog.open, true);
  b.history.back();
  assert.equal(roomPanel.dialog.open, false);
  assert.equal(view.mode, 'hall');

  view.toggleTray(true);
  assert.equal(view.trayOpen, true);
  b.history.back();
  assert.equal(view.trayOpen, false);
  assert.equal(view.mode, 'hall');

  // One more Back returns to the island.
  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
});

test('closing a floating window with X/Esc cleans up its history entry so Back has no dead press', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.enterRoom('lobby');
  const hallIdx = b.idx;
  view.openCard('vega');
  assert.equal(b.idx, hallIdx + 1);

  // Close via X/Esc (not Browser Back)
  view.closeCard();
  assert.equal(view.card, null);
  assert.equal(b.idx, hallIdx, 'overlay entry popped so Back goes straight to island');

  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
});

test('entering a room from an open floating window replaces the overlay entry cleanly without racing Back', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.toggleTray(true);
  assert.equal(view.trayOpen, true);
  // Clicking "Enter lobby" from inside Replies tray:
  view.enterRoom('lobby');
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  assert.equal(view.trayOpen, false);
  assert.deepEqual(b.stack.map(s => s.url), ['/dashboard#world', '/dashboard#world/lobby']);

  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
});

test('Back to empty dashboard hash (/dashboard) does not trap or interfere with leaving World', () => {
  const b = fakeBrowser('');
  b.location.hash = '#world';
  const { view } = makeWorldView(b);
  view.openCard('vega');
  assert.ok(view.card);

  // Back once closes the card and stays at #world.
  b.history.back();
  assert.equal(view.card, null);
  assert.equal(b.location.hash, '#world');

  // Back again leaves #world to /dashboard (empty hash); onPopState ignores non-#world hash.
  b.history.back();
  assert.equal(b.location.hash, '');
});

test('on a narrow screen, explicitly opening the conversation pushes an overlay entry so Back closes it first', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b, { stageWidth: 390 });

  view.enterRoom('lobby');
  assert.equal(view.dom.dialog.hidden, true, 'narrow screen keeps conversation closed on enter');
  view.openDialog();
  assert.equal(view.dom.dialog.hidden, false);

  // First Back closes the floating conversation panel, staying inside the hall.
  b.history.back();
  assert.equal(view.dom.dialog.hidden, true);
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');

  // Second Back returns to the island.
  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
});

test('two stacked windows then entering a room: Back returns to the island, then leaves the World', () => {
  const b = fakeBrowser('#overview');
  b.location.hash = '#world';
  const { view } = makeWorldView(b);

  view.openCard('vega');
  view.toggleHelp(true);
  assert.equal(b.stack.length, 4, 'each window pushed its own entry');
  view.enterRoom('lobby');
  assert.equal(view.mode, 'hall');
  assert.deepEqual(b.stack.slice(0, b.idx + 1).map(s => s.url), ['/dashboard#overview', '/dashboard#world', '/dashboard#world/lobby'],
    'both window entries are gone: the hall replaced the oldest one');
  assert.equal(view.ignoringPops, 0);

  b.history.back();
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
  b.history.back();
  assert.equal(b.location.hash, '#overview', 'the second Back leaves the World: no dead press');
});

test('two stacked windows then leaving a room: Back returns to the hall, then the island', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.enterRoom('lobby');
  view.openCard('vega');
  view.toggleTray(true);
  view.leaveRoom();
  assert.equal(view.mode, 'island');
  assert.deepEqual(b.stack.slice(0, b.idx + 1).map(s => s.url), ['/dashboard#world', '/dashboard#world/lobby', '/dashboard#world']);

  b.history.back();
  assert.equal(view.mode, 'hall');
  assert.equal(view.hall, 'lobby');
  b.history.back();
  assert.equal(view.mode, 'island', 'the second Back reaches the island: no dead press');
  assert.equal(b.idx, 0);
});

test('closing a window that another window covers drops an entry, so every Back does something', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.enterRoom('lobby');
  const hallIdx = b.idx;
  view.openCard('vega');
  view.toggleHelp(true);
  assert.equal(b.idx, hallIdx + 2);

  view.closeCard();
  assert.equal(view.dom.help.hidden, false, 'Help stays open');
  assert.equal(b.idx, hallIdx + 1, 'one window left, one window entry left');

  b.history.back();
  assert.equal(view.dom.help.hidden, true, 'the first Back closes Help');
  assert.equal(view.mode, 'hall');
  assert.equal(b.idx, hallIdx);
  b.history.back();
  assert.equal(view.mode, 'island', 'the second Back leaves the room');
});

test('a reload on a window entry steps back to the place beneath it, so Back is never dead', () => {
  // In a hall, with two windows open, then reload.
  const b = fakeBrowser('#world');
  const first = makeWorldView(b);
  first.view.enterRoom('lobby');
  first.view.openCard('vega');
  first.view.toggleHelp(true);
  assert.equal(b.history.state.mentisWorld.overlay, 'help');
  first.view.stop.abort();

  const reloaded = makeWorldView(b, { initialRoom: 'lobby' });
  assert.equal(reloaded.view.mode, 'hall');
  assert.equal(b.location.hash, '#world/lobby');
  assert.equal(b.history.state.mentisWorld.overlay, undefined, 'landed on the hall entry');
  assert.equal(b.idx, 1);
  assert.equal(reloaded.view.ignoringPops, 0);
  b.history.back();
  assert.equal(reloaded.view.mode, 'island', 'the first Back after the reload leaves the room');

  // On the island, with one window open, then reload.
  const island = fakeBrowser('#overview');
  island.location.hash = '#world';
  const before = makeWorldView(island);
  before.view.openCard('vega');
  before.view.stop.abort();
  makeWorldView(island);
  assert.equal(island.idx, 1);
  assert.equal(island.history.state.mentisWorld.overlay, undefined);
  island.history.back();
  assert.equal(island.location.hash, '#overview', 'the first Back after the reload leaves the World');
});

test('a Back the World started that fires no popstate does not swallow the next real Back', t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);

  view.enterRoom('lobby');
  view.openCard('vega');
  // The traversal closing the card happens, but its popstate never arrives.
  b.dropNextPop = true;
  view.closeCard();
  assert.equal(b.location.hash, '#world/lobby');
  assert.equal(view.ignoringPops, 1, 'still waiting for its own popstate');
  t.mock.timers.tick(1000);
  assert.equal(view.ignoringPops, 0, 'the wait lapses after a short grace');

  b.history.back();
  assert.equal(view.mode, 'island', 'the next real Back is handled, not swallowed');
  assert.equal(b.location.hash, '#world');
});

test('a popstate the World is waiting for is consumed even when it lands outside #world', () => {
  const b = fakeBrowser('#overview');
  b.location.hash = '#world';
  const { view } = makeWorldView(b);
  view.ignoringPops = 1;
  b.history.back();
  assert.equal(b.location.hash, '#overview');
  assert.equal(view.ignoringPops, 0, 'its own traversal settles the wait wherever it lands');
  view.openCard('vega');
  b.history.forward();
  b.history.back();
  assert.equal(view.ignoringPops, 0);
});

test('a hall whose room is deleted goes back to the island and says so, once', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);
  view.enterRoom('lobby');
  const rooms = view.world.rooms, lobby = rooms.get('lobby');

  // A list that is only late, or empty after a reconnect, says nothing about the room.
  view.world.stale = true;
  rooms.delete('lobby');
  view.rebuild(true);
  assert.equal(view.mode, 'hall');
  view.world.stale = false;
  const kept = new Map(rooms);
  rooms.clear();
  view.rebuild(true);
  assert.equal(view.mode, 'hall');
  assert.deepEqual(view.said, []);

  for (const [key, room] of kept) rooms.set(key, room);
  view.rebuild(true);
  view.rebuild(true);
  assert.equal(view.mode, 'island');
  assert.equal(b.location.hash, '#world');
  assert.deepEqual(view.said, [`The room ${lobby.title} is gone.`]);
});

/** A real browser's Back: where it goes is fixed when it is asked for, and it arrives later. */
function lateBack(b) {
  const go = b.history.go.bind(b.history), asked = [];
  b.history.back = () => { asked.push(b.idx - 1); };
  b.history.go = n => { asked.push(b.idx + n); };
  const arrive = () => { while (asked.length) go(asked.shift() - b.idx); };
  return { arrive, press() { go(-1); arrive(); } };
}

for (const [name, first, second, shown] of [
  ['Topics over Help', v => v.toggleHelp(true), v => v.toggleTopics(), v => v.topicPanel.isOpen],
  ['Help over Topics', v => v.toggleTopics(), v => v.toggleHelp(true), v => !v.dom.help.hidden],
  ['Topics over an agent card', v => v.openCard('vega'), v => v.toggleTopics(), v => v.topicPanel.isOpen],
  ['Topics over Replies', v => v.toggleTray(true), v => v.toggleTopics(), v => v.topicPanel.isOpen],
]) {
  test(`${name}: the first Back closes the window now open, the second leaves the room`, () => {
    const b = fakeBrowser('#world');
    const { view } = makeWorldView(b);
    const { arrive, press } = lateBack(b);
    view.enterRoom('lobby');
    arrive();
    first(view);
    arrive();
    second(view);
    arrive();
    assert.equal(shown(view), true);
    press();
    assert.deepEqual([shown(view), view.mode], [false, 'hall']);
    press();
    assert.equal(view.mode, 'island');
  });
}

test('a window closed again before the last step back arrives leaves no entry behind', () => {
  const b = fakeBrowser('#world');
  const { view } = makeWorldView(b);
  const { arrive, press } = lateBack(b);
  view.enterRoom('lobby');
  view.toggleHelp(true);
  view.toggleTopics();
  view.topicPanel.close();
  arrive();
  press();
  assert.equal(view.mode, 'island', 'no dead press');
});
