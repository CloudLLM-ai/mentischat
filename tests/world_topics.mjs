// Run with node --test tests/world_topics.mjs. A room's active topics on the big screen of its
// hall (src/dashboard_static/world/topics.js), and how the World's state keeps them (state.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  MAX_TOPICS, TITLE_CHARS, NOTE_CHARS, MIN_FONT_PX, MAX_FONT_PX, MIN_BOARD_PX, MIN_SCREEN_PX, TOPIC_AREA,
  progressOf, normalizeTopics, topicRows, topicScreen, boardLayout, TopicBoard, MIN_ROW_EM,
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

test('the board fills the screen with text sized to its rows, between the smallest and largest', () => {
  const big = boardLayout(box(100, 100, 600, 400), stage, 3);
  assert.deepEqual([big.x, big.y, big.w, big.h], [100, 100, 600, 400]);
  assert.equal(big.font, MAX_FONT_PX);
  const fit = boardLayout(box(100, 100, 400, 200), stage, 8);
  assert.ok(fit.font >= MIN_FONT_PX && fit.font < MAX_FONT_PX);
  assert.equal(fit.h, 200);
});

test('a narrow screen sizes the text to its width too, so every row keeps room for its title', () => {
  // The hall's default view: the screen is about as wide as tall, and four rows fit its height at a
  // large size, but owner, bar and % would then leave the title no width at all.
  const at = boardLayout(box(740, 240, 135, 135), stage, 4);
  assert.ok(at.w / at.font >= MIN_ROW_EM, `${at.w}px at ${at.font}px is under ${MIN_ROW_EM} text sizes wide`);
  assert.ok(at.font >= MIN_FONT_PX);
  assert.equal(at.x + at.w / 2, 740 + 135 / 2, 'centred on the screen');
  for (const [w, h, rows] of [[600, 400, 3], [400, 200, 8], [100, 40, 8], [300, 600, 1], [160, 500, 8]]) {
    const b = boardLayout(box(100, 100, w, h), stage, rows);
    assert.ok(b.w / b.font >= MIN_ROW_EM, `${w}x${h} with ${rows} rows: ${b.w}px at ${b.font}px`);
  }
});

test('a small screen grows the board past it, up from its bottom, so the text stays readable', () => {
  const at = boardLayout(box(500, 300, 100, 40), stage, 8);
  assert.equal(at.font, MIN_FONT_PX);
  assert.ok(at.h > 40);
  assert.equal(at.y + at.h, 340, 'bottom edge kept');
  assert.equal(at.w, MIN_BOARD_PX);
  assert.equal(at.x + at.w / 2, 550, 'centred on the screen');
});

test('the board hides when the screen is behind the camera, off the stage or too small to read', () => {
  assert.equal(boardLayout([null, { x: 1, y: 1 }, { x: 2, y: 2 }, { x: 3, y: 3 }], stage, 1), null);
  assert.equal(boardLayout(box(1300, 100, 200, 100), stage, 1), null);
  assert.equal(boardLayout(box(-400, 100, 200, 100), stage, 1), null);
  assert.equal(boardLayout(box(100, 100, MIN_SCREEN_PX - 1, 100), stage, 1), null);
  assert.equal(boardLayout(null, stage, 1), null);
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
  assert.equal(board.node.style.width, `${Math.round(((TOPIC_AREA.right - TOPIC_AREA.left) / TILE) * 60)}px`);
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
