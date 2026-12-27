// Run with node --test tests/world_layout.mjs. The dashboard's 3D World view
// (src/dashboard_static/world/): its avatars, the same as the page's, and the island layout.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { avatarFor, avatarCell, AVATAR_OPERATOR } from '../src/dashboard_static/world/avatar.js';
import { layoutRooms, sideFor, standingSpots, FIGURE, DOOR_WAY, OUTSIDE, REACH, hallStep, coastAt, GAP, PLAZA, MIN_ISLAND, CITY_ROOMS } from '../src/dashboard_static/world/layout.js';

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


const roomsOf = n => Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, members: (i * 7) % 60 }));

function assertNoOverlap(plots) {
  const list = [...plots.values()];
  for (let i = 0; i < list.length; i++) {
    const a = list[i];
    assert.ok(Math.abs(a.x) >= PLAZA + a.side / 2 || Math.abs(a.z) >= PLAZA + a.side / 2, `${a.name} is on the plaza`);
    for (let j = i + 1; j < list.length; j++) {
      const b = list[j], reach = (a.side + b.side) / 2 + GAP;
      assert.ok(Math.abs(a.x - b.x) >= reach || Math.abs(a.z - b.z) >= reach, `${a.name} overlaps ${b.name}`);
    }
  }
}

test('the island layout is deterministic and does not depend on input order', () => {
  const rooms = roomsOf(40);
  const a = layoutRooms(rooms), b = layoutRooms([...rooms].reverse());
  assert.equal(a.plots.size, b.plots.size);
  for (const [k, p] of a.plots) assert.deepEqual(b.plots.get(k), p);
  assert.equal(a.radius, b.radius);
});

test('no two buildings overlap, a path is left between them, and the plaza stays clear', () => {
  for (const n of [1, 2, 9, 60, 300]) {
    const { plots } = layoutRooms(roomsOf(n));
    assert.equal(plots.size, n);
    assertNoOverlap(plots);
  }
});

test('buildings sit on whole tiles and grow in steps with their members', () => {
  assert.equal(sideFor(0), 3);
  assert.equal(sideFor(2), 3);
  assert.equal(sideFor(3), 4);
  assert.equal(sideFor(11), 6);
  assert.equal(sideFor(1000), 8);
  for (const p of layoutRooms(roomsOf(30)).plots.values()) {
    assert.ok(Number.isInteger(p.x) && Number.isInteger(p.z));
  }
});

test('a new room moves at most the rooms it collides with', () => {
  const rooms = roomsOf(50);
  const before = layoutRooms(rooms).plots;
  const after = layoutRooms([...rooms, { name: 'zzz-newcomer', members: 3 }]).plots;
  // Placed last by name, the newcomer cannot move anyone.
  for (const [k, p] of before) assert.deepEqual(after.get(k), p);
  assertNoOverlap(after);
});

test('the island stays compact: its radius grows like the square root of the room count', () => {
  const small = layoutRooms(roomsOf(25)).radius, big = layoutRooms(roomsOf(400)).radius;
  assert.ok(big < small * 7, `${small} -> ${big}`);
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
    for (const [x, z] of standingSpots(plot, crowdOf(4))) {
      assert.ok(z - plot.z > HOUSE.z1, `${name}: in front`);
      assert.ok(Math.abs(x - plot.x) >= DOOR_WAY - 1e-9 && Math.abs(x - plot.x) < HOUSE.x1 + 0.6, `${name}: beside the door`);
    }
  }
});

test('a crowd with ground to spare stands loosely, at the front and sides', () => {
  const spots = standingSpots(NOTES, crowdOf(12));
  assert.equal(spots.filter(Boolean).length, 12);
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
    const plot = { ...NOTES, name: `room-${room}` }, members = crowdOf(12, `${room * 37}-`);
    const before = standingSpots(plot, members.slice(0, -1)).map(String), after = standingSpots(plot, members).map(String);
    assert.equal(after.filter(p => !before.includes(p)).length, 1, 'the places already there stay');
    moved += before.filter((p, i) => after[i] !== p).length;
  }
  assert.ok(moved / 30 < 4, `${moved / 30} moved on average`);
});

test('at most 25 stand outside: those listening first, then by name', () => {
  const members = crowdOf(40).map((m, i) => ({ ...m, listening: i >= 30 }));
  const spots = standingSpots(NOTES, members);
  const outside = members.filter((_, i) => spots[i]).map(m => m.name);
  assert.equal(OUTSIDE, 25);
  assert.deepEqual(outside, [...members.slice(0, 15), ...members.slice(30)].map(m => m.name));
});

test('a member waking or falling asleep moves few others', () => {
  const some = crowdOf(20), woken = some.map((m, i) => ({ ...m, listening: i === 7 }));
  assert.deepEqual(standingSpots(NOTES, woken), standingSpots(NOTES, some));
  let moved = 0;
  for (let k = 0; k < 40; k++) {
    const many = crowdOf(40), one = many.map((m, i) => ({ ...m, listening: i === 39 }));
    const plot = { ...NOTES, name: `full-${k}` };
    const before = standingSpots(plot, many).map(String), after = standingSpots(plot, one).map(String);
    assert.ok(before[39] === 'null' && after[39] !== 'null', 'it comes outside');
    moved += before.filter((p, i) => after[i] !== p).length;
  }
  // The one that comes out, the one that goes in, and a few who change places.
  assert.ok(moved / 40 < 5, `${moved / 40} moved on average`);
});

test('on a full island the crowds of neighbours keep to their own ground', () => {
  const { plots, radius } = layoutRooms(Array.from({ length: CITY_ROOMS - 1 }, (_, i) => ({ name: `room-${i}`, members: 8 })));
  const list = [...plots.values()], all = [];
  for (const plot of list) {
    const spots = standingSpots({ ...plot, ground: HOUSE }, crowdOf(60, plot.name), { plots: list, radius }).filter(Boolean);
    assert.equal(spots.length, OUTSIDE, plot.name);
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

test('a room with little ground closes ranks and keeps the rest inside', () => {
  const near = [-1, 0, 1].flatMap(i => [-1, 0, 1].map(j => ({ x: NOTES.x + i * 5, z: NOTES.z + j * 5 })));
  const spots = standingSpots(NOTES, crowdOf(60), { plots: near });
  assert.equal(spots.length, 60);
  const placed = spots.filter(Boolean);
  assert.ok(placed.length > 4 && placed.length < OUTSIDE, `${placed.length} outside`);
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
