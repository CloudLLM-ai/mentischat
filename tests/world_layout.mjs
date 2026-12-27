// Run with node --test tests/world_layout.mjs. The dashboard's 3D World view
// (src/dashboard_static/world/): its avatars, the same as the page's, and the island layout.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { avatarFor, avatarCell, AVATAR_OPERATOR } from '../src/dashboard_static/world/avatar.js';
import { standingSpots, FIGURE, DOOR_WAY, OUTSIDE_ONE_IN, OUTSIDE_MOST, REACH, hallStep, coastAt, PLAZA, MIN_ISLAND, planIsland, stageOf, FOOTER, KERB, SQUARE } from '../src/dashboard_static/world/layout.js';
import { TILE } from '../src/dashboard_static/world/geo.js';

const vectors = JSON.parse(readFileSync(new URL('./fixtures/avatar_vectors.json', import.meta.url), 'utf8'));

test('the World derives the same avatar as src/avatar.rs for every vector', () => {
  assert.ok(vectors.length >= 8);
  for (const v of vectors) {
    const a = avatarFor(v.name, false);
    assert.deepEqual([a.hash, a.colour, a.pattern, a.glyph, a.rgb], [v.hash, v.colour, v.pattern, v.glyph, v.rgb], v.name);
  }
});

test('the World and the dashboard page agree on every avatar', () => {
  const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
  const start = html.indexOf('function utf8Bytes');
  const end = html.indexOf('function avatarSvg');
  assert.ok(start > 0 && end > start, 'the page still has its avatar code');
  const palette = html.slice(html.indexOf('const AVATAR_PALETTE'), html.indexOf('const AVATAR_OPERATOR'));
  const context = vm.createContext({});
  vm.runInContext(palette.replace('const ', 'var ') + html.slice(start, end), context);
  for (const { name } of [...vectors, { name: 'Operator' }, { name: 'constructor' }, { name: '__proto__' }]) {
    const page = context.avatarFor(name, false), world = avatarFor(name, false);
    assert.deepEqual([page.hash, page.colour, page.pattern, page.rgb], [world.hash, world.colour, world.pattern, world.rgb], name);
  }
});

test('the operator is gold with its fixed face, never hashed', () => {
  assert.equal(avatarFor('Anyone', true), AVATAR_OPERATOR);
  assert.equal(AVATAR_OPERATOR.rgb, 0xffd24a);
  // Mirrored: column 0 equals column 4, column 1 equals column 3.
  const a = avatarFor('Vega', false);
  for (let r = 0; r < 5; r++) {
    assert.equal(avatarCell(a, r, 0), avatarCell(a, r, 4));
    assert.equal(avatarCell(a, r, 1), avatarCell(a, r, 3));
  }
});


const crowdOf = (n, tag = '') => Array.from({ length: n }, (_, i) => ({ name: `${tag}agent-${String(i).padStart(3, '0')}`, listening: false }));
/** The least room between any two of `spots`. */
const closest = spots => spots.reduce((least, p, i) =>
  spots.slice(0, i).reduce((near, q) => Math.min(near, Math.hypot(p[0] - q[0], p[1] - q[1])), least), Infinity);
const HOUSE = { x0: -1.5, x1: 1.5, z0: -1.4, z1: 1.6 };
const NOTES = { name: 'notes', x: 12, z: -6, side: 5, ground: HOUSE };

test('the first members stand in front of their building, by its door', () => {
  for (const name of ['notes', 'budget', 'release', 'research', 'team']) {
    const plot = { ...NOTES, name };
    for (const [x, z] of standingSpots(plot, crowdOf(6)).filter(Boolean)) {
      assert.ok(z - plot.z > HOUSE.z1, `${name}: in front`);
      assert.ok(Math.abs(x - plot.x) >= DOOR_WAY - 1e-9 && Math.abs(x - plot.x) < HOUSE.x1 + 0.6, `${name}: beside the door`);
    }
  }
});

test('a crowd with ground to spare stands loosely, at the front and sides', () => {
  const spots = standingSpots(NOTES, crowdOf(18)).filter(Boolean);
  assert.equal(spots.length, 6);
  assert.ok(closest(spots) >= 1.15 - 1e-9, 'room between them');
  for (const [, z] of spots) assert.ok(z - NOTES.z >= HOUSE.z0, 'nobody behind while there is room');
});

test('the same members stand in the same places however they arrive', () => {
  const forward = crowdOf(20), backward = [...forward].reverse();
  const at = list => new Map(standingSpots(NOTES, list).map((p, i) => [list[i].name, String(p)]));
  assert.deepEqual([...at(backward)].sort(), [...at(forward)].sort());
});

