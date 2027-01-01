// What a room's building looks like, as data. Pure: no DOM, no WebGL, so
// tests/world_buildings.mjs can run it under node.
//
// A building is drawn round the middle of its plot in art units (geo.js), its front and door
// facing +z. Its type follows the room's name, its width and height the number of agents in it,
// and its colours and rooftop a hash of the name, so two rooms of one type and size differ.
import { stadium } from './stadium.js';
import { mansion, MANSION_HEIGHT } from './mansion.js';
import { isMansion, isStadium, seedOf } from './layout.js';
import { Geo, KIND, TILE, TEAL, GOLD, SILVER, CORAL, WHITE, STONE, GREENS, glow, widened, sapling } from './geo.js';

/** The five sizes a building grows through, each holding up to `most` agents: `wide` scales the
 * width of its walls and `rise` is its extra height. */
export const SIZES = [
  { label: 'small', most: 2, wide: 0.66, rise: -10 },
  { label: 'medium', most: 5, wide: 0.86, rise: 12 },
  { label: 'large', most: 10, wide: 1, rise: 36 },
  { label: 'tall', most: 20, wide: 1.06, rise: 66 },
  { label: 'landmark', most: Infinity, wide: 1.12, rise: 108 },
];

/** The size, an index of `SIZES`, of a room holding `agents` agents. */
export function sizeFor(agents) {
  return SIZES.findIndex(size => agents <= size.most);
}

/**
 * The building types, in the order a name is matched against them. A word of the name matches a
 * keyword it starts with; a keyword of three letters or fewer must be the whole word.
 */
export const TYPES = {
  tower: { label: 'Office tower', words: ['releas', 'deploy', 'ship', 'launch', 'rollout', 'version'] },
  institute: { label: 'Research institute', words: ['research', 'lab', 'labs', 'experiment', 'eval', 'test', 'benchmark', 'science', 'model'] },
  studio: { label: 'Design studio', words: ['design', 'brand', 'ui', 'ux', 'style', 'art', 'mockup', 'creative'] },
  bank: { label: 'Bank', words: ['budget', 'financ', 'money', 'bank', 'tax', 'sales', 'invoice', 'billing', 'pay'] },
  library: { label: 'Library', words: ['doc', 'docs', 'wiki', 'note', 'librar', 'knowledge', 'memory', 'archive', 'read', 'spec'] },
  workshop: { label: 'Workshop', words: ['build', 'ci', 'infra', 'backend', 'engine', 'code', 'api', 'pipeline', 'data', 'server'] },
  townhall: { label: 'Town hall', words: ['standup', 'general', 'team', 'plan', 'meeting', 'town', 'lobby', 'all', 'project'] },
  broadcast: { label: 'Broadcast house', words: ['news', 'announce', 'alert', 'broadcast', 'radio', 'ops', 'status', 'monitor', 'incident'] },
  theatre: { label: 'Theatre', words: ['lounge', 'random', 'social', 'fun', 'game', 'chat', 'cafe', 'break', 'music'] },
  station: { label: 'Station house', words: ['secur', 'audit', 'review', 'bug', 'bugs', 'guard', 'watch', 'safety', 'qa', 'legal'] },
  loft: { label: 'Brick loft', words: [] },
  rowhouse: { label: 'Brick townhouses', words: [] },
  walkup: { label: 'Brick walk-up', words: [] },
  corner: { label: 'Brick corner shop', words: [] },
  school: { label: 'Brick schoolhouse', words: [] },
  deco: { label: 'Brick tower', words: [] },
  apartments: { label: 'Apartments', words: [] },
  vault: { label: 'Vault', words: [] },
};

/** What a room gets whose name suggests no type; its name picks the same one every time. */
const OTHERS = ['loft', 'rowhouse', 'walkup', 'corner', 'school', 'deco', 'apartments'];

/** The type of the room called `name`; an encrypted room is a vault whatever its name. */
export function typeFor(name, secure = false) {
  if (secure) return 'vault';
  const words = String(name).toLowerCase().split(/[^a-z0-9]+/);
  const hit = keyword => words.some(w => (keyword.length > 3 ? w.startsWith(keyword) : w === keyword));
  return Object.keys(TYPES).find(t => TYPES[t].words.some(hit)) ?? OTHERS[(seedOf(name) >>> 18) % OTHERS.length];
}

const ROOF = [KIND.roof, 0, 0, 0.3], TRIM = [0, 0, 0, 0.3];
/** Half a building's width before it is scaled by its size, in art units. */
const HALF_WIDTH = 36;
/** How far the Operator stops from a wall, and how wide the doorway walked into is, in tiles. */
const MARGIN = 0.25, DOOR_HALF = 10 / TILE;

/** The solid square the Operator cannot walk through reaches this far from the centre. */
export function solidHalf(size) {
  return (HALF_WIDTH * SIZES[size].wide) / TILE + MARGIN;
}

/** Whether a step from `from` to `to`, into the building at `plot` of `size`, goes through its
 * front door. */
