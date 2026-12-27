// Run with node --test tests/world_stroll.mjs. Where those in no room walk on the island
// (src/dashboard_static/world/stroll.js and paths.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import { TILE } from '../src/dashboard_static/world/geo.js';
import { buildIsland, carAt } from '../src/dashboard_static/world/island.js';
import { along, coastAt, planIsland, walkable, FIGURE, FOOTER, OPERATOR_START, SQUARE } from '../src/dashboard_static/world/layout.js';
import { buildPaths } from '../src/dashboard_static/world/paths.js';
import { Strollers, STROLL_SPEED } from '../src/dashboard_static/world/stroll.js';

/** The island of `n` rooms, its greenery and cars, and what a figure walks round, in tiles;
 * made once. */
const made = new Map();
function island(n) {
  if (made.has(n)) return made.get(n);
  const laid = planIsland(Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, lot: i })));
  const plots = [...laid.plots.values()].map((p, i) => ({ ...p, private: i % 4 === 1, height: buildingFor({ name: p.name, agents: 2 }).height }));
  const around = { ...laid, plots };
  const built = buildIsland(around);
  const solid = [...built.ponds, ...built.plants.map(p => [p.x, p.z, (p.kind.startsWith('bush') ? 6 : 8) * p.scale])]
    .map(v => v.map(a => a / TILE));
  made.set(n, { around, cars: built.cars, solid });
  return made.get(n);
}

const names = count => Array.from({ length: count }, (_, i) => `walker-${i}`);
/** Half a figure's width, in art units. A leg is probed every tenth of a tile, so it may graze a
 * corner by less than one unit. */
const HALF = (FIGURE / 2) * TILE, GRAZE = 1;
const into = ([x0, z0, x1, z1], x, z) => x > x0 - HALF + GRAZE && x < x1 + HALF - GRAZE && z > z0 - HALF + GRAZE && z < z1 + HALF - GRAZE;
const square = (x, z, r) => [x - r, z - r, x + r, z + r];
/** The tar of a way. */
function tar(w) {
  const [dx] = along(w), half = w.width / 2, across = Math.abs(dx) > 0.5;
  return [Math.min(w.a[0], w.b[0]) - (across ? 0 : half), Math.min(w.a[1], w.b[1]) - (across ? half : 0),
    Math.max(w.a[0], w.b[0]) + (across ? 0 : half), Math.max(w.a[1], w.b[1]) + (across ? half : 0)];
}

/** What `(x, z)`, in tiles, is in that no figure may walk through, or null. */
function shut({ around, solid }, x, z) {
  const u = x * TILE, v = z * TILE;
  if (Math.hypot(u, v) < 34 + HALF - GRAZE) return 'the basin';
  if (Math.hypot(x, z) >= coastAt(Math.atan2(z, x), around.radius)) return 'the sea';
  for (const p of around.plots) if (into(square(p.x * TILE, p.z * TILE, FOOTER), u, v)) return `${p.name}'s footer`;
  for (const [a, b] of around.lamps) if (into(square(a, b, 2.6), u, v)) return 'a lamp';
  for (const [a, b, r] of solid) if (into(square(a * TILE, b * TILE, r * TILE), u, v)) return 'a tree or a pond';
  return null;
}

/** Whether a figure standing at `(x, z)` is on a road, where none may stay. */
function onRoad({ around }, x, z) {
  if (!around.stage) return false;
  const u = x * TILE, v = z * TILE;
  // Round the fountain the pavement covers the ends of the main roads.
  if (Math.max(Math.abs(u), Math.abs(v)) < SQUARE) return Math.hypot(u, v) > 46;
  return around.ways.some(w => into(tar(w), u, v));
}

/** Whether a car reaches a figure at `(x, z)` at `now`. */
function struck({ cars }, x, z, now) {
  return cars.some(car => {
    const at = carAt(car, now), cos = Math.abs(Math.cos(at.turn)), sin = Math.abs(Math.sin(at.turn));
    return Math.hypot(Math.max(Math.abs(x * TILE - at.x) - 10.6 * cos - 5 * sin, 0), Math.max(Math.abs(z * TILE - at.z) - 10.6 * sin - 5 * cos, 0)) < HALF;
  });
}

/** Walk those of `strollers` for `seconds`, calling `each` after every step of one. */
function walk(strollers, seconds, each = () => {}) {
  for (let step = 1; step <= seconds * 10; step++) {
    for (const w of strollers.list) {
      strollers.step(w, 0.1, OPERATOR_START, step / 10);
      each(w, step / 10);
    }
  }
}

test('over a long walk they cross the island, never through anything, never resting on a road, and no car reaches them', () => {
  for (const n of [5, 9, 15, 30, 48]) {
    const it = island(n), strollers = new Strollers();
    const list = strollers.place(names(6), it.around, it.solid, it.cars);
    const quarters = list.map(() => new Set());
    let walking = 0, crossings = 0, on = new Set();
    walk(strollers, 900, (w, now) => {
      const i = list.indexOf(w), at = `${n} rooms: ${w.key} at ${[w.x, w.z]}`;
      quarters[i].add((w.x > 0) + 2 * (w.z > 0));
      walking += w.walking;
      if (w.cross && !on.has(w)) crossings++;
      on[w.cross ? 'add' : 'delete'](w);
      assert.equal(shut(it, w.x, w.z), null, at);
      if (!w.walking) assert.ok(!onRoad(it, w.x, w.z), `${at}: resting on a road`);
      assert.ok(!struck(it, w.x, w.z, now), `${at}: under a car`);
    });
    assert.ok(quarters.every(q => q.size >= 3), `${n} rooms: ${quarters.map(q => q.size)} quarters visited`);
    const share = walking / (9000 * 6);
    assert.ok(share > 0.4 && share < 0.65, `${n} rooms: walking ${(share * 100).toFixed(0)}% of the time`);
    assert.ok(n < 9 || crossings > 20, `${n} rooms: ${crossings} crossings`);
  }
});

