// Where everything stands on the island. Pure: no DOM, no WebGL, so tests/world_layout.mjs
// can run it under node.
//
// One world unit is one floor tile. A room is a square building of `side` tiles, its centre on
// a whole tile; a gap of at least GAP tiles keeps a path between any two buildings. Rooms are
// placed in name order, each starting at an angle taken from a hash of its name and walking a
// spiral outward until its square is free, so a room keeps its plot when others come and go
// (only the rooms that collided with a newcomer can move) and the same rooms always give the
// same island.

import { TILE } from './geo.js';

/** Tiles kept free between two buildings, for the paths. */
export const GAP = 2;
/** Radius of the plaza in the middle, where the Operator stands and the town crier rings. */
export const PLAZA = 5;
const GOLDEN = Math.PI * (3 - Math.sqrt(5));

/** FNV-1a 32 of a string's UTF-16 units, lowercased: a stable seed per room name. */
export function seedOf(name) {
  let h = 0x811c9dc5;
  const s = String(name).toLowerCase();
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193) >>> 0;
  return h;
}

/** Side in tiles of a room's building: grows in steps with the member count, so a join rarely moves it. */
export function sideFor(members) {
  const n = Math.max(0, members | 0);
  if (n <= 2) return 3;
  if (n <= 5) return 4;
  if (n <= 10) return 5;
  if (n <= 20) return 6;
  if (n <= 50) return 7;
  return 8;
}

/**
 * Lay out `rooms` (`[{ name, members }]`, members a count). Returns
 * `{ plots: Map<lowercase name, {name, x, z, side}>, radius }`, `radius` being the distance
 * from the centre that the island must reach to hold every building.
 */
export function layoutRooms(rooms) {
  const sorted = [...rooms].sort((a, b) => {
    const x = String(a.name).toLowerCase(), y = String(b.name).toLowerCase();
    return x < y ? -1 : x > y ? 1 : 0;
  });
  const placed = [];
  // A coarse grid of the placed squares keeps the overlap test short with hundreds of rooms.
  const CELL = 12, grid = new Map();
  const cellKey = (cx, cz) => cx * 100003 + cz;
  const clear = (x, z, side) => {
    const cx = Math.floor(x / CELL), cz = Math.floor(z / CELL);
    for (let i = -1; i <= 1; i++) {
      for (let j = -1; j <= 1; j++) {
        const list = grid.get(cellKey(cx + i, cz + j));
        if (!list) continue;
        for (let n = 0; n < list.length; n++) {
          const q = list[n], reach = (side + q.side) / 2 + GAP;
          if (Math.abs(x - q.x) < reach && Math.abs(z - q.z) < reach) return false;
        }
      }
    }
    return true;
  };
  const plots = new Map();
  let radius = PLAZA + 4;
  for (const room of sorted) {
    const side = sideFor(room.members);
    const start = (seedOf(room.name) / 2 ** 32) * Math.PI * 2;
    let plot = null;
    for (let k = 0; k < 200000 && !plot; k++) {
      // r grows with the square root of the step: the spiral covers the disc evenly.
      const r = PLAZA + side / 2 + GAP + Math.sqrt(k) * 2.2;
      const a = start + k * GOLDEN;
      const x = Math.round(Math.cos(a) * r), z = Math.round(Math.sin(a) * r);
      // Keep the plaza clear.
      const reach = PLAZA + side / 2;
      if (Math.abs(x) < reach && Math.abs(z) < reach) continue;
      if (clear(x, z, side)) plot = { name: room.name, x, z, side };
    }
    if (!plot) continue;
    placed.push(plot);
    const key = cellKey(Math.floor(plot.x / CELL), Math.floor(plot.z / CELL));
    if (!grid.has(key)) grid.set(key, []);
    grid.get(key).push(plot);
    plots.set(String(room.name).toLowerCase(), plot);
    radius = Math.max(radius, Math.hypot(plot.x, plot.z) + plot.side * 0.75 + 3);
  }
  return { plots, radius: Math.ceil(radius) };
}

// ── Where the members of a room stand ──────────────────────────────────────

