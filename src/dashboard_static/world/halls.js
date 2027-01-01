// A room's hall, seen from a corner above: four walls with what stands against them, tables with
// a chair and an open laptop for each agent, furnished by the type of the room's building.
// Pure data as geometry in art units (geo.js), no DOM and no three.js.
//
// A room of up to `TABLE_SEATS` agents sits round one table that grows with them. A bigger one
// sits at several tables of `TABLE_SEATS`, in rows across the hall with aisles between them and
// round them, the hall as big as they need. The head table, where the room's leaders sit, is the
// one nearest the door, in the middle of the front row. Who sits where (`seatHall`) holds as
// agents come and go: nobody moves for a newcomer, and only those whose table is gone, or a
// leader going to the head table, change places.
import { Geo, KIND, TILE, TEAL, GOLD, SILVER, CORAL, WHITE, STONE, glow } from './geo.js';
import { isMansion, isStadium } from './layout.js';
import { courts, stands } from './stadium.js';
import { ovalFloor, ovalWall } from './mansion.js';
import { CLOCK_HEIGHT, CLOCK_WIDTH } from './clock.js';
import { BIG_SCREEN } from './topics.js';

/** The smallest hall reaches this far from its middle, and a wall stands this high. */
const HALF = 104, WALL = 66;
const WOOD = 0x9a6a42, DARK_WOOD = 0x6b4a30, INK = 0x1a2148, BLUE = 0x4a74d0, GREEN = 0x3f9a78, SCREEN = 0x5ad0f0;
const LID = 0x2a3464;
const BOOKS = [0xc8443c, GREEN, BLUE, 0xe0a030, 0x8a5ac8];
const EDGE = [0, 0, 0, 0.3];
const PLANKS = 0xb07e50, FLAGSTONES = 0xc4cbe0;

/** A home's hall, as apartments and every brick building have. */
const HOME = { paper: 0x5a9080, floor: PLANKS, fit: ['kitchen', 'couch', 'shelf', 'plant'] };

/** Each type's wallpaper, floor, and the four pieces that furnish it. */
export const INTERIORS = {
  tower: { paper: 0x3a5ab0, floor: PLANKS, fit: ['desk', 'board', 'rack', 'plant'] },
  institute: { paper: 0x4a86a8, floor: FLAGSTONES, fit: ['bench', 'board', 'bench', 'plant'] },
  studio: { paper: 0xc8804a, floor: PLANKS, fit: ['easel', 'couch', 'easel', 'plant'] },
  bank: { paper: 0x7a68a8, floor: FLAGSTONES, fit: ['safe', 'cabinet', 'column', 'plant'] },
  library: { paper: 0x5a7a5a, floor: PLANKS, fit: ['shelf', 'shelf', 'desk', 'shelf'] },
  workshop: { paper: 0x9a6250, floor: PLANKS, fit: ['crate', 'rack', 'desk', 'crate'] },
  townhall: { paper: 0xb09058, floor: FLAGSTONES, fit: ['flag', 'board', 'column', 'plant'] },
  broadcast: { paper: 0x46709a, floor: PLANKS, fit: ['rack', 'desk', 'board', 'rack'] },
  theatre: { paper: 0x8a3a7a, floor: PLANKS, fit: ['machine', 'couch', 'machine', 'machine'] },
  station: { paper: 0x5a688c, floor: PLANKS, fit: ['locker', 'board', 'desk', 'plant'] },
  loft: HOME, rowhouse: HOME, walkup: HOME, corner: HOME, school: HOME, deco: HOME, apartments: HOME,
};