test('many out keep their own destinations and walk at the pace of a stroll', () => {
  const it = island(15), strollers = new Strollers();
  const list = strollers.place(names(40), it.around, it.solid, it.cars);
  const was = list.map(w => [w.x, w.z]);
  walk(strollers, 60, (w, now) => {
    const i = list.indexOf(w);
    assert.ok(Math.hypot(w.x - was[i][0], w.z - was[i][1]) <= STROLL_SPEED * 0.1 + 1e-9, `${w.key}: faster than a stroll`);
    was[i] = [w.x, w.z];
    assert.ok(!struck(it, w.x, w.z, now), `${w.key} under a car`);
  });
  list.forEach((a, i) => {
    for (const b of list.slice(0, i)) assert.ok(Math.hypot(a.gx - b.gx, a.gz - b.gz) >= FIGURE - 1e-6, `${a.key} and ${b.key} make for one place`);
  });
});

test('they start spread over the island, few of them round the fountain and none in a pocket', () => {
  for (const n of [5, 15, 30]) {
    const it = island(n);
    for (const count of [6, 20]) {
      const strollers = new Strollers(), list = strollers.place(names(count), it.around, it.solid, it.cars);
      const atRing = list.filter(w => strollers.atRing(w.x, w.z)).length;
      assert.ok(atRing <= Math.floor(count / 3), `${n}, ${count}: ${atRing} round the fountain`);
      const { paths } = strollers;
      list.forEach((a, i) => {
        assert.equal(shut(it, a.x, a.z) ?? (onRoad(it, a.x, a.z) ? 'a road' : null), null, `${n}: ${a.key} starts on it`);
        const node = paths.near(a.x, a.z, () => true);
        assert.equal(paths.area[node], paths.largest, `${n}: ${a.key} starts in a pocket`);
        for (const b of list.slice(0, i)) assert.ok(Math.hypot(a.x - b.x, a.z - b.z) >= FIGURE - 1e-6);
      });
      const far = list.map(w => Math.hypot(w.x, w.z)).sort((a, b) => a - b);
      assert.ok(far[Math.floor(count / 2)] > 4, `${n}, ${count}: half within ${far[Math.floor(count / 2)]} of the middle`);
    }
  }
});

test('one that goes away mid-crossing gets to the other side, then stays', () => {
  const it = island(15), strollers = new Strollers();
  const list = strollers.place(names(6), it.around, it.solid, it.cars);
  let crossing = null, now = 0;
  while (!crossing) {
    now += 0.1;
    for (const w of list) strollers.step(w, 0.1, OPERATOR_START, now);
    crossing = list.find(w => w.cross && onRoad(it, w.x, w.z)) ?? null;
  }
  crossing.awake = false;
  for (let i = 0; i < 100; i++) strollers.step(crossing, 0.1, OPERATOR_START, (now += 0.1));
  assert.ok(!crossing.walking && !onRoad(it, crossing.x, crossing.z));
  const stayed = [crossing.x, crossing.z];
  for (let i = 0; i < 100; i++) strollers.step(crossing, 0.1, OPERATOR_START, (now += 0.1));
  assert.deepEqual([crossing.x, crossing.z], stayed);
});

test('the same names on the same island walk the same way', () => {
  const it = island(5);
  const once = () => {
    const strollers = new Strollers(), list = strollers.place(names(3), it.around, it.solid, it.cars);
    walk(strollers, 50);
    return list.map(w => [w.x, w.z]);
  };
  assert.deepEqual(once(), once());
});

test('a name starts in the same area whoever else is out', () => {
  const it = island(15);
  const alone = new Strollers().place(['walker-3'], it.around, it.solid)[0];
  const among = new Strollers().place(names(12), it.around, it.solid)[3];
  assert.ok(Math.hypot(alone.x - among.x, alone.z - among.z) < 4, `${[alone.x, alone.z]} and ${[among.x, among.z]}`);
});

test('a changed island moves only those whose ground it takes', () => {
  const small = island(4), large = island(9);
  const strollers = new Strollers();
  const before = strollers.place(names(20), small.around, small.solid, small.cars).map(w => [w.x, w.z]);
  const after = strollers.place(names(20), large.around, large.solid, large.cars);
  strollers.work(Infinity);
  after.forEach((w, i) => {
    assert.equal(shut(large, w.x, w.z), null, w.key);
    if (strollers.free(...before[i])) assert.deepEqual([w.x, w.z], before[i], w.key);
  });
});

test('a crossing in the graph runs along x or z', () => {
  const it = island(30), free = walkable(it.around, it.solid);
  const paths = buildPaths(free, it.around.radius, it.around.stage);
  let many = 0;
  for (const area of paths.areas) {
    for (const node of area) {
      for (let q = node * 6; q < node * 6 + 6; q++) {
        const to = paths.joins[q];
        if (to < 0 || !paths.crosses(node, to)) continue;
        many++;
        assert.ok(Math.abs(paths.x(node) - paths.x(to)) < 1e-9 || Math.abs(paths.z(node) - paths.z(to)) < 1e-9, `${node} to ${to}`);
      }
    }
  }
  assert.ok(many > 100, `${many} crossings`);
});
