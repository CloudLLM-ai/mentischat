// Run with node --test tests/world_island.mjs. The ground of the dashboard's World view
// (src/dashboard_static/world/island.js) and the geometry it and the buildings are made of
// (geo.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildIsland, islandSteps, mark, plantModels, carAt, carModel, CAR_COLORS, PLANT_KINDS } from '../src/dashboard_static/world/island.js';
import { Geo, TILE } from '../src/dashboard_static/world/geo.js';
import { planIsland, standingSpots, loiterSpots, coastAt, along, OPERATOR_START, FIGURE, DOOR_WAY, OUTSIDE_ONE_IN, OUTSIDE_MOST, REACH, SAPLING, FOOTER, KERB, SQUARE } from '../src/dashboard_static/world/layout.js';
import { buildingFor } from '../src/dashboard_static/world/buildings.js';

/** The plan of `n` rooms, as the view hands it to the island; every tenth room is private. */
function plan(n) {
  const rooms = Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, lot: i }));
  const { plots, ...rest } = planIsland(rooms);
  return { ...rest, plots: rooms.map(r => ({ ...plots.get(r.name), private: r.name.endsWith('3') })) };
}

const island = n => { const it = plan(n); return { ...it, ...buildIsland(it) }; };
/** The island with no rooms, of `radius` tiles. */
const bare = radius => buildIsland({ ...plan(0), radius });

/** The corners of the flat paving of `color` in `geo`, as `[x, z]`, four to a square. */
function paved(geo, color) {
  const want = [color >> 16 & 255, color >> 8 & 255, color & 255].join(), out = [];
  for (let q = 0; q < geo.vertices; q += 4) {
    if ([0, 1, 2].map(k => Math.round(geo.color[q * 3 + k] * 255)).join() !== want) continue;
    if ([0, 1, 2, 3].some(k => geo.position[(q + k) * 3 + 1] > 1)) continue;
    out.push([0, 1, 2, 3].map(k => [geo.position[(q + k) * 3], geo.position[(q + k) * 3 + 2]]));
  }
  return out;
}
/** The ground way `w` covers: `[x0, z0, x1, z1]`. */
const under = w => {
  const across = Math.abs(along(w)[0]) > 0.5, h = w.width / 2;
  return [Math.min(w.a[0], w.b[0]) - (across ? 0 : h), Math.min(w.a[1], w.b[1]) - (across ? h : 0),
    Math.max(w.a[0], w.b[0]) + (across ? 0 : h), Math.max(w.a[1], w.b[1]) + (across ? h : 0)];
};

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
  assert.deepEqual(island(0).cars, []);
  // Some kinds are rare: a wide island shows them all.
  const { plants } = bare(80);
  assert.deepEqual([...new Set(plants.map(p => p.kind))].sort(), [...PLANT_KINDS].sort());
  assert.deepEqual(Object.keys(plantModels()).sort(), [...PLANT_KINDS].sort());
});

test('most places for a tree are left as open grass', () => {
  // Trees and bushes are drawn from the same places, 66 to 12 in a hundred before any are left out.
  const { plants } = bare(80);
  const count = kind => plants.filter(p => kind.test(p.kind)).length;
  const share = count(/^(oak|pine)/) / count(/^bush/);
  assert.ok(share > 1.6 && share < 2.8, `${share.toFixed(2)} trees to a bush`);
});

test('the ground is the same every time, and built in steps or at once', () => {
  const it = plan(12);
  const steps = islandSteps(it);
  let step = steps.next(), count = 0;
  while (!step.done) { step = steps.next(); count++; }
  assert.ok(count > 12, `${count} steps`);
  assert.deepEqual(step.value, buildIsland(it));
});

test('greenery keeps to the land, clear of the plaza, of every footer and of every way', () => {
  for (const n of [1, 12, 20, 60]) {
    const { plots, ways, radius, plants } = island(n);
    for (const p of plants) {
      assert.ok(Math.max(Math.abs(p.x), Math.abs(p.z)) >= SQUARE, `${n}: a ${p.kind} on the plaza`);
      assert.ok(Math.hypot(p.x, p.z) < coastAt(Math.atan2(p.z, p.x), radius) * TILE, `${n}: a ${p.kind} in the sea`);
      for (const q of plots) {
        // The saplings at the corners of a footer are drawn into the ground, not planted.
        assert.ok(Math.max(Math.abs(p.x - q.x * TILE), Math.abs(p.z - q.z * TILE)) > FOOTER, `${n}: a ${p.kind} on ${q.name}`);
      }
      for (const [x0, z0, x1, z1] of ways.map(under)) {
        assert.ok(p.x < x0 || p.x > x1 || p.z < z0 || p.z > z1, `${n}: a ${p.kind} on a way`);
      }
    }
  }
});