// Furniture stands against a wall: x along it, z out from it.
const PIECES = {
  shelf(g, x) {
    g.box(x - 17, 0, 0, 34, 48, 9, DARK_WOOD);
    for (let r = 0; r < 4; r++) {
      g.box(x - 15, 3 + r * 11, 8, 30, 9, 1.4, 0x3a2618);
      let at = x - 14.5, k = r * 7 + Math.abs(x | 0);
      while (at < x + 12) {
        const w = 2 + (k % 3);
        g.box(at, 3 + r * 11, 8.4, w, 6 + (k % 3), 2.4, BOOKS[k % 5]);
        at += w + 0.4;
        k = (k * 3 + 1) & 63;
      }
    }
  },
  desk(g, x) {
    g.box(x - 17, 12, 1, 34, 2.4, 16, WOOD).box(x - 16, 0, 2, 3, 12, 14, DARK_WOOD).box(x + 13, 0, 2, 3, 12, 14, DARK_WOOD)
      .box(x - 9, 17, 4, 18, 12, 2, INK).box(x - 8, 18, 6, 16, 10, 0.6, SCREEN, glow(0.5)).box(x - 2, 14, 4, 4, 3, 2, INK).box(x - 7, 14.4, 11, 14, 1, 4, SILVER);
  },
  plant(g, x) {
    g.lathe(x, 0, 9, [[0, 5, 0xc8704a], [8, 6.4, 0xc8704a]], 8)
      .lathe(x, 8, 9, [[0, 3, 0x3f9a5a], [6, 9, 0x4fae5a], [16, 8, 0x5cb85a], [26, 0, 0x6fc06a]], 7);
  },
  board(g, x) {
    g.box(x - 20, 18, 0, 40, 26, 1.6, SILVER).box(x - 18.5, 19.5, 1.6, 37, 23, 0.6, 0xf8f9ff, glow(0.1));
    [[26, CORAL], [18, BLUE], [30, GREEN], [12, GOLD]].forEach(([w, c], r) => g.box(x - 15, 37 - r * 5, 2.2, w, 2, 0.5, c));
  },
  bench(g, x) {
    g.box(x - 19, 0, 1, 38, 14, 14, 0xe4eaf6).box(x - 20, 14, 0, 40, 2, 16, 0x4a5a80);
    for (const [d, c] of [[-12, TEAL], [0, CORAL], [11, GOLD]]) g.lathe(x + d, 16, 8, [[0, 3.6, c, glow(0.5)], [5, 3.6, c, glow(0.5)], [5, 1.4, 0xd5ecff], [10, 1.4, 0xd5ecff]], 8);
  },
  easel(g, x) {
    g.box(x - 11, 0, 6, 1.6, 40, 1.6, WOOD).box(x + 9.4, 0, 6, 1.6, 40, 1.6, WOOD).box(x - 13, 13, 7, 26, 22, 1.6, 0xf8f4e6)
      .box(x - 10, 16, 8.6, 9, 9, 0.5, CORAL).box(x + 1, 20, 8.6, 8, 11, 0.5, BLUE).box(x - 8, 27, 8.6, 7, 5, 0.5, GOLD);
  },
  couch(g, x) {
    g.box(x - 19, 0, 2, 38, 7, 16, 0x4a4aa8).box(x - 19, 7, 1, 38, 11, 5, 0x5a5ac0).box(x - 21, 0, 2, 4, 12, 16, 0x5a5ac0)
      .box(x + 17, 0, 2, 4, 12, 16, 0x5a5ac0).box(x - 12, 7, 7, 9, 7, 3, GOLD).box(x + 4, 7, 7, 9, 7, 3, TEAL);
  },
  safe(g, x) {
    g.box(x - 13, 0, 0, 26, 32, 17, 0x66748c, [KIND.vault], [KIND.vault]).box(x - 10, 4, 17, 20, 24, 1, 0x7e8ca6).box(x - 3, 13, 18, 6, 6, 1.6, GOLD, glow(0.3));
  },
  cabinet(g, x) {
    for (let r = 0; r < 3; r++) g.box(x - 12, r * 10, 0, 24, 9.4, 14, 0x8a96b8).box(x - 4, r * 10 + 5, 14, 8, 1.4, 1, 0x2c3566);
  },
  rack(g, x) {
    g.box(x - 11, 0, 0, 22, 50, 15, 0x1c2550);
    for (let r = 0; r < 7; r++) {
      g.box(x - 9, 3 + r * 6.5, 15, 18, 5, 0.8, 0x2e3a74).box(x - 7, 5 + r * 6.5, 15.8, 2, 2, 0.5, r % 3 ? TEAL : GOLD, glow(0.9))
        .box(x - 3, 5 + r * 6.5, 15.8, r % 2 ? 8 : 5, 1.4, 0.5, SCREEN, glow(0.5));
    }
  },
  crate(g, x) {
    g.box(x - 12, 0, 2, 17, 15, 15, 0xb0793c).box(x - 12.5, 6, 1.5, 18, 2.4, 16, 0x7a5028).box(x + 6, 0, 5, 11, 11, 11, 0xc08a4a).box(x - 9, 15, 4, 11, 10, 11, 0xc08a4a);
  },
  column(g, x) {
    g.box(x - 7, 0, 0, 14, 4, 14, STONE).lathe(x, 4, 7, [[0, 5.4, WHITE], [50, 4.6, WHITE]], 9).box(x - 7, 54, 0, 14, 5, 14, STONE);
  },
  machine(g, x) {
    g.box(x - 10, 0, 0, 20, 44, 14, BOOKS[Math.abs(x | 0) % 5]).box(x - 10, 14, 14, 20, 3, 6, INK).box(x - 7, 22, 14, 14, 12, 0.8, TEAL, glow(0.8))
      .box(x - 9, 38, 14, 18, 5, 1.4, GOLD, glow(0.7)).box(x - 4, 17, 16, 1.6, 4, 1.6, SILVER).box(x + 2, 17, 16, 2.4, 1.4, 2.4, CORAL, glow(0.6));
  },
  locker(g, x) {
    for (const d of [-13, -4, 5]) {
      g.box(x + d, 0, 0, 8.6, 42, 12, 0x5a78b0).box(x + d + 2, 34, 12, 4.6, 1, 0.5, 0x24305a).box(x + d + 2, 31, 12, 4.6, 1, 0.5, 0x24305a).box(x + d + 6, 20, 12, 1, 4, 0.8, SILVER);
    }
  },
  kitchen(g, x) {
    g.box(x - 20, 0, 0, 40, 14, 14, 0xf0ead8).box(x - 20.5, 14, 0, 41, 2, 15, 0x8a5a34).box(x - 8, 3, 14, 13, 9, 0.7, INK)
      .box(x + 9, 16, 4, 7, 8, 7, 0xc8443c).box(x - 16, 16, 5, 5, 4, 5, WHITE);
  },
  flag(g, x) {
    g.box(x - 1, 0, 6, 2, 54, 2, GOLD).box(x + 1, 34, 6.5, 18, 18, 1, 0x22368f).box(x + 5, 40, 7.5, 10, 6, 0.5, TEAL, glow(0.4));
  },
};

