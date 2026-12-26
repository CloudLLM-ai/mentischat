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