export function entersDoor(plot, size, from, to) {
  return to.z > plot.z && from.z >= plot.z + solidHalf(size) - MARGIN && Math.abs(to.x - plot.x) < DOOR_HALF + 0.15;
}

// ── Shared pieces ──────────────────────────────────────────────────────────

/** A block with windows: `kind` wall (with a door), boards, upper or glass. */
function storey(g, b, x, y, z, w, h, d, color, kind = KIND.upper) {
  g.box(x, y, z, w, h, d, color, [kind, b.seed, b.lit, 0.3], ROOF);
}
/** The ground floor, centred, `w` × `d`. */
function base(g, b, w, h, d, color) {
  storey(g, b, -w / 2, 0, -d / 2, w, h, d, color, b.wall);
}
const tone = (b, colors) => colors[(b.hash >>> 3) % colors.length];
const cornice = (g, y, w, d, color, x = 0, z = 0) => g.box(x - w / 2 - 1.5, y, z - d / 2 - 1.5, w + 3, 3, d + 3, color, TRIM);
const course = (q, color) => (q % 2 ? color : color - 0x0a0a0a);

/** A pitched roof along x, in steps. */
function roofAlong(g, y, w, d, h, color, z = 0) {
  const steps = Math.round(h / 2);
  for (let q = 0; q < steps; q++) {
    const i = ((q / steps) * d) / 2;
    g.box(-w / 2 - 1.5, y + q * 2, z - d / 2 - 1.5 + i, w + 3, 2, d + 3 - 2 * i, course(q, color), TRIM);
  }
}
/** A pediment: a pitched roof whose gable faces the front. */
function pediment(g, y, w, d, h, color, z = 0) {
  const steps = Math.round(h / 2);
  for (let q = 0; q < steps; q++) {
    const i = ((q / steps) * w) / 2;
    g.box(-w / 2 + i, y + q * 2, z - d / 2, w - 2 * i, 2, d, course(q, color), TRIM);
  }
}
function awning(g, x, y, z, w, color) {
  for (let q = 0; q < w / 5; q++) g.box(x + q * 5, y, z, 5, 2, 5, q % 2 ? color : WHITE);
}
function doorSteps(g, w, z) {
  for (let q = 0; q < 3; q++) g.box(-w / 2, 0, z, w, 5 - q * 1.6, 2 + q * 2, STONE, TRIM);
}
function columns(g, count, w, y, z, h) {
  for (let q = 0; q < count; q++) g.lathe(-w / 2 + (q * w) / (count - 1), y, z, [[0, 2.8, WHITE], [h, 2.3, WHITE]], 7);
}

/** A water tank on legs `legs` high, standing at `y`. */
function waterTank(g, x, y, z, legs) {
  for (const [p, q] of [[-5, -5], [4, -5], [-5, 4], [4, 4]]) g.box(x + p, y, z + q, 1.6, legs, 1.6, 0x4a5478);
  g.lathe(x, y + legs, z, [[0, 8, 0xa8683c], [12, 8, 0x8a5230], [12, 9, 0x6a4a3a], [19, 0, 0x6a4a3a]], 10);
}

const BRICKS = [0xd0523a, 0xb8443c, 0xd8784a, 0xa84a50];
/** A block of brick: `kind` as for `storey`, `vary` to tell it from its neighbour. */
function bricks(g, b, x, y, z, w, h, d, color, kind = KIND.upper, vary = 0) {
  g.box(x, y, z, w, h, d, color, [KIND.brick + kind, b.seed + vary, b.lit, 0.08], ROOF);
}
/** A brick pier, chimney or parapet: courses and no windows. */
function pier(g, x, y, z, w, h, d, color) {
  g.box(x, y, z, w, h, d, color, [KIND.brick + KIND.plain, 0, 0, 0.08]);
}

/** What stands on a flat roof `w` × `d` at `y`: the name picks it. Returns the top. */
function rooftop(g, b, y, w, d, hash = b.hash) {
  g.box(-w / 2, y, -d / 2, w, 3, 2, STONE, TRIM).box(-w / 2, y, d / 2 - 2, w, 3, 2, STONE, TRIM)
    .box(-w / 2, y, -d / 2, 2, 3, d, STONE, TRIM).box(w / 2 - 2, y, -d / 2, 2, 3, d, STONE, TRIM);
  const which = (hash >>> 9) % 5, u = w / 4, v = d / 4;
  if (which === 0) {
    waterTank(g, u * 0.6, y, -v * 0.6, 8);
  } else if (which === 1) {
    g.box(-w / 2 + 4, y, -d / 2 + 4, w - 8, 2, d - 8, 0x5cb85a);
    sapling(g, -u * 0.8, y + 2, v * 0.6, GREENS[0]);
    sapling(g, u * 0.7, y + 2, -v * 0.5, GREENS[2]);
  } else if (which === 2) {
    // Solar panels.
    for (let p = 0; p < 3; p++) for (let q = 0; q < 3; q++) g.box(-u * 1.4 + p * u, y + 1 + p, -v * 1.4 + q * v, u * 0.75, 1.5, v * 0.75, 0x24407a, ROOF);
  } else if (which === 3) {
    g.box(-u, y, -v, u * 2, 7, v * 2, 0xbfe6f4, [KIND.glass, b.seed, b.lit, 0], [KIND.roof]);
  } else {
    for (const [p, q] of [[-u, -v], [u * 0.3, -v], [-u, v * 0.3]]) g.box(p, y, q, 11, 7, 9, 0xb9c2d8, TRIM).box(p + 2, y + 7, q + 1.5, 7, 1, 6, 0x5a668c);
  }
  if (which !== 0) g.box(u * 1.1, y, v * 0.8, 9, 9, 9, STONE, TRIM);
  return y + (which === 0 ? 30 : 20);
}