/** The most agents at one table. Ten is a round banquet table: its agents sit a robot and a half
 * apart, and a table's group stays small enough to be told from the next. */
export const TABLE_SEATS = 10;

/** The table's radius for `seats` agents, in art units. */
const tableOf = seats => 20 + seats * 4.5;
/** How far a table's chairs and agents reach from its middle, and the aisle between two tables'
 * chairs, in art units. */
const RING = 22, AISLE = 36;
/** Room left free from the walls to the chairs nearest them: beside and behind the tables for
 * what stands against the walls and an aisle; before them for the mat, the door and an aisle. */
const SIDE = 50, FRONT = 74;

/** The order the tables of a row of `n` fill: from the middle out, the left first. */
function middleOut(n) {
  const mid = (n - 1) / 2;
  return Array.from({ length: n }, (_, i) => i).sort((a, b) => Math.abs(a - mid) - Math.abs(b - mid) || a - b);
}

/**
 * How a hall of `seats` agents measures, in tiles: `half` from the middle to its walls, `table`
 * each table's radius, `chair` how far from a table's middle its agents sit and `height` their
 * seat's; `tables` lists the middle `{ x, z }` of each table, the head table first, and `cap` how
 * many sit at one (with one table, all of them).
 */
export function hallSize(seats, room = {}) {
  const mansion = isMansion(room);
  const bank = isStadium(room) || mansion ? { stands: 18 / TILE } : {};
  const count = Math.max(0, seats | 0), n = Math.max(1, Math.ceil(count / TABLE_SEATS));
  if (n === 1) {
    const table = tableOf(count);
    const half = mansion ? Math.max(136, table + 90) : Math.max(HALF, table + (bank.stands ? 64 : 44));
    return { ...bank, half: half / TILE, table: table / TILE, chair: (table + 12) / TILE, height: 6 / TILE, tables: [{ x: 0, z: 0 }], cap: Math.max(1, count) };
  }
  const table = tableOf(TABLE_SEATS), ring = table + RING, pitch = ring * 2 + AISLE;
  const cols = Math.ceil(Math.sqrt(n)), rows = Math.ceil(n / cols);
  const wide = cols * pitch - AISLE, deep = rows * pitch - AISLE;
  const half = Math.max(HALF, wide / 2 + SIDE, (deep + FRONT + SIDE) / 2) + (mansion ? 32 : 0);
  // The rows from the door back, in the middle of the room the door's side and the back leave.
  const front = (SIDE - FRONT) / 2 + deep / 2 - ring, order = middleOut(cols);
  const tables = Array.from({ length: n }, (_, t) => {
    const row = Math.floor(t / cols), col = order[t % cols];
    return { x: (-wide / 2 + ring + col * pitch) / TILE, z: (front - row * pitch) / TILE };
  });
  return { ...bank, half: half / TILE, table: table / TILE, chair: (table + 12) / TILE, height: 6 / TILE, tables, cap: TABLE_SEATS };
}

