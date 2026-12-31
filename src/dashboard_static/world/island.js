// The island's ground and everything that grows on it, the plaza and the sea, as geometry in
// art units (geo.js). Pure: no DOM, no WebGL. The same rooms give the same island, and a tree
// or pond stands where it does whatever the rooms are: they only clear it away.
import { along, coastAt, seedOf, FOOTER, KERB, SAPLING, SQUARE } from './layout.js';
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

/** Paving: flat, with no glow. */
const PAVED = [KIND.plain, 0, 0, 0.4];
/** The stones of a path, the pavement beside a road and round a footer, the road, its marks. */
const PATH_STONE = 0xaab6da, PAVEMENT = 0x9aa3b8, FOOTER_STONE = 0xc9cede, TAR = 0x23262e, LINE = 0xffb400, WHITE = 0xf4f6ff;
const LAMP_POST = 0x3a4468, LAMP = 0xffe9a0;
/** Half the side of the road round the fountain, inside its pavement. */
const ROUND = SQUARE - KERB;
/** A road as wide as this has four lanes. */
const FOUR_LANES = 40;

const flat = (g, x0, z0, x1, z1, y, color) => g.quad([x0, y, z0], [x0, y, z1], [x1, y, z1], [x1, y, z0], [0, 1, 0], x1 - x0, z1 - z0, color, PAVED);

/** A flat strip of way `w`, from `from` along it for `length`, `off` to the side and `wide`. */
function strip(g, w, from, length, off, wide, y, color) {
  const [dx, dz] = along(w), x = w.a[0] + dx * from - dz * off, z = w.a[1] + dz * from + dx * off;
  const u = x + dx * length, v = z + dz * length, across = Math.abs(dx) > 0.5, half = wide / 2;
  flat(g, Math.min(x, u) - (across ? 0 : half), Math.min(z, v) - (across ? half : 0),
    Math.max(x, u) + (across ? 0 : half), Math.max(z, v) + (across ? half : 0), y, color);
}

/** The stretches of way `w` with no other way across them, as `[from, to, crossed]`: `crossed`
 * says that something lies across its far end. */
function clearOf(w, ways) {
  const [dx, dz, length] = along(w), on = Math.abs(dx) > 0.5 ? 0 : 1, side = 1 - on;
  const met = [];
  for (const o of ways) {
    if (o === w || (Math.abs(along(o)[0]) > 0.5) === (on === 0)) continue;
    const at = (o.a[on] - w.a[on]) * (on ? dz : dx);
    const from = Math.min(o.a[side], o.b[side]) - w.width / 2 - 2, to = Math.max(o.a[side], o.b[side]) + w.width / 2 + 2;
    if (at > -2 && at < length + 2 && w.a[side] > from && w.a[side] < to) met.push([at - o.width / 2, at + o.width / 2]);
  }
  // The road round the fountain lies across the start of both main roads.
  if (!w.a[0] && !w.a[1]) met.push([0, ROUND]);
  const free = [];
  let done = 0;
  for (const [a, b] of met.sort((p, q) => p[0] - q[0])) {
    if (a - done > 24) free.push([done, a, true]);
    done = Math.max(done, b);
  }
  if (length - done > 24) free.push([done, length, false]);
  return free;
}

/** The marks on a road: a broken line down two lanes; a double line, lane lines and crossings
 * where the road has four. */
function marks(g, w, ways) {
  const four = w.width > FOUR_LANES;
  for (const [a, b, crossed] of clearOf(w, ways)) {
    const zebra = four && b - a > 70, from = a + (zebra && a ? 17 : 5), to = b - (zebra && crossed ? 17 : 5);
    if (!four) {
      for (let s = from; s < to - 7; s += 16) strip(g, w, s, 10, 0, 3, 0.9, LINE);
      continue;
    }
    for (const off of [-2, 2]) strip(g, w, from, to - from, off, 1.8, 0.9, LINE);
    for (let s = from + 3; s < to - 9; s += 20) for (const off of [-13.5, 13.5]) strip(g, w, s, 9, off, 1.5, 0.9, WHITE);
    if (!zebra) continue;
    for (const s of [a ? a + 4 : -1, crossed ? b - 13 : -1]) {
      if (s >= 0) for (let off = -23; off <= 23; off += 6.5) strip(g, w, s, 9, off, 3.4, 0.9, WHITE);
    }
  }
}

/** The ways of `plan`, the footer under every building and the lamps. `land` takes what they
 * cover, so nothing grows on it. */
