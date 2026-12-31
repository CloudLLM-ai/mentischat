// Run with node --test tests/world_topics.mjs. A room's active topics on the big screen of its
// hall (src/dashboard_static/world/topics.js), and how the World's state keeps them (state.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  MAX_TOPICS, TITLE_CHARS, NOTE_CHARS, MIN_SCREEN_PX, TOPIC_AREA, BOARD_PX,
  progressOf, normalizeTopics, topicRows, topicScreen, boardPlacement, TopicBoard, MIN_ROW_EM, MIN_READ_PX, COMPACT_ROW_EM,
} from '../src/dashboard_static/world/topics.js';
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
  const back = hallFor('library', [1, 2], {}).walls[0].geo;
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

test('the board is drawn at its own size, with text sized to its rows and room for each title', () => {
  for (const rows of [1, 3, 8]) {
    const at = boardPlacement(box(100, 100, 400, 230), stage, rows);
    assert.equal(at.w, BOARD_PX);
    assert.ok(at.w / at.font >= MIN_ROW_EM, `${rows} rows: ${at.w}px at ${at.font}px`);
    assert.ok(at.h >= at.font * (2.1 + rows * 1.5) - 0.01, `${rows} rows fit the panel's height`);
  }
});

test('the board hides when the screen is off the stage or too small to read', () => {
  assert.equal(boardPlacement([null, { x: 1, y: 1 }, { x: 2, y: 2 }, { x: 3, y: 3 }], stage, 1), null);
  assert.equal(boardPlacement(box(1300, 100, 200, 100), stage, 1), null);
  assert.equal(boardPlacement(box(-400, 100, 200, 100), stage, 1), null);
  assert.equal(boardPlacement(box(100, 100, MIN_SCREEN_PX - 1, 100), stage, 1), null);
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
  // An orthographic look straight at the back wall: 60 px a tile (a screen wide enough to read
  // without growing), the hall's middle at (600, 400).
  const scene = { size: stage, walls: [wall], project: (x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 }) };
  const room = { topics: [topic(1, { progress: 50 })] };
  board.frame(scene, 6, room, true);
  assert.equal(board.node.hidden, false);
  assert.equal(board.node.style.width, `${BOARD_PX}px`);
  assert.match(board.node.className, /w3d-board-still/, 'reduced motion: the bars do not ease');
  board.frame(scene, 6, room, false);
  assert.doesNotMatch(board.node.className, /w3d-board-still/);
  wall.mesh.visible = false;
  board.frame(scene, 6, room, false);
  assert.equal(board.node.hidden, true);
  wall.mesh.visible = true;
  board.frame(scene, 6, null, false);
  assert.equal(board.node.hidden, true, 'no room, no board');
});

/** Where `transform` (a CSS matrix3d, origin at the top left) puts the point (x, y). */
function mapped(transform, x, y) {
  const m = transform.match(/^matrix3d\(([^)]*)\)$/);
  assert.ok(m, `not a matrix3d: ${transform}`);
  const v = m[1].split(',').map(Number);
  const X = v[0] * x + v[4] * y + v[12], Y = v[1] * x + v[5] * y + v[13], W = v[3] * x + v[7] * y + v[15];
  return { x: X / W, y: Y / W };
}

test('the board lies on the screen itself, corner on corner, however the wall is seen', () => {
  // A hall seen from a corner, as the World draws it: the back wall runs across the page at a
  // slant, so the screen's outline on the page is a slanted four-sided shape, not a box.
  const views = [
    (x, y, z) => ({ x: 600 + (x - z) * 40, y: 400 - y * 40 + (x + z) * 20 }),
    (x, y, z) => ({ x: 600 + (x + z) * 35, y: 380 - y * 45 + (z - x) * 15 }),
    (x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 }),
    // The top recedes from the camera, making it narrower than the base.
    (x, y) => ({ x: 600 + 80 * x / (1 + y / 8), y: 400 - 80 * y / (1 + y / 8) }),
  ];
  for (const project of views) {
    const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
    stageNode.append(bubbles);
    const board = new TopicBoard(bubbles);
    const scene = { size: stage, walls: [{ mesh: { visible: true } }], project };
    board.frame(scene, 6, { topics: [topic(1, { title: 'Rust IceBreaker', progress: 60 })] }, false);
    assert.equal(board.node.hidden, false);
    const w = parseFloat(board.node.style.width), h = parseFloat(board.node.style.height);
    const [bl, br, tr, tl] = topicScreen(6).map(p => project(...p));
    for (const [[x, y], want, name] of [[[0, 0], tl, 'top left'], [[w, 0], tr, 'top right'], [[w, h], br, 'bottom right'], [[0, h], bl, 'bottom left']]) {
      const got = mapped(board.node.style.transform, x, y);
      assert.ok(Math.abs(got.x - want.x) < 0.5 && Math.abs(got.y - want.y) < 0.5, `${name}: ${JSON.stringify(got)} is not on the screen's ${JSON.stringify(want)}`);
    }
    const least = /w3d-board-compact/.test(board.node.className) ? COMPACT_ROW_EM : MIN_ROW_EM;
    assert.ok(w / parseFloat(board.node.style.fontSize) >= least, 'each row keeps room for its title');
  }
});

