// Run with node --test tests/world_topics.mjs. A room's active topics on the big screen of its
// hall and in the window that opens it (src/dashboard_static/world/topics.js), how the view opens
// that window (view.js) and how the World's state keeps the topics (state.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  MAX_TOPICS, TITLE_CHARS, NOTE_CHARS, MIN_SCREEN_PX, TOPIC_AREA, BOARD,
  progressOf, normalizeTopics, topicRows, topicScreen, boardLayout, onBoard, TopicBoard, TopicPanel, MIN_ROW_EM,
} from '../src/dashboard_static/world/topics.js';
import { FOV } from '../src/dashboard_static/world/camera.js';
import { BIG_SCREEN, hallFor, hallSize } from '../src/dashboard_static/world/halls.js';
import { TILE } from '../src/dashboard_static/world/geo.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

const topic = (id, extra = {}) => ({ id, title: `Topic ${id}`, progress: null, note: null, owner: 'Vega', createdMs: 1, updatedMs: 2, ...extra });

test('progress is a whole percentage from 0 to 100, or none', () => {
  assert.equal(progressOf(null), null);
  assert.equal(progressOf(undefined), null);
  assert.equal(progressOf('x'), null);
  assert.equal(progressOf(42.4), 42);
  assert.equal(progressOf(-5), 0);
  assert.equal(progressOf(250), 100);
  assert.equal(progressOf('60'), 60);
});

test('topics are sorted by id, at most eight, each field of the right type and length', () => {
  const many = Array.from({ length: 11 }, (_, i) => topic(11 - i));
  const shown = normalizeTopics([...many, null, { id: 'x', title: 'bad' }, { id: 40, title: '   ' }]);
  assert.equal(shown.length, MAX_TOPICS);
  assert.deepEqual(shown.map(t => t.id), [1, 2, 3, 4, 5, 6, 7, 8]);
  const long = normalizeTopics([topic(1, { title: 'a'.repeat(300) + '\nb', note: 'n'.repeat(500), progress: 101 })])[0];
  assert.equal([...long.title].length, TITLE_CHARS);
  assert.ok(long.title.endsWith('…'));
  assert.equal([...long.note].length, NOTE_CHARS);
  assert.equal(long.progress, 100);
  assert.deepEqual(normalizeTopics(undefined), []);
  assert.deepEqual(normalizeTopics({}), []);
  assert.equal(normalizeTopics([topic(1, { note: '  ' })])[0].note, null);
});

test('each row shows its title, owner and progress, with a dash and no bar when there is no estimate', () => {
  const rows = topicRows([topic(2, { progress: 40, owner: 'Rigel' }), topic(1)]);
  assert.deepEqual(rows.map(r => [r.id, r.title, r.owner, r.label, r.fill]), [
    [1, 'Topic 1', 'Vega', '—', null],
    [2, 'Topic 2', 'Rigel', '40%', 0.4],
  ]);
  assert.deepEqual(topicRows([]), []);
});

test('the topics area lies on the face of the back wall, inside the big screen, at the hall\'s size', () => {
  assert.ok(BIG_SCREEN.left < TOPIC_AREA.left && TOPIC_AREA.right < BIG_SCREEN.right);
  assert.ok(BIG_SCREEN.bottom < TOPIC_AREA.bottom && TOPIC_AREA.top < BIG_SCREEN.top);
  for (const seats of [0, 12, 60]) {
    const half = hallSize(seats).half, corners = topicScreen(half);
    assert.equal(corners.length, 4);
    for (const [x, y, z] of corners) {
      assert.ok(Math.abs(x) * TILE <= BIG_SCREEN.right && y * TILE >= BIG_SCREEN.bottom && y * TILE <= BIG_SCREEN.top);
      assert.ok(Math.abs(z + half - TOPIC_AREA.face / TILE) < 1e-9, 'on the back wall');
    }
  }
  // The back wall's screen face is drawn where the area says: nothing of the wall stands in front.
  const back = hallFor('library', [1, 2], {}, { runs: [[0, 0, 2]], width: 56, height: 36 }).walls[0].geo;
  let nearest = -Infinity;
  for (let i = 0; i < back.position.length; i += 3) {
    const [x, y, z] = back.position.slice(i, i + 3);
    if (x > TOPIC_AREA.left && x < TOPIC_AREA.right && y > TOPIC_AREA.bottom && y < TOPIC_AREA.top) nearest = Math.max(nearest, z);
  }
  const half = hallSize(2).half * TILE;
  assert.ok(nearest <= -half + TOPIC_AREA.face + 1e-6, `${nearest} in front of the face`);
});

