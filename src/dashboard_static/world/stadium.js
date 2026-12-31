// The league's open bowl and its hall share their team colours, crown and lights.
// All parts join the existing building, floor or wall batch.
import { Geo, TILE, NAVY, TEAL, CORAL, GOLD, SILVER, WHITE, glow } from './geo.js';

const INK = 0x0a1030, BLUE = 0x3454ae, SKY = 0x78cbff;
const lit = glow(0.55);

// A stepped gold crown in the plane of the playing surface.
function crown(g, x, y, z, unit) {
  const bar = (a, b, w, h) => g.box(x + a * unit, y, z + b * unit, w * unit, 0.5, h * unit, GOLD, lit);
  bar(-4, 2, 8, 1);
  bar(-4, -1, 8, 2);
  bar(-5, -3, 2, 3);
  bar(3, -3, 2, 3);
  bar(-1, -4, 2, 4);
}

function floodlights(g, x, y, z, team) {
  g.box(x - 10, y, z - 2, 20, 11, 4, INK).box(x - 10, y + 11, z - 2, 20, 2, 4, team, lit);
  for (let i = 0; i < 4; i++) for (let j = 0; j < 2; j++) {
    g.box(x - 9 + i * 4.8, y + 1.3 + j * 5, z + 2, 3, 3.2, 1, WHITE, glow(0.48));
  }
}

// The scoreboard uses one quad per lit pixel, no texture or font atlas.
const LETTERS = {
  L: '8888e', E: 'e8c8e', A: '4aeaa', D: 'caaac', R: 'caaca',
  S: 'e8e2e', G: 'e8aae', U: 'aaaae',
};
function scoreboard(g) {
  g.box(-32, 32, -34, 64, 21, 4, INK).box(-32, 53, -34, 64, 2, 4, GOLD, lit);
  for (const side of [-1, 1]) {
    g.box(side * 26 - 2, 20, -34, 4, 12, 4, SILVER);
    g.box(side * 30 - 1, 33, -30, 2, 19, 1, side < 0 ? CORAL : TEAL, lit);
  }
  ['LEADERS', 'LEAGUE'].forEach((word, row) => {
    const u = 1.55;
    [...word].forEach((letter, i) => {
      [...LETTERS[letter]].forEach((bits, j) => {
        for (let k = 0; k < 3; k++) {
          if (!(parseInt(bits, 16) & (8 >> k))) continue;
          const x = (4 * i + k - 2 * word.length + 0.5) * u, y = 51.5 - row * 9.5 - j * u;
          g.quad([x, y, -29], [x, y - u, -29], [x + u, y - u, -29], [x + u, y, -29], [0, 0, 1], 1, 1, row ? GOLD : WHITE, lit);
        }
      });
    });
  });
}

/** Exterior in art units. The profile runs up the glass shell, across the visor,
 * down the stands and onto the court. The opening is visible from above. */
export function stadium() {
  const g = new Geo().lathe(0, 0, 0, [
    [1, 34, NAVY], [6, 35, TEAL, lit], [8, 35, INK], [15, 38, SKY, lit],
    [17, 38, BLUE], [21, 41, GOLD, lit], [23, 41, SILVER], [26, 39, WHITE],
    [27, 33, TEAL, lit], [27, 31, NAVY], [22, 31, CORAL], [22, 28, INK],
    [19, 28, BLUE], [19, 25, INK], [16, 25, TEAL], [16, 22, NAVY],
    [13, 22, WHITE], [13, 21, 0x168276], [13, 0],
  ], 32);
  for (let i = 0; i < g.position.length; i += 3) g.position[i] *= 1.75;
  for (let k = 0; k < 24; k++) {
    const a = k * Math.PI / 12;
    g.box(63 * Math.sin(a) - 1.5, 2, 36 * Math.cos(a) - 1.5, 3, 16, 3, SILVER);
  }
  // Centre circle and goal boxes on the turf.
  g.lathe(0, 13.1, 0, [[0, 18, WHITE], [0, 16.5, NAVY], [0, 0]], 24);
  crown(g, 0, 13.2, 0, 2.5);
  for (const s of [-1, 1]) {
    const team = s < 0 ? CORAL : TEAL;
    g.box(s * 24 - 0.7, 13.1, -9, 1.4, 0.2, 18, WHITE);
    for (const end of [-1, 1]) {
      g.box(s * 28 - 4, 13.1, end * 9 - 0.7, 8, 0.2, 1.4, WHITE);
      const x = s * 63, z = end * 30, top = end < 0 ? 48 : 34;
      g.box(x - 3, 1, z - 3, 6, top, 6, NAVY).box(x - 1, 2, z + 3, 2, top - 2, 1, team, lit);
      floodlights(g, x, top, z, team);
    }
    g.box(s * 13 - 2, 1, 34, 4, 15, 9, team, lit);
  }
  g.box(-11, 1, 35, 22, 14, 5, INK).box(-17, 16, 34, 34, 2, 10, GOLD, lit)
    .box(-14, 1, 40, 28, 2, 6, SILVER).box(-12, 3, 40, 24, 2, 4, WHITE);
  scoreboard(g);
  return g;
}

/** Lit courts and individual podium seats at the hall's usual robot coordinates. */
export function courts(size, seats) {
  const h = size.half * TILE, r = size.table * TILE;
  const g = new Geo().box(-h - 5, -9, -h - 5, h * 2 + 10, 9, h * 2 + 10, INK, undefined, undefined, NAVY);
  for (const t of size.tables) {
    const x = t.x * TILE, z = t.z * TILE;
    g.lathe(x, 0, z, [[0, r + 24, BLUE], [1, r + 24, SKY, lit], [1, r + 22, INK],
      [1, r, BLUE], [7, r, TEAL, lit], [9, r, WHITE], [9, r - 2, 0x17877e],
      [9, 18, WHITE], [9, 16, NAVY], [9, 0]], 32);
    crown(g, x, 9.1, z, 2.4);
    for (const s of [-1, 1]) {
      g.box(x - 1, 9, z + (s < 0 ? 2 - r : 18), 2, 0.25, r - 20, WHITE);
    }
  }
  for (const { x, z, color } of seats) {
    g.lathe(x * TILE, 0, z * TILE, [[0, 9, INK], [4, 9, color, lit], [6, 9, color]], 8);
  }
  return g.box(-15, 0, h - 15, 30, 1, 19, TEAL, lit);
}

/** Retractable banks of team seats. The rear centre stays clear for the topic screen. */
export function stands(w, half) {
  const g = new Geo(), gap = w === 0 ? 57 : w === 2 ? 18 : 0;
  for (const s of [-1, 1]) {
    const team = s < 0 ? CORAL : TEAL, x = s < 0 ? -half : gap, width = half - gap;
    g.box(x, 0, -5, width, 42, 5, NAVY).box(x, 42, -5, width, 2, 6, team, lit);
    for (let row = 0; row < 3; row++) {
      const y = 8 + row * 10, z = 12 - row * 6;
      g.box(x, 0, z, width, y, 6, BLUE, undefined, undefined, SILVER);
      for (let i = 2; i < width - 8; i += 11) {
        g.box(x + i, y, z, 8, 6, 3, team).box(x + i, y, z + 3, 8, 2, 3, team);
      }
    }
    floodlights(g, s * (half - 20), 44, -2, team);
  }
  if (w === 0) g.box(-57, 0, -5, 114, 64, 5, BLUE).box(-57, 64, -5, 114, 2, 6, GOLD, lit);
  return g;
}