// ── One drawing per type ───────────────────────────────────────────────────
// `g` draws, scaled to the building's width; `b` has the room's lights and extra height; a part
// that moves is added to `moving`. Each returns the height reached.

const DRAW = {
  tower(g, b) {
    const c = tone(b, [0xc8503e, 0x4a78c8, 0x3f9a92]), H = 55 + b.up;
    base(g, b, 66, 27, 66, c);
    cornice(g, 27, 66, 66, WHITE);
    storey(g, b, -25, 30, -25, 50, H, 50, c, KIND.glass);
    for (const x of [-25, 22]) for (const z of [-25, 22]) g.box(x - 0.5, 30, z - 0.5, 4, H, 4, WHITE, TRIM);
    cornice(g, 30 + H, 50, 50, WHITE);
    storey(g, b, -17, 33 + H, -17, 34, 18, 34, c, KIND.glass);
    cornice(g, 51 + H, 34, 34, WHITE);
    g.box(-1, 54 + H, -1, 2, 20, 2, SILVER).box(-2, 74 + H, -2, 4, 4, 4, 0xff5a5a, glow(1));
    return H + 80;
  },

  institute(g, b) {
    const c = tone(b, [0xe8ecf4, 0xd4e0ea, 0xe8e0d0]), H = 38 + b.up;
    storey(g, b, -35, 0, -35, 70, H, 44, c, b.wall);
    storey(g, b, -29, 0, 9, 58, 20, 24, 0x9ac4d8, KIND.glass);
    cornice(g, 20, 58, 24, TEAL, 0, 21);
    g.box(-7, 0, 33, 14, 14, 3, 0xffe9a8, glow(b.shut ? 0 : 0.5));
    cornice(g, H, 70, 44, 0x3f74d8, 0, -13);
    g.lathe(-14, H + 3, -13, [[0, 15, SILVER], [7, 15, SILVER], [15, 12, 0xf4f6ff], [20, 7, 0xf4f6ff], [22, 0, 0xf4f6ff]], 14)
      .box(-16, H + 9, -13, 4, 13.5, 15, 0x24407a);
    g.box(10, H + 3, -24, 16, 8, 18, 0xb9c2d8, TRIM);
    return H + 28;
  },

  studio(g, b) {
    const c = tone(b, [0xe08a3c, 0xd86a5a, 0xc8a04a]), H = 38 + b.up;
    base(g, b, 72, H, 62, c);
    // A sawtooth roof of glass.
    for (let q = 0; q < 3; q++) {
      for (let s = 0; s < 6; s++) g.box(-36 + q * 24 + s * 3, H + s * 2.4, -31, 24 - s * 4, 2.4, 62, s % 2 ? 0x9fd8ee : 0xc9ecff, glow(b.shut ? 0 : 0.1));
    }
    [CORAL, GOLD, TEAL, 0x7cc7ff].slice(0, Math.floor((H - 18) / 5)).forEach((color, i) => {
      g.box(36, 18 + i * 5, -24, 0.8, 5, 48, color).box(-36.8, 18 + i * 5, -24, 0.8, 5, 48, color);
    });
    awning(g, -20, 15, 31, 40, TEAL);
    return H + 18;
  },

  bank(g, b) {
    const c = tone(b, [0xe2d3b4, 0xd8d2c6, 0xdcc8a4]), roof = 0x4f9a86, H = 28 + b.up;
    base(g, b, 66, 27, 60, STONE);
    cornice(g, 27, 66, 60, WHITE);
    storey(g, b, -31, 30, -28, 62, H, 56, c);
    cornice(g, 30 + H, 62, 56, WHITE);
    // A hipped roof, in steps.
    for (let q = 0; q < 8; q++) g.box(-31 + q * 2, 33 + H + q * 2, -28 + q * 2, 62 - q * 4, 2, 56 - q * 4, course(q, roof), TRIM);
    g.box(-13, 49 + H, -10, 26, 3, 20, WHITE, TRIM);
    doorSteps(g, 26, 30);
    g.box(-15, 19, 30, 30, 3, 7, WHITE, TRIM).box(-11, 22, 31, 22, 6, 2, GOLD, glow(0.25));
    return H + 52;
  },

  library(g, b) {
    const c = tone(b, [0xb8604a, 0xa8785a, 0x8a6a78]), roof = tone(b, [0x4a9a86, 0x3f7a9a, 0x5a8a5a]), H = 38 + b.up * 0.6;
    base(g, b, 70, H, 52, c);
    cornice(g, H, 70, 52, STONE);
    roofAlong(g, H + 3, 70, 52, 20, roof);
    // A porch of columns under its own pediment.
    g.box(-15, 0, 26, 30, 4, 9, STONE, TRIM).box(-16, 27, 25, 32, 4, 10, STONE, TRIM);
    columns(g, 4, 25, 4, 32, 23);
    pediment(g, 31, 32, 10, 8, STONE, 30);
    const y = H + 21;
    storey(g, b, -7, y, -7, 14, 13, 14, WHITE);
    g.lathe(0, y + 13, 0, [[0, 10, roof], [6, 8, roof], [10, 3, roof], [17, 0, roof]], 8);
    return y + 32;
  },

  workshop(g, b, moving) {
    const c = tone(b, [0xb8603c, 0x9a6a58, 0x8a8478]), H = 32 + b.up * 0.7;
    base(g, b, 72, H, 60, c);
    cornice(g, H, 72, 60, STONE);
    for (let q = 0; q < 3; q++) for (let s = 0; s < 5; s++) g.box(-34 + q * 23, H + 3 + s * 2.4, -28, 22 - s * 4, 2.4, 34, s % 2 ? 0x707c9c : 0x8a96b8, TRIM);
    awning(g, -30, 15, 30, 60, 0x5a668c);
    [[-22, 34], [-6, 27]].forEach(([x, h], q) => {
      g.lathe(x, H + 3, 18, [[0, 5.5, c], [h - 5, 4.5, c], [h, 5.4, STONE]], 9);
      // Smoke: three puffs that rise and thin out, one after another.
      for (let i = 0; i < 3; i++) {
        moving.push({ move: 'smoke', geo: new Geo().box(-4, -4, -4, 8, 8, 8, 0xd8e0f4), at: [x, H + h + 6, 18], phase: i / 3 + q * 0.15 });
      }
    });
    g.lathe(20, H + 3, 18, [[0, 8, 0xb9c2d8], [14, 8, 0xb9c2d8], [18, 0, 0x8a96b8]], 10);
    return H + 42;
  },

  townhall(g, b, moving) {
    const c = tone(b, [0xe0cda4, 0xc87a62, 0xd8d4cc]), roof = tone(b, [0x3590ac, 0x5a6a9a, 0x4a9a86]), h = 34 + b.up * 0.6;
    base(g, b, 72, h, 50, c);
    cornice(g, h, 72, 50, WHITE);
    roofAlong(g, h + 3, 72, 50, 16, roof);
    doorSteps(g, 30, 25);
    storey(g, b, -12, h, -12, 24, 32, 24, c);
    const y = h + 32;
    g.box(-13.5, y, -13.5, 27, 24, 27, WHITE, TRIM);
    // A clock on each face of the tower.
    for (let side = 0; side < 4; side++) {
      const face = new Geo();
      for (let q = -4; q <= 4; q++) {
        const w = Math.sqrt(81 - q * q * 4) || 3;
        face.box(-w, q * 2 - 1, 0, w * 2, 2, 0.8, 0xfffbe6, glow(b.shut ? 0 : 0.5));
      }
      face.box(-0.8, 0, 0.9, 1.6, 7, 0.5, 0x14204a).box(0, -0.8, 0.9, 5, 1.6, 0.5, 0x14204a);
      moving.push({ move: 'still', geo: face, at: [[0, 1, 0, -1][side] * 13.5, y + 12, [1, 0, -1, 0][side] * 13.5], turn: (side * Math.PI) / 2 });
    }
    cornice(g, y + 24, 27, 27, STONE);
    g.lathe(0, y + 27, 0, [[0, 19, roof], [18, 0, roof]], 4);
    return y + 48;
  },

  broadcast(g, b) {
    const c = tone(b, [0x4a86a8, 0xd8d4cc, 0x7a70a8]), h = 38 + b.up, y = h + 16;
    base(g, b, 66, h, 60, c);
    storey(g, b, -29, h, -26, 58, 13, 52, c, KIND.glass);
    cornice(g, h + 13, 58, 52, WHITE);
    // A lattice mast.
    for (let q = 0; q < 4; q++) {
      const r = 7 - q * 1.5, level = y + q * 9, color = q % 2 ? 0xf4f6ff : CORAL;
      for (const [u, v] of [[-r, -r], [r, -r], [-r, r], [r, r]]) g.box(u - 13, level, v - 0.8, 1.6, 9.5, 1.6, color);
      g.box(-r - 13, level, -r - 0.8, 2 * r + 1.6, 1.4, 2 * r + 1.6, color);
    }
    g.box(-13, y + 36, -1, 2, 8, 2, SILVER).box(-14, y + 44, -2, 4, 4, 4, 0xff4a5a, glow(1));
    g.lathe(15, y, 10, [[0, 1.6, SILVER], [5, 1.6, SILVER], [6, 3, SILVER], [11, 8, 0xf4f6ff], [12, 8, 0xb9c6f0]], 12)
      .lathe(15, y, -12, [[0, 1.2, SILVER], [3, 1.2, SILVER], [4, 2, SILVER], [8, 6, 0xf4f6ff], [9, 6, 0xb9c6f0]], 10);
    return y + 48;
  },

  theatre(g, b) {
    const c = tone(b, [0xa84a7a, 0x3f8a92, 0xc86a4a]), h = 42 + b.up * 0.6, lamp = b.shut ? 0 : 0.7;
    base(g, b, 66, h, 62, c);
    for (let q = 0; q < 4; q++) g.box(-33 + q * 6, h + q * 4, 24, 66 - q * 12, 4, 7, WHITE, TRIM);
    g.box(-33, h, -31, 66, 3, 55, STONE, ROOF);
    // The marquee and its upright sign.
    g.box(-24, 17, 31, 48, 9, 9, WHITE, glow(lamp * 0.5)).box(-25, 16, 30.5, 50, 1.6, 10.5, GOLD, glow(lamp)).box(-25, 26, 30.5, 50, 1.6, 10.5, GOLD, glow(lamp));
    for (let q = 0; q < 6; q++) g.box(-20 + q * 7, 20, 40, 4, 3, 0.6, 0x24305a);
    g.box(25, 20, 31, 6, h - 8, 5, CORAL, glow(lamp * 0.5));
    for (let q = 0; q < (h - 16) / 7; q++) g.box(26, 23 + q * 7, 36, 4, 3, 0.8, 0xfff6c8, glow(lamp));
    return h + 22;
  },

  station(g, b) {
    const c = tone(b, [0x7484a8, 0xb0584a, 0x8a8a92]), H = 30 + b.up * 0.7, beacon = glow(b.shut ? 0 : 0.5);
    base(g, b, 70, H, 58, c);
    cornice(g, H, 70, 58, STONE);
    storey(g, b, 11, H, -27, 22, 30, 22, c);
    cornice(g, H + 30, 22, 22, STONE, 22, -16);
    g.lathe(22, H + 33, -16, [[0, 8, 0xffe9a0, beacon], [8, 8, 0xffe9a0, beacon], [8, 16, 0x5a668c], [20, 0, 0x5a668c]], 4);
    for (const x of [-32, 12]) {
      g.box(x, 0, 29, 20, 14, 1, 0xc8443c);
      for (let q = 0; q < 3; q++) g.box(x, 3 + q * 4, 30, 20, 1, 0.5, 0x8a2a2a);
    }
    g.box(-3, 17, 29, 6, 4, 3, 0x7cc7ff, glow(b.shut ? 0 : 0.9));
    g.box(-24, H + 3, -14, 16, 7, 14, 0xb9c2d8, TRIM).box(-26, H, 14, 1.4, 26, 1.4, SILVER).box(-24.6, H + 18, 14.3, 11, 7, 0.8, TEAL, glow(0.2));
    return H + 56;
  },

  vault(g, b) {
    const c = 0x5f76a8, dark = 0x55627e, H = 34 + b.up;
    base(g, b, 66, 27, 62, dark);
    cornice(g, 27, 66, 62, SILVER);
    storey(g, b, -29, 30, -27, 58, H, 54, c);
    for (const x of [-31, 27]) for (const z of [-29, 25]) g.box(x, 30, z, 4, H, 4, dark, TRIM);
    g.box(-29.6, 25 + H, -27.6, 59.2, 2, 55.2, TEAL, glow(0.5));
    cornice(g, 30 + H, 58, 54, SILVER);
    // A padlock over the door.
    g.box(-13, 21, 31, 26, 3, 7, SILVER, TRIM).box(-4, 25, 32, 8, 7, 2, GOLD, glow(0.3))
      .box(-3, 32, 32, 1.6, 4, 2, SILVER).box(1.4, 32, 32, 1.6, 4, 2, SILVER).box(-3, 35, 32, 6, 1.6, 2, SILVER);
    return rooftop(g, b, 33 + H, 54, 50, 4 << 9);
  },

  loft(g, b) {
    const c = tone(b, BRICKS), H = 40 + b.up, shade = c - 0x101008;
    bricks(g, b, -35, 0, -30, 70, H, 60, c, b.wall);
    g.box(-36, 17, -31, 72, 2, 62, STONE, TRIM);
    // Piers up the front, the back and the sides.
    for (const x of [-35.8, -12.5, 9.5, 32]) {
      pier(g, x, 0, 29.4, 3.8, H, 1.8, shade);
      pier(g, x, 0, -31, 3.8, H, 1.8, shade);
    }
    for (const z of [-30, -1.5, 26.5]) {
      pier(g, 35, 0, z, 1.4, H, 3.8, shade);
      pier(g, -36.4, 0, z, 1.4, H, 3.8, shade);
    }
    cornice(g, H, 70, 60, STONE);
    // A parapet, stepped up in the middle of the front.
    pier(g, -35, H + 3, 27, 70, 5, 3, c);
    pier(g, -35, H + 3, -30, 70, 5, 3, c);
    pier(g, -35, H + 3, -27, 3, 5, 54, c);
    pier(g, 32, H + 3, -27, 3, 5, 54, c);
    pier(g, -12, H + 8, 27, 24, 4, 3, c);
    g.box(-13, H + 12, 26.5, 26, 1.4, 4, STONE, TRIM);
    g.box(-13, 15.5, 30, 26, 1.6, 8, 0x3a4468);
    waterTank(g, -14, H + 3, -12, 9);
    g.box(0, H + 3, -4, 11, 7, 10, 0xb9c2d8, TRIM);
    return H + 33;
  },

  rowhouse(g, b) {
    const H = 34 + b.up * 0.7;
    // Three narrow houses side by side.
    for (let q = 0; q < 3; q++) {
      const w = 23, x = -35 + q * 23.5, c = BRICKS[(b.hash + q) % BRICKS.length], eave = H + [0, 7, 3][q];
      bricks(g, b, x, 0, -26, w, eave, 50, c, b.wall, q * 0.13);
      g.box(x - 0.6, eave, -27, w + 1.2, 2.5, 52.6, WHITE, TRIM).box(x + 1, eave - 3, 24, w - 2, 1.4, 1.6, WHITE)
        .box(x + 6, 0, 24, 11, 3.4, 6, STONE, TRIM).box(x + 6, 0, 30, 11, 1.7, 3, STONE, TRIM)
        .box(x + 5, 16, 24, 13, 1.6, 4, WHITE, TRIM);
      pier(g, x + 3, eave + 2.5, -18, 6, 11, 7, c);
      g.box(x + 2.4, eave + 13.5, -18.6, 7.2, 1.6, 8.2, STONE, TRIM);
      if (q === 1) sapling(g, x + 13, eave + 2.5, 8, GREENS[1]);
    }
    return H + 26;
  },

  walkup(g, b) {
    const c = tone(b, BRICKS), H = 46 + b.up, iron = 0x2c3454;
    bricks(g, b, -31, 0, -29, 62, H, 58, c, b.wall);
    g.box(-32, 17, -30, 64, 1.8, 60, STONE, TRIM);
    cornice(g, H - 1, 62, 58, STONE);
    g.box(-33.5, H + 2, -31.5, 67, 2, 63, WHITE, TRIM);
    // A fire escape: landings with rails, and a stair from each to the next.
    const flights = Math.floor((H - 30) / 11);
    for (let q = 0; q <= flights; q++) {
      const y = 24 + q * 11;
      g.box(-4, y, 29, 30, 1, 6, iron);
      for (let i = 0; i < 3; i++) g.box(-4 + i * 14.5, y + 1, 34, 1, 4, 1, iron);
      g.box(-4, y + 4.4, 34, 30, 1, 1, iron);
      if (q < flights) for (let i = 0; i < 11; i++) g.box(q % 2 ? 20 - i * 1.9 : -1 + i * 1.9, y + 1 + i, 31, 3, 1, 2.4, iron);
    }
    awning(g, -30, 15, 29, 20, TEAL);
    waterTank(g, 10, H + 4, -8, 9);
    g.box(24, H + 4, 0, 6, 7, 10, 0xb9c2d8, TRIM);
    return H + 34;
  },

  corner(g, b) {
    const c = tone(b, BRICKS), H = 34 + b.up * 0.8, lamp = b.shut ? 0 : 0.5;
    // The shop: glass and a door, under its sign.
    storey(g, b, -33, 0, -29, 66, 17, 60, 0x33507a, b.shut ? KIND.boards : KIND.glass);
    g.box(-8, 0, 31, 16, 15, 1, b.shut ? 0x6a4a34 : 0xffe9a8, glow(lamp))
      .box(-34, 17, -30, 68, 5, 62, WHITE, TRIM).box(-24, 17.6, 32, 48, 3.8, 1, TEAL, glow(lamp * 0.7));
    bricks(g, b, -32, 22, -28, 64, H, 58, c);
    awning(g, -32.5, 14, 32, 25, CORAL);
    awning(g, 7.5, 14, 32, 25, CORAL);
    for (let q = 0; q < 8; q++) g.box(-32 + q * 8, 19 + H, 30, 4, 3, 1.4, WHITE, TRIM);
    cornice(g, 22 + H, 64, 58, STONE);
    pier(g, -26, 25 + H, -20, 8, 14, 8, c);
    g.box(-27, 39 + H, -21, 10, 2, 10, STONE, TRIM);
    g.box(-8, 25 + H, -18, 30, 2, 34, 0x5cb85a);
    sapling(g, 14, 27 + H, -8, GREENS[0]);
    sapling(g, 0, 27 + H, 8, GREENS[2]);
    return H + 48;
  },

  school(g, b) {
    const c = tone(b, BRICKS), H = 32 + b.up * 0.7, roof = tone(b, [0x4a5a8a, 0x3f7a78, 0x6a5a7a]);
    bricks(g, b, -36, 0, -26, 72, H, 48, c);
    g.box(-37, 0, -27, 74, 4, 50, STONE, TRIM);
    cornice(g, H, 72, 48, WHITE, 0, -2);
    roofAlong(g, H + 3, 72, 48, 18, roof, -2);
    // The porch bay, with the door, under a pediment.
    bricks(g, b, -14, 0, 20, 28, H + 8, 12, c, b.wall);
    g.box(-15, H + 8, 19, 30, 2, 14, WHITE, TRIM);
    pediment(g, H + 10, 30, 14, 12, WHITE, 26);
    doorSteps(g, 22, 32);
    // A bell tower.
    const y = H + 19;
    bricks(g, b, -8, y - 6, -10, 16, 14, 16, c);
    g.box(-9, y + 8, -11, 18, 2, 18, WHITE, TRIM);
    for (const [u, v] of [[-8, -10], [5.5, -10], [-8, 3.5], [5.5, 3.5]]) g.box(u, y + 10, v, 2.5, 10, 2.5, WHITE, TRIM);
    g.lathe(0, y + 11, -2, [[0, 4.6, GOLD], [2, 4, GOLD], [7, 2, GOLD], [8, 0, GOLD]], 8);
    g.lathe(0, y + 20, -2, [[0, 14, roof], [12, 0, roof]], 4);
    return y + 34;
  },

  deco(g, b) {
    const c = tone(b, BRICKS), H = 44 + b.up, y = 30.5 + H;
    bricks(g, b, -33, 0, -31, 66, 28, 62, c, b.wall);
    g.box(-34, 28, -32, 68, 2.5, 64, STONE, TRIM);
    bricks(g, b, -26, 30.5, -25, 52, H, 50, c);
    // Stone ribs up the shaft.
    for (const x of [-26.8, -9.5, 6.5, 23.8]) g.box(x, 30.5, 24, 3, H + 5, 2, STONE, TRIM).box(x, 30.5, -26, 3, H + 5, 2, STONE, TRIM);
    for (const z of [-25.8, -1.5, 22.8]) g.box(25, 30.5, z, 2, H + 5, 3, STONE, TRIM).box(-27, 30.5, z, 2, H + 5, 3, STONE, TRIM);
    // It steps in twice to a crown.
    g.box(-26, y, -25, 52, 2, 50, STONE, TRIM);
    bricks(g, b, -17, y, -16, 34, 18, 32, c);
    g.box(-18, y + 18, -17, 36, 2.5, 34, STONE, TRIM);
    bricks(g, b, -10, y + 20, -9, 20, 9, 18, c);
    g.box(-11, y + 29, -10, 22, 2, 20, TEAL, glow(b.shut ? 0 : 0.5));
    g.lathe(0, y + 31, 0, [[0, 11, 0x3f8f86], [6, 6, 0x3f8f86], [10, 1, 0x3f8f86], [22, 0.6, SILVER]], 4);
    return y + 54;
  },

  apartments(g, b) {
    const shape = b.hash % 4, c = tone(b, [0xc8705a, 0x5a9a8a, 0x7a8cc8, 0xd0a45a, 0xa87a98, 0x8aa06a]);
    if (shape === 0) {
      // A block with balconies.
      const H = 38 + b.up;
      base(g, b, 62, H, 58, c);
      cornice(g, H, 62, 58, WHITE);
      for (let q = 0; q < (H - 28) / 11; q++) g.box(12, 25 + q * 11, 29, 15, 1.2, 5, 0x3a4468).box(12, 26 + q * 11, 33.4, 15, 4, 0.7, 0x3a4468);
      awning(g, -28, 15, 29, 25, CORAL);
      return rooftop(g, b, H + 3, 62, 58);
    }
    if (shape === 1) {
      // Three narrow houses side by side.
      const H = 34 + b.up * 0.7;
      [c, WHITE, 0x7a8cc8].forEach((color, q) => {
        const x = -35 + q * 23.5, w = 23, eave = H + (q % 2) * 8;
        g.box(x, 0, -26, w, eave, 52, color, [b.wall, b.seed + q * 0.1, b.lit, 0.3], ROOF);
        for (let s = 0; s < 6; s++) g.box(x + s * 1.9, eave + s * 2, -27, w - s * 3.8, 2, 54, s % 2 ? 0xa84a3a : 0x9a4034, TRIM);
        g.box(x + 3, eave + 4, -14, 4, 12, 5, 0x8a5a4a);
      });
      return H + 26;
    }
    if (shape === 2) {
      // Three tiers, each narrower.
      const H = 40 + b.up;
      base(g, b, 64, 28, 64, c);
      storey(g, b, -25, 28, -25, 50, H - 14, 50, c);
      cornice(g, 27, 64, 64, STONE);
      cornice(g, H + 14, 50, 50, STONE);
      storey(g, b, -16, H + 17, -16, 32, 16, 32, c);
      return rooftop(g, b, H + 33, 32, 32);
    }
    // A block with a lower wing and a tree in its corner.
    const H = 46 + b.up;
    storey(g, b, -31, 0, -31, 62, H, 40, c, b.wall);
    storey(g, b, -31, 0, 9, 34, H - 14, 22, c, b.wall);
    cornice(g, H, 62, 40, WHITE, 0, -11);
    cornice(g, H - 14, 34, 22, WHITE, -14, 20);
    for (let q = 0; q < (H - 30) / 11; q++) g.box(8, 24 + q * 11, 9, 18, 1.4, 6, WHITE, TRIM).box(8, 25 + q * 11, 14, 18, 4, 0.8, 0x7cc7ff);
    sapling(g, 18, 0, 24, GREENS[0]);
    return rooftop(g, b, H + 3, 40, 34, b.hash >>> 2);
  },
};