const box = (x, y, w, h) => [{ x, y: y + h }, { x: x + w, y: y + h }, { x: x + w, y }, { x, y }];
const stage = { width: 1200, height: 800 };

/** `point` (tiles) on a stage of `size`, seen by the orthographic camera standing at `view`. */
function seen(view, size, [x, y, z]) {
  const { yaw, pitch } = view, perPx = (2 * view.zoom * Math.tan((FOV * Math.PI) / 360)) / size.height;
  const d = [x - view.x, y, z - view.z], dot = a => a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
  return {
    x: size.width / 2 + dot([Math.cos(yaw), 0, -Math.sin(yaw)]) / perPx,
    y: size.height / 2 - dot([-Math.sin(yaw) * Math.sin(pitch), Math.cos(pitch), -Math.cos(yaw) * Math.sin(pitch)]) / perPx,
  };
}

/** Where the panel's own point `(u, v)` lands on the stage. */
const laid = ({ m: [a, b, c, d, e, f] }, u, v) => ({ x: a * u + c * v + e, y: b * u + d * v + f });
const close = (got, want, what) => assert.ok(Math.hypot(got.x - want.x, got.y - want.y) < 0.5, `${what}: ${JSON.stringify(got)} is not ${JSON.stringify(want)}`);

test('the panel\'s corners are on the screen\'s however the view is turned, tilted or zoomed', () => {
  for (const seats of [4, 60]) {
    const half = hallSize(seats).half;
    for (const yaw of [-1, 0, 0.62, 1.2]) {
      for (const pitch of [0.18, 0.62, 1.45]) {
        for (const zoom of [12, 30]) {
          const view = { x: 0.5, z: -1, zoom, yaw, pitch }, corners = topicScreen(half).map(p => seen(view, stage, p));
          const at = boardLayout(corners, stage, 4);
          if (!at) continue;
          const [bl, br, tr, tl] = corners, what = `${seats} seats, yaw ${yaw}, pitch ${pitch}, zoom ${zoom}`;
          close(laid(at, 0, 0), tl, what);
          close(laid(at, at.w, 0), tr, what);
          close(laid(at, 0, at.h), bl, what);
          close(laid(at, at.w, at.h), br, what);
        }
      }
    }
  }
});

test('the panel has one size in the screen\'s shape, and its text fits one to eight rows', () => {
  assert.ok(Math.abs(BOARD.width / BOARD.height - (TOPIC_AREA.right - TOPIC_AREA.left) / (TOPIC_AREA.top - TOPIC_AREA.bottom)) < 1e-9);
  for (let rows = 0; rows <= MAX_TOPICS; rows++) {
    const near = boardLayout(box(0, 0, 900, 500), stage, rows), far = boardLayout(box(100, 100, 90, 50), stage, rows);
    assert.deepEqual([far.w, far.h, far.font], [near.w, near.h, near.font], 'nothing is laid out again by the camera');
    assert.deepEqual([near.w, near.h], [BOARD.width, BOARD.height]);
    assert.ok(near.w / near.font >= MIN_ROW_EM, `${rows} rows: every row keeps room for its title`);
    assert.ok((2.1 + Math.max(1, rows) * 1.5) * near.font <= near.h + 1e-9, `${rows} rows fit`);
  }
});

test('titles take two lines while every row has room for two, and one line when they do not', () => {
  const layout = rows => boardLayout(box(100, 100, 600, 340), stage, rows);
  assert.deepEqual([1, 2, 3, 4, 5, 8].map(rows => layout(rows).lines), [2, 2, 2, 2, 1, 1]);
  for (const rows of [1, 4, 8]) {
    const at = layout(rows);
    assert.ok((2.1 + rows * (at.lines > 1 ? 2.5 : 1.5)) * at.font <= at.h + 1e-9, `${rows} rows fit at one text size`);
  }
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-board-wrap \.w3d-board-title \{[^}]*-webkit-line-clamp: 2;[^}]*white-space: normal/);
});

