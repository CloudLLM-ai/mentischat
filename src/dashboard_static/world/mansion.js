// The Chiefs-Mansion neoclassical estate exterior and its oval office hall interior.
// Pure geometry in art units (geo.js), joining the existing building, floor and wall batches
// with zero extra draw calls. Generic neoclassical styling only (no seals, insignia or text).
import { Geo, KIND, TILE, TEAL, GOLD, SILVER, CORAL, WHITE, glow } from './geo.js';
import { BIG_SCREEN } from './topics.js';

// Exterior neoclassical palette (brand = 0 so marble stays crisp white and lawn lush green).
const MARBLE = 0xf7f5ee;
const LIMESTONE = 0xe6e1d3;
const SHADE = 0xd6d0c0;
const ROOF_SLATE = 0xcfcac0;
const SHUTTER = 0x26384d;
const GLASS_WARM = 0xffe8a6;
const GLASS_COOL = 0x90cce8;
const DOOR_WOOD = 0x3b2a1e;
const LAWN = 0x3c9a52;
const LAWN_STRIPE = 0x47aa5c;
const HEDGE = 0x2c7840;
const DRIVE = 0xd9d3c3;
const DRIVE_EDGE = 0xc2bba9;
const IRON = 0x1e263a;
const WATER = 0x2a90c0;
const JET = 0xe8f9ff;
const FLAG_BLUE = 0x22448a;
const FLAG_GOLD = 0xf0c244;

// Interior Oval Office palette.
const WALL_CREAM = 0xefe7d2;
const WAINSCOT = 0xf6f3ea;
const CROWN_WHITE = 0xfaf8f2;
const PARQUET = 0xa87646;
const PARQUET_TRIM = 0x7a502c;
const MAHOGANY = 0x5c341d;
const MAHOGANY_DARK = 0x3d2112;
const LEATHER = 0x2e241f;
const BRASS = 0xdeb446;
const RUG_IVORY = 0xf4ebd0;
const RUG_NAVY = 0x1f3566;
const RUG_GOLD = 0xdcb24c;
const SOFA_CREAM = 0xe8d9b4;
const SOFA_SHADE = 0xd8c394;
const DRAPE = 0xdcc488;
const DRAPE_DEEP = 0xb99a56;
const HEARTH_DARK = 0x181c28;
const EMBER = 0xff7b36;
const BOOKS = [0x9c3832, 0x2c5a8a, 0x3b7a52, 0xc89a38, 0x6c488a];
const LID = 0x2a3464;
const INK = 0x1a2148;

/** Top of the exterior flagpole in art units. */
export const MANSION_HEIGHT = 67;

// ── Shared exterior helpers ────────────────────────────────────────────────

/** A vertical flat quad facing +z (`dir = 1`) or -z (`dir = -1`) at depth `z`. */
function faceZ(g, x0, x1, y0, y1, z, dir, color, paint) {
  const w = Math.abs(x1 - x0), h = Math.abs(y1 - y0);
  if (dir > 0) g.quad([x0, y1, z], [x0, y0, z], [x1, y0, z], [x1, y1, z], [0, 0, 1], w, h, color, paint);
  else g.quad([x1, y1, z], [x1, y0, z], [x0, y0, z], [x0, y1, z], [0, 0, -1], w, h, color, paint);
}

/** A vertical flat quad facing +x (`dir = 1`) or -x (`dir = -1`) at `x`. */
function faceX(g, z0, z1, y0, y1, x, dir, color, paint) {
  const w = Math.abs(z1 - z0), h = Math.abs(y1 - y0);
  if (dir > 0) g.quad([x, y1, z1], [x, y0, z1], [x, y0, z0], [x, y1, z0], [1, 0, 0], w, h, color, paint);
  else g.quad([x, y1, z0], [x, y0, z0], [x, y0, z1], [x, y1, z1], [-1, 0, 0], w, h, color, paint);
}

/** A tall neoclassical window with dark shutters, white sill and optional pediment hood, drawn
 * with minimal quads proud of a facade at `z`. */
function tallWindowZ(g, cx, y0, h, z, dir, warm, ped) {
  const dz = dir * 0.35, zGlass = z + dz, zTrim = z + dir * 0.55;
  const hw = 1.85, sw = 1.45;
  // Glass pane and dark flanking shutters.
  faceZ(g, cx - hw, cx + hw, y0, y0 + h, zGlass, dir, warm ? GLASS_WARM : GLASS_COOL, glow(warm ? 0.34 : 0.16));
  faceZ(g, cx - hw - sw - 0.15, cx - hw - 0.15, y0, y0 + h, zTrim, dir, SHUTTER);
  faceZ(g, cx + hw + 0.15, cx + hw + sw + 0.15, y0, y0 + h, zTrim, dir, SHUTTER);
  // Crisp white sill and lintel.
  faceZ(g, cx - hw - 0.5, cx + hw + 0.5, y0 - 0.8, y0, zTrim, dir, LIMESTONE);
  faceZ(g, cx - hw - 0.7, cx + hw + 0.7, y0 + h, y0 + h + 0.9, zTrim, dir, LIMESTONE);
  if (ped) {
    // Stepped triangular classical window hood on the piano nobile.
    faceZ(g, cx - hw + 0.3, cx + hw - 0.3, y0 + h + 0.9, y0 + h + 1.8, zTrim, dir, MARBLE);
  }
}

/** Side-wall tall window with shutters facing ±x. */
function tallWindowX(g, cz, y0, h, x, dir, warm) {
  const xGlass = x + dir * 0.35, xTrim = x + dir * 0.55;
  const hw = 1.85, sw = 1.4;
  faceX(g, cz - hw, cz + hw, y0, y0 + h, xGlass, dir, warm ? GLASS_WARM : GLASS_COOL, glow(warm ? 0.3 : 0.16));
  faceX(g, cz - hw - sw - 0.15, cz - hw - 0.15, y0, y0 + h, xTrim, dir, SHUTTER);
  faceX(g, cz + hw + 0.15, cz + hw + sw + 0.15, y0, y0 + h, xTrim, dir, SHUTTER);
  faceX(g, cz - hw - 0.5, cz + hw + 0.5, y0 - 0.8, y0, xTrim, dir, LIMESTONE);
  faceX(g, cz - hw - 0.6, cz + hw + 0.6, y0 + h, y0 + h + 0.8, xTrim, dir, LIMESTONE);
}