// ── What the room's state adds ─────────────────────────────────────────────

/** Members only: a fence round the plot, with a gate before the door. */
function fence(g) {
  for (let q = 0; q <= 8; q++) {
    for (const edge of [-44, 42.5]) {
      for (const along of [0, 1]) {
        if (edge > 0 && along && q === 4) continue;
        const at = -44 + q * 10.8;
        g.box(along ? at : edge, 0, along ? edge : at, 1.6, 10, 1.6, SILVER);
      }
    }
  }
  for (const y of [4, 8]) {
    g.box(-44, y, -44, 88, 1.2, 1.2, 0x8fb0ff).box(-44, y, -44, 1.2, 1.2, 88, 0x8fb0ff).box(42.8, y, -44, 1.2, 1.2, 88, 0x8fb0ff)
      .box(-44, y, 42.8, 36, 1.2, 1.2, 0x8fb0ff).box(8, y, 42.8, 36, 1.2, 1.2, 0x8fb0ff);
  }
}

/** The rectangle of ground, `{ x0, x1, z0, z1 }` in tiles from the middle of the plot, that
 * what is drawn lower than a robot takes. */
function groundOf(geo) {
  const ground = { x0: 0, x1: 0, z0: 0, z1: 0 };
  for (let i = 0; i < geo.position.length; i += 3) {
    if (geo.position[i + 1] >= TILE) continue;
    const x = geo.position[i] / TILE, z = geo.position[i + 2] / TILE;
    ground.x0 = Math.min(ground.x0, x);
    ground.x1 = Math.max(ground.x1, x);
    ground.z0 = Math.min(ground.z0, z);
    ground.z1 = Math.max(ground.z1, z);
  }
  return ground;
}

