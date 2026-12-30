// Run with node --test tests/world_leaders.mjs. A room's leaders in the dashboard's World view
// (src/dashboard_static/world/leaders.js): who leads, the top hat and megaphone a lead's robot
// wears and the police badge a room admin's wears (robots.js), the megaphone raised while it
// speaks (view.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { BADGE, CHIEF, CHIEF_PROPS, HAT, HAT_RISE, HELD, LEADER, PROP_INKS, PROP_SLACK, RAISED, SPEAKING, adminKeys, chiefKeys, leadKeys, leaderKeys } from '../src/dashboard_static/world/leaders.js';
import { BADGE_LEFT, CELL, FACE, FACE_TOP, FIXED_INKS, INKS, KINDS, OPERATOR_CELL, OPERATOR_POSES, PAD, POSES, PROP_MARK, PROP_ROWS, VIEWS, cellFor, finer, robotAtlas, rowsFor } from '../src/dashboard_static/world/robots.js';
import { OPERATOR_INKS } from '../src/dashboard_static/world/operator.js';
import { BubbleQueue } from '../src/dashboard_static/world/bubbles.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';

const code = letter => INKS.length + 1 + FIXED_INKS.findIndex(([l], i) => l === letter && i >= OPERATOR_INKS.length);
const colour = new Map(PROP_INKS);
const HAT_INKS = 'Kk', BAND = 'Gg', BRASS = 'RYyn', HEADSET = 'cCm', CLIPBOARD = 'bdrl', CHIEF_INKS = HEADSET + CLIPBOARD;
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

test('a room admin wears the badge and a lead the hat: in the room shown, on the island in any room it is in, never the Operator', () => {
  const world = createWorld();
  reduce(world, { type: 'snapshot', data: {
    operator: 'Operator',
    agents: [
      ...['Vega', 'Rigel', 'Deneb', 'Altair'].map(agent => ({ agent, listening: true })),
      { agent: 'Heron', listening: true, lead: true },
      { agent: 'Ibis', listening: true, lead: true },
      { agent: 'Operator', listening: true, lead: true },
    ],
    rooms: [
      { room: 'lobby', lot: 0, members: ['Vega', 'Rigel', 'Heron', 'Ibis', 'Operator'], admins: ['Vega', 'Ibis', 'Operator'] },
      { room: 'lab', lot: 1, members: ['Deneb', 'Rigel'], admins: ['Deneb', 'Altair'] },
    ],
  } }, 0);
  const sorted = set => [...set].sort();
  // In the lobby: Vega is an admin only, Heron a lead only, Ibis both.
  assert.deepEqual(sorted(adminKeys(world, 'lobby')), ['ibis', 'vega']);
  assert.deepEqual(sorted(leadKeys(world, 'lobby')), ['heron', 'ibis']);
  assert.deepEqual(sorted(leaderKeys(world, 'lobby')), ['heron', 'ibis', 'vega'], 'leaderKeys is both together');
  // Altair is listed but not in the room: it is admin of nothing there.
  assert.deepEqual(sorted(adminKeys(world, 'lab')), ['deneb']);
  assert.deepEqual(sorted(leadKeys(world, 'lab')), [], 'the leads are in the lobby, not the lab');
  // On the island: an admin of any room it is in, a lead in any room.
  assert.deepEqual(sorted(adminKeys(world, null)), ['deneb', 'ibis', 'vega']);
  assert.deepEqual(sorted(leadKeys(world, null)), ['heron', 'ibis']);
  for (const where of ['lobby', 'lab', null, 'gone']) {
    assert.ok(!adminKeys(world, where).has('operator') && !leadKeys(world, where).has('operator'), `${where}: never the Operator`);
  }
  assert.deepEqual(sorted(leaderKeys(world, 'gone')), []);
  // A leader who leaves is no longer one.
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Vega' } }, 1);
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Ibis' } }, 1);
  assert.deepEqual(sorted(adminKeys(world, 'lobby')), []);
  assert.deepEqual(sorted(leadKeys(world, 'lobby')), ['heron']);
});