test('a join takes one new place and moves few members', () => {
  let moved = 0;
  for (let room = 0; room < 30; room++) {
    // The tenth member makes a third of the room one more.
    const plot = { ...NOTES, name: `room-${room}` }, members = crowdOf(10, `${room * 37}-`);
    const before = standingSpots(plot, members.slice(0, -1)).map(String), after = standingSpots(plot, members).map(String);
    assert.equal(after.filter(p => !before.includes(p)).length, 1, 'the places already there stay');
    moved += before.filter((p, i) => after[i] !== p).length;
  }
  assert.ok(moved / 30 < 4, `${moved / 30} moved on average`);
});

test('a third of a room stands outside, rounded up, and never more than 6', () => {
  assert.deepEqual([OUTSIDE_ONE_IN, OUTSIDE_MOST], [3, 6]);
  for (const [members, out] of [[0, 0], [1, 1], [3, 1], [4, 2], [12, 4], [18, 6], [30, 6], [60, 6]]) {
    const spots = standingSpots(NOTES, crowdOf(members));
    assert.equal(spots.length, members);
    assert.equal(spots.filter(Boolean).length, out, `${members} members`);
  }
});

test('those listening stand outside first, then by name', () => {
  const members = crowdOf(15).map((m, i) => ({ ...m, listening: i >= 12 }));
  const spots = standingSpots(NOTES, members);
  const outside = members.filter((_, i) => spots[i]).map(m => m.name);
  assert.deepEqual(outside, [...members.slice(0, 2), ...members.slice(12)].map(m => m.name));
});

test('a member waking or falling asleep moves few others', () => {
  const some = crowdOf(20), woken = some.map((m, i) => ({ ...m, listening: i === 3 }));
  assert.deepEqual(standingSpots(NOTES, woken), standingSpots(NOTES, some));
  let moved = 0;
  for (let k = 0; k < 40; k++) {
    const many = crowdOf(40), one = many.map((m, i) => ({ ...m, listening: i === 39 }));
    const plot = { ...NOTES, name: `full-${k}` };
    const before = standingSpots(plot, many).map(String), after = standingSpots(plot, one).map(String);
    assert.ok(before[39] === 'null' && after[39] !== 'null', 'it comes outside');
    moved += before.filter((p, i) => after[i] !== p).length;
  }
  // The one that comes out, the one that goes in, and hardly anyone else.
  assert.ok(moved / 40 < 3, `${moved / 40} moved on average`);
});

test('on a full island the crowds of neighbours keep to their own ground', () => {
  const { plots, radius } = planIsland(NAMED(14));
  const list = [...plots.values()], all = [];
  for (const plot of list) {
    const spots = standingSpots({ ...plot, ground: HOUSE }, crowdOf(60, plot.name), { plots: list, radius }).filter(Boolean);
    assert.equal(spots.length, OUTSIDE_MOST, plot.name);
    for (const [x, z] of spots) {
      const own = Math.hypot(x - plot.x, z - plot.z);
      for (const q of list) if (q !== plot) assert.ok(Math.hypot(x - q.x, z - q.z) - own >= FIGURE - 1e-9, `${plot.name}: nearer ${q.name}`);
      assert.ok(Math.abs(x - plot.x) <= REACH + 1e-9 && Math.abs(z - plot.z) <= REACH + 1e-9, 'within reach');
      assert.ok(Math.hypot(x, z) > PLAZA + 0.5, `${plot.name}: on the plaza`);
      assert.ok(Math.hypot(x, z) < coastAt(Math.atan2(z, x), radius) - 0.5, `${plot.name}: on the beach`);
    }
    all.push(...spots);
  }
  assert.ok(closest(all) >= FIGURE - 1e-9, 'no two anywhere on one another');
});

test('a room with little ground keeps those it has no place for inside', () => {
  // Inside a fence on a block, round a building that fills all but the corners.
  const walls = { x0: -1.9, x1: 1.9, z0: -1.9, z1: 1.9 };
  const spots = standingSpots({ ...NOTES, private: true, walls }, crowdOf(60), { stage: 2 });
  assert.equal(spots.length, 60);
  const placed = spots.filter(Boolean);
  assert.ok(placed.length > 0 && placed.length < OUTSIDE_MOST, `${placed.length} outside`);
  assert.ok(closest(placed) >= FIGURE - 1e-9, 'none on another');
});

