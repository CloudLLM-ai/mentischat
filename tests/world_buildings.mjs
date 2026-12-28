// Run with node --test tests/world_buildings.mjs. The buildings of the dashboard's World view
// (src/dashboard_static/world/buildings.js): which type a room gets and what it is made of.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildingFor, typeFor, sizeFor, SIZES, entersDoor, solidHalf, TYPES } from '../src/dashboard_static/world/buildings.js';
import { FOOTER } from '../src/dashboard_static/world/layout.js';
import { TILE, KIND } from '../src/dashboard_static/world/geo.js';

const room = (name, more = {}) => ({ name, agents: 4, private: false, secure: false, paused: false, ...more });
/** The types a room gets whose name suggests none, each with a name that draws it. */
const HOMES = { loft: 'garden', rowhouse: 'cellar', walkup: 'pond', corner: 'kitchen', school: 'hut', deco: 'tor2', apartments: 'attic' };
/** A name of each type. */
const NAMES = {
  tower: 'release', institute: 'research', studio: 'ui-review', bank: 'budget', library: 'docs', workshop: 'backend build',
  townhall: 'standup', broadcast: 'news', theatre: 'lounge', station: 'bug triage', ...HOMES,
};

test('a name picks the type, and short keywords match a whole word only', () => {
  for (const [type, name] of Object.entries(NAMES)) assert.equal(typeFor(name), type, name);
  assert.equal(typeFor('Releasing 2.0'), 'tower');
  assert.equal(typeFor('build'), 'workshop', '"build" must not match "ui"');
  assert.ok(typeFor('circle') in HOMES, '"ci" is a whole word only');
  assert.equal(typeFor('the-ci'), 'workshop');
});

test('names that suggest nothing are spread over the brick buildings and apartments', () => {
  const count = {};
  for (let i = 0; i < 700; i++) {
    const type = typeFor(`x${i}`);
    count[type] = (count[type] ?? 0) + 1;
  }
  assert.deepEqual(Object.keys(count).sort(), Object.keys(HOMES).sort());
  for (const [type, n] of Object.entries(count)) assert.ok(n > 60 && n < 140, `${n} of 700 are ${type}`);
});

test('brick buildings are laid in courses, and no other', () => {
  const laid = b => b.geo.meta.some((v, i) => i % 4 === 0 && v >= KIND.brick);
  for (const [type, name] of Object.entries(NAMES)) {
    for (const paused of [false, true]) assert.equal(laid(buildingFor(room(name, { paused }))), type in HOMES && type !== 'apartments', type);
  }
});

test('an encrypted room is a vault whatever its name', () => {
  for (const name of Object.values(NAMES)) assert.equal(typeFor(name, true), 'vault');
  assert.equal(buildingFor(room('release', { secure: true })).type, 'vault');
});

test('a room always looks the same, and two rooms of one type differ', () => {
  assert.deepEqual(buildingFor(room('release')), buildingFor(room('release')));
  const looks = new Set(Array.from({ length: 12 }, (_, i) => JSON.stringify(buildingFor(room(`release-${i}`)))));
  assert.ok(looks.size >= 6, `${looks.size} looks for 12 towers`);
});

/** Every vertex of a building, standing and moving, as `[x, y, z]` in art units. */
function vertices(building) {
  const points = (geo, at, wide) => Array.from({ length: geo.vertices }, (_, i) =>
    [0, 1, 2].map(k => (at[k] + geo.position[i * 3 + k]) * (k === 1 ? 1 : wide)));
  return [...points(building.geo, [0, 0, 0], 1), ...building.moving.flatMap(m => points(m.geo, m.at, m.wide ?? 1))];
}

test('every type stays on its footer, above the ground, with a whole mesh', () => {
  const reach = FOOTER;
  for (const agents of [1, 4, 8, 15, 30]) {
    for (let i = 0; i < 8; i++) {
      for (const name of [...Object.values(NAMES), 'keys']) {
        for (const flags of [{}, { private: true }, { paused: true }, { secure: name === 'keys' }]) {
          const b = buildingFor(room(`${name} ${i}`, { agents, ...flags }));
          assert.ok(b.type in TYPES);
          for (const [x, y, z] of vertices(b)) {
            assert.ok(Number.isFinite(x + y + z) && y >= 0, `${b.type}: ${x}, ${y}, ${z}`);
            assert.ok(Math.max(Math.abs(x), Math.abs(z)) <= reach, `${b.type} reaches ${x}, ${z}`);
          }
          assert.equal(b.geo.index.length, (b.geo.vertices / 4) * 6, `${b.type}: two triangles a quad`);
          assert.ok(b.height > 0, b.type);
        }
      }
    }
  }
});