/**
 * The building of `room` (`{ name, agents, private, secure, paused }`, `agents` not counting the
 * Operator; a system room's `title` is its sign): `{ type, size, geo, moving, height, ground }`. `moving` lists the parts
 * that are drawn on their own, `{ move, geo, at, turn?, phase? }`; `height` is its top, in
 * tiles; `ground` is where its walls, steps and fence stand.
 */
export function buildingFor(room) {
  if (isStadium(room)) {
    const geo = stadium();
    return { type: 'stadium', sign: room.title ?? room.name, size: SIZES.length - 1,
      geo, moving: [], height: 61 / TILE, ground: groundOf(geo) };
  }
  if (isMansion(room)) {
    const geo = mansion();
    return { type: 'mansion', sign: room.title ?? room.name, size: SIZES.length - 1,
      geo, moving: [], height: MANSION_HEIGHT / TILE, ground: groundOf(geo) };
  }
  const hash = seedOf(room.name), type = typeFor(room.name, room.secure), size = sizeFor(room.agents ?? 0);
  const { wide, rise } = SIZES[size], shut = !!room.paused;
  const b = {
    hash, wide, shut, seed: (hash % 97) / 97, up: rise + ((hash >>> 6) % 3) * 4,
    lit: shut ? 0 : 0.7, wall: shut ? KIND.boards : KIND.wall,
  };
  const geo = new Geo(), moving = [];
  let height = DRAW[type](widened(geo, wide), b, moving);
  // What was drawn so far is as wide as the building; what never moves joins its walls.
  for (const part of moving) part.wide = wide;
  for (let i = moving.length - 1; i >= 0; i--) {
    const { move, geo: piece, at: [x, y, z], turn = 0 } = moving[i];
    if (move !== 'still') continue;
    geo.add(piece.scale(wide).place(turn, x * wide, z * wide).lift(y));
    moving.splice(i, 1);
  }
  if (room.private || room.secure) fence(geo);
  return { type, size, geo, moving, height: height / TILE, ground: groundOf(geo) };
}