function* streets(g, land, { plots, ways, lamps, stage }) {
  if (!stage) {
    for (const w of ways) strip(g, w, -w.width / 2, along(w)[2] + w.width, 0, w.width, 0.4, PATH_STONE);
    g.lathe(0, 0, 0, [[0.45, SQUARE, PATH_STONE, PAVED], [0.45, 0, PATH_STONE, PAVED]], 24);
  } else {
    for (const w of ways) {
      const length = along(w)[2];
      strip(g, w, 0, length + KERB, 0, w.width + 2 * KERB, 0.3, PAVEMENT);
      strip(g, w, 0, length, 0, w.width, 0.6, TAR);
    }
    flat(g, -SQUARE, -SQUARE, SQUARE, SQUARE, 0.32, PAVEMENT);
    flat(g, -ROUND, -ROUND, ROUND, ROUND, 0.62, TAR);
  }
  // Markings and lamps come once the roads go round the blocks.
  if (stage > 1) {
    for (const w of ways) {
      marks(g, w, ways);
      yield;
    }
  }
  for (const [x, z] of lamps) {
    g.box(x - 0.8, 0, z - 0.8, 1.6, 15, 1.6, LAMP_POST).box(x - 2, 15, z - 2, 4, 4, 4, LAMP, glow(0.8))
      .box(x - 2.6, 19, z - 2.6, 5.2, 1.2, 5.2, LAMP_POST);
    land.take(x, z, 4);
  }
  for (const w of ways) {
    yield;
    const [dx, dz, length] = along(w), half = w.width / 2 + KERB + 2;
    for (let s = 0; ; s = Math.min(s + half, length)) {
      land.take(w.a[0] + dx * s, w.a[1] + dz * s, half);
      if (s >= length) break;
    }
  }
  for (const p of plots) {
    yield;
    const x = p.x * TILE, z = p.z * TILE;
    const width = p.halfWidth ?? FOOTER;
    g.box(x - width, 0, z - FOOTER, 2 * width, 1.4, 2 * FOOTER, FOOTER_STONE, [KIND.roof, 0, 0, 0.4]);
    if (!p.private && !p.halfWidth) for (const [a, b] of [[-1, -1], [1, -1], [-1, 1], [1, 1]]) sapling(g, x + a * SAPLING, 1.4, z + b * SAPLING, GREENS[1]);
    land.take(x, z, FOOTER + 2);
    if (width > FOOTER) for (const side of [-1, 1]) land.take(x + side * (width - FOOTER), z, FOOTER + 2);
  }
}

/** Ponds, trees, bushes, flowers and rocks on the open grass. */
function* greenery(g, land, radius, plants, ponds) {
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
        ponds.push([x, z, 21]);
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
 * The island of `plan` (`planIsland`, with `plots` a list, each `{ x, z, private }` in tiles): the
 * mesh of its ground, `plants` (`{ kind, x, z, scale }` in art units), `ponds` (`[x, z, radius]`
 * in art units) and its `cars`. It yields between small steps, so it can be built over several
 * frames.
 */
export function* islandSteps(plan) {
  const geo = new Geo(), plants = [], ponds = [], land = ground();
  shore(geo, plan.radius);
  land.take(0, 0, SQUARE + 6);
  yield* streets(geo, land, plan);
  yield* greenery(geo, land, plan.radius, plants, ponds);
  return { geo, plants, ponds, cars: carsFor(plan) };
}

/** The island of `islandSteps`, built at once. */
export function buildIsland(plan) {
  const steps = islandSteps(plan);
  let step = steps.next();
  while (!step.done) step = steps.next();
  return step.value;
}

export const CAR_COLORS = [0xffc83c, 0xff6f86, 0xf0f4ff, 0x7cc7ff, 0x5ef08a];
/** How fast a car drives, in art units a second, and how near the fountain's middle it comes. */
const CAR_SPEED = 26, ROUND_FOUNTAIN = 60;

/** The cars, from the second stage on: each drives up and down one street or main road, in its
 * lane, `length` from `(x, z)` the way (`dx`, `dz`); `offset` is how far along it starts and
 * `color` an index of `CAR_COLORS`. */
function carsFor({ ways, stage }) {
  const cars = [];
  if (!stage) return cars;
  for (const w of ways) {
    if (w.kind !== 'street' && w.kind !== 'main') continue;
    const [dx, dz, whole] = along(w), start = w.kind === 'main' ? ROUND + 5 : 8, length = whole - 12 - start;
    if (length < 70) continue;
    // Small roads are quiet at first; a four-lane road has cars on two lanes each way.
    const four = w.width > FOUR_LANES, many = Math.max(1, Math.round(length / (stage > 1 ? 260 : 900))) * (four ? 2 : 1);
    for (let q = 0; q < many; q++) {
      cars.push({
        x: w.a[0] + dx * start, z: w.a[1] + dz * start, dx, dz, length, lane: four ? (q % 2 ? 20 : 7.5) : w.width / 4,
        offset: (2 * length * q) / many + 40, color: cars.length % CAR_COLORS.length,
      });
    }
  }
  return cars;
}

/** Where `car` is `t` seconds on, and the way it heads (radians about the upright axis). */
export function carAt(car, t) {
  const gone = (car.offset + t * CAR_SPEED) % (2 * car.length), there = gone < car.length, s = there ? gone : 2 * car.length - gone, k = there ? 1 : -1;
  let x = car.x + car.dx * s - car.dz * car.lane * k, z = car.z + car.dz * s + car.dx * car.lane * k;
  const out = Math.hypot(x, z);
  if (out < ROUND_FOUNTAIN) [x, z] = [(x * ROUND_FOUNTAIN) / out, (z * ROUND_FOUNTAIN) / out];
  return { x, z, turn: -Math.atan2(car.dz * k, car.dx * k) };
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