test('a vault has windows and a door like any building, and is boarded when paused', () => {
  const kinds = (b, kind) => b.geo.meta.filter((v, i) => i % 4 === 0 && v === kind).length;
  const flags = { secure: true, private: true };
  const open = buildingFor(room('keys', flags)), shut = buildingFor(room('keys', { ...flags, paused: true }));
  assert.ok(kinds(open, KIND.upper) > 0, 'windows');
  assert.ok(kinds(open, KIND.wall) > 0, 'a ground floor with a door');
  assert.equal(kinds(open, KIND.boards), 0);
  assert.ok(kinds(shut, KIND.boards) > 0);
});

test('a paused room is boarded up and dark, and nothing floats over it', () => {
  const open = buildingFor(room('release')), shut = buildingFor(room('release', { paused: true }));
  const boarded = b => b.geo.meta.filter((v, i) => i % 4 === 0 && v === KIND.boards).length;
  assert.equal(boarded(open), 0);
  assert.ok(boarded(shut) > 0);
  // Its state is shown by its name: the building gets no sign and stands no taller.
  assert.deepEqual(shut.moving.map(m => m.move), open.moving.map(m => m.move));
  assert.equal(shut.height, open.height);
});

test('the size steps with the agents, at every boundary', () => {
  const size = n => SIZES[sizeFor(n)].label;
  assert.deepEqual([0, 1, 2, 3, 5, 6, 10, 11, 20, 21, 500].map(size),
    ['small', 'small', 'small', 'medium', 'medium', 'large', 'large', 'tall', 'tall', 'landmark', 'landmark']);
});

/** An agent count of each size. */
const COUNTS = [1, 4, 8, 15, 30];
/** Every type, as `[type, name, secure]`. */
const EVERY = [...Object.entries(NAMES).map(([type, name]) => [type, name, false]), ['vault', 'keys', true]];

test('every room\'s building grows with every size', () => {
  assert.equal(EVERY.length, Object.keys(TYPES).length);
  for (const [type, name, secure] of EVERY) {
    for (let i = 0; i < 200; i++) {
      const heights = COUNTS.map(agents => buildingFor(room(`${name} ${i}`, { agents, secure })).height);
      for (let k = 1; k < COUNTS.length; k++) {
        assert.ok(heights[k - 1] < heights[k], `${type}: ${SIZES[k - 1].label} is ${heights[k - 1]}, ${SIZES[k].label} is ${heights[k]}`);
      }
    }
  }
});

test('a join within a size leaves the building as it is', () => {
  for (const [, name, secure] of EVERY) {
    for (const [few, many] of [[1, 2], [3, 5], [6, 10], [11, 20], [21, 50]]) {
      assert.deepEqual(buildingFor(room(name, { agents: few, secure })), buildingFor(room(name, { agents: many, secure })));
    }
  }
});

test('a private room has a fence with a gate before its door, and nothing floats over it', () => {
  const open = buildingFor(room('budget')), closed = buildingFor(room('budget', { private: true }));
  const fence = vertices({ geo: closed.geo, moving: [] }).slice(open.geo.vertices);
  assert.ok(fence.length > 0);
  // Along the front, at the fence's foot, nothing stands in the gate.
  assert.ok(fence.every(([x, y, z]) => !(z > 42 && y < 4 && Math.abs(x) < 6)), 'nothing across the gate');
  assert.deepEqual(closed.moving.map(m => m.move), open.moving.map(m => m.move));
  assert.equal(closed.height, open.height);
  const vault = buildingFor(room('budget', { secure: true }));
  // Only a fence has posts that far out.
  assert.ok(vertices(vault).some(([x]) => x <= -44), 'a vault is fenced too');
});

test('the door is walked into from the front only', () => {
  const plot = { x: 10, z: -4 };
  for (let size = 0; size < SIZES.length; size++) {
    const half = solidHalf(size), edge = plot.z + half;
    assert.ok(entersDoor(plot, size, { x: 10, z: edge + 0.1 }, { x: 10, z: edge - 0.1 }));
    assert.ok(!entersDoor(plot, size, { x: 10 + half, z: edge + 0.1 }, { x: 10 + half, z: edge - 0.1 }), 'beside the door');
    assert.ok(!entersDoor(plot, size, { x: 10, z: plot.z - half - 0.2 }, { x: 10, z: plot.z - half + 0.1 }), 'from behind');
  }
});

test('the ground of a building is its walls, and its fence when members only', () => {
  const open = buildingFor(room('release', { agents: 4 })).ground;
  const fenced = buildingFor(room('release', { agents: 4, private: true })).ground;
  for (const side of ['x0', 'x1', 'z0', 'z1']) assert.ok(Math.abs(open[side]) < Math.abs(fenced[side]), side);
  assert.ok(fenced.x0 <= -44 / 18 && fenced.x1 >= 44 / 18);
});

