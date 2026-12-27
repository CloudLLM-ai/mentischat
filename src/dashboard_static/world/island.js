// The island's ground and everything that grows on it, the plaza and the sea, as geometry in
// art units (geo.js). Pure: no DOM, no WebGL. The same rooms give the same island, and a tree
// or pond stands where it does whatever the rooms are: they only clear it away.
import { coastAt, seedOf, CITY_ROOMS, SAPLING, CAR_LANE } from './layout.js';
import { lay } from './paths.js';
import { Geo, KIND, TILE, TEAL, GOLD, SILVER, CORAL, GREENS, glow, sapling } from './geo.js';

/** The sea lies this far below the grass. */
const SEA = -10;
const LEAF = [0, 0, 0, 0];
/** The line round the mark. */
const OUTLINE = 0x0a1030;
const SHORE_STEPS = 72;
/** Spacing of the jittered grid the greenery grows on. */
const STEP = 27;
const POINT = (a, r, y) => [Math.cos(a) * r, y, Math.sin(a) * r];

/** 0..1 from a place on the grid and a salt. */
const chance = (i, j, salt) => (seedOf(`${i},${j},${salt}`) >>> 7) % 1000 / 1000;

/** The open sea round the island. */
export function sea() {
  const far = 6000;
  return new Geo().quad([-far, SEA - 0.5, -far], [-far, SEA - 0.5, far], [far, SEA - 0.5, far], [far, SEA - 0.5, -far],
    [0, 1, 0], far * 2, far * 2, 0, [KIND.sea]);
}

/** The plaza in the middle: a round pavement with the fountain the mark floats over. */
export function plaza() {
  const g = new Geo();
  g.lathe(0, 0, 0, [[0, 46, 0xb9c6f0], [2, 46, 0xb9c6f0, [KIND.roof, 0, 0, 0.3]]], 16);
  g.lathe(0, 2, 0, [[0, 34, SILVER], [5, 34, SILVER], [5, 30, 0x2a90c0, [KIND.water]], [5.1, 30, 0x2a90c0, [KIND.water]]], 20)
    .lathe(0, 2, 0, [[0, 15, 0x3a54b4], [12, 15, 0x3a54b4], [12, 17, SILVER], [15, 17, SILVER]], 8);
  return g;
}

/** Runs of the cells that touch a cell of `runs`, corners included, and are in none. */
function around(runs) {
  const lit = new Set(), rows = new Map();
  for (const [x, y, n] of runs) for (let a = x; a < x + n; a++) lit.add(`${a},${y}`);
  for (const [x, y, n] of runs) {
    for (let b = y - 1; b <= y + 1; b++) {
      if (!rows.has(b)) rows.set(b, new Set());
      for (let a = x - 1; a <= x + n; a++) if (!lit.has(`${a},${b}`)) rows.get(b).add(a);
    }
  }
  return [...rows].flatMap(([y, xs]) => [...xs].sort((a, b) => a - b).reduce((out, x) => {
    const last = out.at(-1);
    if (last && last[0] + last[2] === x) last[2]++;
    else out.push([x, y, 1]);
    return out;
  }, []));
}

/** The Mentis mark from its runs of lit cells (`[x, y, length]` on a `w` × `h` grid), standing
 * round the origin. A plain navy line a cell wide goes round the lit cells, into the gaps too,
 * and stands just proud of them, so the shape reads through its own soft light. */
export function mark(runs, w, h) {
  const g = new Geo(), cell = 1.35;
  const row = ([x, y, n], z, depth, color, paint) => g.box((x - w / 2) * cell, (h - y) * cell, z, n * cell, cell, depth, color, paint);
  for (const run of runs) row(run, -4, 8, TEAL, glow(0.3));
  for (const run of around(runs)) row(run, -4.4, 8.8, OUTLINE);
  return g;
}

/** The kinds of greenery, each drawn once and placed many times. */
export const PLANT_KINDS = ['oak0', 'oak1', 'oak2', 'pine', 'bush0', 'bush1', 'bush2'];
export function plantModels() {
  const models = {};
  GREENS.forEach((c, i) => {
    models[`oak${i}`] = new Geo().lathe(0, 0, 0, [[0, 1.8, 0x6b4a2e], [7, 1.8, 0x6b4a2e]], 5)
      .lathe(0, 6, 0, [[0, 4, c, LEAF], [4, 9, c, LEAF], [11, 9.5, c, LEAF], [17, 5, c, LEAF], [19, 0, c, LEAF]], 7);
    models[`bush${i}`] = new Geo().lathe(0, 0, 0, [[0, 5, c, LEAF], [4, 6, c, LEAF], [7, 3, c, LEAF]], 6);
  });
  models.pine = new Geo().lathe(0, 0, 0, [[0, 1.6, 0x6b4a2e], [5, 1.6, 0x6b4a2e]], 5)
    .lathe(0, 5, 0, [[0, 9, 0x2f7f5a, LEAF], [10, 3.5, 0x2f7f5a, LEAF]], 7)
    .lathe(0, 13, 0, [[0, 7, 0x3a9068, LEAF], [15, 0, 0x3a9068, LEAF]], 7);
  return models;
}