test('the panel wraps long titles only where they have room', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles), scene = { size: stage, walls: [], project: (x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 }) };
  const long = 'Rewrite the release notes so that a reader who has never seen the project can tell what changed, why it did, and more';
  for (const [count, wrapped] of [[1, true], [4, true], [8, false]]) {
    board.frame(scene, 6, { topics: Array.from({ length: count }, (_, i) => topic(i + 1, { title: i ? `Topic ${i}` : long.padEnd(TITLE_CHARS, '.') })) }, false);
    assert.equal(/w3d-board-wrap/.test(board.node.className), wrapped, `${count} topics`);
    assert.equal(board.list.children[0].children[0].textContent.length, TITLE_CHARS);
  }
});

test('the panel hides when the screen is behind the camera, off the stage, too small, edge on or turned away', () => {
  assert.equal(boardLayout([null, { x: 1, y: 1 }, { x: 2, y: 2 }, { x: 3, y: 3 }], stage, 1), null);
  assert.equal(boardLayout(box(1300, 100, 200, 100), stage, 1), null);
  assert.equal(boardLayout(box(-400, 100, 200, 100), stage, 1), null);
  assert.equal(boardLayout(box(100, 100, MIN_SCREEN_PX - 8, (MIN_SCREEN_PX - 8) / 2), stage, 1), null);
  assert.equal(boardLayout(box(100, 100, 300, 1), stage, 1), null);
  assert.equal(boardLayout(box(400, 100, -300, 200), stage, 1), null, 'mirrored');
  assert.equal(boardLayout(null, stage, 1), null);
  assert.ok(boardLayout(box(100, 100, MIN_SCREEN_PX, MIN_SCREEN_PX / 2 + 1), stage, 1));
});

test('a point is on the panel only inside the screen\'s four corners, not in the box round them', () => {
  const slant = [{ x: 100, y: 300 }, { x: 500, y: 400 }, { x: 500, y: 200 }, { x: 100, y: 100 }];
  const at = boardLayout(slant, stage, 2);
  assert.equal(onBoard(at, { x: 300, y: 250 }), true);
  assert.equal(onBoard(at, { x: 480, y: 130 }), false, 'above the slanted top edge');
  assert.equal(onBoard(at, { x: 90, y: 200 }), false);
});

// The view's own handling of the window (view.js imports three.js, so its methods are lifted out of
// its source).
const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => viewSource.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function('HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement',
  `return class { ${['toggleTopics', 'noteTopics', 'fitBar', 'clicked', 'key'].map(method).join(' ')} };`)(class Input {}, class {}, class {});

function hall() {
  const log = [], panel = {
    isOpen: false, rows: null,
    open(rows) { this.isOpen = true; this.rows = rows; log.push('open'); },
    close() { this.isOpen = false; log.push('close'); },
    fill(rows) { this.rows = rows; },
  };
  const attrs = {}, view = Object.assign(new View(), {
    mode: 'hall', hall: 'lobby', world: { rooms: new Map([['lobby', { topics: [topic(1)] }]]) }, held: new Set(['w']),
    topicPanel: panel, trayOpen: false, closed: 0,
    closeCard() { log.push('card'); }, closeDialog() { this.closed++; },
    board: { covers: ({ x }) => x < 100, point() {} }, openCard(agent) { this.opened = agent; }, agentNear: () => null, spriteAt: [{ key: 'vega' }],
    dom: {
      dialog: { hidden: false, contains: () => false }, help: { hidden: false }, say: { hidden: false }, tray: { contains: () => false }, tip: { hidden: false },
      menu: { contains: () => false, ownerDocument: {} }, root: { focus: () => log.push('root') },
      topics: { hidden: true, setAttribute: (k, v) => { attrs[k] = v; } }, topicsCount: { textContent: '' },
    },
  });
  const press = key => view.key({ key, target: {}, preventDefault() {} });
  return { view, panel, log, attrs, press };
}

test('a click on the screen, or T, opens the list, and Esc closes it before the conversation', () => {
  const { view, panel, press } = hall();
  view.clicked(null, { x: 50, y: 50 }, false);
  assert.deepEqual([panel.isOpen, panel.rows.length, view.held.size, view.dom.help.hidden, view.dom.tip.hidden], [true, 1, 0, true, true]);
  press('Escape');
  assert.deepEqual([panel.isOpen, view.closed], [false, 0]);
  press('t');
  assert.equal(panel.isOpen, true, 'T is the keyboard way in');
  press('t');
  assert.equal(panel.isOpen, false, 'and the way out');
  view.dom.help.hidden = true;
  press('Escape');
  assert.equal(view.closed, 1, 'then the conversation');
});

