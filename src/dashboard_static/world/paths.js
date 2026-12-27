// The paths of the World's island: from the plaza to every front door, in art units (geo.js).
// Pure: no DOM, no WebGL, so tests/world_paths.mjs can run it under node.
//
// The ways are one shortest-path tree from the plaza over a square grid, so ways that run
// together share a path. A way never enters a building's core; the ground round a core is
// crossed only where there is no other way, which keeps it between buildings that stand close.
import { KIND, glow } from './geo.js';

/** The side of a cell of the grid the ways are found on. */
const GRID = 10;
/** Half the square round a room that no way enters. The closest rooms stand 90 apart, so a
 * corridor wider than a cell is left between any two. */
export const CORE = 38;
/** A step in the ground round a core costs this many times a step in the open. */
const NEAR_COST = 4;
/** Where a room's front door is, south of its middle, and where the way turns to run to it. */
const DOOR = 14, GATE = 50;
/** In a town a way ends this far to one side of the room, on the paving of its block, which
 * reaches BLOCK from the middle. */
const SIDE_END = 40, BLOCK = 64;
/** In a town no lamp stands this near the middle of a room: on the block's pavement, where its
 * members gather, or on its kerb. */
const PAVEMENT_CLEAR = 50;
/** Cells settled between two yields. */
const SLICE = 1500;
/** The side of a paving square. */
const PAVE = 5;
const SIDES = [[0, 1], [0, -1], [1, 0], [-1, 0]];
const STONES = [0xe6e4dc, 0xf4f1e6, 0xd8d6d0, 0xeeeae0], STREET = [0x4a5578, 0x4a5578, 0x465174];
const EDGE = 0x7f88ac, POST = 0x3a4468;

/** A number that depends on a pair of small integers, for a stone's shade. */
const mix = (i, j) => (Math.imul(i, 73856093) ^ Math.imul(j, 19349663)) >>> 0;

/**
 * The way of each of `rooms` (`[{ x, z }]`) as points `[x, z]` from where it ends at the room to
 * the plaza in the middle. On the island it runs straight from the front door; in a town it
 * starts at the side of the room's block that is nearest the plaza. Yields between slices.
 */
export function* ways(rooms, town) {
  if (!rooms.length) return [];
  const margin = town ? BLOCK : GATE;
  const far = rooms.reduce((most, r) => Math.max(most, Math.abs(r.x), Math.abs(r.z)), 0) + margin + 4 * GRID;
  const half = Math.ceil(far / GRID), wide = 2 * half + 1;
  const cellAt = (x, z) => (Math.round(z / GRID) + half) * wide + Math.round(x / GRID) + half;
  // The cell a way ends at, `away` from a room along (a, b): rounded toward the room, so that it
  // is never inside the next one's core, and `away` is a cell or more past this one's.
  const toward = (middle, way, away) => (way > 0 ? Math.floor((middle + away) / GRID) : way < 0 ? Math.ceil((middle - away) / GRID) : Math.round(middle / GRID)) * GRID;
  const endAt = (room, a, b, away) => cellAt(toward(room.x, a, away), toward(room.z, b, away));
  // 0 open, 1 round a core, 2 a core.
  const taken = new Uint8Array(wide * wide);
  const mark = (room, reach, value) => {
    const x0 = Math.ceil((room.x - reach) / GRID) + half, x1 = Math.floor((room.x + reach) / GRID) + half;
    const z0 = Math.ceil((room.z - reach) / GRID) + half, z1 = Math.floor((room.z + reach) / GRID) + half;
    for (let z = z0; z <= z1; z++) for (let x = x0; x <= x1; x++) if (taken[z * wide + x] < value) taken[z * wide + x] = value;
  };
  for (const room of rooms) {
    mark(room, town ? BLOCK : GATE, 1);
    mark(room, CORE, 2);
  }

  // Dijkstra with a bucket per cost: steps cost 10 straight and 14 across, times NEAR_COST.
  const cost = new Int32Array(wide * wide).fill(0x7fffffff), from = new Int32Array(wide * wide).fill(-1);
  const buckets = [[cellAt(0, 0)]];
  cost[cellAt(0, 0)] = 0;
  let settled = 0;
  for (let d = 0; d < buckets.length; d++) {
    for (const cell of buckets[d] ?? []) {
      if (cost[cell] !== d) continue;
      if (++settled % SLICE === 0) yield;
      const x = cell % wide, z = (cell - x) / wide;
      for (let a = -1; a <= 1; a++) {
        for (let b = -1; b <= 1; b++) {
          if ((!a && !b) || x + a < 0 || z + b < 0 || x + a >= wide || z + b >= wide) continue;
          const next = cell + b * wide + a;
          // Never into a core, nor across the corner of one.
          if (taken[next] === 2 || a && b && (taken[cell + a] === 2 || taken[cell + b * wide] === 2)) continue;
          const to = d + (a && b ? 14 : 10) * (taken[next] === 1 ? NEAR_COST : 1);
          if (to >= cost[next]) continue;
          cost[next] = to;
          from[next] = cell;
          (buckets[to] ??= []).push(next);
        }
      }
    }
    buckets[d] = undefined;
  }

  const lines = [];
  for (const room of rooms) {
    // The straight run into the room, which smoothing leaves alone, then where the grid starts.
    let run = [[room.x, room.z + DOOR], [room.x, room.z + GATE]], end = endAt(room, 0, 1, GATE);
    if (town) {
      let [a, b] = SIDES[0];
      for (const [c, d] of SIDES) if (cost[endAt(room, c, d, SIDE_END + GRID)] < cost[endAt(room, a, b, SIDE_END + GRID)]) [a, b] = [c, d];
      end = endAt(room, a, b, SIDE_END + GRID);
      run = [[room.x + a * SIDE_END, room.z + b * SIDE_END]];
    }
    const line = [...run];
    for (let cell = end; cell >= 0; cell = from[cell]) {
      const x = cell % wide;
      line.push([(x - half) * GRID, ((cell - x) / wide - half) * GRID]);
    }
    for (let pass = 0; pass < 4; pass++) {
      for (let i = run.length; i < line.length - 1; i++) {
        const [a, b] = line[i - 1], [x, z] = line[i], [c, d] = line[i + 1];
        line[i] = [(a + 2 * x + c) / 4, (b + 2 * z + d) / 4];
      }
    }
    lines.push(line);
    yield;
  }
  return lines;
}

