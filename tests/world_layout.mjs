// Run with node --test tests/world_layout.mjs. The dashboard's 3D World view
// (src/dashboard_static/world/): its avatars, the same as the page's, and the island layout.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { avatarFor, avatarCell, AVATAR_OPERATOR } from '../src/dashboard_static/world/avatar.js';
import { layoutRooms, sideFor, standingSpots, hallStep, coastAt, GAP, PLAZA, MIN_ISLAND, CITY_ROOMS } from '../src/dashboard_static/world/layout.js';

const vectors = JSON.parse(readFileSync(new URL('./fixtures/avatar_vectors.json', import.meta.url), 'utf8'));

test('the World derives the same avatar as src/avatar.rs for every vector', () => {
  assert.ok(vectors.length >= 8);
  for (const v of vectors) {
    const a = avatarFor(v.name, false);
    assert.deepEqual([a.hash, a.colour, a.pattern, a.glyph], [v.hash, v.colour, v.pattern, v.glyph], v.name);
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
  for (const name of ['Vega', 'claude-Kappa', 'ünïcødé', 'GPT-Sigma', 'x', 'Operator', '😀face']) {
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

test('agents stand around their building and outside it', () => {
  const plot = { x: 10, z: -4, side: 5 };
  const spots = standingSpots(plot, 40);
  assert.equal(spots.length, 40);
  for (const [x, z] of spots) {
    assert.ok(Math.max(Math.abs(x - plot.x), Math.abs(z - plot.z)) > plot.side / 2, 'outside the walls');
  }
  const keys = new Set(spots.map(([x, z]) => `${x.toFixed(2)},${z.toFixed(2)}`));
  assert.equal(keys.size, 40, 'no two on the same spot');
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
