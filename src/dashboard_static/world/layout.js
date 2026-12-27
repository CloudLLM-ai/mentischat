// Where everything stands on the island. Pure: no DOM, no WebGL, so tests/world_layout.mjs
// can run it under node.
//
// One world unit is one floor tile. The plan of the island (`planIsland`) gives each room a
// square plot by the lot the dashboard holds for it, so the same rooms and lots give the same
// island in every page.

import { TILE } from './geo.js';

/** Radius of the plaza in the middle, where the Operator stands and the town crier rings. */
export const PLAZA = 5;

/** FNV-1a 32 of a string's UTF-16 units, lowercased: a stable seed per room name. */
export function seedOf(name) {
  let h = 0x811c9dc5;
  const s = String(name).toLowerCase();
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193) >>> 0;
  return h;
}

/** Half the side of the footer every building stands on, the width of the pavement beside a
 * road, and half the side of the plaza, in art units (`TILE` to a tile). */
export const FOOTER = 47, KERB = 7, SQUARE = 62;

// ── What a figure keeps off ────────────────────────────────────────────────

/** Which way `w` runs, and how long it is: `[dx, dz, length]`, (dx, dz) a unit step from `a`. */
export function along({ a, b }) {
  const length = Math.hypot(b[0] - a[0], b[1] - a[1]);
  return [(b[0] - a[0]) / length, (b[1] - a[1]) / length, length];
}

/** The ground of `ways` and of `lamps` (art units), as rectangles `[x0, z0, x1, z1]` in tiles. */
function keptOff(ways, lamps) {
  const road = ({ a, b, width }) => {
    const across = a[1] === b[1], half = width / 2;
    return [(Math.min(a[0], b[0]) - (across ? 0 : half)) / TILE, (Math.min(a[1], b[1]) - (across ? half : 0)) / TILE,
      (Math.max(a[0], b[0]) + (across ? 0 : half)) / TILE, (Math.max(a[1], b[1]) + (across ? half : 0)) / TILE];
  };
  return [...ways.map(road), ...lamps.map(([x, z]) => [x / TILE - LAMP, z / TILE - LAMP, x / TILE + LAMP, z / TILE + LAMP])];
}

/** The side of a cell of an index of rectangles, in tiles. */
const CELL = 8, cellOf = v => Math.floor(v / CELL);
const cellKey = (i, j) => i * 4096 + j;

/** `rects` by the cells they come within `pad` of. */
function cellsOf(rects, pad = 0) {
  const cells = new Map();
  for (const r of rects) {
    for (let i = cellOf(r[0] - pad); i <= cellOf(r[2] + pad); i++) {
      for (let j = cellOf(r[1] - pad); j <= cellOf(r[3] + pad); j++) {
        const key = cellKey(i, j);
        (cells.get(key) ?? cells.set(key, []).get(key)).push(r);
      }
    }
  }
  return cells;
}

/** The cells of `keptOff`, worked out once for each island. */
const indexed = new WeakMap();

/** The rectangles of `keptOff` that come within `reach` of `(x, z)`, each once. */
function keptNear(ways, lamps, x, z, reach) {
  let cells = indexed.get(ways);
  if (!cells) indexed.set(ways, (cells = cellsOf(keptOff(ways, lamps))));
  const found = new Set();
  for (let i = cellOf(x - reach); i <= cellOf(x + reach); i++) {
    for (let j = cellOf(z - reach); j <= cellOf(z + reach); j++) {
      for (const r of cells.get(cellKey(i, j)) ?? []) {
        if (r[0] < x + reach && r[2] > x - reach && r[1] < z + reach && r[3] > z - reach) found.add(r);
      }
    }
  }
  return [...found];
}

/** Whether a figure at `(x, z)` keeps off every one of `rects`. */
const off = (rects, x, z) => rects.every(([x0, z0, x1, z1]) => x <= x0 - FIGURE / 2 || x >= x1 + FIGURE / 2 || z <= z0 - FIGURE / 2 || z >= z1 + FIGURE / 2);

// ── Where the members of a room stand ──────────────────────────────────────

