// Run with node --test tests/world_island.mjs. The ground of the dashboard's World view
// (src/dashboard_static/world/island.js) and the geometry it and the buildings are made of
// (geo.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildIsland, islandSteps, mark, plantModels, carAt, carModel, CAR_COLORS, PLANT_KINDS } from '../src/dashboard_static/world/island.js';
import { Geo, TILE } from '../src/dashboard_static/world/geo.js';
import { layoutRooms, standingSpots, coastAt, FIGURE, DOOR_WAY, SAPLING, CAR_LANE, CAR_WIDE, MIN_ISLAND, CITY_ROOMS } from '../src/dashboard_static/world/layout.js';
import { buildingFor } from '../src/dashboard_static/world/buildings.js';

/** The plots and radius of `n` rooms, as the view hands them to the planner. */
function town(n) {
  const rooms = Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, members: 8 }));
  const { plots, radius } = layoutRooms(rooms);
  return { plots: rooms.map(r => ({ ...plots.get(r.name), private: r.name.endsWith('3') })), radius: Math.max(MIN_ISLAND, radius) };
}

const island = n => { const { plots, radius } = town(n); return { plots, radius, ...buildIsland(plots, radius) }; };

test('a quad has four corners, two triangles and its values on each corner', () => {
  const g = new Geo().box(0, 0, 0, 2, 3, 4, 0xff8000);
  assert.equal(g.vertices, 24);
  assert.equal(g.index.length, 36);
  assert.deepEqual([g.position.length, g.normal.length, g.uv.length, g.dim.length, g.color.length, g.meta.length], [72, 72, 48, 48, 72, 96]);
  assert.deepEqual(g.color.slice(0, 3), [1, 128 / 255, 0]);
});

test('geometry is turned, moved, widened and joined', () => {
  const g = new Geo().box(1, 0, -1, 1, 1, 2, 0xffffff).scale(2).lift(5).place(Math.PI / 2, 10, 0);
  const xs = g.position.filter((v, i) => i % 3 === 0), ys = g.position.filter((v, i) => i % 3 === 1), zs = g.position.filter((v, i) => i % 3 === 2);
  const span = list => [Math.min(...list), Math.max(...list)].map(v => Math.round(v * 1000) / 1000);
  assert.deepEqual([span(xs), span(ys), span(zs)], [[8, 12], [5, 6], [-4, -2]]);
  const two = new Geo().add(g).add(g);
  assert.equal(two.vertices, g.vertices * 2);
  assert.equal(Math.max(...two.index), two.vertices - 1);
});

test('an island without rooms is all greenery, of every kind', () => {
  assert.equal(island(0).city, false);
  // Some kinds are rare: a wide island shows them all.
  const { plants } = buildIsland([], 80);
  assert.deepEqual([...new Set(plants.map(p => p.kind))].sort(), [...PLANT_KINDS].sort());
  assert.deepEqual(Object.keys(plantModels()).sort(), [...PLANT_KINDS].sort());
});

test('most places for a tree are left as open grass', () => {
  // Trees and bushes are drawn from the same places, 66 to 12 in a hundred before any are left out.
  const { plants } = buildIsland([], 80);
  const count = kind => plants.filter(p => kind.test(p.kind)).length;
  const share = count(/^(oak|pine)/) / count(/^bush/);
  assert.ok(share > 1.6 && share < 2.8, `${share.toFixed(2)} trees to a bush`);
});

test('the ground is the same every time, and built in steps or at once', () => {
  const { plots, radius } = town(12);
  const steps = islandSteps(plots, radius);
  let step = steps.next(), count = 0;
  while (!step.done) { step = steps.next(); count++; }
  assert.ok(count > 12, `${count} steps`);
  assert.deepEqual(step.value, buildIsland(plots, radius));
});

test('greenery keeps to the land, clear of the plaza and of every plot', () => {
  for (const n of [1, 12, 60]) {
    const { plots, radius, plants } = island(n);
    for (const p of plants) {
      // The pavement of the plaza is 46 art units across the middle.
      assert.ok(Math.hypot(p.x, p.z) >= 46, `a ${p.kind} on the plaza`);
      assert.ok(Math.hypot(p.x, p.z) < coastAt(Math.atan2(p.z, p.x), radius) * TILE, `a ${p.kind} in the sea`);
      for (const q of plots) assert.ok(Math.max(Math.abs(p.x - q.x * TILE), Math.abs(p.z - q.z * TILE)) > 46, `a ${p.kind} on ${q.name}`);
    }
  }
});

