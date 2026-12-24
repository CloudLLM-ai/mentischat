// Where everything stands on the island. Pure: no DOM, no WebGL, so tests/world_layout.mjs
// can run it under node.
//
// One world unit is one floor tile. A room is a square building of `side` tiles, its centre on
// a whole tile; a gap of at least GAP tiles keeps a path between any two buildings. Rooms are
// placed in name order, each starting at an angle taken from a hash of its name and walking a
// spiral outward until its square is free, so a room keeps its plot when others come and go
// (only the rooms that collided with a newcomer can move) and the same rooms always give the
// same island.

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

function overlaps(a, b) {
  const reach = (a.side + b.side) / 2 + GAP;
  return Math.abs(a.x - b.x) < reach && Math.abs(a.z - b.z) < reach;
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
  const near = p => {
    const out = [], cx = Math.floor(p.x / CELL), cz = Math.floor(p.z / CELL);
    for (let i = -1; i <= 1; i++) for (let j = -1; j <= 1; j++) {
      const list = grid.get(cellKey(cx + i, cz + j));
      if (list) out.push(...list);
    }
    return out;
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
      const p = { name: room.name, x: Math.round(Math.cos(a) * r), z: Math.round(Math.sin(a) * r), side };
      // Keep the plaza clear.
      const reach = PLAZA + side / 2;
      if (Math.abs(p.x) < reach && Math.abs(p.z) < reach) continue;
      if (!near(p).some(q => overlaps(p, q))) plot = p;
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

/**
 * Where the `count` agents of a building stand: on the ring of tiles around it, half a tile
 * out, evenly spread; more than the ring holds stand in a second ring further out.
 * Returns `[[x, z], ...]`.
 */
export function standingSpots(plot, count) {
  const out = [];
  let ring = 0, placed = 0;
  while (placed < count) {
    const half = plot.side / 2 + 0.9 + ring * 0.9;
    const perimeter = half * 8;
    const fits = Math.max(4, Math.floor(perimeter / 0.9));
    const here = Math.min(fits, count - placed);
    for (let i = 0; i < here; i++) {
      // Walk the square's edge: t in 0..4, one unit per side, starting at the front (south) door.
      const t = (((i + 0.5) / here) * 4 + 0.5) % 4;
      const side = Math.floor(t), f = t - side, u = -half + f * 2 * half;
      const [dx, dz] = side === 0 ? [u, half] : side === 1 ? [half, -u] : side === 2 ? [-u, -half] : [-half, u];
      out.push([plot.x + dx, plot.z + dz]);
    }
    placed += here;
    ring++;
  }
  return out;
}

/** Seats around the round table of a room's hall: `count` evenly spaced, the first at the front. */
export function seats(count, radius = 3.2) {
  const out = [];
  for (let i = 0; i < count; i++) {
    const a = Math.PI / 2 + (i / Math.max(1, count)) * Math.PI * 2;
    out.push([Math.cos(a) * radius, Math.sin(a) * radius, a]);
  }
  return out;
}

/** Radius of the table for `count` members: everyone gets about 1.4 tiles of the ring they sit on. */
export function tableRadius(count) {
  return Math.max(1.4, Math.min(14, (count * 1.4) / (Math.PI * 2) - 0.2));
}