/** How wide a robot's figure is, in tiles. */
export const FIGURE = 0.73;
/** Half the width of the way to a building's front door, which stays clear. */
export const DOOR_WAY = 0.9;
/** How far from its building's middle, either way, a robot may stand. */
export const REACH = 4.5;
/** Where the Operator starts, south of the fountain. */
export const OPERATOR_START = { x: 0, z: PLAZA * 0.4 };
/** One in this many of a room's agents stands outside, rounded up, and never more than the most. */
export const OUTSIDE_ONE_IN = 3, OUTSIDE_MOST = 6;
/** The room between robots: a loose crowd's, then closer where that does not fit them all. */
const APART = [1.15, FIGURE];
/** The first places are in front, by the door. */
const BY_DOOR = 4;
/** How far out from the middle of the island the plaza keeps to itself, and how far in from the
 * coast the beach does. */
const PLAZA_CLEAR = PLAZA + 0.6, SHORE = 0.8;
/** Spacing of the ground tried, and how far chance moves a place up or down the order. */
const TRIED = 0.15, UNEVEN = 1.4;
/** The nearest the coast comes, as a share of `radius + 2` (see `coastAt`). */
const COAST_LEAST = 0.895;
/** How far from the middle of its footer the small tree at each corner of a public room's
 * stands, both ways, in art units. */
export const SAPLING = 41;
/** Where the roads go round the blocks: how far out a robot stands on its own footer and the
 * pavement round it without reaching into the road, or inside its fence, where a figure
 * overlaps the rail by about a quarter; how far out walls go (lower trim beyond them is stepped
 * on). */
const PAVEMENT = (FOOTER + KERB) / TILE - FIGURE / 2, YARD = 40 / TILE;
const WALLS = 2;
/** The trunk of a corner tree, and half a lamp's cap, in tiles. */
const TRUNK = 0.1, LAMP = 2.6 / TILE;