test('a Chief of Staff is read from role, combines with admin, never with Leader, and is never the Operator', () => {
  const world = createWorld();
  reduce(world, { type: 'snapshot', data: {
    operator: 'Operator',
    agents: [
      { agent: 'Mira', listening: true, role: 'chief_of_staff' },
      { agent: 'Spica', listening: true, role: 'chief_of_staff', lead: true }, // role wins: never a Leader
      { agent: 'Heron', listening: true, role: 'lead', lead: true },
      { agent: 'Vega', listening: true, role: 'member' },
      { agent: 'Drifter', listening: true, role: 'chief_of_staff' },
      { agent: 'Operator', listening: true, role: 'chief_of_staff' },
    ],
    rooms: [
      { room: 'lobby', lot: 0, members: ['Mira', 'Spica', 'Heron', 'Vega', 'Operator'], admins: ['Spica', 'Vega', 'Operator'] },
      { room: 'lab', lot: 1, members: ['Vega'], admins: [] },
    ],
  } }, 0);
  const sorted = set => [...set].sort();
  // In the lobby: Mira is Chief only, Spica is Chief + Admin (never Leader), Heron is Leader, Vega is Admin.
  assert.deepEqual(sorted(chiefKeys(world, 'lobby')), ['mira', 'spica']);
  assert.deepEqual(sorted(leadKeys(world, 'lobby')), ['heron']);
  assert.deepEqual(sorted(adminKeys(world, 'lobby')), ['spica', 'vega']);
  assert.deepEqual(sorted(leaderKeys(world, 'lobby')), ['heron', 'mira', 'spica', 'vega']);
  // Lab has no Chiefs or Leaders.
  assert.deepEqual(sorted(chiefKeys(world, 'lab')), []);
  // On the island: every non-Operator Chief of Staff (even Drifter in no room).
  assert.deepEqual(sorted(chiefKeys(world, null)), ['drifter', 'mira', 'spica']);
  assert.ok(!chiefKeys(world, 'lobby').has('operator') && !chiefKeys(world, null).has('operator'));
  // Promoting/demoting live via agent event changes chiefKeys/leadKeys and bumps shape.
  const shapeBefore = world.shape;
  reduce(world, { type: 'agent', data: { agent: 'Heron', change: 'updated', role: 'chief_of_staff' } }, 1);
  assert.ok(world.shape > shapeBefore);
  assert.ok(chiefKeys(world, 'lobby').has('heron') && !leadKeys(world, 'lobby').has('heron'));
  reduce(world, { type: 'agent', data: { agent: 'Heron', change: 'updated', role: 'member' } }, 2);
  assert.ok(!chiefKeys(world, 'lobby').has('heron') && !leadKeys(world, 'lobby').has('heron'));
});

test('the props have inks of their own: hat, gold band, brass megaphone, silver/cyan headset and wood/ivory clipboard', () => {
  const letters = PROP_INKS.map(([l]) => l);
  assert.equal(new Set(letters).size, letters.length);
  for (const l of letters) assert.ok(!INKS.includes(l), `${l} is not a robot ink`);
  assert.deepEqual(FIXED_INKS.slice(OPERATOR_INKS.length), PROP_INKS);
  for (const l of HAT_INKS) assert.ok(luma(colour.get(l)) < 0.3, `${l} is dark`);
  for (const l of BAND + BRASS) {
    const [r, g, b] = rgb(colour.get(l));
    assert.ok(r > g && g > b && r > 140, `${l} is gold or brass`);
  }
  assert.ok(luma(colour.get('r')) > 0.85, 'clipboard paper is bright');
  assert.ok(luma(colour.get('c')) > luma(colour.get('C')), 'silver highlight brighter than shade');
  const chiefPictures = Object.values(CHIEF_PROPS).flat().map(([rows]) => rows);
  for (const picture of [HAT, HELD, SPEAKING, ...chiefPictures]) {
    assert.ok(picture.every(r => r.length === picture[0].length && [...r].every(c => c === '.' || c === 'O' || 'pPq'.includes(c) || letters.includes(c))));
  }
});