test('the ways are stone paths, then dark roads, marked from 15 rooms with crossings from 25', () => {
  const drawn = n => {
    const { geo } = island(n);
    return Object.fromEntries(Object.entries({ stone: 0xaab6da, tar: 0x23262e, line: 0xffb400, white: 0xf4f6ff }).map(([k, c]) => [k, paved(geo, c).length > 0]));
  };
  // The road round the fountain is dark from the second stage.
  assert.deepEqual(drawn(6), { stone: true, tar: false, line: false, white: false });
  assert.deepEqual(drawn(14), { stone: false, tar: true, line: false, white: false });
  assert.deepEqual(drawn(15), { stone: false, tar: true, line: true, white: false });
  assert.deepEqual(drawn(25), { stone: false, tar: true, line: true, white: true });
});

test('every footer is paved under its building, and lamps stand on pavements from 15 rooms', () => {
  for (const n of [6, 14, 15, 30, 200]) {
    const { geo, plots, ways, lamps } = island(n);
    assert.equal(lamps.length > 0, n >= 15, `${n}: ${lamps.length} lamps`);
    for (const [x, z] of lamps) {
      for (const p of plots) assert.ok(Math.max(Math.abs(x - p.x * TILE), Math.abs(z - p.z * TILE)) > FOOTER, `${n}: a lamp on the footer of ${p.name}`);
      for (const [x0, z0, x1, z1] of ways.map(under)) assert.ok(x <= x0 || x >= x1 || z <= z0 || z >= z1, `${n}: a lamp in the road`);
    }
    // The top of a footer is a square of its own side.
    let footers = 0;
    for (let q = 0; q < geo.vertices; q += 4) {
      const xs = [0, 1, 2, 3].map(k => geo.position[(q + k) * 3]), ys = [0, 1, 2, 3].map(k => geo.position[(q + k) * 3 + 1]);
      if (ys.every(y => Math.abs(y - 1.4) < 1e-6) && Math.abs(Math.max(...xs) - Math.min(...xs) - 2 * FOOTER) < 1e-6) footers++;
    }
    assert.equal(footers, plots.length);
  }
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

test('cars drive from 7 rooms, on the streets and main roads', () => {
  assert.equal(island(6).cars.length, 0);
  for (const n of [7, 15, 30, 200]) {
    const { cars, ways } = island(n);
    assert.ok(cars.length > 0, `${n}: no cars`);
    assert.ok(cars.every(car => car.color >= 0 && car.color < CAR_COLORS.length));
    for (const car of cars) {
      assert.ok(ways.some(w => (w.kind === 'street' || w.kind === 'main') && within(under(w), car.x, car.z)), `${n}: a car off the roads`);
    }
  }
});

const within = ([x0, z0, x1, z1], x, z) => x >= x0 && x <= x1 && z >= z0 && z <= z1;

test('a car keeps its lane, goes round the fountain and heads the way it goes', () => {
  const wide = Math.max(...carModel(0xffffff).position.filter((_, i) => i % 3 === 2).map(Math.abs));
  for (const n of [7, 15, 30]) {
    const { cars, plots } = island(n);
    for (const car of cars) {
      for (let t = 0; t < (2 * car.length) / 26; t += 0.1) {
        const at = carAt(car, t);
        assert.ok(Math.hypot(at.x, at.z) >= 60 - 1e-6, `${n}: a car in the fountain`);
        for (const p of plots) {
          assert.ok(Math.max(Math.abs(at.x - p.x * TILE), Math.abs(at.z - p.z * TILE)) - wide > FOOTER, `${n}: a car on the footer of ${p.name}`);
        }
        const next = carAt(car, t + 0.001), dx = next.x - at.x, dz = next.z - at.z;
        // But for the turn at either end, and the curve round the fountain.
        if (Math.hypot(dx, dz) < 1 && Math.hypot(at.x, at.z) > 61) assert.ok(dx * Math.cos(at.turn) - dz * Math.sin(at.turn) > 0, `${n}: forward at ${t}`);
      }
    }
  }
});

/** Half a figure's width and half a lamp's cap, in art units. */
const HALF = (FIGURE / 2) * TILE, LAMP = 2.6;
/** Whether a figure at `(x, z)` (art units) reaches into the rectangle. */
const into = ([x0, z0, x1, z1], x, z) => x > x0 - HALF + 0.01 && x < x1 + HALF - 0.01 && z > z0 - HALF + 0.01 && z < z1 + HALF - 0.01;
const lampBox = ([x, z]) => [x - LAMP, z - LAMP, x + LAMP, z + LAMP];

/** The members of every room of `it` standing outside, each room holding `count`, with its
 * building; every fourth room is private. */
function crowds(it, count) {
  const list = it.plots.map((p, i) => ({ ...p, private: i % 4 === 1 }));
  return list.map(plot => {
    const { ground, walls } = buildingFor({ name: plot.name, agents: count, private: plot.private });
    const members = Array.from({ length: count }, (_, i) => ({ name: `${plot.name}-agent-${i}`, listening: false }));
    const spots = standingSpots({ ...plot, ground, walls }, members, { ...it, plots: list }).filter(Boolean);
    return { plot, ground, walls, spots };
  });
}

test('robots stand clear of ways, lamps, saplings and walls, near their own building, at every stage', () => {
  for (const n of [1, 4, 6, 9, 14, 15, 24, 25, 48]) {
    const it = plan(n), roads = [...it.ways.map(under), ...it.lamps.map(lampBox)];
    for (const count of [1, 3, 4, 12, 18, 30, 60]) {
      const all = [];
      for (const { plot, ground, walls, spots } of crowds(it, count)) {
        const at = `${plot.name} of ${n} with ${count}`;
        const share = Math.min(Math.ceil(count / OUTSIDE_ONE_IN), OUTSIDE_MOST);
        // A private room has less ground: its fence takes it, and a very full one may take all.
        if (plot.private) assert.ok(spots.length <= share && spots.length >= (count < 30 ? 1 : 0), `${at}: ${spots.length} outside`);
        else assert.equal(spots.length, share, `${at}: ${spots.length} outside`);
        const inside = it.stage > 1 && plot.private;
        for (const [x, z] of spots) {
          const dx = x - plot.x, dz = z - plot.z, u = x * TILE, v = z * TILE;
          for (const road of roads) assert.ok(!into(road, u, v), `${at}: on a way or a lamp at ${[u, v]}`);
          if (!plot.private) assert.ok(Math.hypot(Math.abs(dx * TILE) - SAPLING, Math.abs(dz * TILE) - SAPLING) >= HALF, `${at}: in a tree`);
          assert.ok(!(dz > 0 && Math.abs(dx) < DOOR_WAY - 0.01), `${at}: in the way to the door`);
          const box = inside ? walls : ground;
          assert.ok(Math.hypot(Math.max(box.x0 - dx, dx - box.x1, 0), Math.max(box.z0 - dz, dz - box.z1, 0)) > 0 || it.stage > 1, `${at}: in the building`);
          if (inside) assert.ok(Math.max(Math.abs(dx), Math.abs(dz)) * TILE <= 40 + 0.01, `${at}: past its fence`);
          else if (it.stage > 1) assert.ok(Math.max(Math.abs(dx), Math.abs(dz)) * TILE + HALF <= FOOTER + KERB + 0.01, `${at}: in the road`);
          else assert.ok(Math.max(Math.abs(dx), Math.abs(dz)) <= REACH + 0.01, `${at}: out of reach`);
          for (const q of it.plots) {
            if (q.name !== plot.name) assert.ok(Math.hypot(x - q.x, z - q.z) > Math.hypot(dx, dz), `${at}: nearer ${q.name}`);
          }
          all.push([x, z]);
        }
      }
      all.forEach(([x, z], i) => assert.ok(all.slice(0, i).every(([a, b]) => Math.hypot(x - a, z - b) >= FIGURE - 1e-6), `${n} with ${count}: two on one another`));
    }
  }
});

test('no car drives through a robot', () => {
  for (const n of [7, 9, 14, 30]) {
    const it = plan(n), { cars } = buildIsland(it);
    const gathered = crowds(it, 30).flatMap(c => c.spots);
    const robots = [...gathered, ...loiterSpots(40, it)].map(([x, z]) => [x * TILE, z * TILE]);
    for (const car of cars) {
      // Up and back, in steps far shorter than a figure.
      for (let t = 0; t < (2 * car.length) / 26; t += 0.08) {
        const at = carAt(car, t), cos = Math.abs(Math.cos(at.turn)), sin = Math.abs(Math.sin(at.turn));
        const hx = 10.6 * cos + 5 * sin, hz = 10.6 * sin + 5 * cos;
        for (const [x, z] of robots) {
          if (Math.abs(x - at.x) > 20 || Math.abs(z - at.z) > 20) continue;
          assert.ok(Math.hypot(Math.max(Math.abs(x - at.x) - hx, 0), Math.max(Math.abs(z - at.z) - hz, 0)) >= HALF - 0.01, `${n}: a car drives through a robot at ${[x, z]}`);
        }
      }
    }
  }
});

test('those in no room stand on free ground nearest the fountain, and none is left out', () => {
  const { x: ox, z: oz } = OPERATOR_START;
  for (const n of [0, 4, 9, 15, 48, 200]) {
    const it = plan(n), free = loiterSpots(400, it), roads = [...it.ways.map(under), ...it.lamps.map(lampBox)];
    // Every place a crowd may stand, however many its members.
    const crowded = [1, 4, 12, 60].flatMap(count => crowds(it, count).flatMap(c => c.spots));
    assert.equal(free.length, 400, `${n}: ${free.length}`);
    free.forEach(([x, z], i) => {
      const u = x * TILE, v = z * TILE;
      // The fountain's pavement covers the ends of the main roads: nobody there stands on one.
      const fountain = Math.hypot(x, z) <= 2.4;
      if (!fountain) for (const road of roads) assert.ok(!into(road, u, v), `${n}: on a way or a lamp`);
      for (const p of it.plots) assert.ok(!into([p.x * TILE - FOOTER, p.z * TILE - FOOTER, p.x * TILE + FOOTER, p.z * TILE + FOOTER], u, v), `${n}: on ${p.name}'s footer`);
      assert.ok(Math.hypot(u, v) >= 34 + HALF, `${n}: in the fountain`);
      // Beyond the second stage the plaza's edge is road.
      if (it.stage && !fountain) assert.ok(!into([-SQUARE, -SQUARE, SQUARE, SQUARE], u, v), `${n}: on the road round the fountain`);
      assert.ok(Math.hypot(x - ox, z - oz) >= FIGURE - 1e-6, `${n}: where the Operator starts`);
      for (const [a, b] of [...crowded, ...free.slice(0, i)]) assert.ok(Math.hypot(x - a, z - b) >= FIGURE - 1e-6, `${n}: on another`);
    });
    // The island alone decides them, and one more agent moves no other.
    assert.deepEqual(loiterSpots(400, it), free);
    assert.deepEqual(loiterSpots(30, it), free.slice(0, 30));
  }
  assert.deepEqual(loiterSpots(0, plan(4)), []);
  // A few stand on land, near the middle.
  for (const [x, z] of loiterSpots(20, plan(4))) assert.ok(Math.hypot(x, z) < 8 && Math.hypot(x, z) < coastAt(Math.atan2(z, x), plan(4).radius));
});

test('a private room of 1, 4 or 12 members shows someone at every stage', () => {
  for (const n of [4, 12, 20, 200]) {
    const it = plan(n);
    for (const plot of it.plots) {
      for (const count of [1, 4, 12]) {
        const { ground, walls } = buildingFor({ name: plot.name, agents: count, private: true });
        const members = Array.from({ length: count }, (_, i) => ({ name: `agent-${i}`, listening: false }));
        const spots = standingSpots({ ...plot, private: true, ground, walls }, members, it);
        assert.ok(spots.some(Boolean), `${plot.name} of ${n}: nobody of ${count}`);
      }
    }
  }
});