/** The way seat `i` of `seats` lies from the middle of the table: an angle from the x axis. The
 * first, where a leader sits, is the head of the table: across it from the door, facing the door
 * and whoever comes in. */
export const seatAngle = (i, seats) => -Math.PI / 2 + (i / Math.max(1, seats)) * Math.PI * 2;

/** Where seat `seat` of a hall measured by `size` is, in tiles: at `table`, `out` the way from its
 * middle, and `heading` the way its agent faces that middle (an angle from the z axis). Seat
 * `t * cap + i` is place `i` at table `t`. */
export function seatAt(size, seat) {
  const t = Math.min(size.tables.length - 1, Math.floor(seat / size.cap)), { x, z } = size.tables[t];
  const a = seatAngle(seat - t * size.cap, size.cap), out = [Math.cos(a), Math.sin(a)];
  return { x: x + out[0] * size.chair, z: z + out[1] * size.chair, heading: Math.atan2(-out[0], -out[1]), table: t, out };
}

/** How far `(x, z)` is from the middle of the nearest table of a hall measured by `size`, in
 * tiles. */
export function tableAway(size, x, z) {
  let near = Infinity;
  for (const t of size.tables) near = Math.min(near, Math.hypot(x - t.x, z - t.z));
  return near;
}

/**
 * Who sits where in a hall: a `Map` from each of `names` (lower case) to its seat, as `seatAt`
 * places it. `leaders` is a `Set` of the lower-case names of the room's leaders, `before` the map
 * this gave last time, if any. Everyone keeps the seat it had while its table is still laid;
 * newcomers take the lowest free seats, leaders first, each in name order; then a leader away
 * from the head table changes places with one at it who does not lead. At one table the seats
 * close up, in their order.
 */
export function seatHall(names, leaders, before = null) {
  const keys = [...new Set(names.map(n => String(n).toLowerCase()))];
  const n = Math.max(1, Math.ceil(keys.length / TABLE_SEATS)), laid = n * TABLE_SEATS;
  const seats = new Map(), taken = new Array(laid).fill(null);
  for (const key of keys) {
    const s = before?.get(key);
    if (Number.isInteger(s) && s >= 0 && s < laid && taken[s] === null) { seats.set(key, s); taken[s] = key; }
  }
  const fresh = keys.filter(k => !seats.has(k)).sort((a, b) => leaders.has(b) - leaders.has(a) || (a < b ? -1 : a > b ? 1 : 0));
  let free = 0;
  for (const key of fresh) {
    while (taken[free] !== null) free++;
    seats.set(key, free);
    taken[free] = key;
  }
  if (n > 1) {
    const away = keys.filter(k => leaders.has(k) && seats.get(k) >= TABLE_SEATS).sort((a, b) => seats.get(a) - seats.get(b));
    for (const key of away) {
      let s = taken.indexOf(null);
      if (s < 0 || s >= TABLE_SEATS) s = taken.findIndex((k, i) => i < TABLE_SEATS && !leaders.has(k));
      if (s < 0 || s >= TABLE_SEATS) break;
      const mine = seats.get(key), other = taken[s];
      taken[mine] = other;
      if (other !== null) seats.set(other, mine);
      taken[s] = key;
      seats.set(key, s);
    }
  } else {
    [...seats].sort((a, b) => a[1] - b[1]).forEach(([key], i) => seats.set(key, i));
  }
  return seats;
}

/** The floor, a rug under each table, the tables, the mat before the door, and at each seat a
 * chair and a laptop. `colors[i]` is the colour of the agent in seat `seats[i]`. */