test('walking down through the door of a hall leaves it', () => {
  const half = 7;
  // From where the Operator comes in, in steps as small as a frame's.
  let z = half - 1.6, step = 'walk';
  while (step === 'walk') { z += 0.11; step = hallStep(0, z, half); }
  assert.equal(step, 'leave');
  assert.equal(hallStep(3, half - 0.5, half), 'blocked');
  assert.equal(hallStep(0, 0.5 - half, half), 'blocked');
  assert.equal(hallStep(half - 0.5, 0, half), 'blocked');
  assert.equal(hallStep(3, 0, half), 'walk');
});

// ── The island's plan ──────────────────────────────────────────────────────

const NAMED = n => Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, lot: i }));
const SIZES_TRIED = [...Array.from({ length: 60 }, (_, i) => i + 1), 200, 400];
/** The footers of a plan, as middles in art units, by room. */
const footers = plan => [...plan.plots].map(([key, p]) => [key, Math.round(p.x * TILE), Math.round(p.z * TILE)]);
/** The ground a way covers: `[x0, z0, x1, z1]`. */
const under = ({ a, b, width }) => {
  const across = a[1] === b[1], h = width / 2;
  return [Math.min(a[0], b[0]) - (across ? 0 : h), Math.min(a[1], b[1]) - (across ? h : 0),
    Math.max(a[0], b[0]) + (across ? 0 : h), Math.max(a[1], b[1]) + (across ? h : 0)];
};
const within = ([x0, z0, x1, z1], x, z, d) => x > x0 - d && x < x1 + d && z > z0 - d && z < z1 + d;

/** Every rule a plan keeps, whatever the rooms. */
function sound(plan, n) {
  const at = footers(plan), ground = plan.ways.map(under);
  assert.equal(at.length, n);
  assert.equal(plan.stage, stageOf(n));
  for (const w of plan.ways) assert.ok(w.a[0] === w.b[0] || w.a[1] === w.b[1], `${n}: a way not at a right angle`);
  at.forEach(([key, x, z], i) => {
    for (const [other, u, v] of at.slice(i + 1)) {
      assert.ok(Math.abs(x - u) > 2 * FOOTER || Math.abs(z - v) > 2 * FOOTER, `${n}: ${key} touches ${other}`);
    }
    for (const [x0, z0, x1, z1] of ground) {
      assert.ok(x1 <= x - FOOTER || x0 >= x + FOOTER || z1 <= z - FOOTER || z0 >= z + FOOTER, `${n}: ${key} stands on a way`);
    }
    assert.ok(Math.abs(x) >= FOOTER + SQUARE || Math.abs(z) >= FOOTER + SQUARE, `${n}: ${key} stands on the plaza`);
    // From the second stage on, a road runs along or up to the middle of its front.
    const front = ground.some(([x0, z0, x1, z1]) => x0 < x + 8 && x1 > x - 8 && z0 <= z + FOOTER + KERB + 1 && z1 > z + FOOTER);
    if (plan.stage) assert.ok(front, `${n}: ${key} has no road at its front`);
    else assert.ok(plan.ways.some(w => w.a[0] === x && w.a[1] === z + FOOTER), `${n}: ${key} has no path from its door`);
    // Once the roads are marked they go round the block.
    if (plan.stage > 1) {
      const sides = { front: [0, 1], back: [0, -1], left: [-1, 0], right: [1, 0] };
      for (const [side, [a, b]] of Object.entries(sides)) {
        let found = false;
        for (let d = 1; d <= 60 && !found; d++) found = ground.some(box => within(box, x + a * (FOOTER + d), z + b * (FOOTER + d), 0));
        assert.ok(found, `${n}: ${key} has no road at its ${side}`);
      }
    }
  });
  // No way ends anywhere but a building's door, another way or the plaza.
  const door = ([x, z]) => at.some(([, u, v]) => Math.abs(x - u) <= FOOTER && z - (v + FOOTER) >= 0 && z - (v + FOOTER) <= 1);
  plan.ways.forEach((w, k) => {
    for (const end of [w.a, w.b]) {
      const plaza = Math.abs(end[0]) <= SQUARE && Math.abs(end[1]) <= SQUARE;
      const joins = ground.some((box, q) => q !== k && within(box, end[0], end[1], 1));
      // A street runs on past the last door on it.
      const past = w.kind !== 'path' && at.some(([, u, v]) => Math.abs(end[0] - u) <= FOOTER + 6 && Math.abs(end[1] - v) <= FOOTER + KERB + w.width / 2 + 40);
      assert.ok(plaza || joins || door(end) || past, `${n}: a ${w.kind} way ends nowhere at ${end}`);
    }
  });
  // The coast clears every footer and way.
  const dry = (x, z) => assert.ok(Math.hypot(x, z) < coastAt(Math.atan2(z, x), plan.radius) * TILE, `${n}: (${x}, ${z}) is in the sea`);
  for (const [, x, z] of at) for (const a of [-FOOTER, FOOTER]) for (const b of [-FOOTER, FOOTER]) dry(x + a, z + b);
  for (const [x0, z0, x1, z1] of ground) {
    for (let x = x0; x <= x1; x += 20) for (const z of [z0, z1]) dry(x, z);
    for (let z = z0; z <= z1; z += 20) for (const x of [x0, x1]) dry(x, z);
  }
}

