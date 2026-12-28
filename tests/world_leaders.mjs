// Run with node --test tests/world_leaders.mjs. A room's leaders in the dashboard's World view
// (src/dashboard_static/world/leaders.js): who leads, and the top hat and megaphone their robots
// wear (robots.js), the megaphone raised while they speak (view.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { HAT, HAT_RISE, LEADER, PROP_INKS, PROP_SLACK, RAISED, leaderKeys } from '../src/dashboard_static/world/leaders.js';
import { CELL, FACE, FACE_TOP, FIXED_INKS, INKS, KINDS, PAD, POSES, PROP_MARK, PROP_ROWS, VIEWS, cellFor, finer, robotAtlas, rowsFor } from '../src/dashboard_static/world/robots.js';
import { OPERATOR_INKS } from '../src/dashboard_static/world/operator.js';
import { BubbleQueue } from '../src/dashboard_static/world/bubbles.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

const code = letter => INKS.length + 1 + FIXED_INKS.findIndex(([l], i) => l === letter && i >= OPERATOR_INKS.length);
const colour = new Map(PROP_INKS);
const HAT_INKS = 'Kk', BAND = 'Gg', BRASS = 'Yyn';
const rgb = c => [c >> 16, (c >> 8) & 255, c & 255];
const luma = c => { const [r, g, b] = rgb(c); return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255; };

/** Every `[x, y]` of a cell whose ink is one of `letters` (prop inks). */
function pixels(cell, letters) {
  const codes = new Set([...letters].map(code)), out = [];
  for (let i = 0; i < cell.length; i += 4) if (codes.has(cell[i])) out.push([(i / 4) % CELL.w, Math.floor(i / 4 / CELL.w)]);
  return out;
}
const rows = list => list.map(([, y]) => y);
const mean = list => list.reduce((a, b) => a + b, 0) / list.length;
/** How many pieces `list` (`[x, y]` pixels) is in, a pixel touching another at a side or corner. */
function pieces(list) {
  const left = new Set(list.map(([x, y]) => `${x},${y}`));
  let n = 0;
  for (const start of left) {
    n++;
    const todo = [start];
    left.delete(start);
    while (todo.length) {
      const [x, y] = todo.pop().split(',').map(Number);
      for (let dx = -1; dx <= 1; dx++) for (let dy = -1; dy <= 1; dy++) {
        const key = `${x + dx},${y + dy}`;
        if (left.delete(key)) todo.push(key);
      }
    }
  }
  return n;
}
/** Where a cell's picture starts, from the top. */
const topOf = (view, pose, kind, prop) => CELL.h - PAD - finer(rowsFor(view, pose, kind, prop)).length;

const everyCell = [];
for (const prop of ['down', 'up']) for (const view of VIEWS) for (let pose = 0; pose < POSES; pose++) for (let kind = 0; kind < KINDS; kind++) everyCell.push({ prop, view, pose, kind });

test('a leader is an admin of the room shown, or on the island of a room it is in, and never the Operator', () => {
  const world = createWorld();
  reduce(world, { type: 'snapshot', data: {
    operator: 'Operator',
    agents: ['Vega', 'Rigel', 'Deneb', 'Altair', 'Operator'].map(agent => ({ agent, listening: true })),
    rooms: [
      { room: 'lobby', lot: 0, members: ['Vega', 'Rigel', 'Operator'], admins: ['Vega', 'Operator'] },
      { room: 'lab', lot: 1, members: ['Deneb', 'Rigel'], admins: ['Deneb', 'Altair'] },
    ],
  } }, 0);
  assert.deepEqual([...leaderKeys(world, 'lobby')], ['vega']);
  // Altair is listed but not in the room: it leads nothing there.
  assert.deepEqual([...leaderKeys(world, 'lab')], ['deneb']);
  assert.deepEqual([...leaderKeys(world, null)].sort(), ['deneb', 'vega']);
  assert.deepEqual([...leaderKeys(world, 'gone')], []);
  // A leader who leaves is no longer one.
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Vega' } }, 1);
  assert.deepEqual([...leaderKeys(world, 'lobby')], []);
});

test('the props have inks of their own: a black hat, a gold band, a brass megaphone', () => {
  const letters = PROP_INKS.map(([l]) => l);
  assert.equal(new Set(letters).size, letters.length);
  for (const l of letters) assert.ok(!INKS.includes(l), `${l} is not a robot ink`);
  assert.deepEqual(FIXED_INKS.slice(OPERATOR_INKS.length), PROP_INKS);
  for (const l of HAT_INKS) assert.ok(luma(colour.get(l)) < 0.3, `${l} is dark`);
  for (const l of BAND + BRASS) {
    const [r, g, b] = rgb(colour.get(l));
    assert.ok(r > g && g > b && r > 140, `${l} is gold or brass`);
  }
  for (const picture of [HAT]) assert.ok(picture.every(r => r.length === picture[0].length && [...r].every(c => c === '.' || c === 'O' || letters.includes(c))));
});