/** How wide a robot's figure is, in tiles. */
export const FIGURE = 0.73;
/** Half the width of the way to a building's front door, which stays clear. */
export const DOOR_WAY = 0.9;
/** How far from its building's middle a robot may stand, and the most that stand outside one. */
export const REACH = 6, OUTSIDE = 25;
/** The room between robots: a loose crowd's, then closer where that does not fit them all. */
const APART = [1.15, 0.95, FIGURE];
/** The first to stand outside stand in front, by the door. */
const BY_DOOR = 4;
/** How far out from the middle of the island the plaza keeps to itself, and how far in from the
 * coast the beach does. */
const PLAZA_CLEAR = PLAZA + 0.6, SHORE = 0.8;
/** Spacing of the ground tried; how far chance moves a place up or down the order; and how far
 * it stirs the order a full crowd is packed in. */
const TRIED = 0.15, UNEVEN = 1.4, STIR = 0.1;
/** The nearest the coast comes, as a share of `radius + 2` (see `coastAt`). */
const COAST_LEAST = 0.895;
/** A town block in art units (`TILE` to a tile): the small tree at each of its corners stands
 * `SAPLING` from the middle both ways, and cars `CAR_WIDE` across drive round it `CAR_LANE` out. */
export const SAPLING = 41, CAR_LANE = 56, CAR_WIDE = 10;
/** In a town: how far out a robot stands on its own block's pavement without reaching into the
 * cars' way, or inside its fence, where a figure overlaps the rail by about a quarter; how far
 * out walls go (lower trim beyond them is stepped on); the trunk of a corner tree; and the
 * spacing of the ground tried, finer as there is less. */
const PAVEMENT = (CAR_LANE - CAR_WIDE / 2) / TILE - FIGURE / 2, YARD = 40 / TILE;
const WALLS = 2, TRUNK = 0.1, TRIED_TOWN = 0.06;