test('an island of any size keeps every building clear, reached and ashore', () => {
  for (const n of SIZES_TRIED) sound(planIsland(NAMED(n)), n);
  assert.deepEqual([planIsland([]).ways, planIsland([]).radius], [[], MIN_ISLAND]);
});

test('the island grows in stages, and has four-lane main roads from the last', () => {
  assert.deepEqual([1, 6, 7, 14, 15, 24, 25, 400].map(stageOf), [0, 0, 1, 1, 2, 2, 3, 3]);
  const kinds = n => new Set(planIsland(NAMED(n)).ways.map(w => w.kind));
  assert.deepEqual([...kinds(6)], ['path']);
  assert.deepEqual([...kinds(10)].sort(), ['door', 'main', 'street']);
  for (const n of [15, 25]) assert.deepEqual([...kinds(n)].sort(), ['cross', 'main', 'street']);
  const main = n => Math.max(...planIsland(NAMED(n)).ways.filter(w => w.kind === 'main').map(w => w.width));
  assert.deepEqual([main(10), main(20), main(30)], [16, 28, 54]);
});

test('the same rooms and lots give the same island, in any order', () => {
  for (const n of [5, 12, 20, 60]) {
    const rooms = NAMED(n), back = [...rooms].reverse();
    assert.deepEqual(planIsland(back).ways, planIsland(rooms).ways);
    for (const [key, plot] of planIsland(rooms).plots) assert.deepEqual(planIsland(back).plots.get(key), plot);
  }
});

test('within a stage a deleted or added room moves no other building', () => {
  for (const n of [2, 5, 6, 8, 13, 16, 23, 26, 48]) {
    const rooms = NAMED(n), before = planIsland(rooms);
    for (let gone = 0; gone < n; gone++) {
      // The dashboard gives the next new room the lowest free lot.
      const left = rooms.filter((_, i) => i !== gone), more = [...left, { name: 'newcomer', lot: gone }];
      for (const now of [left, more]) {
        if (stageOf(now.length) !== stageOf(n)) continue;
        const plan = planIsland(now);
        for (const r of left) assert.deepEqual(plan.plots.get(r.name), before.plots.get(r.name), `${n}, without ${gone}: ${r.name}`);
      }
      if (stageOf(more.length) === stageOf(n)) assert.deepEqual(planIsland(more).plots.get('newcomer'), { ...before.plots.get(`room-${gone}`), name: 'newcomer' });
    }
  }
});

test('lots left far out by deletions, shared or missing still draw', () => {
  // In the first stage a lot past the six takes a lot no one holds, and keeps it when a room
  // comes.
  const rooms = [{ name: 'a', lot: 0 }, { name: 'b', lot: 9 }, { name: 'c', lot: 12 }];
  const before = planIsland(rooms);
  sound(before, 3);
  const after = planIsland([...rooms, { name: 'd', lot: 1 }]);
  sound(after, 4);
  for (const r of rooms) assert.deepEqual(after.plots.get(r.name), before.plots.get(r.name), r.name);
  // A deletion may move it: here lot 5 was free and borrowed last, and lot 1 is the new last.
  const two = [{ name: 'e', lot: 5 }, { name: 'i', lot: 9 }], alone = [{ name: 'i', lot: 9 }];
  assert.notDeepEqual(planIsland(alone).plots.get('i'), planIsland(two).plots.get('i'));
  // In a later stage it stands where its lot says.
  sound(planIsland(NAMED(20).map((r, i) => ({ ...r, lot: i * 3 }))), 20);
  // A room with no lot comes after the rest, by name, and so does the later of two with one.
  for (const n of [4, 20]) {
    const odd = [...NAMED(n), { name: 'zed' }, { name: 'amy', lot: null }, { name: 'dup', lot: 1 }];
    sound(planIsland(odd), n + 3);
    const named = [...NAMED(n).map(r => (r.lot === 1 ? { ...r, lot: n } : r)), { name: 'dup', lot: 1 }, { name: 'amy', lot: n + 1 }, { name: 'zed', lot: n + 2 }];
    assert.deepEqual(planIsland(odd).plots, planIsland(named).plots);
  }
});