/** A classical white column with plinth base, tapered shaft and capital. */
function column(g, x, y0, z, h, r = 1.4) {
  g.lathe(x, y0, z, [
    [0, r * 1.28, LIMESTONE],
    [1.8, r, MARBLE],
    [h - 1.8, r * 0.86, MARBLE],
    [h, r * 1.28, LIMESTONE],
  ], 7);
}

/** A horizontal balustrade run along X (`alongX = true`) or Z (`alongX = false`). */
function balustrade(g, x0, z0, length, y0, height, alongX) {
  const rail = 1.0, thick = 1.4, count = Math.max(2, Math.floor(length / 7.5));
  if (alongX) {
    g.box(x0, y0, z0 - thick / 2, length, rail, thick, LIMESTONE)
      .box(x0, y0 + height - rail, z0 - thick / 2, length, rail, thick, MARBLE);
    for (let i = 0; i <= count; i++) {
      const px = x0 + (length * i) / count;
      const w = i === 0 || i === count ? 1.8 : 0.9;
      g.box(px - w / 2, y0 + rail, z0 - w / 2, w, height - rail * 2, w, i === 0 || i === count ? LIMESTONE : MARBLE);
    }
  } else {
    g.box(x0 - thick / 2, y0, z0, thick, rail, length, LIMESTONE)
      .box(x0 - thick / 2, y0 + height - rail, z0, thick, rail, length, MARBLE);
    for (let i = 0; i <= count; i++) {
      const pz = z0 + (length * i) / count;
      const w = i === 0 || i === count ? 1.8 : 0.9;
      g.box(x0 - w / 2, y0 + rail, pz - w / 2, w, height - rail * 2, w, i === 0 || i === count ? LIMESTONE : MARBLE);
    }
  }
}

/** A semicircular / elliptical ribbon slab (top + outer wall + inner wall) on the +z side of `(0, z0)`. */
function semiArc(g, z0, rxIn, rzIn, rxOut, rzOut, y0, y1, segments, color, topColor = color) {
  const step = Math.PI / segments;
  for (let i = 0; i < segments; i++) {
    const a0 = i * step, a1 = (i + 1) * step, mid = (a0 + a1) / 2;
    const c0 = Math.cos(a0), s0 = Math.sin(a0), c1 = Math.cos(a1), s1 = Math.sin(a1);
    const ox0 = rxOut * c0, oz0 = z0 + rzOut * s0, ox1 = rxOut * c1, oz1 = z0 + rzOut * s1;
    const ix0 = rxIn * c0, iz0 = z0 + rzIn * s0, ix1 = rxIn * c1, iz1 = z0 + rzIn * s1;
    const outN = [Math.cos(mid), 0, Math.sin(mid)];
    const wOut = Math.hypot(ox1 - ox0, oz1 - oz0);
    // Outer wall.
    g.quad([ox0, y1, oz0], [ox0, y0, oz0], [ox1, y0, oz1], [ox1, y1, oz1], outN, wOut, y1 - y0, color);
    // Top face.
    g.quad([ix0, y1, iz0], [ox0, y1, oz0], [ox1, y1, oz1], [ix1, y1, iz1], [0, 1, 0], wOut, Math.max(1, rxOut - rxIn), topColor);
    if (rxIn > 0.01) {
      g.quad([ix1, y1, iz1], [ix1, y0, iz1], [ix0, y0, iz0], [ix0, y1, iz0], [-outN[0], 0, -outN[2]], wOut, y1 - y0, SHADE);
    }
  }
}

/** Curved pale-stone carriage driveway sweeping across the front lawn around the fountain. */
function driveway(g) {
  const y = 2.02;
  // Horseshoe arc curving from left & right front lawn around the fountain to the South Portico.
  const segs = 16, zCenter = 43.5, rxIn = 27, rzIn = 22.5, rxOut = 35, rzOut = 28.5;
  for (let i = 0; i < segs; i++) {
    const a0 = Math.PI + (Math.PI * i) / segs;
    const a1 = Math.PI + (Math.PI * (i + 1)) / segs;
    const c0 = Math.cos(a0), s0 = Math.sin(a0), c1 = Math.cos(a1), s1 = Math.sin(a1);
    const ix0 = rxIn * c0, iz0 = zCenter + rzIn * s0;
    const ix1 = rxIn * c1, iz1 = zCenter + rzIn * s1;
    const ox0 = rxOut * c0, oz0 = zCenter + rzOut * s0;
    const ox1 = rxOut * c1, oz1 = zCenter + rzOut * s1;
    g.quad([ox0, y, oz0], [ix0, y, iz0], [ix1, y, iz1], [ox1, y, oz1], [0, 1, 0], 6, 6, DRIVE);
    // Subtle outer kerb line.
    const kx0 = (rxOut + 0.9) * c0, kz0 = zCenter + (rzOut + 0.9) * s0;
    const kx1 = (rxOut + 0.9) * c1, kz1 = zCenter + (rzOut + 0.9) * s1;
    g.quad([kx0, y - 0.04, kz0], [ox0, y - 0.04, oz0], [ox1, y - 0.04, oz1], [kx1, y - 0.04, kz1], [0, 1, 0], 6, 1, DRIVE_EDGE);
  }
  // Ceremonial entry apron from the central front gate to the fountain ring.
  g.box(-6.5, 1.9, 39.2, 13, 0.16, 7.2, DRIVE);
  // Circular limestone apron around the front fountain.
  g.lathe(0, 1.95, 31.5, [[0, 11.4, DRIVE], [0.1, 11.4, DRIVE]], 16);
}