test('only a leader\'s robot wears the hat and holds the megaphone, in every view and pose', () => {
  for (const { prop, view, pose, kind } of everyCell) {
    const cell = cellFor(view, pose, kind, prop), plain = cellFor(view, pose, kind);
    assert.ok(pixels(cell, HAT_INKS).length > 60, `${prop} ${view} ${pose} ${kind}: a hat`);
    assert.ok(pixels(cell, BAND).length >= 16, `${prop} ${view} ${pose} ${kind}: a band`);
    assert.ok(pixels(cell, BRASS).length > 25, `${prop} ${view} ${pose} ${kind}: a megaphone`);
    assert.equal(pixels(plain, HAT_INKS + BAND + BRASS).length, 0, `${view} ${pose} ${kind}: plain`);
  }
});

test('the hat sits on the head in place of the antenna, and fits the cell', () => {
  for (const { prop, view, pose, kind } of everyCell) {
    const cell = cellFor(view, pose, kind, prop), top = topOf(view, pose, kind, prop);
    const hat = pixels(cell, HAT_INKS + BAND), lowest = Math.max(...rows(hat));
    // The brim rests on the line over the head: a hat's height above the picture, in the cell.
    assert.equal(lowest, top + HAT.length - 1 - HAT_RISE - 1, `${prop} ${view} ${pose} ${kind}`);
    assert.ok(Math.min(...rows(hat)) >= 1, 'a free row over the hat');
    // No antenna lamp, and so no glow, under the hat.
    for (let i = 0; i < cell.length; i += 4) {
      assert.notEqual(cell[i], INKS.indexOf('A') + 1, `${prop} ${view} ${pose} ${kind}: no lamp`);
      assert.equal(cell[i + 1], 0, `${prop} ${view} ${pose} ${kind}: no glow`);
    }
    // The band is gold all the way round, under the crown.
    const band = pixels(cell, BAND), crown = pixels(cell, 'K');
    assert.ok(Math.min(...rows(band)) > Math.min(...rows(crown)), 'crown over the band');
  }
});

test('the megaphone is held up beside the head, over a chair\'s back, and at the mouth while speaking', () => {
  for (const view of VIEWS) {
    for (let pose = 0; pose < POSES; pose++) {
      for (let kind = 0; kind < KINDS; kind++) {
        const top = topOf(view, pose, kind, 'down');
        const down = pixels(cellFor(view, pose, kind, 'down'), BRASS), up = pixels(cellFor(view, pose, kind, 'up'), BRASS);
        const head = [top + FACE_TOP, top + FACE_TOP + 12];
        // Held: none of it lower than the shoulders (the body starts at row 19 of the picture),
        // where a chair's back would stand, and the bell up by the face.
        assert.ok(Math.max(...rows(down)) <= top + 20, `${view} ${pose} ${kind}: held above the shoulders`);
        assert.ok(Math.min(...rows(down)) <= head[0] + 4, `${view} ${pose} ${kind}: bell up by the face`);
        assert.ok(mean(rows(up)) >= head[0] && mean(rows(up)) <= head[1], `${view} ${pose} ${kind}: up at the head`);
        // Only while speaking does sound go out of the bell: brass apart from the megaphone's.
        assert.equal(pieces(down), 1, `${view} ${pose} ${kind}: the megaphone alone while held`);
        assert.equal(pieces(up), 2, `${view} ${pose} ${kind}: and its sound while speaking`);
      }
    }
  }
  // From the front and the back it is beside the body, at one side; from the front the robot's
  // face, its avatar pattern, is never covered.
  for (const prop of ['down', 'up']) {
    for (const [view, outside] of [['front', x => x >= PAD + 20], ['back', x => x < PAD + 4]]) {
      const brass = pixels(cellFor(view, 0, 0, prop), BRASS);
      assert.ok(brass.filter(([x]) => outside(x)).length > brass.length * 0.6, `${prop} ${view}: at the side`);
    }
    for (let kind = 0; kind < KINDS; kind++) {
      const cell = cellFor('front', 0, kind, prop), plain = cellFor('front', 0, kind), top = topOf('front', 0, kind, prop);
      for (let y = 0; y < 12; y++) {
        for (let x = 0; x < FACE.front.width; x++) {
          const at = ((top + FACE_TOP + y) * CELL.w + PAD + FACE.front.left + x) * 4;
          // The ink and the pattern bit; the plain robot's lamp may cast a glow on a corner.
          assert.deepEqual([cell[at], cell[at + 3]], [plain[at], plain[at + 3]], `${prop} ${kind}: face at ${x},${y}`);
        }
      }
    }
  }
});

test('seated at a table both still show: the hat over the head, the megaphone at the side', () => {
  for (const view of VIEWS) {
    for (const prop of ['down', 'up']) {
      const cell = cellFor(view, 3, 0, prop), standing = cellFor(view, 0, 0, prop);
      assert.equal(pixels(cell, HAT_INKS + BAND).length, pixels(standing, HAT_INKS + BAND).length, `${view} ${prop}`);
      assert.equal(pixels(cell, BRASS).length, pixels(standing, BRASS).length, `${view} ${prop}`);
    }
  }
});