test('only a leader\'s robot wears the hat and holds the megaphone, in every view and pose, never chief props', () => {
  for (const { prop, view, pose, kind } of everyCell) {
    const cell = cellFor(view, pose, kind, prop), plain = cellFor(view, pose, kind);
    assert.ok(pixels(cell, HAT_INKS).length > 60, `${prop} ${view} ${pose} ${kind}: a hat`);
    assert.ok(pixels(cell, BAND).length >= 16, `${prop} ${view} ${pose} ${kind}: a band`);
    assert.ok(pixels(cell, BRASS).length > 25, `${prop} ${view} ${pose} ${kind}: a megaphone`);
    assert.equal(pixels(cell, CHIEF_INKS).length, 0, `${prop} ${view} ${pose} ${kind}: never chief props`);
    assert.equal(pixels(plain, HAT_INKS + BAND + BRASS + CHIEF_INKS).length, 0, `${view} ${pose} ${kind}: plain`);
  }
});

test('the megaphone reads as a bullhorn: a long widening cone, bright flared rim, dark hollow mouth and pistol grip with closed hand', () => {
  assert.ok(luma(colour.get('R')) > luma(colour.get('Y')), 'bell rim ink R is lighter than cone sheen Y');
  for (const [name, pic] of [['HELD', HELD], ['SPEAKING', SPEAKING]]) {
    assert.ok(pic[0].length >= 12, `${name}: long enough to read at 1x/2x (${pic[0].length}px)`);
    const brassCols = new Map();
    const rimRows = [];
    const darkAt = [];
    pic.forEach((row, y) => {
      for (let x = 0; x < row.length; x++) {
        if (BRASS.includes(row[x])) {
          const span = brassCols.get(x) ?? [y, y];
          span[0] = Math.min(span[0], y); span[1] = Math.max(span[1], y);
          brassCols.set(x, span);
        }
        if (row[x] === 'R') rimRows.push(y);
        if (HAT_INKS.includes(row[x])) darkAt.push([x, y]);
      }
    });
    const xs = [...brassCols.keys()].sort((a, b) => a - b);
    const heightAt = x => brassCols.get(x)[1] - brassCols.get(x)[0] + 1;
    const throat = heightAt(xs[0]), bell = heightAt(xs.at(-1));
    assert.ok(bell >= throat + 5, `${name}: cone widens dramatically toward bell (${throat} -> ${bell})`);
    assert.ok(rimRows.length >= 10, `${name}: bright flared rim at the mouth (${rimRows.length} px)`);
    // Distinct pistol grip hanging below the cone.
    const coneBottom = Math.max(...xs.slice(0, 3).map(x => brassCols.get(x)[1]));
    const grip = darkAt.filter(([x, y]) => y > coneBottom && x <= xs[Math.floor(xs.length / 2)]);
    assert.ok(grip.length >= 10, `${name}: distinct dark pistol grip below the cone (${grip.length} px)`);
    // Narrow mouthpiece behind the cone widens dramatically to the bell.
    const mouthRows = darkAt.filter(([x, y]) => x < xs[0] && y <= coneBottom).map(([, y]) => y);
    const mouthH = Math.max(...mouthRows) - Math.min(...mouthRows) + 1;
    assert.ok(bell >= mouthH + 6, `${name}: bell flares from mouthpiece (${mouthH} -> ${bell})`);
    // Dark hollow opening at the mouth right of the bright flared rim.
    const hollow = darkAt.filter(([x]) => x === xs.at(-1) + 1);
    assert.ok(hollow.length >= 8, `${name}: dark hollow opening at the bell mouth`);
  }
  // In the rendered cell the robot's hand closes across the middle of the dark pistol grip,
  // leaving dark grip pixels clearly visible both above (below the cone) and below the hand.
  const handInks = new Set(['p', 'P', 'q'].map(l => INKS.indexOf(l) + 1));
  for (const prop of ['down', 'up']) {
    for (const view of ['front', 'side']) {
      const cell = cellFor(view, 0, 0, prop), top = topOf(view, 0, 0, prop);
      const gripY = prop === 'up' ? top + 13 : top + 18;
      const gripPixels = pixels(cell, HAT_INKS).filter(([x, y]) => x >= PAD + 21 && x <= PAD + 25 && y >= gripY);
      const handPixels = [];
      for (let y = gripY; y < CELL.h; y++) for (let x = PAD + 21; x <= PAD + 25; x++) {
        const at = (y * CELL.w + x) * 4;
        if (handInks.has(cell[at]) && cell[at + 2] === PROP_MARK) handPixels.push([x, y]);
      }
      assert.ok(handPixels.length >= 3, `${prop} ${view}: hand closed on the grip`);
      const handMinY = Math.min(...rows(handPixels)), handMaxY = Math.max(...rows(handPixels));
      assert.ok(gripPixels.some(([, y]) => y < handMinY), `${prop} ${view}: dark grip visible above the hand`);
      assert.ok(gripPixels.some(([, y]) => y > handMaxY), `${prop} ${view}: dark grip butt visible below the hand`);
    }
  }
});