/** Low stone-and-iron perimeter fence surrounding the estate, with a wide open front gate. */
function estateFence(g) {
  const xL = -75.5, xR = 75.5, zB = -44.8, zF = 44.5, gate = 9.8;
  // Low stone base curb (broken at the front gate).
  g.box(xL, 1.6, zB, xR - xL, 1.8, 1.4, LIMESTONE)
    .box(xL, 1.6, zB, 1.4, 1.8, zF - zB + 1.4, LIMESTONE)
    .box(xR - 1.4, 1.6, zB, 1.4, 1.8, zF - zB + 1.4, LIMESTONE)
    .box(xL, 1.6, zF, -gate - xL, 1.8, 1.4, LIMESTONE)
    .box(gate, 1.6, zF, xR - gate, 1.8, 1.4, LIMESTONE);
  // Horizontal iron rails.
  for (const ry of [4.2, 6.8]) {
    g.box(xL, ry, zB + 0.35, xR - xL, 0.7, 0.7, IRON)
      .box(xL + 0.35, ry, zB, 0.7, 0.7, zF - zB + 1.0, IRON)
      .box(xR - 1.05, ry, zB, 0.7, 0.7, zF - zB + 1.0, IRON)
      .box(xL, ry, zF + 0.35, -gate - xL, 0.7, 0.7, IRON)
      .box(gate, ry, zF + 0.35, xR - gate, 0.7, 0.7, IRON);
  }
  // Evenly spaced iron fence posts along all four edges.
  for (let x = xL; x <= xR + 0.1; x += 15) {
    g.box(x - 0.45, 3.2, zB + 0.25, 0.9, 4.6, 0.9, IRON);
    if (Math.abs(x) > gate + 1) g.box(x - 0.45, 3.2, zF + 0.25, 0.9, 4.6, 0.9, IRON);
  }
  for (let z = zB + 15; z < zF - 4; z += 15) {
    g.box(xL + 0.25, 3.2, z - 0.45, 0.9, 4.6, 0.9, IRON)
      .box(xR - 1.15, 3.2, z - 0.45, 0.9, 4.6, 0.9, IRON);
  }
  // Monumental stone gate piers with ball finials and open wrought-iron gate leaves.
  for (const s of [-1, 1]) {
    const px = s * (gate + 1.2);
    g.box(px - 1.6, 1.6, zF - 1.0, 3.2, 7.6, 3.2, LIMESTONE)
      .box(px - 1.9, 9.2, zF - 1.3, 3.8, 1.0, 3.8, MARBLE)
      .box(px - 0.9, 10.2, zF - 0.3, 1.8, 1.6, 1.8, MARBLE);
    // Open gate leaf swung inward so the central approach stays unobstructed.
    g.box(s * (gate - 0.5) - 0.35, 3.2, zF - 5.2, 0.7, 4.5, 5.2, IRON);
  }
}

/**
 * Exterior of Chiefs-Mansion in art units, fitting within `[-78, 78] × [0, 67] × [-47, 47]`.
 * Neoclassical three-storey white residence with wings, tall windows & shutters, rounded south
 * portico (+z) with columns & balcony, columned north portico (-z) with triangular pediment,
 * flat roof with balustrade & generic flying flag, green lawn, front fountain, curved driveway,
 * and low perimeter fence with front gate.
 */