test('a robot wins over the screen, an empty screen opens too, and the island has no list', () => {
  const { view, panel, press } = hall();
  view.clicked({ agent: 0 }, { x: 50, y: 50 }, false);
  assert.deepEqual([view.opened, panel.isOpen], ['vega', false]);
  view.clicked(null, { x: 500, y: 50 }, false);
  assert.equal(panel.isOpen, false, 'beside the screen');
  view.world.rooms.get('lobby').topics = [];
  view.clicked(null, { x: 50, y: 50 }, false);
  assert.deepEqual([panel.isOpen, panel.rows], [true, []]);
  press('t');
  view.mode = 'island';
  press('t');
  assert.equal(panel.isOpen, false);
});

test('T types a letter in a text box', () => {
  const { view, panel } = hall(), Input = new Function('return class {}')();
  const Typing = new Function('HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', `return class { ${method('key')} };`)(Input, class {}, class {});
  Typing.prototype.key.call(view, { key: 't', target: new Input(), preventDefault() {} });
  assert.equal(panel.isOpen, false);
});

test('the bar\'s button is for a hall, counts its topics, and the open list follows them', () => {
  const { view, panel, attrs } = hall(), room = view.world.rooms.get('lobby');
  view.noteTopics();
  assert.deepEqual([view.dom.topics.hidden, view.dom.topicsCount.textContent, attrs['aria-label']], [false, '1', 'Topics: 1 active (T)']);
  view.toggleTopics();
  room.topics = [topic(1), topic(2)];
  view.noteTopics();
  assert.deepEqual([view.dom.topicsCount.textContent, panel.rows.length], ['2', 2]);
  view.mode = 'island';
  view.noteTopics();
  assert.equal(view.dom.topics.hidden, true);
});

test('closed by its button behind the menu, the World keeps the keys', () => {
  const { view, log } = hall();
  view.toggleTopics();
  view.toggleTopics();
  assert.ok(!log.includes('root'), 'the window itself gives the focus back');
  view.toggleTopics();
  view.dom.menu.contains = () => true;
  view.toggleTopics();
  assert.equal(log.at(-1), 'root');
});

test('on a small bar the button goes behind the menu with the room lists', () => {
  const inBar = new Set(['picks', 'topics']), list = [];
  let room = 0;
  const bar = { insertBefore: node => inBar.add(node), get scrollWidth() { return inBar.size; }, get clientWidth() { return room; } };
  const view = Object.assign(new View(), {
    dom: {
      root: { clientWidth: 0, classList: { add: c => list.push(c), remove() {} } }, bar, picks: 'picks', topics: 'topics',
      menu: { prepend: (...nodes) => nodes.forEach(node => { inBar.delete(node); list.push(node); }) }, controls: { hidden: false },
      place: { textContent: 'lobby', scrollWidth: 0, clientWidth: 0 }, mode: { textContent: '' }, counts: { textContent: '' }, back: { hidden: false },
    },
  });
  for (const [width, moved] of [[2, []], [1, ['w3d-tight', 'w3d-small', 'topics', 'picks']]]) {
    [room, view.barShows] = [width, ''];
    view.dom.root.clientWidth = width;
    list.length = 0;
    view.fitBar();
    assert.deepEqual(list, moved, `room for ${width}`);
  }
});

test('the list makes way for another window and goes with the hall', () => {
  for (const name of ['enterRoom', 'leaveRoom', 'openSay', 'toggleHelp']) assert.match(method(name), /this\.topicPanel\?\.close\(\)/, name);
});