test('the hat sits on the head in place of the antenna, and fits the cell', () => {
  for (const { prop, view, pose, kind } of everyCell) {
    const cell = cellFor(view, pose, kind, prop), top = topOf(view, pose, kind, prop);
    // Filter to the head region above the face (the megaphone's grip/bell also uses K/k below).
    const hat = pixels(cell, HAT_INKS + BAND).filter(([, y]) => y < top + FACE_TOP), lowest = Math.max(...rows(hat));
    // The brim rests on the line over the head: a hat's height above the picture, in the cell.
    assert.equal(lowest, top + HAT.length - 1 - HAT_RISE - 1, `${prop} ${view} ${pose} ${kind}`);
    assert.ok(Math.min(...rows(hat)) >= 1, 'a free row over the hat');
    // No antenna lamp, and so no glow, under the hat.
    for (let i = 0; i < cell.length; i += 4) {
      assert.notEqual(cell[i], INKS.indexOf('A') + 1, `${prop} ${view} ${pose} ${kind}: no lamp`);
      assert.equal(cell[i + 1], 0, `${prop} ${view} ${pose} ${kind}: no glow`);
    }
    // The band is gold all the way round, under the crown.
    const band = pixels(cell, BAND), crown = pixels(cell, 'K').filter(([, y]) => y < top + FACE_TOP);
    assert.ok(Math.min(...rows(band)) > Math.min(...rows(crown)), 'crown over the band');
  }
});

