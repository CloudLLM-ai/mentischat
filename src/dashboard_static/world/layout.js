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

/** Half the side of the footer every building stands on, the width of the pavement beside a
 * road, and half the side of the plaza. */
export const FOOTER = 47, KERB = 7, SQUARE = 62;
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
 * past the last path lot takes the last of those no other room holds, so that the next new
 * room, which takes the lowest free lot, moves no one. */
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
function order_(stage, count) {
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
  const { places, line, left } = order_(stage, lots.at(-1) + 1);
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
 * The island of `rooms` (`[{ name, lot }]`): `{ stage, plots, ways, radius }`. `plots` maps a
 * lowercase name to `{ name, x, z, side }` in tiles; `ways` are straight stretches
 * `{ a: [x, z], b: [x, z], width, kind }` in art units, along x or z, `kind` one of 'path',
 * 'door', 'cross', 'street' and 'main'; `radius` is in tiles. The order of `rooms` does not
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
  return { stage, plots, ways, radius: shoreFor(spots, ways) };
}