test('the snapshot, a new room and the topics event keep each room\'s topics, and only topics change', () => {
  const snap = {
    operator: 'Operator',
    rooms: [{ room: 'lobby', members: ['Vega'], admins: [], topics: [topic(2, { progress: 10 }), topic(1)] }, { room: 'quiet', members: ['Vega'] }],
    agents: [{ agent: 'Vega' }],
  };
  const w = reduce(createWorld(), { type: 'snapshot', data: snap, id: '1' }, 1000);
  assert.deepEqual(w.rooms.get('lobby').topics.map(t => t.id), [1, 2]);
  assert.deepEqual(w.rooms.get('quiet').topics, []);
  const shape = w.shape;
  reduce(w, { type: 'room', data: { room: 'Lobby', change: 'topics', topics: [topic(2, { progress: 70 })] }, id: '2' }, 1100);
  assert.deepEqual(w.rooms.get('lobby').topics.map(t => [t.id, t.progress]), [[2, 70]]);
  assert.equal(w.shape, shape, 'a topic list moves nothing');
  reduce(w, { type: 'room', data: { room: 'lobby', change: 'topics', topics: [] }, id: '3' }, 1200);
  assert.deepEqual(w.rooms.get('lobby').topics, []);
  reduce(w, { type: 'room', data: { room: 'new', change: 'created', members: ['Vega'], topics: [topic(5)] }, id: '4' }, 1300);
  assert.deepEqual(w.rooms.get('new').topics.map(t => t.title), ['Topic 5']);
  // A topics event for a room the World does not know is ignored.
  reduce(w, { type: 'room', data: { room: 'ghost', change: 'topics', topics: [topic(1)] }, id: '5' }, 1400);
  assert.equal(w.rooms.has('ghost'), false);
});

// A DOM just big enough for the board.
class Node {
  constructor(doc, tag) { this.ownerDocument = doc; this.tagName = tag; this.children = []; this.attrs = {}; this.style = {}; this.hidden = false; this.textContent = ''; this.className = ''; this.parent = null; this.title = ''; }
  get classList() { const n = this; return { toggle(c, on) { const s = new Set(n.className.split(' ').filter(Boolean)); if (on) s.add(c); else s.delete(c); n.className = [...s].join(' '); } }; }
  append(...kids) { for (const k of kids) { k.parent = this; this.children.push(k); } }
  replaceChildren(...kids) { this.children = []; this.append(...kids); }
  before(node) { const p = this.parent; node.parent = p; p.children.splice(p.children.indexOf(this), 0, node); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  text() { return this.textContent + this.children.map(c => c.text()).join(' '); }
  addEventListener(type, fn) { (this.on ??= {})[type] = fn; }
  focus() { this.ownerDocument.activeElement = this; }
  contains(node) { for (; node; node = node.parent) if (node === this) return true; return false; }
  getClientRects() { return this.hidden ? [] : [{}]; }
}
const fakeDoc = () => { const doc = { createElement: tag => new Node(doc, tag) }; return doc; };

test('the board lists each topic, says when there are none, and sits under the bubbles', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles);
  assert.equal(stageNode.children[0], board.node, 'before the bubbles');
  board.fill([]);
  assert.match(board.list.text(), /No active topics/);
  board.fill([topic(1, { title: 'Ship 0.8.10', progress: 40, owner: 'Rigel' }), topic(2, { title: 'Docs' })]);
  const [first, second] = board.list.children;
  assert.match(first.text(), /Ship 0\.8\.10.*Rigel.*40%/);
  assert.equal(first.children[2].children[0].style.width, '40%');
  assert.equal(first.children[2].attrs['aria-valuenow'], '40');
  assert.match(second.text(), /Docs.*Vega.*—/);
  assert.match(second.children[2].className, /w3d-board-bar-none/);
  // The same list again leaves the nodes alone.
  board.fill([topic(1, { title: 'Ship 0.8.10', progress: 40, owner: 'Rigel' }), topic(2, { title: 'Docs' })]);
  assert.equal(board.list.children[0], first);
});

test('each frame lays the board over the projected screen, and hides it with the back wall', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles);
  const wall = { mesh: { visible: true } };
  // An orthographic look straight at the back wall: 60 px a tile, the hall's middle at (600, 400).
  const scene = { size: stage, walls: [wall], project: (x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 }) };
  const room = { topics: [topic(1, { progress: 50 })] };
  board.frame(scene, 6, room, true);
  assert.equal(board.node.hidden, false);
  assert.equal(board.node.style.width, `${BOARD.width}px`);
  assert.match(board.node.style.transform, /^matrix\(/);
  assert.equal(board.covers({ x: 600 + ((TOPIC_AREA.left + 2) / TILE) * 60, y: 400 - ((TOPIC_AREA.bottom + 2) / TILE) * 60 }), true);
  assert.match(board.node.className, /w3d-board-still/, 'reduced motion: the bars do not ease');
  board.frame(scene, 6, room, false);
  assert.doesNotMatch(board.node.className, /w3d-board-still/);
  wall.mesh.visible = false;
  board.frame(scene, 6, room, false);
  assert.equal(board.node.hidden, true);
  wall.mesh.visible = true;
  board.frame(scene, 6, null, false);
  assert.equal(board.node.hidden, true, 'no room, no board');
  assert.equal(board.covers({ x: 600, y: 300 }), false, 'a hidden board takes no click');
});