/** The disc of grass, its cliff, the beach and the foam, round an island of `radius` tiles. */
function shore(g, radius) {
  for (let k = 0; k < SHORE_STEPS; k++) {
    const a = (k / SHORE_STEPS) * Math.PI * 2, b = ((k + 1) / SHORE_STEPS) * Math.PI * 2, m = (a + b) / 2;
    const out = [Math.cos(m), 0, Math.sin(m)], ra = coastAt(a, radius) * TILE, rb = coastAt(b, radius) * TILE;
    g.quad([0, 0, 0], POINT(b, rb, 0), POINT(a, ra, 0), [0, 0, 0], [0, 1, 0], 9, 9, 0, [KIND.grass]);
    g.quad(POINT(b, rb, 0), POINT(b, rb, -5), POINT(a, ra, -5), POINT(a, ra, 0), out, 9, 5, 0x7a5a40, [0, 0, 0, 0.3]);
    g.quad(POINT(b, rb, -5), POINT(b, rb + 26, -5), POINT(a, ra + 26, -5), POINT(a, ra, -5), [0, 1, 0], 9, 9, 0, [KIND.sand]);
    g.quad(POINT(b, rb + 26, -5), POINT(b, rb + 26, SEA), POINT(a, ra + 26, SEA), POINT(a, ra + 26, -5), out, 9, 5, 0xffffff);
  }
}

/** The side of a cell of the index of taken ground, and the widest margin asked of it. */
const CELL = 64, REACH = 22;

/** Ground already spoken for, as squares `[x, z, half]`, indexed by the cells they reach. */
function ground() {
  const cells = new Map();
  const cellOf = v => Math.floor(v / CELL);
  return {
    take(x, z, half) {
      const square = [x, z, half];
      for (let i = cellOf(x - half - REACH); i <= cellOf(x + half + REACH); i++) {
        for (let j = cellOf(z - half - REACH); j <= cellOf(z + half + REACH); j++) {
          const at = i * 4096 + j;
          if (!cells.has(at)) cells.set(at, []);
          cells.get(at).push(square);
        }
      }
    },
    /** Whether nothing taken comes within `margin` (at most `REACH`) of (x, z). */
    free(x, z, margin) {
      const near = cells.get(cellOf(x) * 4096 + cellOf(z));
      return !near || near.every(([a, b, half]) => Math.abs(x - a) > half + margin || Math.abs(z - b) > half + margin);
    },
  };
}

/** A town: a paved block under every plot and avenues from a paved plaza to the shore. */
function* streets(g, land, rooms) {
  for (const room of rooms) {
    yield;
    g.box(room.x - 64, 0, room.z - 64, 128, 0.5, 128, 0x4a5578, [0, 0, 0, 0.5])
      .box(room.x - 47, 0.5, room.z - 47, 94, 0.9, 94, 0xc9cede, [KIND.roof, 0, 0, 0.4]);
    if (!room.private) for (const [a, b] of [[-1, -1], [1, -1], [-1, 1], [1, 1]].map(([u, v]) => [u * SAPLING, v * SAPLING])) sapling(g, room.x + a, 1.4, room.z + b, GREENS[1]);
  }
  const blocks = rooms.map(r => [r.x, r.z]);
  g.lathe(0, 0, 0, [[0, 74, 0x4a5578], [0.6, 74, 0x4a5578, [0, 0, 0, 0.5]]], 20);
  const far = Math.max(...blocks.map(([x, z]) => Math.max(Math.abs(x), Math.abs(z))));
  for (let d = 60; d < far; d += 10) {
    for (const [x, z] of [[d, 0], [-d, 0], [0, d], [0, -d]]) {
      if (blocks.some(([a, b]) => Math.abs(x - a) < 64 && Math.abs(z - b) < 64)) continue;
      g.box(x - (z ? 15 : 5), 0, z - (z ? 5 : 15), z ? 30 : 10, 0.5, z ? 10 : 30, 0x4a5578, [0, 0, 0, 0.5]);
      land.take(x, z, 17);
    }
  }
}

/** Ponds, trees, bushes, flowers and rocks on the open grass. */
function* greenery(g, land, radius, plants) {
  const cells = Math.ceil((radius * TILE * 1.11) / STEP);
  for (let i = -cells; i <= cells; i++) {
    yield;
    for (let j = -cells; j <= cells; j++) {
      const x = (i + chance(i, j, 'x') * 0.8 - 0.4) * STEP, z = (j + chance(i, j, 'z') * 0.8 - 0.4) * STEP;
      if (Math.hypot(x, z) > coastAt(Math.atan2(z, x), radius) * TILE - 9) continue;
      const k = chance(i, j, 'k'), tint = Math.floor(chance(i, j, 'c') * 3), scale = 0.8 + chance(i, j, 's') * 0.6;
      if (k < 0.035 && land.free(x, z, 22)) {
        g.lathe(x, 0, z, [[0, 21, 0xc9d2e8], [1.4, 21, 0xc9d2e8], [1.4, 18, 0x2a90c0, [KIND.water]], [1.5, 18, 0x2a90c0, [KIND.water]]], 12);
        land.take(x, z, 21);
        continue;
      }
      if (!land.free(x, z, 8)) continue;
      // More than half the places for a tree are left as open grass.
      if (k < 0.66 && chance(i, j, 'n') < 0.6) continue;
      if (k < 0.42) plants.push({ kind: `oak${tint}`, x, z, scale });
      else if (k < 0.66) plants.push({ kind: 'pine', x, z, scale });
      else if (k < 0.78) plants.push({ kind: `bush${tint}`, x, z, scale: 1 });
      else if (k < 0.86) flowers(g, x, z, i, j);
      else if (k < 0.89) g.box(x - 4, 0, z - 3, 8, 5, 7, 0x9aa6c4, [0, 0, 0, 0.3]).box(x + 2, 0, z + 1, 6, 3, 5, 0x8593b6, [0, 0, 0, 0.3]);
    }
  }
}