function furnishings(look, size, colors, seats) {
  const g = new Geo(), half = size.half * TILE, table = size.table * TILE, { paper, floor } = look;
  g.box(-half - 5, -9, -half - 5, half * 2 + 10, 9, half * 2 + 10, 0x2c3566, EDGE, [KIND.roof, 0, 0, 0.2], floor);
  for (const t of size.tables) {
    const x = t.x * TILE, z = t.z * TILE;
    g.lathe(x, 0, z, [[0, table + 34, paper, EDGE], [0.7, table + 34, paper, EDGE], [0.7, table + 30, 0xe8dcc0, EDGE],
      [0.9, table + 30, 0xe8dcc0, EDGE], [0.9, table + 27, paper, EDGE], [1.1, table + 27, paper, EDGE]], 24);
    g.lathe(x, 0, z, [[0, 9, 0x5a3a22], [10, 7, 0x5a3a22], [10, table, 0x7a5030], [13, table + 1, 0xa87448], [13.2, table - 2, 0xb8824f]], 20);
  }
  g.box(-14, 0, half - 16, 28, 0.8, 20, TEAL, [0, 0, 0, 0.2]);
  colors.forEach((color, i) => {
    const seat = seatAt(size, seats ? seats[i] : i), mid = size.tables[seat.table];
    const [x, z] = seat.out, turn = seat.heading, cx = mid.x * TILE, cz = mid.z * TILE;
    g.add(new Geo().box(-6, 0, -5, 12, 6, 10, DARK_WOOD).box(-6, 6, -7, 12, 13, 2.4, 0x7a5636)
      .place(turn, cx + x * (table + 14), cz + z * (table + 14)));
    // The table's middle is toward +z, so the lid stands beyond the keyboard: dark behind, with
    // its screen lit in the agent's colour toward the agent, and a distinct dark-framed keyboard
    // with bright key rows and spacebar right in front of the seat so it reads at hall zoom.
    const laptop = new Geo()
      .box(-5, 13.2, -0.8, 10, 0.8, 4.2, SILVER)
      .box(-5, 14, 2.4, 10, 7, 1, LID).box(-4.2, 14.8, 1.9, 8.4, 5.4, 0.5, color, glow(0.5))
      .box(-5, 13.2, -4.8, 10, 0.8, 3.8, INK)
      .box(-4.4, 14.0, -2.0, 8.8, 0.55, 0.7, SILVER)
      .box(-4.4, 14.0, -3.0, 8.8, 0.55, 0.7, WHITE)
      .box(-4.4, 14.0, -4.0, 1.8, 0.55, 0.7, SILVER)
      .box(-2.2, 14.0, -4.0, 4.4, 0.55, 0.7, WHITE)
      .box(2.6, 14.0, -4.0, 1.8, 0.55, 0.7, SILVER)
      .box(3.6, 14.0, -1.4, 0.8, 0.4, 0.4, TEAL, glow(0.4))
      .box(8, 13.2, -1, 3, 3.4, 3, WHITE);
    g.add(laptop.place(turn, cx + x * (table - 7), cz + z * (table - 7)));
  });
  return g;
}

export { BIG_SCREEN };

/** The big screen: a dark screen with the area the topics are laid over. */
function sign(g, z) {
  const { left, right, bottom, top } = BIG_SCREEN;
  g.box(left, bottom, z + 5, right - left, top - bottom, 2, 0x101a50).box(left + 2, bottom + 2, z + 7, right - left - 4, top - bottom - 4, 0.6, 0x16246c, glow(0.12));
}

/** Where the foot of the clock's casing is on a hall's left wall: its head is level with the
 * windows' heads. The casing fits between the two windows nearest the middle. */
const CLOCK_FOOT = 34;

/** The clock's casing in the middle of the wall face at `z`, its foot at `foot`. */
function casing(g, z, foot) {
  const edge = CLOCK_WIDTH / 2 + 1;
  g.box(-edge, foot, z + 5, 2 * edge, CLOCK_HEIGHT + 2, 3, 0x202338);
}

function window_(g, x, z, paused) {
  g.box(x - 15, 26, z + 5, 30, 28, 1, WHITE);
  if (paused) {
    for (let q = 0; q < 4; q++) g.box(x - 15, 28 + q * 6.6, z + 6, 30, 5, 1, q % 2 ? 0xa87440 : 0x8a5a30);
  } else {
    g.box(x - 13, 28, z + 6, 26, 24, 0.4, 0x8ed0f0, glow(0.45)).box(x - 1, 28, z + 6.2, 2, 24, 0.8, WHITE).box(x - 13, 39, z + 6.2, 26, 2, 0.8, WHITE);
  }
}

/** What stands against a wall is drawn in front of it: move pieces to the wall's face. A piece
 * that would reach the height `below` is left out. */
function against(g, name, x, z, below = Infinity) {
  const piece = new Geo();
  PIECES[name](piece, x);
  if (piece.position.some((v, i) => i % 3 === 1 && v >= below)) return;
  g.add(piece.place(0, 0, z + 5));
}

/** Wall `w` (0 the back, 1 the left, 2 the front with the door, 3 the right) with all on it,
 * drawn along x at the back and then turned to its side. */