export function mansion() {
  const g = new Geo();

  // 1. Manicured green estate lawn sitting cleanly over the stone footer (y = 1.4).
  g.box(-76.5, 1.45, -45.5, 153, 0.45, 91, LAWN);
  for (let i = -3; i <= 3; i += 2) {
    g.box(-72, 1.91, 10 + i * 9, 144, 0.05, 4.5, LAWN_STRIPE);
  }

  // 2. Curved driveway and circular front fountain at (0, z = 31.5).
  driveway(g);
  g.lathe(0, 2.0, 31.5, [
    [0, 9.0, LIMESTONE],
    [1.8, 9.0, LIMESTONE],
    [1.8, 7.9, LIMESTONE],
    [2.4, 7.9, LIMESTONE],
    [2.4, 7.1, WATER, [KIND.water]],
    [2.5, 7.1, WATER, [KIND.water]],
  ], 16);
  g.lathe(0, 2.4, 31.5, [
    [0, 2.5, LIMESTONE],
    [3.0, 1.4, LIMESTONE],
    [3.8, 3.6, MARBLE],
    [4.6, 3.2, MARBLE],
    [5.0, 1.1, JET, glow(0.45)],
    [8.2, 0.45, JET, glow(0.6)],
    [9.2, 0, WHITE, glow(0.6)],
  ], 10);

  // 3. Low perimeter fence with front gate and trimmed hedges flanking the estate.
  estateFence(g);
  for (const s of [-1, 1]) {
    g.box(s * 57 - 10, 1.9, -2, 20, 3.2, 4.2, HEDGE)
      .box(s * 60 - 6, 1.9, 10, 12, 2.8, 3.6, HEDGE);
  }

  // 4. Main three-storey neoclassical mansion body (x in [-45, 45], z in [-29, 3], y in [2, 43]).
  g.box(-46.5, 1.8, -30.2, 93, 3.2, 34.4, LIMESTONE);
  g.box(-45, 5, -29, 90, 35, 32, MARBLE);
  // Classical belt stringcourses between the three storeys and deep crowning entablature/cornice.
  g.box(-45.8, 16.4, -29.8, 91.6, 1.2, 33.6, LIMESTONE)
    .box(-45.8, 28.4, -29.8, 91.6, 1.2, 33.6, LIMESTONE)
    .box(-46.2, 40, -30.2, 92.4, 1.6, 34.4, SHADE)
    .box(-47.2, 41.6, -31.2, 94.4, 1.6, 36.4, LIMESTONE, undefined, undefined, MARBLE);
  // Flat roof deck inside the balustrade.
  g.box(-44, 43.2, -28, 88, 0.6, 30, ROOF_SLATE);
  // Corner pilasters.
  for (const px of [-45.5, 43.5]) {
    for (const pz of [-29.5, 1.5]) g.box(px, 5, pz, 2.0, 35, 2.0, LIMESTONE);
  }

  // 5. Classical West & East colonnade wings (x in [-68, -45] and [45, 68]).
  for (const s of [-1, 1]) {
    const wx = s < 0 ? -67.5 : 45;
    g.box(wx - 0.5, 1.8, -23.5, 23.5, 2.8, 19, LIMESTONE)
      .box(wx, 4.6, -23, 22.5, 13.4, 18, MARBLE)
      .box(wx - 0.6, 18, -23.6, 23.7, 1.4, 19.2, LIMESTONE)
      .box(wx + 1, 19.4, -22, 20.5, 0.4, 16, ROOF_SLATE);
    balustrade(g, wx + 0.5, -5.4, 21.5, 19.4, 2.6, true);
    balustrade(g, wx + 0.5, -22.6, 21.5, 19.4, 2.6, true);
    balustrade(g, s < 0 ? -67.1 : 67.1, -22.6, 17.2, 19.4, 2.6, false);
    for (const offset of [5.5, 11.5, 17.5]) {
      tallWindowZ(g, wx + offset, 7.2, 8.2, -5, 1, offset === 11.5, false);
      tallWindowZ(g, wx + offset, 7.2, 8.2, -23, -1, offset === 11.5, false);
    }
  }

  // 6. Three storeys of tall windows with shutters across South (+z), North (-z) & end walls.
  const bays = [-38, -28.5, -19, -9.5, 0, 9.5, 19, 28.5, 38];
  const floors = [
    { y: 6.8, h: 7.8, ped: false },
    { y: 18.6, h: 8.2, ped: true },
    { y: 30.6, h: 7.2, ped: false },
  ];
  floors.forEach(({ y, h, ped }, fi) => {
    bays.forEach((bx, bi) => {
      const warm = (fi + bi) % 3 !== 0;
      if (!(fi === 0 && bx === 0)) {
        tallWindowZ(g, bx, y, h, 3, 1, warm, ped && bi % 2 === 1);
        tallWindowZ(g, bx, y, h, -29, -1, !warm, ped && bi % 2 === 0);
      }
    });
  });
  // Upper side-wall windows above the wings (2nd and 3rd storeys).
  for (const s of [-1, 1]) {
    for (const wz of [-21, -13, -5]) {
      tallWindowX(g, wz, 18.6, 8.0, s * 45, s, wz === -13);
      tallWindowX(g, wz, 30.6, 7.0, s * 45, s, wz !== -13);
    }
  }

  // Grand double entrance doors on both South (+z) and North (-z) ground floors.
  for (const [zDoor, dir] of [[3, 1], [-29, -1]]) {
    faceZ(g, -4.4, 4.4, 5.2, 15.2, zDoor + dir * 0.25, dir, LIMESTONE);
    faceZ(g, -3.5, 3.5, 5.2, 12.6, zDoor + dir * 0.4, dir, DOOR_WOOD);
    faceZ(g, -3.2, 3.2, 13.0, 14.8, zDoor + dir * 0.45, dir, GLASS_WARM, glow(0.55));
  }

  // 7. Rounded South Portico (+z): semicircular colonnade, curved balcony, balustrade & steps.
  semiArc(g, 3, 0, 0, 16.2, 11.4, 1.9, 5.0, 8, LIMESTONE, MARBLE);
  // Curved grand entry steps stepping down toward the driveway.
  semiArc(g, 3, 15.8, 11.0, 17.6, 12.8, 1.9, 3.9, 8, LIMESTONE);
  semiArc(g, 3, 17.2, 12.4, 19.0, 14.2, 1.9, 2.9, 8, LIMESTONE);
  // Six classical columns arranged around the semicircular portico.
  for (let i = 0; i < 6; i++) {
    const a = 0.12 * Math.PI + (0.76 * Math.PI * i) / 5;
    column(g, Math.cos(a) * 14.2, 5.0, 3 + Math.sin(a) * 9.8, 35.0, 1.25);
  }
  // Curved second-floor balcony deck and balustrade between the columns.
  semiArc(g, 3, 0, 0, 14.8, 10.2, 16.2, 17.6, 8, LIMESTONE, MARBLE);
  semiArc(g, 3, 13.6, 9.2, 14.7, 10.1, 17.6, 20.6, 8, MARBLE);
  // Curved crowning entablature and roof parapet over the South Portico.
  semiArc(g, 3, 0, 0, 16.6, 11.6, 40.0, 43.2, 8, MARBLE, ROOF_SLATE);
  semiArc(g, 3, 15.2, 10.4, 16.4, 11.4, 43.2, 47.4, 8, MARBLE);

  // 8. Columned North Portico (-z) with triangular pediment and steps.
  g.box(-17.5, 1.9, -40.2, 35, 3.1, 11.2, LIMESTONE)
    .box(-14, 1.9, -41.6, 28, 2.2, 1.4, LIMESTONE)
    .box(-12, 1.9, -42.8, 24, 1.2, 1.2, LIMESTONE);
  for (const cx of [-14.2, -4.8, 4.8, 14.2]) column(g, cx, 5.0, -38.4, 35.0, 1.35);
  for (const cx of [-14.2, 14.2]) column(g, cx, 5.0, -33.4, 35.0, 1.3);
  // North portico entablature.
  g.box(-18.2, 40.0, -40.6, 36.4, 3.0, 11.6, MARBLE)
    .box(-18.8, 42.4, -41.2, 37.6, 1.0, 12.2, LIMESTONE);
  // Crisp stepped triangular pediment facing -z (plain recessed tympanum, no seals or text).
  const pedSteps = 6;
  for (let q = 0; q < pedSteps; q++) {
    const inset = (q / pedSteps) * 18.2;
    const w = 37.2 - inset * 2;
    const y = 43.4 + q * 1.4;
    g.box(-w / 2, y, -40.8, w, 1.4, 11.8, q === 0 || q === pedSteps - 1 ? LIMESTONE : MARBLE);
    if (q > 0 && q < pedSteps - 1 && w > 6) {
      faceZ(g, -w / 2 + 2.2, w / 2 - 2.2, y, y + 1.4, -40.85, -1, SHADE);
    }
  }

  // 9. Flat roof balustrade, symmetrical white chimneys and central flagpole with flying flag.
  balustrade(g, -44.6, 2.2, 28.4, 43.2, 4.4, true);
  balustrade(g, 16.2, 2.2, 28.4, 43.2, 4.4, true);
  balustrade(g, -44.6, -28.2, 26.2, 43.2, 4.4, true);
  balustrade(g, 18.4, -28.2, 26.2, 43.2, 4.4, true);
  balustrade(g, -44.6, -28.2, 30.4, 43.2, 4.4, false);
  balustrade(g, 44.6, -28.2, 30.4, 43.2, 4.4, false);

  for (const cx of [-29, 25]) {
    for (const cz of [-22, -8]) {
      g.box(cx, 43.2, cz, 4.2, 6.2, 3.6, MARBLE)
        .box(cx - 0.4, 49.4, cz - 0.4, 5.0, 0.9, 4.4, LIMESTONE);
    }
  }

  // Flagpole & sculpted waving generic civic banner (navy / white / gold / teal stripes, no insignia).
  const fx = 0, fz = -13;
  g.lathe(fx, 43.5, fz, [
    [0, 1.7, LIMESTONE],
    [1.8, 0.7, SILVER],
    [22.0, 0.45, WHITE],
    [22.5, 1.05, GOLD, glow(0.35)],
    [23.5, 0, GOLD, glow(0.35)],
  ], 6);
  const waveZ = [0, 1.0, -0.4, 0.8, -0.1];
  const bands = [
    [0, 2.2, FLAG_BLUE],
    [2.2, 1.6, MARBLE],
    [3.8, 1.6, FLAG_GOLD],
    [5.4, 2.2, TEAL],
  ];
  for (let s = 0; s < waveZ.length - 1; s++) {
    const x0 = fx + 0.6 + s * 3.8, x1 = x0 + 3.8;
    const z0 = fz + waveZ[s], z1 = fz + waveZ[s + 1];
    for (const [dy, bh, col] of bands) {
      const y0 = 57.6 + dy, y1 = y0 + bh;
      const paint = col === FLAG_GOLD || col === TEAL ? glow(0.18) : undefined;
      g.quad([x0, y1, z0], [x0, y0, z0], [x1, y0, z1], [x1, y1, z1], [0, 0, 1], 3.8, bh, col, paint);
    }
  }

  return g;
}