function flowers(g, x, z, i, j) {
  const color = [CORAL, GOLD, 0xffffff, 0xc3a6ff][Math.floor(chance(i, j, 'f') * 4)];
  for (let q = 0; q < 5; q++) {
    const fx = x + (chance(i, j, 'a' + q) - 0.5) * 18, fz = z + (chance(i, j, 'b' + q) - 0.5) * 18;
    g.box(fx, 0, fz, 1, 4, 1, 0x3f9a4a).box(fx - 1, 4, fz - 1, 3, 2.5, 3, color, glow(0.12));
  }
}

/**
 * The island of `radius` tiles holding `plots` (`[{ name, x, z, private }]`, in tiles): the
 * mesh of its ground and `plants`, `{ kind, x, z, scale }` in art units. From `CITY_ROOMS`
 * rooms on it is a town. It yields between small steps, so it can be built over several frames.
 */
export function* islandSteps(plots, radius) {
  const geo = new Geo(), plants = [], land = ground();
  const rooms = plots.map(p => ({ name: p.name, private: p.private, x: p.x * TILE, z: p.z * TILE }));
  const city = rooms.length >= CITY_ROOMS;
  shore(geo, radius);
  land.take(0, 0, 50);
  // A town's blocks take more ground than a lone building.
  for (const room of rooms) land.take(room.x, room.z, city ? 56 : 46);
  if (city) yield* streets(geo, land, rooms);
  yield* lay(geo, land, rooms, city);
  yield* greenery(geo, land, radius, plants);
  return { geo, plants, city, cars: city ? carsFor(rooms) : [] };
}

/** The island of `islandSteps`, built at once. */
export function buildIsland(plots, radius) {
  const steps = islandSteps(plots, radius);
  let step = steps.next();
  while (!step.done) step = steps.next();
  return step.value;
}

export const CAR_COLORS = [0xffc83c, 0xff6f86, 0xf0f4ff, 0x7cc7ff, 0x5ef08a];
/** How fast a car drives round its block, in art units a second. */
const CAR_SPEED = 26;

/** The town's cars, one for every second room: the block each one rounds, in art units, how far
 * along its way it starts and its colour, an index of `CAR_COLORS`. */
function carsFor(rooms) {
  return rooms.filter((_, i) => i % 2 === 0).map((room, q) => ({ x: room.x, z: room.z, offset: q * 71, color: q % CAR_COLORS.length }));
}

/** Where `car` is `t` seconds on, and the way it heads (radians about the upright axis). */
export function carAt(car, t) {
  const side = 2 * CAR_LANE, along = (car.offset + t * CAR_SPEED) % (4 * side), k = Math.floor(along / side), u = along - k * side - CAR_LANE;
  const [x, z] = [[u, CAR_LANE], [CAR_LANE, -u], [-u, -CAR_LANE], [-CAR_LANE, u]][k];
  return { x: car.x + x, z: car.z + z, turn: (k * Math.PI) / 2 };
}

/** A car of `color`, its front toward +x. */
export function carModel(color) {
  return new Geo().box(-10, 1.5, -4.5, 20, 5, 9, color).box(-6, 6.5, -4, 11, 4, 8, 0x9fd8ee, undefined, undefined, color)
    .box(-7, 0, -5, 4, 3.4, 10, 0x101428).box(4, 0, -5, 4, 3.4, 10, 0x101428).box(9.6, 3, -3.8, 1, 2, 7.6, 0xfff2b0, glow(0.8));
}

/** A sailing boat, its bow toward +x. */
export function boat(color) {
  const g = new Geo().box(-13, 0, -5, 26, 5, 10, color).box(13, 1, -3, 5, 4, 6, color).box(-1, 5, -1, 2, 30, 2, 0x8a5a34);
  for (let k = 0; k < 7; k++) g.box(2, 8 + k * 3.6, -0.6, 15 - k * 2, 3.6, 1.2, 0xffffff, glow(0.1));
  return g;
}

/** A gull's body and one of its wings (`side` 1 or -1). */
export const gull = () => new Geo().box(-2, -0.6, -1, 7, 2, 2, 0xffffff, glow(0.15));
export const wing = side => new Geo().box(0, 0, side > 0 ? 0 : -7, 3, 1, 7, 0xffffff, glow(0.15));
