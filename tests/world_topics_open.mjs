// Run with node --test tests/world_topics_open.mjs. Opening a hall's topics to be read: the click
// on the big screen, T and the bar's button (view.js), the screen's hit test and its mark, and the
// window over the World (world/topics.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { MAX_TOPICS, TITLE_CHARS, TOPIC_AREA, inQuad, topicScreen, TopicBoard, TopicPanel } from '../src/dashboard_static/world/topics.js';
import { BIG_SCREEN } from '../src/dashboard_static/world/halls.js';
import { TILE } from '../src/dashboard_static/world/geo.js';

const topic = (id, extra = {}) => ({ id, title: `Topic ${id}`, progress: null, note: null, owner: 'Vega', createdMs: 1, updatedMs: 2, ...extra });

// A DOM just big enough for the board and the window.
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
    closeCard() { log.push('card'); }, closeDialog() { this.closed++; }, toggleHelp(on) { this.dom.help.hidden = !on; },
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

/** A board in a hall seen as `project` draws it, and a point on the screen's frame, left of the topics. */
function screenSeen(project, topics) {
  const doc = fakeDoc(), stageNode = new Node(doc, 'div'), bubbles = new Node(doc, 'div');
  stageNode.append(bubbles);
  const board = new TopicBoard(bubbles), scene = { size: { width: 1200, height: 800 }, walls: [], project };
  board.frame(scene, 6, { topics }, false);
  const z = -6 + TOPIC_AREA.face / TILE;
  const at = (x, y) => project(x / TILE, y / TILE, z);
  return { board, scene, onMark: at((BIG_SCREEN.left + TOPIC_AREA.left) / 2, (BIG_SCREEN.bottom + BIG_SCREEN.top) / 2), at };
}

// Straight at the back wall, near and far, and from a corner, where the wall runs at a slant.
const near = (x, y) => ({ x: 600 + x * 140, y: 400 - y * 140 });
const far = (x, y) => ({ x: 600 + x * 30, y: 400 - y * 30 });
const slant = (x, y, z) => ({ x: 600 + (x - z) * 40, y: 400 - y * 40 + (x + z) * 20 });
const eight = Array.from({ length: MAX_TOPICS }, (_, i) => topic(i + 1));

test('a click anywhere on the big screen is on it: near, far and compact, slanted, and with no topics', () => {
  for (const [project, topics, what] of [[near, eight, 'near'], [far, eight, 'far'], [slant, eight, 'slanted'], [near, [], 'empty'], [far, [], 'far and empty']]) {
    const { board, onMark, at } = screenSeen(project, topics);
    assert.equal(board.covers(onMark), true, `${what}: at the screen's left edge`);
    for (const [x, y] of [[BIG_SCREEN.left - 2, 30], [BIG_SCREEN.right + 2, 30], [0, BIG_SCREEN.bottom - 2], [0, BIG_SCREEN.top + 2]]) {
      assert.equal(board.covers(at(x, y)), false, `${what}: beside the screen at ${x}, ${y}`);
    }
  }
  assert.match(screenSeen(far, eight).board.node.className, /w3d-board-compact/, 'the far case is the compact board');
});

test('the hit test follows a slanted shape, not the box round it, whichever way it is given', () => {
  const corners = [{ x: 100, y: 300 }, { x: 500, y: 400 }, { x: 480, y: 220 }, { x: 100, y: 100 }];
  for (const ring of [corners, [...corners].reverse()]) {
    assert.equal(inQuad(ring, { x: 300, y: 250 }), true);
    assert.equal(inQuad(ring, { x: 450, y: 140 }), false, 'above the slanted top edge');
    assert.equal(inQuad(ring, { x: 90, y: 200 }), false);
  }
  assert.equal(inQuad([0, 1, 2, 3].map(() => ({ x: 5, y: 5 })), { x: 9, y: 9 }), false, 'no shape');
});

test('a hidden board takes no click, and lights its edge only while pointed at', () => {
  const { board, scene, onMark } = screenSeen(near, eight);
  board.point(true);
  assert.match(board.node.className, /w3d-board-hover/);
  board.hide();
  assert.deepEqual([board.covers(onMark), /w3d-board-hover/.test(board.node.className)], [false, false]);
  board.frame(scene, 6, { topics: eight }, false);
  assert.equal(board.covers(onMark), true);
});

test('the mark that the screen opens is decoration, and a compact board still opens every topic', () => {
  const { board } = screenSeen(far, eight);
  assert.equal(board.mark.attrs['aria-hidden'], 'true');
  assert.ok(board.list.children.some(li => li.hidden), 'some topics do not fit');
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-board-row\[hidden\] \{ display: none; \}/, 'what does not fit is not read aloud either');
  const { panel } = opened(eight);
  assert.equal(panel.list.children.filter(li => !li.hidden).length, MAX_TOPICS);
});