// ── Oval Office interior ───────────────────────────────────────────────────

/** Wall height of the Oval Office hall in art units. */
const OVAL_WALL = 66;
/** Segments per directional quadrant wall (32 total around the oval). */
const QUAD_SEGS = 8;
/** Superellipse exponent: smooth architectural oval that fits within `[-half, half]`. */
const OVAL_P = 2.2;

/** Point `[x, z]` on the oval contour of radius `half` at angle `theta` (0 = +x, π/2 = +z). */
function ovalPoint(theta, half) {
  const c = Math.cos(theta), s = Math.sin(theta);
  const k = 1 / Math.pow(Math.pow(Math.abs(c), OVAL_P) + Math.pow(Math.abs(s), OVAL_P), 1 / OVAL_P);
  return [c * k * half, s * k * half];
}

/** Ordered contour points `[x, z]` for directional wall `w` (0 back -z, 1 left -x, 2 front +z, 3 right +x),
 * ordered clockwise when viewed from above so `[p0 -> p1]` has its inward normal pointing inside the room. */
function wallArc(w, half) {
  // Angles around the circle: w=0 centered at -π/2 (-z), w=1 at π (-x), w=2 at +π/2 (+z), w=3 at 0 (+x).
  // Going clockwise from above (increasing angle from -3π/4 to -π/4 for w=0, etc.):
  const start = [-3 * Math.PI / 4, 3 * Math.PI / 4, Math.PI / 4, -Math.PI / 4][w];
  const step = (Math.PI / 2) / QUAD_SEGS;
  const pts = [];
  for (let i = 0; i <= QUAD_SEGS; i++) pts.push(ovalPoint(start + i * step, half));
  return pts;
}

/** Extrude one curved wall segment from `p0` to `p1` (clockwise around interior) with thickness `thick`
 * pushed outward, height `y0..y1`. */
function wallSeg(g, p0, p1, y0, y1, thick, inColor, outColor = WAINSCOT, topColor = CROWN_WHITE) {
  const dx = p1[0] - p0[0], dz = p1[1] - p0[1], len = Math.hypot(dx, dz);
  if (len < 1e-4) return;
  // Clockwise in (x, z) with +z down -> inward normal is (-dz/len, dx/len); outward is (dz/len, -dx/len).
  const inX = -dz / len, inZ = dx / len;
  const outX = -inX, outZ = -inZ;
  const o0 = [p0[0] + outX * thick, p0[1] + outZ * thick];
  const o1 = [p1[0] + outX * thick, p1[1] + outZ * thick];
  const h = y1 - y0;
  // Inner face (facing into room).
  g.quad([p0[0], y1, p0[1]], [p0[0], y0, p0[1]], [p1[0], y0, p1[1]], [p1[0], y1, p1[1]], [inX, 0, inZ], len, h, inColor);
  // Outer shell face.
  g.quad([o1[0], y1, o1[1]], [o1[0], y0, o1[1]], [o0[0], y0, o0[1]], [o0[0], y1, o0[1]], [outX, 0, outZ], len, h, outColor);
  // Top cap.
  g.quad([o0[0], y1, o0[1]], [p0[0], y1, p0[1]], [p1[0], y1, p1[1]], [o1[0], y1, o1[1]], [0, 1, 0], len, thick, topColor);
}

/** Draw one classical paneled curved wall segment (baseboard, wainscot, cream plaster, crown). */
function paneledSeg(g, p0, p1) {
  wallSeg(g, p0, p1, 0, 3.5, 5.5, MAHOGANY);
  wallSeg(g, p0, p1, 3.5, 18, 5.5, WAINSCOT);
  wallSeg(g, p0, p1, 18, 20, 5.2, CROWN_WHITE);
  wallSeg(g, p0, p1, 20, OVAL_WALL - 3, 5.5, WALL_CREAM);
  wallSeg(g, p0, p1, OVAL_WALL - 3, OVAL_WALL, 6.2, CROWN_WHITE);
}