function wall(w, look, half, room) {
  const angle = (w * Math.PI) / 2;
  const face = geo => ({ geo: geo.place(angle, -Math.sin(angle) * half, -Math.cos(angle) * half), x: Math.sin(angle), z: Math.cos(angle) });
  if (isStadium(room)) {
    const bank = stands(w, half);
    if (w === 0) {
      sign(bank, -5);
      casing(bank, -5, BIG_SCREEN.top);
    }
    return face(bank);
  }
  if (isMansion(room)) {
    return { geo: ovalWall(w, half, room.paused, sign, casing), x: Math.sin(angle), z: Math.cos(angle) };
  }
  const g = new Geo(), z = -5, { paper, fit } = look, front = w === 2;
  if (front) {
    g.box(-half, 0, z, half - 16, WALL, 5, paper, EDGE).box(16, 0, z, half - 16, WALL, 5, paper, EDGE).box(-16, 40, z, 32, WALL - 40, 5, paper, EDGE)
      .box(-18, 0, z - 0.6, 3, 42, 6.2, DARK_WOOD).box(15, 0, z - 0.6, 3, 42, 6.2, DARK_WOOD).box(-18, 40, z - 0.6, 36, 3, 6.2, DARK_WOOD);
  } else {
    g.box(-half, 0, z, half * 2, WALL, 5, paper, EDGE).box(-half, 0, 0, half * 2, 4, 1.2, 0x5a3a22);
  }
  g.box(-half - 5, WALL, z - 1, half * 2 + 10, 3, 7, WHITE, EDGE);
  const far = half - HALF;
  if (w === 0) {
    sign(g, z);
    against(g, fit[0], -72 - far, z);
    against(g, fit[1], 72 + far, z);
  } else {
    if (w === 1) casing(g, z, CLOCK_FOOT);
    for (const x of front ? [-60, 60] : [-44, 44]) window_(g, x, z, room.paused);
    if (front) {
      against(g, 'plant', -88 - far, z);
      against(g, 'plant', 88 + far, z);
    } else {
      against(g, fit[2], (w === 1 ? -80 : 80) + (w === 1 ? -far : far), z);
      // The middle of the left wall is the clock's: a piece as tall as that gives way to it.
      against(g, fit[w === 1 ? 0 : 1], 0, z, w === 1 ? CLOCK_FOOT : Infinity);
      against(g, fit[3], (w === 1 ? 82 : -82) + (w === 1 ? far : -far), z);
    }
  }
  // A big hall's long walls have more windows, evenly between what stands at their middle and
  // their ends.
  const [inner, outer] = w === 0 ? [40, 72 + far] : front ? [60, 88 + far] : [44, 80 + far];
  for (let x = inner + 110; x < outer - 50; x += 110) for (const at of [-x, x]) window_(g, at, z, room.paused);
  return face(g);
}

/**
 * The hall of a room of building `type`: `colors` has one `0xrrggbb` per agent in it, sitting in
 * seat `seats[i]` (as `seatHall` gives them; by default in turn), `room` is `{ paused, system }`.
 * Returns `{ fixed, clock, walls }`; `clock` is `{ wall, at, turn }`: the wall it hangs on, its centre in art
 * units and its turn round the up axis.
 * `walls` lists `{ geo, x, z }` with the way each wall faces from the middle of the room.
 */
export function hallFor(type, colors, room, seats = null) {
  const look = INTERIORS[type], size = hallSize(colors.length, room), half = size.half * TILE;
  const stadium = isStadium(room), mansion = isMansion(room);
  const fixed = stadium
    ? courts(size, colors.map((color, i) => ({ ...seatAt(size, seats ? seats[i] : i), color })))
    : mansion
      ? ovalFloor(size, seats, colors, seatAt)
      : furnishings(look, size, colors, seats);
  // The clock hangs on the left wall, seen beside the screen as a hall opens. The stadium's side
  // walls are stands and the mansion's left curved wall holds the tall bay windows behind the desk,
  // so both hang their clock on the back wall above the screen.
  const on = stadium || mansion ? 0 : 1, turn = (on * Math.PI) / 2, out = 3.1 - half;
  const y = (on ? CLOCK_FOOT : BIG_SCREEN.top) + 1 + CLOCK_HEIGHT / 2;
  const clock = { wall: on, turn, at: [Math.sin(turn) * out, y, Math.cos(turn) * out] };
  return { fixed, clock, walls: [0, 1, 2, 3].map(w => wall(w, look, half, room)) };
}