/** A number with every bit of `h` spread over it, as 0..1. */
function scatter(h) {
  h = Math.imul(h ^ (h >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return ((h ^ (h >>> 16)) >>> 0) / 2 ** 32;
}

/**
 * The ground round `plot` a robot may stand on, as places `{ x, z }` from its middle, the nearer
 * the building the earlier, give or take chance: clear of its walls, the way to its door, the
 * corner trees and `rects`, the ways and lamps. In the open it is also nearer to the plot than
 * to any of the plots `near` it by a figure's width (so two rooms' crowds never meet), off the
 * plaza and, on an island of `radius`, off the beach. On a `block`, with roads round it, it is
 * on the plot's own footer and pavement, or inside the fence of a room that has one.
 */
function ground(plot, near, rects, radius, block) {
  const half = plot.side / 2, any = { x0: -half, x1: half, z0: -half, z1: half };
  const fenced = plot.private || plot.secure;
  let { x0, x1, z0, z1 } = (block ? plot.walls : plot.ground) ?? any;
  if (block) [x0, x1, z0, z1] = [Math.max(x0, -WALLS), Math.min(x1, WALLS), Math.max(z0, -WALLS), Math.min(z1, WALLS)];
  const reach = !block ? REACH : fenced ? YARD : PAVEMENT;
  const steps = Math.ceil((2 * reach) / TRIED), step = (2 * reach) / steps;
  const seed = seedOf(plot.name), tried = [];
  const theirs = near.map(q => [q.x - plot.x, q.z - plot.z]);
  const tree = SAPLING / TILE, clear = FIGURE / 2 + TRUNK;
  for (let i = 0; i <= steps; i++) {
    for (let j = 0; j <= steps; j++) {
      const x = i * step - reach, z = j * step - reach;
      if (z > 0 && Math.abs(x) < DOOR_WAY) continue;
      const dx = Math.max(x0 - x, x - x1, 0), dz = Math.max(z0 - z, z - z1, 0), gap = Math.sqrt(dx * dx + dz * dz);
      if (gap < FIGURE / 2) continue;
      if (!plot.private && Math.hypot(Math.abs(x) - tree, Math.abs(z) - tree) < clear) continue;
      if (!block) {
        // Nearer its own middle than a neighbour's, by a figure's width.
        const own = Math.sqrt(x * x + z * z) + FIGURE;
        if (theirs.some(([qx, qz]) => (x - qx) * (x - qx) + (z - qz) * (z - qz) < own * own)) continue;
        const wx = plot.x + x, wz = plot.z + z, out = Math.sqrt(wx * wx + wz * wz);
        if (out < PLAZA_CLEAR || (radius && out > coastAt(Math.atan2(wz, wx), radius) - SHORE)) continue;
      }
      if (!off(rects, plot.x + x, plot.z + z)) continue;
      const chance = scatter(seed ^ Math.imul(i * 4096 + j + 1, 0x9e3779b1));
      tried.push({
        x, z, behind: z < z0, door: z > z1 && Math.abs(x) < Math.max(x1, -x0) + 0.6,
        rank: gap + chance * UNEVEN,
      });
    }
  }
  return tried.sort((a, b) => a.rank - b.rank);
}

/** Add to `taken` from `tried`, up to `count` in all, those at least `apart` from all of it. */
function fill(taken, tried, count, apart, wanted = () => true) {
  for (const p of tried) {
    if (taken.length >= count) break;
    if (wanted(p) && taken.every(q => Math.hypot(p.x - q.x, p.z - q.z) >= apart)) taken.push(p);
  }
  return taken;
}

/** `count` places from `tried`, `apart` from each other: by the door, then in front and at the
 * sides, then behind. A longer list starts with the shorter one. */
function arrange(tried, count, apart) {
  const taken = fill([], tried, Math.min(count, BY_DOOR), apart, p => p.door);
  fill(taken, tried, count, apart, p => !p.behind);
  return fill(taken, tried, count, apart);
}

/** Each room's places, as last worked out, with what they were worked out from. */
const remembered = new Map();

/**
 * Up to `count` places round the building of `plot` (`{ name, x, z, side, ground?, walls?,
 * private?, secure? }`, `walls` the rectangle its walls and steps take and `ground` that with its
 * fence), as offsets from its middle, on the island of `plots`, `ways`, `lamps`, `stage` and
 * `radius`, as `planIsland` gives them. When they do not fit loosely, they stand as near as
 * figures stay apart; past what fits then, there are no more places.
 */
function places(plot, count, { plots = [], ways = [], lamps = [], stage = 0, radius = 0 }) {
  // From the third stage the roads go round every block.
  const block = stage > 1;
  const near = block ? [] : plots.filter(q => (q.x !== plot.x || q.z !== plot.z) && Math.abs(q.x - plot.x) <= 2 * REACH + 1 && Math.abs(q.z - plot.z) <= 2 * REACH + 1);
  // As far as ground is tried, and a figure past that.
  const rects = keptNear(ways, lamps, plot.x, plot.z, (block ? PAVEMENT : REACH) + FIGURE);
  // The island's size matters only where the coast could come within reach of this plot.
  const farthest = Math.hypot(Math.abs(plot.x) + REACH, Math.abs(plot.z) + REACH);
  const coast = !block && farthest > (radius + 2) * COAST_LEAST - SHORE ? radius : 0;
  const g = plot.ground, w = plot.walls;
  const key = [plot.x, plot.z, plot.side, count, coast, block, !!plot.private, !!plot.secure,
    g?.x0, g?.x1, g?.z0, g?.z1, w?.x0, w?.x1, w?.z0, w?.z1, ...near.flatMap(q => [q.x, q.z]), ...rects.flat()].join();
  const last = remembered.get(plot.name);
  if (last?.key === key) return last.taken;
  const tried = ground(plot, near, rects, coast, block);
  let taken = [];
  for (const apart of APART) {
    const got = arrange(tried, count, apart);
    if (got.length > taken.length) taken = got;
    if (taken.length >= count) break;
  }
  remembered.set(plot.name, { key, taken });
  return taken;
}

/**
 * Where the `members` (`[{ name, listening }]`) of the room on `plot` stand: a loose crowd near
 * its building, mostly in front and at the sides. One in `OUTSIDE_ONE_IN` of them, rounded up,
 * at most `OUTSIDE_MOST` and no more than the ground has room for, stand out: those listening
 * first, then by name. Returns, for each
 * member in turn, `[x, z]`, or null for one who is inside. The answer does not depend on the
 * order of the members: those outside are gone through in an order of their own and each takes
 * the free place it likes best, so one more or one fewer moves few of the others.
 */
export function standingSpots(plot, members, around = {}) {
  const share = Math.min(Math.ceil(members.length / OUTSIDE_ONE_IN), OUTSIDE_MOST);
  // Twice as many places as ever stand out, however many members there are, so that one who
  // joins or comes out rarely takes another's.
  const free = places(plot, 2 * OUTSIDE_MOST, around).map((p, i) => [i, [plot.x + p.x, plot.z + p.z]]);
  const outside = members.map((m, at) => at)
    .sort((a, b) => !!members[b].listening - !!members[a].listening || (members[a].name < members[b].name ? -1 : 1))
    .slice(0, Math.min(share, free.length))
    .map(at => [scatter(seedOf(members[at].name)), at])
    .sort((a, b) => a[0] - b[0]);
  const out = members.map(() => null);
  for (const [, at] of outside) {
    const liked = seedOf(members[at].name);
    let best = 0, most = -1;
    free.forEach(([i], k) => {
      // The places by the door are taken before any other.
      const liking = scatter(liked ^ Math.imul(i + 1, 0x9e3779b1)) + (i < BY_DOOR);
      if (liking > most) [best, most] = [k, liking];
    });
    out[at] = free.splice(best, 1)[0][1];
  }
  return out;
}

// ── Where those in no room stand ───────────────────────────────────────────

/** How far apart those in no room stand on open ground, how far chance moves one, and the ring
 * round the fountain's basin where they stand once the plaza's edge is road. */
const LOITER = 1, SHIFT = 0.12, ROUND_BASIN = 2.3;
/** How far from the middle open ground begins: clear of the fountain's basin, 34 art units out. */
const BASIN_CLEAR = 34 / TILE + FIGURE / 2;

/**
 * `count` places for agents that are in no room, on the free ground nearest the fountain: off
 * the ways, the lamps, all the ground a room's crowd may use and where the Operator starts, and
 * a figure's width from each other. `around` is the island, as `standingSpots` takes it, and
 * alone decides the places: nothing anyone else does moves them. None is left out: when the
 * land is full they stand past the shore.
 */
export function loiterSpots(count, { plots = [], ways = [], lamps = [], stage = 0, radius = 0 }) {
  if (count <= 0) return [];
  const rects = keptOff(ways, lamps), half = (stage > 1 ? PAVEMENT : REACH) + FIGURE / 2;
  for (const p of plots) rects.push([p.x - half, p.z - half, p.x + half, p.z + half]);
  // Once there are roads, the plaza's edge is the road round the fountain.
  const square = SQUARE / TILE;
  if (stage) rects.push([-square, -square, square, square]);
  const { x: ox, z: oz } = OPERATOR_START, operator = [ox - FIGURE / 2, oz - FIGURE / 2, ox + FIGURE / 2, oz + FIGURE / 2];
  // A figure reaches less than a tile, so one cell holds all that can touch it.
  const cells = cellsOf([...rects, operator], FIGURE);
  const ring = [];
  if (stage) {
    const many = Math.floor((2 * Math.PI * ROUND_BASIN) / (FIGURE + 0.05));
    for (let k = 0; k < many; k++) {
      const a = Math.PI / 2 + (k / many) * Math.PI * 2, x = Math.cos(a) * ROUND_BASIN, z = Math.sin(a) * ROUND_BASIN;
      if (off([operator], x, z)) ring.push([x, z]);
    }
  }
  // Every place no further than `reach` is gathered, so the nearest do not depend on it.
  for (let reach = Math.sqrt(count) + 8; ; reach *= 1.5) {
    const found = [], n = Math.ceil(reach / LOITER), last = reach > (radius + 2) * 1.2;
    for (let i = -n; i <= n; i++) {
      for (let j = -n; j <= n; j++) {
        const at = scatter(Math.imul(i * 8192 + j + 1, 0x9e3779b1));
        const x = i * LOITER + ((at * 16) % 1 - 0.5) * 2 * SHIFT, z = j * LOITER + ((at * 256) % 1 - 0.5) * 2 * SHIFT;
        const out = Math.hypot(x, z);
        if (out > reach || out < BASIN_CLEAR || !off(cells.get(cellKey(cellOf(x), cellOf(z))) ?? [], x, z)) continue;
        found.push({ x, z, out, wet: out > coastAt(Math.atan2(z, x), radius) - SHORE });
      }
    }
    found.sort((a, b) => a.wet - b.wet || a.out - b.out);
    const dry = found.filter(p => !p.wet).length;
    if (ring.length + dry >= count || (last && ring.length + found.length >= count)) {
      return [...ring, ...found.map(p => [p.x, p.z])].slice(0, count);
    }
  }
}

/** Half the width of a hall's doorway, in the middle of the wall at +z. */
const HALL_DOOR = 0.9;

/** What a step to `(x, z)` does in a hall reaching `half` each way: 'walk', 'blocked' by a
 * wall, or 'leave' through the door. */
export function hallStep(x, z, half) {
  const doorway = Math.abs(x) < HALL_DOOR;
  if (doorway && z > half - 0.3) return 'leave';
  if (Math.abs(x) > half - 0.6 || z < 0.6 - half || (z > half - 0.6 && !doorway)) return 'blocked';
  return 'walk';
}

// ── The island's shore ─────────────────────────────────────────────────────

/** The smallest island drawn, so that an empty one still has room for its greenery. */
export const MIN_ISLAND = 10;

/** How far the coast at `angle` lies out, as a share of `radius + 2`. */
const wobble = angle => 1 + 0.05 * Math.sin(angle * 3 + 1) + 0.035 * Math.sin(angle * 5 + 2) + 0.02 * Math.sin(angle * 11);

/** Distance from the centre to the edge of the grass at `angle`, in tiles, for an island that
 * must hold `radius`. */
export function coastAt(angle, radius) {
  return (radius + 2) * wobble(angle);
}

// ── The island's plan ──────────────────────────────────────────────────────
//
// Where each room's building stands and the ways between them, worked out from the rooms' lots
// alone, in art units (`TILE` to a tile). A room's lot is its number in the dashboard: the place
// it takes in its stage's order, so that within a stage a building stays where it is. The island
// grows in stages: stone paths, small dark roads to each door, marked roads round every block,
// and those with four-lane main roads.

/** The fewest rooms of each stage after the first. */
export const STAGES = [7, 15, 25];
/** The stage of an island of `rooms` rooms, 0 to 3. */
export const stageOf = rooms => STAGES.filter(fewest => rooms >= fewest).length;
/** A building's side in tiles: every plot is as large as every other. */
export const PLOT_SIDE = 5;

/** The six lots of the first stage, loose round the fountain, and how wide their paths are. */
const PATH_LOTS = [[172, -118], [-168, 104], [-186, -96], [176, 122], [-34, -226], [-6, 238]];
const PATH = 12;
/** The later stages: the width of a small road and of a main one, how far a building stands
 * back from its street, how far chance moves it along it, and the extra room a block takes. */
const ROADS = [
  null,
  { small: 16, main: 16, back: 36, uneven: 15, extra: 34 },
  { small: 28, main: 28, back: 0, uneven: 0, extra: 0 },
  { small: 28, main: 54, back: 0, uneven: 0, extra: 0 },
];
/** How much further a lot counts for being away from the main road across. */
const OFF_MAIN = 24;
/** Ground kept between the outermost road or footer and the coast. */
const COAST_CLEAR = TILE;

/** A number from -`reach` to `reach` that depends only on `key`. */
const jitter = (key, reach) => (((seedOf('q' + key) >>> 7) % 1000) / 500 - 1) * reach;

const way = (a, b, width, kind) => ({ a, b, width, kind });

/** The corners of the way from the door of the building at path lot `k` to the plaza. */
function pathFrom(k, x, z) {
  const side = Math.sign(x) || 1, door = z + FOOTER;
  if (k === 4) {
    const m = x > 0 ? x - 26 : x + 26;
    return [[x, door], [x, door + 34], [m, door + 34], [m, 4 - SQUARE]];
  }
  if (k === 5) {
    const m = x + FOOTER + 18;
    return [[x, door], [x, door + 14], [m, door + 14], [m, 44], [36, 44]];
  }
  if (z < 0) return [[x, door], [x, door + 30], [side * 104, door + 30], [side * 104, side * 12 - 6], [side * (SQUARE - 6), side * 12 - 6]];
  const m = x - side * (FOOTER + 16);
  return [[x, door], [x, door + 14], [m, door + 14], [m, 48], [side * 30, 48]];
}

/** The first stage, for rooms holding `lots`, which are in ascending order: a room whose lot is
 * past the last path lot borrows the last of those no other room holds, so that the next new
 * room, which takes the lowest free lot, does not take its place. A deletion can still move a
 * borrower: the lot it frees may be the last free one. */
function paths(lots) {
  const free = PATH_LOTS.map((_, k) => k).filter(k => !lots.includes(k));
  const spare = free.slice(free.length - lots.filter(lot => lot >= PATH_LOTS.length).length);
  let next = 0;
  const spots = [], ways = [];
  for (const lot of lots) {
    const k = lot < PATH_LOTS.length ? lot : spare[next++];
    const x = Math.round(PATH_LOTS[k][0] + jitter('x' + k, 20)), z = Math.round(PATH_LOTS[k][1] + jitter('z' + k, 14));
    spots.push([x, z]);
    const corners = pathFrom(k, x, z);
    for (let i = 1; i < corners.length; i++) ways.push(way(corners[i - 1], corners[i], PATH, 'path'));
  }
  return { spots, ways };
}

/** The first `count` places of `stage`, nearest the middle first: rows of single buildings on
 * both sides of the main road across, every other row shifted by half a block. Each place is
 * the side of the island (`s`), the row (`r`), the block along it (`b`) and the middle. */
function nearestPlaces(stage, count) {
  const { small, main, back, uneven, extra } = ROADS[stage];
  const pitch = 2 * FOOTER + small + 2 * KERB + extra, rows = small + 2 * KERB + 2 * FOOTER + back;
  // Row line `k`: 0 is the main road across, the others small streets either side of it.
  const line = k => (k ? Math.sign(k) * (main / 2 + 2 * KERB + 2 * FOOTER + back + small / 2 + (Math.abs(k) - 1) * rows) : 0);
  const front = r => line(r + 1) - (r === -1 ? main : small) / 2 - KERB - FOOTER - back;
  const left = (r, b) => SQUARE + 1 + pitch * b + (r & 1 ? pitch / 2 : 0) + (uneven ? Math.max(0, uneven + jitter(r + ';' + b, uneven)) : 0);
  // Every place no further than `limit` is gathered, so the first ones do not depend on it.
  for (let limit = Math.sqrt(count * pitch * rows) + 2 * pitch; ; limit *= 1.5) {
    const found = [], most = Math.ceil(limit / rows) + 1;
    for (let r = -most; r < most; r++) {
      const z = front(r);
      for (let b = 0; ; b++) {
        const x = left(r, b) + FOOTER;
        if (x > limit) break;
        const cost = Math.hypot(x, z) + (r === -1 || r === 0 ? 0 : OFF_MAIN);
        if (cost <= limit) for (const s of [1, -1]) found.push({ s, r, b, x, z, cost });
      }
    }
    if (found.length >= count) {
      found.sort((a, b) => a.cost - b.cost || a.r - b.r || b.s - a.s);
      return { places: found.slice(0, count), line, left };
    }
  }
}

/** A later stage, for rooms holding `lots`, which are in ascending order. */
function grid(stage, lots) {
  const { small, main, back } = ROADS[stage];
  const { places, line, left } = nearestPlaces(stage, lots.at(-1) + 1);
  const taken = lots.map(lot => places[lot]), ways = [];
  // How far out each street goes, on each side.
  const reach = new Map(), crossed = new Set();
  const far = (k, s, x) => reach.set(`${k},${s}`, Math.max(reach.get(`${k},${s}`) ?? 0, x));
  for (const p of taken) {
    far(p.r + 1, p.s, back ? p.x + 6 : p.x + FOOTER);
    // A building set back from its street has a short road to the middle of its front.
    if (back) ways.push(way([p.s * p.x, line(p.r + 1)], [p.s * p.x, p.z + FOOTER], PATH, 'door'));
  }
  const cross = (s, r, x) => {
    const key = `${s},${r},${Math.round(x)}`;
    if (crossed.has(key)) return;
    crossed.add(key);
    ways.push(way([s * x, line(r)], [s * x, line(r + 1)], small, 'cross'));
    far(r, s, x + small / 2);
    far(r + 1, s, x + small / 2);
  };
  // Once the roads are marked they go round every block.
  if (!back) {
    for (const { s, r, b } of taken) {
      const near = left(r, b) - KERB - small / 2;
      cross(s, r, near + 2 * FOOTER + small + 2 * KERB);
      // Next to the main road up and down, that road is the block's side.
      if (near > main / 2 + small + 12 && (b || r & 1)) cross(s, r, near);
    }
  }
  // How far the two main roads go from the plaza, each way.
  const arms = new Map();
  const arm = (x, z, length) => arms.set(`${x},${z}`, Math.max(arms.get(`${x},${z}`) ?? 0, length));
  for (const [key, x] of reach) {
    const [k, s] = key.split(',').map(Number);
    if (!k) { arm(s, 0, x); continue; }
    ways.push(way([0, line(k)], [s * x, line(k)], small, 'street'));
    arm(0, Math.sign(k), Math.abs(line(k)) + small / 2);
  }
  for (const [key, length] of arms) {
    const [x, z] = key.split(',').map(Number);
    ways.push(way([0, 0], [x * length, z * length], main, 'main'));
  }
  return { spots: taken.map(p => [p.s * p.x, p.z]), ways };
}

/** How far apart the lamps stand along a marked road, and how far along it the first is. */
const LAMP_EVERY = 104, FIRST_LAMP = 100;

/** Lamps on the pavements of `ways`, on one side then the other, never on another way. */
function lampsBy(ways) {
  const lamps = [];
  const on = (w, x, z) => {
    const [dx, dz, length] = along(w);
    const u = (x - w.a[0]) * dx + (z - w.a[1]) * dz, v = (x - w.a[0]) * -dz + (z - w.a[1]) * dx;
    return Math.abs(v) < w.width / 2 + 3 && u > -4 && u < length + 4;
  };
  for (const w of ways) {
    const [dx, dz, length] = along(w);
    for (let s = FIRST_LAMP, k = 0; s < length - 10; s += LAMP_EVERY, k++) {
      const side = (k % 2 ? 1 : -1) * (w.width / 2 + KERB / 2);
      const x = w.a[0] + dx * s - dz * side, z = w.a[1] + dz * s + dx * side;
      if (!ways.some(other => other !== w && on(other, x, z))) lamps.push([x, z]);
    }
  }
  return lamps;
}

/** The smallest radius, in tiles, whose coast clears every footer, way and the plaza. */
function shoreFor(spots, ways) {
  let radius = MIN_ISLAND;
  const hold = (x, z) => {
    radius = Math.max(radius, Math.ceil((Math.hypot(x, z) + COAST_CLEAR) / TILE / wobble(Math.atan2(z, x)) - 2));
  };
  const square = (x, z, half) => {
    for (const [a, b] of [[-1, -1], [1, -1], [-1, 1], [1, 1]]) hold(x + a * half, z + b * half);
  };
  square(0, 0, SQUARE);
  for (const [x, z] of spots) square(x, z, FOOTER);
  // Along the whole of each way: the coast is not a circle.
  for (const { a, b, width } of ways) {
    const steps = Math.ceil(Math.hypot(b[0] - a[0], b[1] - a[1]) / (2 * TILE)) || 1;
    for (let i = 0; i <= steps; i++) square(a[0] + ((b[0] - a[0]) * i) / steps, a[1] + ((b[1] - a[1]) * i) / steps, width / 2 + KERB);
  }
  return radius;
}

/**
 * The island of `rooms` (`[{ name, lot }]`): `{ stage, plots, ways, lamps, radius }`. `plots` maps a
 * lowercase name to `{ name, x, z, side }` in tiles; `ways` are straight stretches
 * `{ a: [x, z], b: [x, z], width, kind }` in art units, along x or z, `kind` one of 'path',
 * 'door', 'cross', 'street' and 'main'; `lamps` are `[x, z]` in art units; `radius` is in tiles. The order of `rooms` does not
 * matter. A room with no lot, or with a lot that a room before it by name has, comes after the rest.
 */
export function planIsland(rooms) {
  const known = r => Number.isInteger(r.lot) && r.lot >= 0;
  const lower = r => String(r.name).toLowerCase();
  const sorted = [...rooms].sort((a, b) => known(b) - known(a) || (known(a) && a.lot - b.lot) || (lower(a) < lower(b) ? -1 : 1));
  const lots = [];
  let highest = -1;
  let after = sorted.reduce((most, r) => (known(r) ? Math.max(most, r.lot + 1) : most), 0);
  for (const r of sorted) lots.push(known(r) && r.lot > highest ? (highest = r.lot) : after++);
  const order = sorted.map((r, i) => i).sort((a, b) => lots[a] - lots[b]);
  const stage = stageOf(rooms.length), held = order.map(i => lots[i]);
  const { spots, ways } = !rooms.length ? { spots: [], ways: [] } : stage ? grid(stage, held) : paths(held);
  const plots = new Map(order.map((i, at) => {
    const [x, z] = spots[at];
    return [lower(sorted[i]), { name: sorted[i].name, x: x / TILE, z: z / TILE, side: PLOT_SIDE }];
  }));
  return { stage, plots, ways, lamps: stage > 1 ? lampsBy(ways) : [], radius: shoreFor(spots, ways) };
}