/** A tall arched Oval Office bay window set on a curved wall segment `(p0 -> p1)` facing inward. */
function bayWindow(g, p0, p1, paused) {
  const dx = p1[0] - p0[0], dz = p1[1] - p0[1], len = Math.hypot(dx, dz);
  const inX = -dz / len, inZ = dx / len;
  const lerp = (t, inset) => [p0[0] + dx * t + inX * inset, p0[1] + dz * t + inZ * inset];
  // Outer window casing frame (pushed cleanly proud of curved wall to avoid z-fighting).
  const f0 = lerp(0.10, 1.3), f1 = lerp(0.90, 1.3);
  g.quad([f0[0], 57, f0[1]], [f0[0], 14, f0[1]], [f1[0], 14, f1[1]], [f1[0], 57, f1[1]], [inX, 0, inZ], len * 0.80, 43, CROWN_WHITE);
  // Window glass (or boards when paused).
  const g0 = lerp(0.16, 1.8), g1 = lerp(0.84, 1.8);
  if (paused) {
    for (let q = 0; q < 5; q++) {
      const y = 17 + q * 7.5;
      g.quad([g0[0], y + 5.6, g0[1]], [g0[0], y, g0[1]], [g1[0], y, g1[1]], [g1[0], y + 5.6, g1[1]], [inX, 0, inZ], len * 0.68, 5.6, q % 2 ? 0xa87440 : 0x8a5a30);
    }
  } else {
    g.quad([g0[0], 54, g0[1]], [g0[0], 16, g0[1]], [g1[0], 16, g1[1]], [g1[0], 54, g1[1]], [inX, 0, inZ], len * 0.68, 38, 0xb8e6ff, glow(0.45));
    // Classical sash muntins (vertical center mullion + two horizontal transoms).
    const m0 = lerp(0.47, 2.2), m1 = lerp(0.53, 2.2);
    g.quad([m0[0], 54, m0[1]], [m0[0], 16, m0[1]], [m1[0], 16, m1[1]], [m1[0], 54, m1[1]], [inX, 0, inZ], 2, 38, CROWN_WHITE);
    for (const ty of [28, 41]) {
      g.quad([g0[0], ty + 1.4, g0[1]], [g0[0], ty, g0[1]], [g1[0], ty, g1[1]], [g1[0], ty + 1.4, g1[1]], [inX, 0, inZ], len * 0.68, 1.4, CROWN_WHITE);
    }
  }
  // Gold-and-cream floor-length curtains & valance framing the tall bay window.
  const cL0 = lerp(0.03, 2.6), cL1 = lerp(0.18, 2.6);
  const cR0 = lerp(0.82, 2.6), cR1 = lerp(0.97, 2.6);
  const v0 = lerp(0.03, 3.0), v1 = lerp(0.97, 3.0);
  g.quad([cL0[0], 58, cL0[1]], [cL0[0], 3.5, cL0[1]], [cL1[0], 3.5, cL1[1]], [cL1[0], 58, cL1[1]], [inX, 0, inZ], 4, 54.5, DRAPE);
  g.quad([cR0[0], 58, cR0[1]], [cR0[0], 3.5, cR0[1]], [cR1[0], 3.5, cR1[1]], [cR1[0], 58, cR1[1]], [inX, 0, inZ], 4, 54.5, DRAPE);
  g.quad([v0[0], 60.5, v0[1]], [v0[0], 55.2, v0[1]], [v1[0], 55.2, v1[1]], [v1[0], 60.5, v1[1]], [inX, 0, inZ], len * 0.94, 5.3, DRAPE_DEEP);
}

/** Big Resolute-style carved mahogany executive desk & high-back leather armchair facing +x. */
function executiveDesk(g, x, z) {
  // Heavy carved base plinth & twin pedestals with recessed front panels and knee-well.
  g.box(x - 10, 0, z - 24, 20, 2.4, 48, MAHOGANY_DARK)
    .box(x - 9, 2.4, z - 23, 18, 11.2, 15, MAHOGANY)
    .box(x - 9, 2.4, z + 8, 18, 11.2, 15, MAHOGANY)
    // Modesty panel across the front of the desk (facing +x into the room).
    .box(x + 5, 2.4, z - 8, 4, 11.2, 16, MAHOGANY)
    .box(x + 9.0, 4.2, z - 20.5, 0.8, 7.6, 10, MAHOGANY_DARK)
    .box(x + 9.0, 4.2, z - 6.0, 0.8, 7.6, 12, MAHOGANY_DARK)
    .box(x + 9.0, 4.2, z + 10.5, 0.8, 7.6, 10, MAHOGANY_DARK)
    // Brass drawer pulls & trim accent.
    .box(x + 9.7, 7.5, z - 17, 0.5, 1.2, 3, BRASS)
    .box(x + 9.7, 7.5, z + 14, 0.5, 1.2, 3, BRASS)
    // Moulded overhang desktop.
    .box(x - 10.5, 13.6, z - 25, 21, 2.2, 50, MAHOGANY_DARK, undefined, undefined, MAHOGANY)
    // Desk leather blotter pad, neat folder stack and brass banker's lamp.
    .box(x - 4.5, 15.8, z - 9, 10, 0.4, 18, LEATHER)
    .box(x - 1, 15.8, z + 12, 7, 1.2, 9, CROWN_WHITE)
    .box(x + 1, 17.0, z + 13, 5.5, 0.9, 7, RUG_NAVY)
    .lathe(x + 2, 15.8, z - 16, [
      [0, 2.6, BRASS],
      [1.2, 1.0, BRASS],
      [6.5, 0.8, BRASS],
      [7.0, 4.0, 0x3b8a5a, glow(0.4)],
      [10.2, 2.4, 0x3b8a5a, glow(0.4)],
      [10.5, 0, BRASS],
    ], 8);
  // High-back executive leather armchair behind the desk (facing +x).
  const cx = x - 16;
  g.box(cx - 5, 0, z - 6, 10, 6.2, 12, MAHOGANY_DARK)
    .box(cx - 5.5, 6.2, z - 6.5, 11, 2.4, 13, LEATHER)
    .box(cx - 6.5, 6.2, z - 6.5, 3.2, 16.5, 13, LEATHER)
    .box(cx - 5.5, 8.6, z - 7.4, 10, 4.2, 1.8, LEATHER)
    .box(cx - 5.5, 8.6, z + 5.6, 10, 4.2, 1.8, LEATHER);
}

/** A classic Oval Office sofa centered at `(x, z)`, facing `+z` (`dir = 1`) or `-z` (`dir = -1`). */
function sofa(g, x, z, dir) {
  const w = 36, d = 14, hw = w / 2, hd = d / 2;
  // Wood base rail & feet.
  g.box(x - hw, 0, z - hd, w, 2.6, d, MAHOGANY);
  // Seat cushion deck.
  g.box(x - hw + 2.4, 2.6, z - hd + 1, w - 4.8, 5.0, d - 2, SOFA_CREAM);
  // Rolled armrests on left & right.
  g.box(x - hw, 2.6, z - hd, 3.8, 9.2, d, SOFA_SHADE)
    .box(x + hw - 3.8, 2.6, z - hd, 3.8, 9.2, d, SOFA_SHADE);
  // Tufted backrest on the side away from `dir`.
  const bz = dir > 0 ? z - hd : z + hd - 4.2;
  g.box(x - hw + 1.2, 5.5, bz, w - 2.4, 10.5, 4.2, SOFA_SHADE);
  // Accent cushions.
  const pz = dir > 0 ? z - hd + 4.4 : z + hd - 6.8;
  g.box(x - 11.5, 7.6, pz, 7, 5.2, 2.4, RUG_NAVY)
    .box(x + 4.5, 7.6, pz, 7, 5.2, 2.4, RUG_GOLD);
}