/**
 * Pave the ways of `rooms` into `g`: square stones with a darker edge, or in a town the dark of
 * its streets, and a lamp here and there. `land` takes what is paved, so nothing grows on it.
 */
export function* lay(g, land, rooms, town) {
  const lines = yield* ways(rooms, town);
  const half = town ? 13 : 7, reach = Math.ceil((half + 3) / PAVE);
  // Each paving square once, by its distance to the nearest way, so joins never overlap. Ways
  // share most of their length: a stretch already laid is passed over. Distances are squared.
  const out = lines.reduce((most, line) => line.reduce((m, [x, z]) => Math.max(m, Math.abs(x), Math.abs(z)), most), 0);
  const span = Math.ceil(out / PAVE) + reach + 2, wide = 2 * span + 1;
  const near = new Float32Array(wide * wide).fill(Infinity), done = new Set();
  const at = (i, j) => (j + span) * wide + i + span;
  for (const line of lines) {
    for (let k = 1; k < line.length; k++) {
      const [a, b] = line[k - 1], [x, z] = line[k], steps = Math.max(1, Math.ceil(Math.hypot(x - a, z - b) / 3));
      for (let q = 0; q <= steps; q++) {
        const u = a + ((x - a) * q) / steps, v = b + ((z - b) * q) / steps;
        const spot = (Math.round(u / 2) + 8192) * 16384 + Math.round(v / 2) + 8192;
        if (done.has(spot)) continue;
        done.add(spot);
        const ci = Math.round(u / PAVE), cj = Math.round(v / PAVE);
        for (let i = ci - reach; i <= ci + reach; i++) {
          for (let j = cj - reach; j <= cj + reach; j++) {
            const dx = i * PAVE - u, dz = j * PAVE - v, d = dx * dx + dz * dz, n = at(i, j);
            if (d <= (half + 3) ** 2 && d < near[n]) near[n] = d;
          }
        }
        if (q === steps) land.take(x, z, half);
      }
    }
    yield;
  }

  // The colour of square (i, j), or -1 where nothing is laid. The plaza has its own pavement.
  const stones = town ? STREET : STONES;
  const colorAt = (i, j) => {
    const d = near[at(i, j)];
    if (d === Infinity || Math.hypot(i * PAVE, j * PAVE) < 44) return -1;
    return !town && d > (half - 0.5) ** 2 ? EDGE : stones[mix(i, j) % stones.length];
  };
  for (let j = -span; j <= span; j++) {
    for (let i = -span; i <= span; i++) {
      const color = colorAt(i, j);
      if (color < 0) continue;
      // Stones of one shade in a row are one quad.
      let end = i;
      while (end < span && colorAt(end + 1, j) === color) end++;
      const x0 = i * PAVE - PAVE / 2, x1 = end * PAVE + PAVE / 2, z0 = j * PAVE - PAVE / 2, z1 = z0 + PAVE;
      const y = town ? 0.45 : color === EDGE ? 0.5 : 0.8;
      g.quad([x0, y, z0], [x0, y, z1], [x1, y, z1], [x1, y, z0], [0, 1, 0], x1 - x0, PAVE, color, [KIND.plain, 0, 0, 0.35]);
      i = end;
    }
    if (j % 8 === 0) yield;
  }

  const lamps = [], clear = town ? PAVEMENT_CLEAR : CORE + 4;
  for (const line of lines) {
    for (let k = 9; k < line.length - 5; k += 9) {
      const [x, z] = line[k], [a, b] = line[k - 1], long = Math.hypot(x - a, z - b) || 1;
      const u = x - ((z - b) / long) * (half + 6), v = z + ((x - a) / long) * (half + 6);
      // Beside the path: not on another, on the plaza, against a building or near a lamp.
      const i = Math.round(u / PAVE), j = Math.round(v / PAVE);
      if (Math.max(Math.abs(i), Math.abs(j)) <= span && near[at(i, j)] < (half + 2) ** 2 || Math.hypot(u, v) < 60
        || rooms.some(r => Math.abs(u - r.x) < clear && Math.abs(v - r.z) < clear)
        || lamps.some(([p, q]) => Math.hypot(p - u, q - v) < 60)) continue;
      lamps.push([u, v]);
      g.box(u - 0.8, 0, v - 0.8, 1.6, 13, 1.6, POST).box(u - 2, 13, v - 2, 4, 4, 4, 0xffe9a0, glow(0.8))
        .box(u - 2.6, 17, v - 2.6, 5.2, 1.2, 5.2, POST);
      land.take(u, v, 4);
    }
    yield;
  }
}