test('the island becomes a town at 16 rooms', () => {
  assert.equal(island(CITY_ROOMS - 1).city, false);
  assert.equal(island(CITY_ROOMS).city, true);
});

/** The boxes of the mark of `runs` on a `w` × `h` grid: the cells each covers, how far it
 * reaches forward, its colour and how much it glows. */
function markBoxes(runs, w, h) {
  const g = mark(runs, w, h), cell = 1.35, boxes = [];
  for (let first = 0; first < g.vertices; first += 24) {
    const at = Array.from({ length: 24 }, (_, i) => g.position.slice((first + i) * 3, (first + i) * 3 + 3));
    const low = k => Math.min(...at.map(p => p[k])), high = k => Math.max(...at.map(p => p[k]));
    const x = Math.round(low(0) / cell + w / 2), y = Math.round(h - low(1) / cell), n = Math.round((high(0) - low(0)) / cell);
    boxes.push({
      cells: Array.from({ length: n }, (_, i) => `${x + i},${y}`), front: high(2),
      color: g.color.slice(first * 3, first * 3 + 3), glows: g.meta[first * 4 + 2],
    });
  }
  return boxes;
}

test('a navy line goes round every lit cell of the mark, into its gaps', () => {
  // Two cells with a gap of one between them, and one alone below.
  const boxes = markBoxes([[1, 1, 1], [3, 1, 1], [2, 4, 1]], 6, 6);
  const lit = boxes.filter(b => b.glows > 0), line = boxes.filter(b => b.glows === 0);
  assert.deepEqual(lit.flatMap(b => b.cells).sort(), ['1,1', '2,4', '3,1']);
  const want = new Set();
  for (const [x, y] of [[1, 1], [3, 1], [2, 4]]) for (let a = -1; a <= 1; a++) for (let b = -1; b <= 1; b++) if (a || b) want.add(`${x + a},${y + b}`);
  assert.deepEqual(line.flatMap(b => b.cells).sort(), [...want].sort(), 'each once');
  assert.ok(want.has('2,1'), 'the gap is lined');
  for (const b of lit) assert.ok(Math.abs(b.glows - 0.3) < 1e-6);
  for (const b of line) {
    assert.deepEqual(b.color, [10 / 255, 16 / 255, 48 / 255]);
    assert.ok(b.front > lit[0].front, 'proud of the teal');
  }
});

test('a town has one car for every second room, and a smaller island none', () => {
  assert.equal(island(CITY_ROOMS - 1).cars.length, 0);
  for (const n of [CITY_ROOMS, CITY_ROOMS + 1, 40]) {
    const { plots, cars } = island(n);
    assert.equal(cars.length, Math.ceil(n / 2));
    cars.forEach((car, q) => assert.deepEqual([car.x, car.z], [plots[q * 2].x * TILE, plots[q * 2].z * TILE]));
    assert.ok(cars.every(car => car.color >= 0 && car.color < CAR_COLORS.length));
  }
});

test('a car goes round its block on the paving, heading the way it goes', () => {
  const car = { x: 100, z: -40, offset: 71, color: 0 };
  // Its body and wheels reach 5 units to either side: inside the paving, between 47 and 64.
  const wide = Math.max(...carModel(0xffffff).position.filter((_, i) => i % 3 === 2).map(Math.abs));
  for (let t = 0; t < 40; t += 0.1) {
    const at = carAt(car, t), out = Math.max(Math.abs(at.x - car.x), Math.abs(at.z - car.z));
    assert.ok(out - wide > 47 && out + wide < 64, `${out} at ${t}`);
    const next = carAt(car, t + 0.001), dx = next.x - at.x, dz = next.z - at.z;
    if (Math.hypot(dx, dz) < 1) assert.ok(dx * Math.cos(at.turn) - dz * Math.sin(at.turn) > 0, `forward at ${t}`);
  }
});