/** Classical white marble fireplace and glowing hearth on wall 3 (+x). */
function fireplace(g, half) {
  const x = half - 2;
  g.box(x - 5, 0, -20, 7, 26, 40, CROWN_WHITE)
    .box(x - 6.5, 26, -22, 8.5, 3.2, 44, MARBLE)
    // Dark firebox opening and warm glowing hearth embers.
    .box(x - 5.4, 1.5, -11, 2.4, 16, 22, HEARTH_DARK)
    .box(x - 5.6, 2.2, -7, 1.4, 4.2, 14, EMBER, glow(0.65))
    .box(x - 5.8, 5.0, -4, 1.2, 3.4, 8, GOLD, glow(0.75))
    // Decorative abstract framed canvas above the mantel (generic geometric color blocks).
    .box(x - 4.2, 33, -15, 2.0, 22, 30, BRASS)
    .box(x - 4.6, 35, -13, 1.2, 18, 26, RUG_NAVY)
    .box(x - 4.9, 41, -7, 0.8, 6, 14, RUG_GOLD, glow(0.15));
}

/** Built-in recessed mahogany bookcase against a curved wall segment. */
function bookcase(g, p0, p1) {
  const dx = p1[0] - p0[0], dz = p1[1] - p0[1], len = Math.hypot(dx, dz);
  const inX = -dz / len, inZ = dx / len;
  const at = (t, inset) => [p0[0] + dx * t + inX * inset, p0[1] + dz * t + inZ * inset];
  const b0 = at(0.14, 2.2), b1 = at(0.86, 2.2);
  g.quad([b0[0], 50, b0[1]], [b0[0], 3.5, b0[1]], [b1[0], 3.5, b1[1]], [b1[0], 50, b1[1]], [inX, 0, inZ], len * 0.72, 46.5, MAHOGANY_DARK);
  for (let row = 0; row < 4; row++) {
    const y = 8 + row * 10;
    const s0 = at(0.18, 2.8), s1 = at(0.82, 2.8);
    g.quad([s0[0], y + 1.2, s0[1]], [s0[0], y, s0[1]], [s1[0], y, s1[1]], [s1[0], y + 1.2, s1[1]], [inX, 0, inZ], len * 0.64, 1.2, MAHOGANY);
    for (let k = 0; k < 5; k++) {
      const k0 = at(0.2 + k * 0.12, 3.1), k1 = at(0.2 + (k + 0.85) * 0.12, 3.1);
      const bh = 6 + ((row + k) % 3);
      g.quad([k0[0], y + 1.2 + bh, k0[1]], [k0[0], y + 1.2, k0[1]], [k1[0], y + 1.2, k1[1]], [k1[0], y + 1.2 + bh, k1[1]], [inX, 0, inZ], 3, bh, BOOKS[(row * 3 + k) % BOOKS.length]);
    }
  }
}

/**
 * Oval Office floor and fixed furnishings: curved oval parquet floor, grand abstract round rug,
 * big executive desk & armchair before the tall windows, two facing sofas & walnut coffee table,
 * and executive conference table(s) with chairs and laptops at each agent seat.
 */
export function ovalFloor(size, seats, colors, seatAtFn) {
  const g = new Geo();
  const half = size.half * TILE;
  const table = size.table * TILE;

  // 1. Oval parquet floor polygon + mahogany perimeter skirt (32 segments matching the oval walls).
  const total = QUAD_SEGS * 4;
  const ring = Array.from({ length: total }, (_, i) => ovalPoint((i / total) * Math.PI * 2, half + 4));
  for (let i = 0; i < total; i++) {
    const p0 = ring[i], p1 = ring[(i + 1) % total];
    // Top fan triangle (as degenerate quad from center).
    g.quad([0, 0, 0], [p1[0], 0, p1[1]], [p0[0], 0, p0[1]], [0, 0, 0], [0, 1, 0], half, half, i % 2 ? PARQUET : 0xb2804e);
    // Outer slab edge down to y = -9.
    const dx = p1[0] - p0[0], dz = p1[1] - p0[1], len = Math.hypot(dx, dz);
    g.quad([p0[0], 0, p0[1]], [p0[0], -9, p0[1]], [p1[0], -9, p1[1]], [p1[0], 0, p1[1]], [dz / len, 0, -dx / len], len, 9, MAHOGANY_DARK);
  }
  // Decorative inlaid parquet border ring and recessed media-bay floor apron.
  g.lathe(0, 0.05, 0, [[0, half - 14, PARQUET_TRIM], [0.15, half - 14, PARQUET_TRIM], [0.15, half - 18, PARQUET], [0.2, half - 18, PARQUET]], 32);
  g.box(-56, -9, -half, 112, 9, 14, MAHOGANY_DARK, undefined, undefined, PARQUET);

  // 2. Grand round rug with abstract geometric border & central medallion (no seals or insignia).
  const rugR = Math.min(half - 34, Math.max(58, table + 30));
  g.lathe(0, 0, 0, [
    [0, rugR, RUG_NAVY],
    [0.6, rugR, RUG_NAVY],
    [0.6, rugR - 4.5, RUG_GOLD],
    [0.75, rugR - 4.5, RUG_GOLD],
    [0.75, rugR - 7.5, RUG_IVORY],
    [0.95, rugR - 7.5, RUG_IVORY],
    [0.95, 22, RUG_GOLD],
    [1.05, 22, RUG_GOLD],
    [1.05, 18.5, RUG_NAVY],
    [1.1, 18.5, RUG_NAVY],
    [1.1, 0, RUG_NAVY],
  ], 28);
  // Subtle abstract geometric diamond rays on the rug field.
  for (let k = 0; k < 8; k++) {
    const a = (k * Math.PI) / 4;
    const d = new Geo().box(-1.6, 1.0, 24, 3.2, 0.16, Math.max(8, rugR - 36), RUG_GOLD);
    g.add(d.place(a, 0, 0));
  }

  // 3. Big executive desk & chair in front of the three tall bay windows on the left (-x).
  executiveDesk(g, -half + 32, 0);

  // 4. Two facing sofas & low walnut coffee table on the right (+x) lounge side.
  const sofaX = half - 42;
  sofa(g, sofaX, -34, 1);
  sofa(g, sofaX, 34, -1);
  g.box(sofaX - 11, 0, -6.5, 22, 6.2, 13, MAHOGANY_DARK)
    .box(sofaX - 12, 6.2, -7.5, 24, 1.4, 15, MAHOGANY)
    .lathe(sofaX, 7.6, 0, [[0, 2.2, CROWN_WHITE], [2.4, 3.4, CROWN_WHITE], [2.6, 2.4, HEDGE], [4.5, 0, CORAL]], 8);

  // 5. Central executive meeting table(s), chairs and laptops for each seated Chief of Staff.
  for (const t of size.tables) {
    const x = t.x * TILE, z = t.z * TILE;
    g.lathe(x, 0, z, [
      [0, 10, MAHOGANY_DARK],
      [10, 7.5, MAHOGANY_DARK],
      [10, table, MAHOGANY],
      [12.4, table + 1, BRASS],
      [13.2, table - 1.2, MAHOGANY],
    ], 24);
  }
  colors.forEach((color, i) => {
    const seat = seatAtFn(size, seats ? seats[i] : i);
    const mid = size.tables[seat.table];
    const [ox, oz] = seat.out, turn = seat.heading;
    const cx = mid.x * TILE, cz = mid.z * TILE;
    // Executive mahogany & leather chair (seat top at y = 6 matching size.height).
    g.add(new Geo()
      .box(-6, 0, -5, 12, 6, 10, MAHOGANY_DARK)
      .box(-6, 6, -7, 12, 13, 2.4, LEATHER)
      .box(-6.6, 6, -5, 1.4, 5, 9, MAHOGANY)
      .box(5.2, 6, -5, 1.4, 5, 9, MAHOGANY)
      .place(turn, cx + ox * (table + 14), cz + oz * (table + 14)));
    // Open laptop facing its seated agent.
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
    g.add(laptop.place(turn, cx + ox * (table - 7), cz + oz * (table - 7)));
  });

  // 6. Welcome runner before the +z doorway.
  g.box(-15, 0, half - 18, 30, 0.7, 16, RUG_NAVY)
    .box(-13, 0.7, half - 16, 26, 0.2, 12, RUG_GOLD);

  return g;
}