test('the megaphone is held lowered at rest and raised to the mouth while speaking', () => {
  for (const view of VIEWS) {
    for (let pose = 0; pose < POSES; pose++) {
      for (let kind = 0; kind < KINDS; kind++) {
        const top = topOf(view, pose, kind, 'down');
        const down = pixels(cellFor(view, pose, kind, 'down'), BRASS), up = pixels(cellFor(view, pose, kind, 'up'), BRASS);
        const head = [top + FACE_TOP, top + FACE_TOP + 12];
        // Lowered at the side/shoulder (still well above the seated baseline) and raised clearly
        // to the mouth when speaking.
        assert.ok(Math.max(...rows(down)) <= top + 24, `${view} ${pose} ${kind}: held at the side above the lap`);
        assert.ok(mean(rows(up)) <= mean(rows(down)) - 4, `${view} ${pose} ${kind}: raised clearly higher while speaking`);
        assert.ok(mean(rows(up)) >= head[0] && mean(rows(up)) <= head[1], `${view} ${pose} ${kind}: up at the mouth`);
        // One continuous cone+rim in both poses (sound lines dropped to give the cone full width).
        assert.equal(pieces(down), 1, `${view} ${pose} ${kind}: one megaphone while lowered`);
        assert.equal(pieces(up), 1, `${view} ${pose} ${kind}: one megaphone while raised`);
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

test('the atlas has every robot plain, as a Leader with megaphone down and up, and as a Chief of Staff', () => {
  assert.deepEqual(PROP_ROWS, [null, 'down', 'up', 'chief']);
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
  // The shader picks the row from the flags: 512 Chief of Staff, 128 Leader, 64 megaphone up.
  const shader = readFileSync(new URL('../src/dashboard_static/world/shaders.js', import.meta.url), 'utf8');
  assert.match(shader, /leader = flag\(flags, 128\.0\)/);
  assert.match(shader, /chief = flag\(flags, 512\.0\)/);
  assert.match(shader, /chief > 0\.5 \? 3\.0 : leader \* \(1\.0 \+ raised\)/);
  assert.equal(LEADER, 128);
  assert.equal(RAISED, 64);
  assert.equal(CHIEF, 512);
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

// ── The police badge a room admin wears ───────────────────────────────────

const OUTLINE = INKS.indexOf('O') + 1;
/** The pixels, `[x, y, ink]`, where a cell with the badge differs from the same cell without. */
function badgeOf(view, pose, kind, prop = null) {
  const on = cellFor(view, pose, kind, prop, true), off = cellFor(view, pose, kind, prop), out = [];
  for (let i = 0; i < on.length; i += 4) {
    if (on[i] !== off[i] || on[i + 2] !== off[i + 2]) out.push([(i / 4) % CELL.w, Math.floor(i / 4 / CELL.w), on[i]]);
  }
  return out;
}
const width = list => Math.max(...list.map(([x]) => x)) - Math.min(...list.map(([x]) => x)) + 1;
const badgeCells = [];
for (const prop of PROP_ROWS) for (let pose = 0; pose < POSES; pose++) for (let kind = 0; kind < KINDS; kind++) badgeCells.push({ prop, pose, kind });

test('a room admin\'s robot wears a police badge on its chest, under the face and clear of the megaphone, never on its back', () => {
  for (const { prop, pose, kind } of badgeCells) {
    const what = `${prop} ${pose} ${kind}`, top = topOf('front', pose, kind, prop);
    const front = badgeOf('front', pose, kind, prop), plain = cellFor('front', pose, kind, prop);
    // Gold, outlined, as wide as a hand: 5 to 8 pixels.
    const gold = front.filter(([, , k]) => k > INKS.length);
    assert.ok(gold.length >= 10, `${what}: ${gold.length} gold pixels`);
    assert.ok(width(front) >= 5 && width(front) <= 8, `${what}: ${width(front)} wide`);
    // On the chest: below the face's screen, within the body (the plain picture is there), no
    // lower than the hips.
    for (const [x, y] of front) {
      assert.ok(y >= top + FACE_TOP + 12 + 1 && y <= top + 30, `${what}: row ${y - top} on the chest`);
      const at = (y * CELL.w + x) * 4;
      assert.ok(plain[at] !== 0 && plain[at] !== INKS.indexOf('S') + 1, `${what}: ${x - PAD},${y - top} on the body`);
      // Not over the raised arm or the megaphone: those stay as they were.
      assert.ok(!(plain[at + 2] === PROP_MARK && plain[at + 1] === 0), `${what}: ${x - PAD},${y - top} clear of the props`);
    }
    // A side view shows a sliver of it at the chest's edge, narrower; the back none.
    const side = badgeOf('side', pose, kind, prop);
    assert.ok(side.length > 0 && width(side) < width(front), `${what}: a sliver from the side`);
    for (const [x, y] of side) assert.ok(y >= top + FACE_TOP + 12 + 1 && y <= top + 30, `${what}: side on the chest`);
    assert.equal(badgeOf('back', pose, kind, prop).length, 0, `${what}: none on the back`);
  }
});

test('the badge is a gold star with a darker edge and a light glint, outlined, and the same on every robot', () => {
  const letters = PROP_INKS.map(([l]) => l), inkOf = k => (k === OUTLINE ? 'O' : letters[k - INKS.length - 1 - OPERATOR_INKS.length]);
  const first = badgeOf('front', 0, 0).map(([x, y, k]) => [x - PAD, y - topOf('front', 0, 0, null), k]);
  const counts = {};
  for (const [, , k] of first) counts[inkOf(k)] = (counts[inkOf(k)] ?? 0) + 1;
  assert.ok(counts.O > 0, 'outlined in the robots\' ink');
  assert.ok(counts.G >= Math.max(counts.g ?? 0, counts.Y ?? 0), `mostly gold: ${JSON.stringify(counts)}`);
  assert.ok(counts.Y > 0, 'a light glint');
  assert.ok((counts.g ?? 0) + (counts.n ?? 0) > 0, 'a darker edge');
  for (const [, , k] of first) assert.ok(k === OUTLINE || k > INKS.length + OPERATOR_INKS.length, 'only the outline and the props\' fixed inks');
  // Every shape, standing or seated, wears it at the same place of its picture.
  for (const { prop, pose, kind } of badgeCells) {
    const top = topOf('front', pose, kind, prop);
    const gold = badgeOf('front', pose, kind, prop).filter(([, , k]) => k !== OUTLINE).map(([x, y, k]) => [x - PAD, y - top, k]);
    assert.deepEqual(gold, first.filter(([, , k]) => k !== OUTLINE), `${prop} ${pose} ${kind}`);
  }
});

test('a badge is worn on the body: unmarked, so a table\'s edge hides it as it hides the chest', () => {
  for (const { prop, pose, kind } of badgeCells) {
    for (const view of VIEWS) {
      const cell = cellFor(view, pose, kind, prop, true);
      for (const [x, y] of badgeOf(view, pose, kind, prop)) {
        const at = (y * CELL.w + x) * 4;
        assert.ok(!(cell[at + 2] === PROP_MARK && cell[at + 1] === 0), `${prop} ${view} ${pose} ${kind}: ${x},${y}`);
      }
    }
  }
});

test('an admin keeps its own head; only a hat wearer is bare under the hat', () => {
  const lamp = INKS.indexOf('A') + 1;
  for (const view of VIEWS) {
    for (let pose = 0; pose < POSES; pose++) {
      for (let kind = 0; kind < KINDS; kind++) {
        const top = topOf(view, pose, kind, null);
        const admin = cellFor(view, pose, kind, null, true), plain = cellFor(view, pose, kind);
        // Everything from the top of the cell down through the face is the plain robot's.
        const head = (top + FACE_TOP + 12) * CELL.w * 4;
        assert.deepEqual(admin.subarray(0, head), plain.subarray(0, head), `${view} ${pose} ${kind}`);
        assert.deepEqual(rowsFor(view, pose, kind, null).slice(0, 2), rowsFor(view, pose, kind).slice(0, 2));
        // A lead's head is bare, with or without the badge: no antenna lamp.
        for (const prop of ['down', 'up']) {
          assert.deepEqual(rowsFor(view, pose, kind, prop).slice(0, 2), ['...........', '...........']);
          const both = cellFor(view, pose, kind, prop, true);
          for (let i = 0; i < both.length; i += 4) assert.notEqual(both[i], lamp, `${prop} ${view} ${pose} ${kind}: no lamp`);
        }
      }
    }
  }
  // Some robots have a lamp on the head, and an admin's keeps it.
  assert.ok([...cellFor('front', 0, 0, null, true)].some((v, i) => i % 4 === 0 && v === lamp));
});

test('the badge is a second block of the atlas beside the first: as tall as before, picked by the flag 256', () => {
  const atlas = robotAtlas();
  const block = VIEWS.length * Math.max(POSES * CELL.w, OPERATOR_POSES * OPERATOR_CELL.w);
  console.log(`robot atlas ${atlas.width} x ${atlas.height}`);
  assert.equal(BADGE_LEFT, block);
  assert.equal(atlas.width, block * 2);
  assert.equal(atlas.height, PROP_ROWS.length * KINDS * CELL.h + 2 * OPERATOR_CELL.h, 'no taller than before');
  assert.ok(atlas.width <= 4096 && atlas.height <= 4096, 'fits a phone\'s GPU');
  for (const [r, prop] of PROP_ROWS.entries()) {
    for (const [v, view] of VIEWS.entries()) {
      for (const [kind, pose] of [[0, 0], [7, 1], [11, 3]]) {
        const cell = cellFor(view, pose, kind, prop, true), x = BADGE_LEFT + (v * POSES + pose) * CELL.w, y = (r * KINDS + kind) * CELL.h;
        for (let j = 0; j < CELL.h; j++) {
          const from = ((y + j) * atlas.width + x) * 4;
          assert.deepEqual(atlas.data.subarray(from, from + CELL.w * 4), cell.subarray(j * CELL.w * 4, (j + 1) * CELL.w * 4), `${prop} ${view} ${kind}`);
        }
      }
    }
  }
  // The Operator wears no badge: beside its cells the atlas is empty.
  for (let y = PROP_ROWS.length * KINDS * CELL.h; y < atlas.height; y++) {
    const from = (y * atlas.width + BADGE_LEFT) * 4;
    assert.ok(atlas.data.subarray(from, from + BADGE_LEFT * 4).every(v => v === 0), `row ${y}`);
  }
  // The flags are bits of a float: 256 (BADGE) and 512 (CHIEF) are exact in float32.
  const flags = [1, 2, 4, 8, 16, 32, 64, 128, BADGE, CHIEF];
  assert.equal(BADGE, 256);
  assert.equal(CHIEF, 512);
  assert.equal(flags.reduce((a, b) => a | b), 1023);
  const flag = (f, bit) => Math.floor(Math.fround(f) / bit) % 2;
  for (let f = 0; f < 1024; f++) for (const bit of flags) assert.equal(flag(f, bit), (f & bit) ? 1 : 0);
  const shader = readFileSync(new URL('../src/dashboard_static/world/shaders.js', import.meta.url), 'utf8');
  assert.match(shader, /badge = flag\(flags, 256\.0\)/);
  assert.match(shader, /chief = flag\(flags, 512\.0\)/);
  assert.match(shader, /badge \* \$\{BADGE_LEFT\}\.0/);
});

// ── The Chief of Staff's comms headset and clipboard ────────────────────────

test('a Chief of Staff wears a headset and clipboard in every view and pose, keeps its head top, never wears hat or megaphone', () => {
  const lamp = INKS.indexOf('A') + 1;
  for (const view of VIEWS) {
    for (let pose = 0; pose < POSES; pose++) {
      for (let kind = 0; kind < KINDS; kind++) {
        const cell = cellFor(view, pose, kind, 'chief', false);
        assert.ok(pixels(cell, HEADSET).length >= 10, `${view} ${pose} ${kind}: headset`);
        assert.ok(pixels(cell, CLIPBOARD).length >= 40, `${view} ${pose} ${kind}: clipboard`);
        // Never wears the Leader's gold band or brass megaphone.
        assert.equal(pixels(cell, BAND + BRASS).length, 0, `${view} ${pose} ${kind}: no hat band or megaphone`);
        // Keeps its own head top (not bare like a top-hat wearer).
        assert.deepEqual(rowsFor(view, pose, kind, 'chief').slice(0, 2), rowsFor(view, pose, kind).slice(0, 2));
        // Every chief prop pixel is marked with PROP_MARK so it shows over chairs and tables.
        for (const [x, y] of pixels(cell, CHIEF_INKS)) {
          const at = (y * CELL.w + x) * 4;
          assert.equal(cell[at + 1], 0, `${view} ${pose} ${kind}: no glow on prop`);
          assert.equal(cell[at + 2], PROP_MARK, `${view} ${pose} ${kind}: prop marked`);
        }
      }
    }
  }
  // A Chief of Staff keeps its antenna lamp, and its front face screen is never covered.
  assert.ok([...cellFor('front', 0, 0, 'chief', false)].some((v, i) => i % 4 === 0 && v === lamp));
  for (let kind = 0; kind < KINDS; kind++) {
    const cell = cellFor('front', 0, kind, 'chief', false), plain = cellFor('front', 0, kind), top = topOf('front', 0, kind, 'chief');
    for (let y = 0; y < 12; y++) {
      for (let x = 0; x < FACE.front.width; x++) {
        const at = ((top + FACE_TOP + y) * CELL.w + PAD + FACE.front.left + x) * 4;
        assert.deepEqual([cell[at], cell[at + 3]], [plain[at], plain[at + 3]], `chief front face ${kind} at ${x},${y}`);
      }
    }
  }
});

test('a Chief of Staff who is also a room admin wears headset, clipboard and chest badge together', () => {
  for (const view of ['front', 'side']) {
    for (const pose of [0, 3]) {
      for (let kind = 0; kind < KINDS; kind++) {
        const both = cellFor(view, pose, kind, 'chief', true);
        const chiefOnly = cellFor(view, pose, kind, 'chief', false);
        // Has headset, clipboard, AND the gold star badge.
        assert.equal(pixels(both, HEADSET).length, pixels(chiefOnly, HEADSET).length, `${view} ${pose} ${kind}: headset intact`);
        assert.equal(pixels(both, CLIPBOARD).length, pixels(chiefOnly, CLIPBOARD).length, `${view} ${pose} ${kind}: clipboard intact`);
        assert.ok(pixels(both, BAND + BRASS).length >= (view === 'front' ? 10 : 4), `${view} ${pose} ${kind}: badge present`);
      }
    }
  }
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

test('the card says what an agent holds: its chain-of-command mark and the rooms it administers', async () => {
  const { qualifications, insigniaCells, INSIGNIA } = await import('../src/dashboard_static/world/leaders.js');
  const world = { rooms: new Map([
    ['ops', { name: 'ops', members: ['Vega', 'Rigel'], admins: ['Vega'] }],
    ['Alpha', { name: 'Alpha', members: ['VEGA'], admins: ['vega'] }],
    ['lobby', { name: 'lobby', members: ['vega', 'Rigel'], admins: ['Operator'] }],
  ]) };
  assert.deepEqual(qualifications(world, 'vega', 'lead'), {
    chain: { role: 'lead', label: 'Leader', icon: 'hat' },
    rooms: { admin: ['Alpha', 'ops'], other: 1 },
  });
  assert.deepEqual(qualifications(world, 'rigel', 'chief_of_staff').chain, { role: 'chief_of_staff', label: 'Chief of Staff', icon: 'headset' });
  assert.deepEqual(qualifications(world, 'rigel', 'chief_of_staff').rooms, { admin: [], other: 2 });
  assert.deepEqual(qualifications(world, 'nobody', undefined), {
    chain: { role: 'member', label: 'Member', icon: null },
    rooms: { admin: [], other: 0 },
  });
  // Every icon is nine wide, drawn only in the props' own inks, and decorative.
  for (const [kind, rows] of Object.entries(INSIGNIA)) {
    assert.ok(rows.every(row => row.length === 9), kind);
    const art = insigniaCells(kind);
    assert.deepEqual([art.width, art.height], [9, 7], kind);
    assert.ok(art.cells.length > 10, kind);
    assert.ok(art.cells.every(c => /^#[0-9a-f]{6}$/.test(c.fill) && c.x >= 0 && c.x < 9 && c.y >= 0 && c.y < 7), kind);
  }
  assert.equal(insigniaCells('crown'), null);
  // The card draws them under its status line.
  const read = p => readFileSync(new URL(p, import.meta.url), 'utf8');
  assert.match(read('../src/dashboard_static/world/hud.js'), /d\.cardStatus, d\.cardQuals, d\.cardKey/);
  assert.match(read('../src/dashboard_static/world/view.js'), /drawQualifications\(operator \? null : qualifications\(/);
});