test('in a town the robots keep to their block, off the street and out of the cars\' way', () => {
  const { plots, radius } = layoutRooms(Array.from({ length: 24 }, (_, i) => ({ name: `room-${i}`, members: 8 })));
  const list = [...plots.values()].map((p, i) => ({ ...p, private: i % 4 === 1 }));
  const half = (FIGURE / 2) * TILE, robots = [];
  for (const plot of list) {
    for (const count of [1, 4, 12, 30]) {
      const { ground, walls } = buildingFor({ name: plot.name, agents: count, private: plot.private });
      const members = Array.from({ length: count }, (_, i) => ({ name: `agent-${i}`, listening: false }));
      const spots = standingSpots({ ...plot, ground, walls }, members, { plots: list, radius }).filter(Boolean);
      if (!plot.private) assert.ok(spots.length >= Math.min(count, 12), `${plot.name}: ${spots.length} of ${count}`);
      else if (count <= 4) assert.equal(spots.length, count, `${plot.name}: inside its fence`);
      for (const [x, z] of spots) {
        const dx = (x - plot.x) * TILE, dz = (z - plot.z) * TILE, out = Math.max(Math.abs(dx), Math.abs(dz));
        assert.ok(out + half <= CAR_LANE - CAR_WIDE / 2 + 0.01, `${plot.name}: in the street`);
        if (plot.private) assert.ok(out <= 40 + 0.01 && !(dz > 0 && Math.abs(dx) < DOOR_WAY * TILE - 0.01), `${plot.name}: past its fence or in the gate`);
        else assert.ok(Math.hypot(Math.abs(dx) - SAPLING, Math.abs(dz) - SAPLING) >= half, `${plot.name}: in a tree`);
        robots.push([x * TILE, z * TILE]);
      }
    }
  }
  const { cars } = buildIsland(list, radius);
  assert.ok(cars.length > 0);
  for (const car of cars) {
    // A lap, in steps far shorter than a figure.
    for (let t = 0; t < 20; t += 0.05) {
      const at = carAt(car, t), sideways = Math.round(at.turn / (Math.PI / 2)) % 2 !== 0;
      const [hx, hz] = sideways ? [CAR_WIDE / 2, 10.6] : [10.6, CAR_WIDE / 2];
      for (const [x, z] of robots) {
        assert.ok(Math.hypot(Math.max(Math.abs(x - at.x) - hx, 0), Math.max(Math.abs(z - at.z) - hz, 0)) >= half - 0.01, 'a car drives through a robot');
      }
    }
  }
});

test('a town puts no lamp on a block\'s pavement, where the robots stand', () => {
  const { plots, radius } = town(30);
  const { geo } = buildIsland(plots, radius);
  let lamps = 0;
  for (let i = 0; i < geo.vertices; i++) {
    const [r, g, b] = [0, 1, 2].map(k => Math.round(geo.color[i * 3 + k] * 255));
    if (r !== 0xff || g !== 0xe9 || b !== 0xa0) continue;
    lamps++;
    const x = geo.position[i * 3], z = geo.position[i * 3 + 2];
    for (const p of plots) assert.ok(Math.max(Math.abs(x - p.x * TILE), Math.abs(z - p.z * TILE)) >= 47, `a lamp on the pavement of ${p.name}`);
  }
  assert.ok(lamps > 0, 'there are lamps between the blocks');
});

test('in a town a private room of 1, 4 or 12 members shows someone', () => {
  const { plots, radius } = layoutRooms(Array.from({ length: 200 }, (_, i) => ({ name: `room-${i}`, members: 8 })));
  const list = [...plots.values()];
  for (const plot of list) {
    for (const count of [1, 4, 12]) {
      const { ground, walls } = buildingFor({ name: plot.name, agents: count, private: true });
      const members = Array.from({ length: count }, (_, i) => ({ name: `agent-${i}`, listening: false }));
      const spots = standingSpots({ ...plot, private: true, ground, walls }, members, { plots: list, radius });
      assert.ok(spots.some(Boolean), `${plot.name}: nobody of ${count}`);
    }
  }
});