/**
 * One directional quadrant wall `w` (0 back -z, 1 left -x, 2 front +z doorway, 3 right +x) of the
 * Oval Office hall, built directly in world hall coordinates so curved walls cull cleanly on orbit.
 * Wall 0 keeps its central media bay flush at `z = -half` so `BIG_SCREEN` and the wall clock align.
 */
export function ovalWall(w, half, paused, signFn, casingFn) {
  const g = new Geo();
  const pts = wallArc(w, half);

  if (w === 0) {
    // Back oval wall (-z): recessed straight media alcove for x in [-56, +56] at z = -half,
    // meeting the curved oval contour seamlessly at exact z = ovalZ(±56).
    const bay = 56;
    const zCurve = -half * Math.pow(Math.max(0, 1 - Math.pow(bay / half, OVAL_P)), 1 / OVAL_P);
    const leftPts = [], rightPts = [];
    for (const p of pts) {
      if (p[0] < -bay - 1) leftPts.push(p);
      else if (p[0] > bay + 1) rightPts.push(p);
    }
    const leftRun = [...leftPts, [-bay, zCurve], [-bay, -half]];
    for (let i = 0; i < leftRun.length - 1; i++) paneledSeg(g, leftRun[i], leftRun[i + 1]);
    const rightRun = [[bay, -half], [bay, zCurve], ...rightPts];
    for (let i = 0; i < rightRun.length - 1; i++) paneledSeg(g, rightRun[i], rightRun[i + 1]);

    // Straight architectural media bay backdrop behind BIG_SCREEN & over-screen clock.
    g.box(-bay, 0, -half - 5, bay * 2, 84, 5, WALL_CREAM)
      .box(-bay, 0, -half - 0.1, bay * 2, 3.5, 0.8, MAHOGANY)
      .box(-bay - 2, 84, -half - 6, bay * 2 + 4, 3.2, 8, CROWN_WHITE)
      // Flanking classical pilasters framing the topic screen.
      .box(-bay - 2.5, 0, -half - 1, 4.5, 84, 3.2, CROWN_WHITE)
      .box(bay - 2.0, 0, -half - 1, 4.5, 84, 3.2, CROWN_WHITE);
    // Shared big topic screen & over-screen clock casing at exact z = -half.
    signFn(g, -half - 5);
    casingFn(g, -half - 5, BIG_SCREEN.top);
    return g;
  }

  if (w === 1) {
    // Left curved oval bay (-x): three tall arched Oval Office windows behind the big desk.
    for (let i = 0; i < QUAD_SEGS; i++) paneledSeg(g, pts[i], pts[i + 1]);
    // Place 3 grand tall windows across the middle bay segments.
    bayWindow(g, pts[1], pts[3], paused);
    bayWindow(g, pts[3], pts[5], paused);
    bayWindow(g, pts[5], pts[7], paused);
    return g;
  }

  if (w === 2) {
    // Front curved oval wall (+z): clip cleanly at x = ±16 so walls meet the doorway jambs with no gap.
    const door = 16;
    const zDoorEdge = half * Math.pow(Math.max(0, 1 - Math.pow(door / half, OVAL_P)), 1 / OVAL_P);
    // pts runs clockwise along +z from (+C, +C) to (-C, +C) (decreasing x).
    const rightSide = [...pts.filter(p => p[0] > door + 1), [door, zDoorEdge]];
    const leftSide = [[-door, zDoorEdge], ...pts.filter(p => p[0] < -door - 1)];
    for (let i = 0; i < rightSide.length - 1; i++) paneledSeg(g, rightSide[i], rightSide[i + 1]);
    for (let i = 0; i < leftSide.length - 1; i++) paneledSeg(g, leftSide[i], leftSide[i + 1]);
    // Above-door transom wall and crown moulding spanning the doorway opening.
    wallSeg(g, [door, zDoorEdge], [-door, zDoorEdge], 40, OVAL_WALL - 3, 5.5, WALL_CREAM);
    wallSeg(g, [door, zDoorEdge], [-door, zDoorEdge], OVAL_WALL - 3, OVAL_WALL, 6.2, CROWN_WHITE);
    // Classical white door jambs and pedimented lintel framing the entrance.
    g.box(-19, 0, zDoorEdge - 1.5, 3.5, 42, 7.2, CROWN_WHITE)
      .box(15.5, 0, zDoorEdge - 1.5, 3.5, 42, 7.2, CROWN_WHITE)
      .box(-20, 40, zDoorEdge - 2, 40, 3.5, 8.2, CROWN_WHITE);
    return g;
  }

  // w === 3: Right curved oval bay (+x) with marble fireplace & flanking built-in bookcases.
  for (let i = 0; i < QUAD_SEGS; i++) paneledSeg(g, pts[i], pts[i + 1]);
  bookcase(g, pts[1], pts[3]);
  bookcase(g, pts[5], pts[7]);
  fireplace(g, half);
  return g;
}