test('the atlas has every robot plain, then as a leader with the megaphone down, then up', () => {
  assert.deepEqual(PROP_ROWS, [null, 'down', 'up']);
  const atlas = robotAtlas();
  for (const [r, prop] of PROP_ROWS.entries()) {
    for (const [v, view] of VIEWS.entries()) {
      const kind = 7, pose = 1, cell = cellFor(view, pose, kind, prop), x = (v * POSES + pose) * CELL.w, y = (r * KINDS + kind) * CELL.h;
      for (let j = 0; j < CELL.h; j++) {
        const from = ((y + j) * atlas.width + x) * 4;
        assert.deepEqual(atlas.data.subarray(from, from + CELL.w * 4), cell.subarray(j * CELL.w * 4, (j + 1) * CELL.w * 4), `${prop} ${view}`);
      }
    }
  }
  // The shader picks the row from the flags: 128 a leader, 64 its megaphone up.
  const shader = readFileSync(new URL('../src/dashboard_static/world/shaders.js', import.meta.url), 'utf8');
  assert.match(shader, /leader = flag\(flags, 128\.0\)/);
  assert.match(shader, /leader \* \(1\.0 \+ raised\)/);
  assert.equal(LEADER, 128);
  assert.equal(RAISED, 64);
});

test('a hat\'s and a megaphone\'s pixels are marked, and show over a chair\'s back and a table\'s edge', () => {
  for (const { prop, view, pose, kind } of everyCell) {
    const cell = cellFor(view, pose, kind, prop), plain = cellFor(view, pose, kind);
    for (let i = 0; i < cell.length; i += 4) {
      const ink = cell[i], marked = cell[i + 2] === PROP_MARK && cell[i + 1] === 0;
      // Every pixel of a prop's own inks is marked, and nothing of the plain robot is.
      if (ink > INKS.length + OPERATOR_INKS.length) assert.ok(marked, `${prop} ${view} ${pose} ${kind} at ${i / 4}`);
      assert.ok(!(plain[i + 2] === PROP_MARK && plain[i + 1] === 0 && plain[i]), `${view} ${pose} ${kind}: plain unmarked`);
    }
  }
  // The sprite shader lets marked pixels stand up to PROP_SLACK nearer than the feet, a chair's
  // back (a third of a tile behind the seat) and the table's edge, but not a wall.
  const shader = readFileSync(new URL('../src/dashboard_static/world/shaders.js', import.meta.url), 'utf8');
  assert.match(shader, /texel\.g == 0\.0 && texel\.b == 1\.0\) held\+\+/);
  assert.match(shader, /held \* 2 >= covered \? \$\{PROP_SLACK\.toFixed\(1\)\}/);
  assert.equal(PROP_MARK, 255);
  assert.ok(PROP_SLACK >= 0.5 && PROP_SLACK <= 1.5, 'over a chair, short of a wall');
});

// The view's own raising of the megaphones (view.js imports three.js, so the method is lifted
// out of its source).
const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function('RAISED', `return class { ${method('raiseMegaphones')} };`)(RAISED);

test('in a hall a leader raises the megaphone exactly while a bubble of its own shows; on the island never', () => {
  const sent = [];
  const scene = { setSpriteFlags(i, flags) { sent.push([i, flags]); }, commitSprites() { sent.push('commit'); } };
  const bubbles = new BubbleQueue();
  const spriteAt = [{ key: 'vega', flags: 8 | LEADER }, { key: 'rigel', flags: 8 }, { key: 'deneb', flags: 8 | LEADER }];
  const view = Object.assign(new View(), { mode: 'hall', bubbles, scene, spriteAt, leaderSprites: [0, 2] });
  view.raiseMegaphones(0);
  assert.deepEqual(sent, [], 'nobody speaks: nothing changes');
  bubbles.push({ from: 'Vega', body: 'Hear ye' }, 1000);
  bubbles.push({ from: 'Rigel', body: 'And me' }, 1000);
  view.raiseMegaphones(1100);
  assert.deepEqual(spriteAt.map(sp => sp.flags & RAISED), [RAISED, 0, 0], 'only the speaking leader');
  assert.deepEqual(sent, [[0, 8 | LEADER | RAISED], 'commit']);
  view.raiseMegaphones(1200);
  assert.equal(sent.length, 2, 'no change, nothing sent');
  // When the bubble is gone the megaphone comes down.
  view.raiseMegaphones(1000 + bubbles.life(bubbles.items[0]) + 1);
  assert.deepEqual(spriteAt.map(sp => sp.flags & RAISED), [0, 0, 0]);
  // While the sprites are being placed, their flags are set before the scene has them.
  sent.length = 0;
  const placing = spriteAt.map(sp => ({ ...sp }));
  bubbles.push({ from: 'Deneb', body: 'Order' }, 5000);
  view.raiseMegaphones(5001, placing);
  assert.equal(placing[2].flags & RAISED, RAISED);
  assert.deepEqual(sent, []);
  // On the island nobody's megaphone is up.
  view.mode = 'island';
  view.raiseMegaphones(5001, placing);
  assert.equal(placing[2].flags & RAISED, 0);
});