function opened(topics) {
  const doc = fakeDoc(), root = new Node(doc, 'div'), toast = new Node(doc, 'div'), button = new Node(doc, 'button'), said = [];
  root.append(button, toast);
  button.focus();
  const panel = new TopicPanel(toast, { home: root, onToggle: open => said.push(open) });
  panel.open(topics);
  const press = (key, target = doc.activeElement, shiftKey = false) => {
    const event = { key, target, shiftKey, stopped: false, prevented: false, stopPropagation() { this.stopped = true; }, preventDefault() { this.prevented = true; } };
    panel.node.on.keydown(event);
    return event;
  };
  return { doc, root, button, panel, said, press };
}

test('the window shows each topic whole, with its owner, progress named after it, and note', () => {
  const long = 'A title that runs on '.padEnd(TITLE_CHARS, '.');
  const { panel } = opened([topic(1, { title: long, progress: 40, note: 'Waiting on review', owner: 'Rigel' }), topic(2)]);
  const [first, second] = panel.list.children, [title, owner, progress, note] = first.children;
  assert.deepEqual([title.textContent, owner.textContent, note.textContent], [long, 'Rigel', 'Waiting on review']);
  const [bar, pct] = progress.children;
  assert.deepEqual([bar.attrs.role, bar.attrs['aria-label'], bar.attrs['aria-valuenow'], bar.children[0].style.width, pct.textContent],
    ['progressbar', long, '40', '40%', '40%']);
  assert.match(second.text(), /Topic 2.*Vega.*No estimate/);
  assert.equal(second.children.length, 3, 'no note, and no bar without an estimate');
  assert.equal(second.children[2].children.length, 1);
  panel.fill([]);
  assert.match(panel.list.text(), /No active topics/);
});

test('the window is a named dialog that keeps the focus and gives it back', () => {
  const { doc, root, button, panel, said, press } = opened([topic(1)]);
  assert.deepEqual([panel.node.attrs.role, panel.node.attrs['aria-label'], root.children[1]], ['dialog', 'Active topics', panel.node]);
  assert.equal(doc.activeElement, panel.closer);
  press('Tab');
  assert.equal(doc.activeElement, panel.list);
  press('Tab');
  assert.equal(doc.activeElement, panel.closer, 'round again');
  press('Tab', panel.closer, true);
  assert.equal(doc.activeElement, panel.list, 'and backwards');
  assert.deepEqual([press('w').stopped, press('w').prevented, panel.isOpen], [true, false, true], 'no key walks the World behind it');
  panel.close();
  for (const way of [() => press('Escape'), () => press('t'), () => panel.closer.on.click()]) {
    button.focus();
    panel.open([]);
    way();
    assert.deepEqual([panel.isOpen, doc.activeElement], [false, button]);
  }
  button.focus();
  panel.open([]);
  button.hidden = true;
  panel.close();
  assert.equal(doc.activeElement, root, 'what had the focus is out of sight');
  assert.deepEqual(said.slice(0, 4), [true, false, true, false]);
});

test('the hover hint on the screen names the topics', () => {
  const view = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.ok(view.includes("text: 'Click to open the topics'"));
});

test('the whole big screen opens the list, its mark side too, and shows that it does', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles), scene = { size: stage, walls: [], project: (x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 }) };
  board.frame(scene, 6, { topics: [] }, false);
  const middle = y => ({ x: 600 + ((BIG_SCREEN.left + TOPIC_AREA.left) / 2 / TILE) * 60, y });
  const height = 400 - ((BIG_SCREEN.bottom + BIG_SCREEN.top) / 2 / TILE) * 60;
  assert.equal(board.covers(middle(height)), true, 'on the mark, left of the list, with no topics');
  assert.equal(board.covers(middle(height + 400)), false);
  assert.equal(board.node.children.at(-1).attrs['aria-hidden'], 'true', 'the mark in the corner is decoration');
  board.point(true);
  assert.match(board.node.className, /w3d-board-hover/);
  board.hide();
  assert.deepEqual([board.covers(middle(height)), /w3d-board-hover/.test(board.node.className)], [false, false]);
});