/** A number with every bit of `h` spread over it, as 0..1. */
function scatter(h) {
  h = Math.imul(h ^ (h >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return ((h ^ (h >>> 16)) >>> 0) / 2 ** 32;
}

/**
 * The ground round `plot` a robot may stand on, as places `{ x, z }` from its middle, the nearer
 * the building the earlier, give or take chance: clear of its walls and the way to its door.
 * On the island it is nearer to the plot than to any of the plots `near` it by a figure's width
 * (so two rooms' crowds never meet), off the plaza and, on an island of `radius`, off the beach.
 * In a `town` it is on the plot's own block, out of the street: on the pavement clear of the
 * corner trees, or inside the fence of a room that has one.
 */
function ground(plot, near, radius, town) {
  const half = plot.side / 2, any = { x0: -half, x1: half, z0: -half, z1: half };
  const fenced = plot.private || plot.secure;
  let { x0, x1, z0, z1 } = (town ? plot.walls : plot.ground) ?? any;
  if (town) [x0, x1, z0, z1] = [Math.max(x0, -WALLS), Math.min(x1, WALLS), Math.max(z0, -WALLS), Math.min(z1, WALLS)];
  const reach = !town ? REACH : fenced ? YARD : PAVEMENT;
  const steps = Math.ceil((2 * reach) / (town ? TRIED_TOWN : TRIED)), step = (2 * reach) / steps;
  const seed = seedOf(plot.name), tried = [];
  const theirs = near.map(q => [q.x - plot.x, q.z - plot.z]);
  const tree = SAPLING / TILE, clear = FIGURE / 2 + TRUNK;
  for (let i = 0; i <= steps; i++) {
    for (let j = 0; j <= steps; j++) {
      const x = i * step - reach, z = j * step - reach;
      if (z > 0 && Math.abs(x) < DOOR_WAY) continue;
      const dx = Math.max(x0 - x, x - x1, 0), dz = Math.max(z0 - z, z - z1, 0), gap = Math.sqrt(dx * dx + dz * dz);
      if (gap < FIGURE / 2) continue;
      if (town) {
        if (!plot.private && Math.hypot(Math.abs(x) - tree, Math.abs(z) - tree) < clear) continue;
      } else {
        // Nearer its own middle than a neighbour's, by a figure's width.
        const own = Math.sqrt(x * x + z * z) + FIGURE;
        if (theirs.some(([qx, qz]) => (x - qx) * (x - qx) + (z - qz) * (z - qz) < own * own)) continue;
        const wx = plot.x + x, wz = plot.z + z, out = Math.sqrt(wx * wx + wz * wz);
        if (out < PLAZA_CLEAR || (radius && out > coastAt(Math.atan2(wz, wx), radius) - SHORE)) continue;
      }
      const chance = scatter(seed ^ Math.imul(i * 4096 + j + 1, 0x9e3779b1));
      tried.push({
        x, z, behind: z < z0, door: z > z1 && Math.abs(x) < Math.max(x1, -x0) + 0.6,
        rank: gap + chance * UNEVEN, sweep: z + chance * STIR,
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
 * fence), as offsets from its middle, on an island holding `plots` out to `radius`; from
 * `CITY_ROOMS` plots on it is a town. When a loose crowd does not fit, the whole room closes
 * ranks, to as near as figures stay apart; past what fits then, there are no more places.
 */
function places(plot, count, { plots = [], radius = 0 }) {
  const town = plots.length >= CITY_ROOMS;
  const near = town ? [] : plots.filter(q => (q.x !== plot.x || q.z !== plot.z) && Math.abs(q.x - plot.x) <= 2 * REACH + 1 && Math.abs(q.z - plot.z) <= 2 * REACH + 1);
  // The island's size matters only where the coast could come within reach of this plot.
  const farthest = Math.hypot(Math.abs(plot.x) + REACH, Math.abs(plot.z) + REACH);
  const coast = !town && farthest > (radius + 2) * COAST_LEAST - SHORE ? radius : 0;
  const g = plot.ground, w = plot.walls;
  const key = [plot.x, plot.z, plot.side, count, coast, town, !!plot.private, !!plot.secure,
    g?.x0, g?.x1, g?.z0, g?.z1, w?.x0, w?.x1, w?.z0, w?.z1, ...near.flatMap(q => [q.x, q.z])].join();
  const last = remembered.get(plot.name);
  if (last?.key === key) return last.taken;
  const tried = ground(plot, near, coast, town);
  let taken = [];
  for (const apart of APART) {
    const got = arrange(tried, count, apart);
    if (got.length > taken.length) taken = got;
    if (taken.length >= count) break;
  }
  if (taken.length < count) {
    // Packed row on row from the back, which fits the most; the front and sides go first.
    const close = fill([], [...tried].sort((a, b) => a.sweep - b.sweep || a.x - b.x), Infinity, FIGURE);
    close.sort((a, b) => a.behind - b.behind || a.rank - b.rank);
    if (close.length > taken.length) taken = close.slice(0, count);
  }
  remembered.set(plot.name, { key, taken });
  return taken;
}

/**
 * Where the `members` (`[{ name, listening }]`) of the room on `plot` stand: a loose crowd near
 * its building, mostly in front and at the sides. At most `OUTSIDE` of them, and no more than
 * the ground has room for, stand out: those listening first, then by name. Returns, for each
 * member in turn, `[x, z]`, or null for one who is inside. The answer does not depend on the
 * order of the members: those outside are gone through in an order of their own and each takes
 * the free place it likes best, so one more or one fewer moves few of the others.
 */
export function standingSpots(plot, members, around = {}) {
  const free = places(plot, Math.min(members.length, OUTSIDE), around).map((p, i) => [i, [plot.x + p.x, plot.z + p.z]]);
  const outside = members.map((m, at) => at)
    .sort((a, b) => !!members[b].listening - !!members[a].listening || (members[a].name < members[b].name ? -1 : 1))
    .slice(0, free.length)
    .map(at => [scatter(seedOf(members[at].name)), at])
    .sort((a, b) => a[0] - b[0]);
  const out = members.map(() => null);
  for (const [, at] of outside) {
    const liked = seedOf(members[at].name);
    let best = 0, most = -1;
    free.forEach(([i], k) => {
      const liking = scatter(liked ^ Math.imul(i + 1, 0x9e3779b1));
      if (liking > most) [best, most] = [k, liking];
    });
    out[at] = free.splice(best, 1)[0][1];
  }
  return out;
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
/** From this many rooms the island is a town: paved between plots, with avenues from the plaza. */
export const CITY_ROOMS = 16;

/** Distance from the centre to the edge of the grass at `angle`, in tiles, for an island that
 * must hold `radius`. */
export function coastAt(angle, radius) {
  return (radius + 2) * (1 + 0.05 * Math.sin(angle * 3 + 1) + 0.035 * Math.sin(angle * 5 + 2) + 0.02 * Math.sin(angle * 11));
}
