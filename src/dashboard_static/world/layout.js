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

/** Whether a figure at `(x, z)` keeps off every one of `rects`. */
const off = (rects, x, z) => rects.every(([x0, z0, x1, z1]) => x <= x0 - FIGURE / 2 || x >= x1 + FIGURE / 2 || z <= z0 - FIGURE / 2 || z >= z1 + FIGURE / 2);

// ── What stands outside ────────────────────────────────────────────────────
//
// An agent in a room is inside its building and is not drawn on the island. Only those in no
// room are out of doors, with the Operator.

/** How wide a robot's figure is, in tiles. */
export const FIGURE = 0.73;
/** Where the Operator starts, south of the fountain. */
export const OPERATOR_START = { x: 0, z: PLAZA * 0.4 };
/** How far in from the coast the beach keeps to itself. */
const SHORE = 0.8;
/** How far from the middle of its footer the small tree at each corner of a public room's
 * stands, both ways, in art units. */
export const SAPLING = 41;
/** Half a lamp's cap, in tiles. */
const LAMP = 2.6 / TILE;

/** A number with every bit of `h` spread over it, as 0..1. */
export function scatter(h) {
  h = Math.imul(h ^ (h >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return ((h ^ (h >>> 16)) >>> 0) / 2 ** 32;
}

// ── Where those in no room may be ──────────────────────────────────────────

/** Where one stands on the pavement round the fountain, and how far out on it, clear of the
 * cars that pass, in tiles. */
export const ROUND_BASIN = 2.3;
const RING_OUT = 2.32;
/** How far from the middle open ground begins: clear of the fountain's basin, 34 art units out. */
const BASIN_CLEAR = 34 / TILE + FIGURE / 2;
/** The way to the camera of the first view, along the ground; how far a building hides the
 * ground behind it for each tile of its height; and half the width it hides. */
const TO_EYE = [Math.sin(0.6), Math.cos(0.6)], SHADOW = 1 / Math.tan(0.85), HIDES = 2;

/**
 * Whether a figure may be at `(x, z)` on the island `around` (as `planIsland` gives it, with
 * `plots` a list) with `solid` (`[x, z, radius]` in tiles: trees, bushes and ponds): on land,
 * clear of the basin, the footers, the lamps and `solid`. Stone paths may be walked on. Once
 * there are cars it may not stay on a road, and round the fountain only the plaza's pavement is
 * left. The returned function has three more: `ring` says whether a place is on the plaza,
 * `road` whether one may cross it though not stay, and `hidden` whether a building (one with a
 * `height`) hides it from the first view.
 */
export function walkable({ plots = [], ways = [], lamps = [], stage = 0, radius = 0 }, solid = []) {
  const closed = keptOff([], lamps), half = FOOTER / TILE;
  for (const p of plots) {
    const width = (p.halfWidth ?? FOOTER) / TILE;
    closed.push([p.x - width, p.z - half, p.x + width, p.z + half]);
  }
  for (const [x, z, r] of solid) closed.push([x - r, z - r, x + r, z + r]);
  // A car overhangs the edge of a narrow road: the road takes half a kerb more on each side.
  const roads = keptOff(stage ? ways.map(w => ({ ...w, width: w.width + KERB })) : [], []);
  const shut = cellsOf(closed, FIGURE / 2), tar = cellsOf(roads, FIGURE / 2), square = SQUARE / TILE;
  const clear = (cells, x, z) => off(cells.get(cellKey(cellOf(x), cellOf(z))) ?? [], x, z);
  const ring = (x, z) => stage > 0 && Math.abs(x) < square && Math.abs(z) < square;
  const land = (x, z) => Math.hypot(x, z) < coastAt(Math.atan2(z, x), radius) - SHORE;
  const free = (x, z) => {
    const out = Math.hypot(x, z);
    if (out < BASIN_CLEAR) return false;
    if (ring(x, z)) return out <= RING_OUT;
    return land(x, z) && clear(shut, x, z) && clear(tar, x, z);
  };
  free.ring = ring;
  // What the ground is made of, for a graph of it: the shut and the road rectangles, each as
  // far round as half a figure, and the land.
  free.shut = closed;
  free.tar = roads;
  free.land = land;
  free.road = (x, z) => Math.hypot(x, z) >= BASIN_CLEAR && (ring(x, z) || (land(x, z) && clear(shut, x, z) && !clear(tar, x, z)));
  free.hidden = (x, z) => plots.some(p => {
    const dx = p.x - x, dz = p.z - z, toward = dx * TO_EYE[0] + dz * TO_EYE[1];
    return toward > 0 && toward < (p.height ?? 0) * SHADOW + 1 && Math.abs(dx * TO_EYE[1] - dz * TO_EYE[0]) < HIDES;
  });
  return free;
}

/** Half the width of a hall's doorway, in the middle of the wall at +z. */
const HALL_DOOR = 0.9;

/** What a step to `(x, z)` does in a hall reaching `half` each way: 'walk', 'blocked' by a
 * wall, or 'leave' through the door. */
export function hallStep(x, z, half, stands = 0) {
  const doorway = Math.abs(x) < HALL_DOOR;
  if (doorway && z > half - 0.3) return 'leave';
  const edge = half - 0.6 - stands;
  if (Math.abs(x) > edge || z < -edge || (z > edge && !doorway)) return 'blocked';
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

// The league takes the north-west path lot, or the first block west of the plaza
// on the north side of Main; the mansion mirrors it on the north-east side. Both
// extend their wider frontages into the unused setback.
const LEAGUE_PATH = 2, LEAGUE_WIDTH = 78;
const MANSION_PATH = 0, MANSION_WIDTH = 78;

/** How far up its own building a name tag's foot stands, as a share of the building's top. */
export const LABEL_RISE = 0.75;

/**
 * Where the name tag of `plot` (`{ x, z, height }` in tiles, as the World lays it out) is pinned:
 * `[x, y, z]` in tiles, over the middle of its own plot, three quarters of the way up its
 * building. The tag hangs up from there, so its foot rests on that building's roof. Pinned
 * above the top instead, it would float on screen over whatever stands behind, the Chiefs-Mansion's
 * over the room north of it: the top of the mansion and of the stadium is a flagpole or a light
 * mast far above the roof, and the same holds for a spire or chimney.
 */
export function labelAnchor(plot) {
  return [plot.x, (plot.height ?? 0) * LABEL_RISE, plot.z];
}

/** Only a system designation from the daemon can award the stadium. */
export const isStadium = room => room.system === 'leaders-league';

/** Only a system designation from the daemon can award the Chiefs-Mansion. */
export const isMansion = room => room.system === 'chiefs-mansion';

/** The first stage, for rooms holding `lots`, which are in ascending order: a room whose lot is
 * past the last path lot borrows the last of those no other room holds, so that the next new
 * room, which takes the lowest free lot, does not take its place. A deletion can still move a
 * borrower: the lot it frees may be the last free one. */
function paths(lots, stadium, mansion) {
  const reserved = [...(mansion ? [MANSION_PATH] : []), ...(stadium ? [LEAGUE_PATH] : [])].sort((a, b) => a - b);
  if (reserved.length) {
    lots = lots.map(k => {
      for (const r of reserved) if (k >= r) k++;
      return k;
    });
    if (stadium) lots.push(LEAGUE_PATH);
    if (mansion) lots.push(MANSION_PATH);
  }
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

/** Take the first block north of Main on side `s` (-1 west, 1 east) out of `places`, for a wide
 * system building. When it is not among them, no other place is taken (splicing at index -1
 * would drop the last one): the block is made where it stands, its front at `z`. */
export function takeReservedBlock(places, s, z) {
  const index = places.findIndex(p => p.s === s && p.r === -1 && p.b === 0);
  if (index >= 0) return places.splice(index, 1)[0];
  return { s, r: -1, b: 0, x: 0, z, cost: 0 };
}

/** A later stage, for rooms holding `lots`, which are in ascending order. */
function grid(stage, lots, stadium, mansion) {
  const { small, main, back } = ROADS[stage];
  const { places, line, left } = nearestPlaces(stage, (lots.at(-1) ?? -1) + 1 + Number(stadium) + Number(mansion));
  // Where the front of a block in the first row north of Main stands (nearestPlaces' front(-1)).
  const northFront = line(0) - main / 2 - KERB - FOOTER - back;
  const reserved = [];
  if (stadium) reserved.push({ ...takeReservedBlock(places, -1, northFront), x: 144, wide: true });
  if (mansion) reserved.push({ ...takeReservedBlock(places, 1, northFront), x: 144, wide: true });
  if (reserved.length) {
    lots = [...lots];
    for (const block of reserved) {
      places.push(block);
      lots.push(places.length - 1);
    }
  }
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
    for (const { s, r, b, wide } of taken) {
      const near = left(r, b) - KERB - small / 2;
      cross(s, r, near + 2 * FOOTER + small + 2 * KERB);
      // Next to the main road up and down, that road is the block's side.
      if (!wide && near > main / 2 + small + 12 && (b || r & 1)) cross(s, r, near);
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
  for (const [x, z, width = FOOTER] of spots) {
    for (const dx of [-width, width]) for (const dz of [-FOOTER, FOOTER]) hold(x + dx, z + dz);
  }
  // Along the whole of each way: the coast is not a circle.
  for (const { a, b, width } of ways) {
    const steps = Math.ceil(Math.hypot(b[0] - a[0], b[1] - a[1]) / (2 * TILE)) || 1;
    for (let i = 0; i <= steps; i++) square(a[0] + ((b[0] - a[0]) * i) / steps, a[1] + ((b[1] - a[1]) * i) / steps, width / 2 + KERB);
  }
  return radius;
}

/**
 * The island of `rooms` (`[{ name, lot }]`): `{ stage, plots, ways, lamps, radius }`. `plots` maps a
 * lowercase name to `{ name, x, z, side }` in tiles (a wider footer has `halfWidth` in art units); `ways` are straight stretches
 * `{ a: [x, z], b: [x, z], width, kind }` in art units, along x or z, `kind` one of 'path',
 * 'door', 'cross', 'street' and 'main'; `lamps` are `[x, z]` in art units; `radius` is in tiles. The order of `rooms` does not
 * matter. A room with no lot, or with a lot that a room before it by name has, comes after the rest.
 */
export function planIsland(rooms) {
  const known = r => Number.isInteger(r.lot) && r.lot >= 0;
  const lower = r => String(r.name).toLowerCase();
  const league = rooms.find(isStadium);
  const mansion = rooms.find(isMansion);
  const sorted = rooms.filter(r => r !== league && r !== mansion).sort((a, b) => known(b) - known(a) || (known(a) && a.lot - b.lot) || (lower(a) < lower(b) ? -1 : 1));
  const lots = [];
  let highest = -1;
  let after = sorted.reduce((most, r) => (known(r) ? Math.max(most, r.lot + 1) : most), 0);
  for (const r of sorted) lots.push(known(r) && r.lot > highest ? (highest = r.lot) : after++);
  const order = sorted.map((r, i) => i).sort((a, b) => lots[a] - lots[b]);
  const stage = stageOf(rooms.length), held = order.map(i => lots[i]);
  const { spots, ways } = !rooms.length ? { spots: [], ways: [] } : stage ? grid(stage, held, !!league, !!mansion) : paths(held, !!league, !!mansion);
  const plots = new Map(order.map((i, at) => {
    const [x, z] = spots[at];
    return [lower(sorted[i]), { name: sorted[i].name, x: x / TILE, z: z / TILE, side: PLOT_SIDE }];
  }));
  const specials = [
    ...(league ? [[league, LEAGUE_WIDTH]] : []),
    ...(mansion ? [[mansion, MANSION_WIDTH]] : []),
  ];
  specials.forEach(([room, width], idx) => {
    const spot = spots[order.length + idx];
    spot.push(width);
    plots.set(lower(room), { name: room.name, x: spot[0] / TILE, z: spot[1] / TILE, side: PLOT_SIDE, halfWidth: width });
  });
  return { stage, plots, ways, lamps: stage > 1 ? lampsBy(ways) : [], radius: shoreFor(spots, ways) };
}