test('the board hides when the screen is behind the camera, seen from behind, or a speck', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles);
  const room = { topics: [topic(1)] };
  const show = project => { board.frame({ size: stage, walls: [{ mesh: { visible: true } }], project }, 6, room, false); return !board.node.hidden; };
  assert.equal(show((x, y) => ({ x: 600 + x * 60, y: 400 - y * 60 })), true);
  assert.equal(show(() => null), false, 'behind the camera');
  assert.equal(show((x, y) => ({ x: 600 - x * 60, y: 400 - y * 60 })), false, 'mirrored: the wall is seen from behind');
  assert.equal(show((x, y) => ({ x: 600 + x * 2, y: 400 - y * 2 })), false, 'too far away to read');
});

test('far away, the board turns compact: no owner column, larger text, and as many topics as fit', () => {
  // The hall's usual zoom: the topics area is about 200 px wide on the page.
  const small = boardPlacement(box(700, 220, 203, 85), stage, 8);
  assert.equal(small.compact, true);
  const scale = 203 / small.w;
  assert.ok(small.font * scale >= MIN_READ_PX - 0.01, `text is ${small.font * scale}px on the page`);
  assert.ok(small.w / small.font >= COMPACT_ROW_EM - 0.01, 'a compact row keeps room for its title');
  assert.ok(small.shown >= 1 && small.shown < 8);
  assert.equal(small.more, 8 - small.shown);
  assert.ok(small.h >= small.font * (2.1 + (small.shown + (small.more ? 1 : 0)) * 1.5) - 0.01, 'the rows shown and the "+N more" line fit');
  // Close up: the full rows, every topic, the owner shown.
  const near = boardPlacement(box(300, 100, 700, 400), stage, 8);
  assert.equal(near.compact, false);
  assert.equal(near.shown, 8);
  assert.equal(near.more, 0);
});

test('the topics have the whole screen, and even a far board keeps room for three of them', () => {
  assert.equal(TOPIC_AREA.left - BIG_SCREEN.left, BIG_SCREEN.right - TOPIC_AREA.right);
  for (let width = MIN_SCREEN_PX; width <= 900; width += 3) {
    for (let rows = 1; rows <= 8; rows++) {
      const at = boardPlacement(box(100, 100, width, width * 0.42), stage, rows);
      assert.equal(at.h, 204, 'as high as it has always been, so the text is as large');
      assert.ok(at.shown >= Math.min(rows, 3), `${width}px, ${rows} topics: ${at.shown} shown`);
    }
  }
});

test('a compact board hides the owners and the topics past what fits, and says how many more', () => {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles);
  // As in a browser, a list's children are a live collection, not an array: no forEach or map.
  const realChildren = board.list.replaceChildren.bind(board.list);
  board.list.replaceChildren = (...kids) => { realChildren(...kids); board.list.children.forEach = undefined; board.list.children.map = undefined; };
  const topics = Array.from({ length: 8 }, (_, i) => topic(i + 1, { title: `Topic ${i + 1}`, progress: 10 * i }));
  const far = { size: stage, walls: [{ mesh: { visible: true } }], project: (x, y) => ({ x: 600 + x * 30, y: 400 - y * 30 }) };
  board.frame(far, 6, { topics }, false);
  assert.match(board.node.className, /w3d-board-compact/);
  const hidden = board.list.children.filter(li => li.hidden).length;
  assert.ok(hidden > 0, 'not every topic fits');
  assert.equal(board.more.hidden, false);
  assert.equal(board.more.text(), `+${hidden} more`);
  const near = { ...far, project: (x, y) => ({ x: 600 + x * 140, y: 400 - y * 140 }) };
  board.frame(near, 6, { topics }, false);
  assert.doesNotMatch(board.node.className, /w3d-board-compact/);
  assert.equal(board.list.children.filter(li => li.hidden).length, 0);
  assert.equal(board.more.hidden, true);
});
