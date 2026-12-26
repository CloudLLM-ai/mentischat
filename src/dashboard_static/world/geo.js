// Geometry of the World's pixel-art surfaces, as plain arrays. Pure: no DOM, no WebGL, so the
// tests can run it under node.
//
// Lengths are in art units, TILE of them to a tile of the layout: a window, a door or a post is
// that many texels wide, and the surface shader paints each face texel by texel.

export const TILE = 18;

/** Surface kinds, painted per texel by the surface shader. */
export const KIND = {
  plain: 0, wall: 1, roof: 2, light: 3, vault: 4, water: 5, grass: 7, boards: 8,
  sand: 9, upper: 10, sea: 11, glass: 13,
  /** Added to a kind: that surface laid in courses of brick. */
  brick: 16,
};

const PLAIN = [0, 0, 0, 0];

/** A face that shines `strength` of its own colour, lit or not. */
export const glow = (strength = 0.7) => [KIND.light, 0, strength];

export const TEAL = 0x30f0cc, GOLD = 0xffd24a, SILVER = 0xd5defa, NAVY = 0x142058, CORAL = 0xff6f86;
export const WHITE = 0xf2f0e6, STONE = 0xd9cfb8;

/**
 * A mesh being built of quads. A face carries its colour and `[kind, seed, lit, brand]`: how it
 * is painted, a number that varies it, how many of its windows are lit (or how much it glows),
 * and how far the Mentis look recolours it.
 */
export class Geo {
  constructor() {
    this.position = [];
    this.normal = [];
    this.uv = [];
    this.dim = [];
    this.color = [];
    this.meta = [];
    this.index = [];
  }

  get vertices() { return this.position.length / 3; }

  /** Corners top left, bottom left, bottom right, top right seen from outside; `w` × `h` texels. */
  quad(tl, bl, br, tr, normal, w, h, color, [kind = 0, seed = 0, lit = 0, brand = 0] = PLAIN) {
    // Written out value by value: an island is some tens of thousands of quads.
    const base = this.position.length / 3;
    const r = (color >> 16 & 255) / 255, g = (color >> 8 & 255) / 255, b = (color & 255) / 255;
    const nx = normal[0], ny = normal[1], nz = normal[2];
    this.position.push(tl[0], tl[1], tl[2], bl[0], bl[1], bl[2], br[0], br[1], br[2], tr[0], tr[1], tr[2]);
    this.uv.push(0, 0, 0, h, w, h, w, 0);
    this.normal.push(nx, ny, nz, nx, ny, nz, nx, ny, nz, nx, ny, nz);
    this.dim.push(w, h, w, h, w, h, w, h);
    this.color.push(r, g, b, r, g, b, r, g, b, r, g, b);
    this.meta.push(kind, seed, lit, brand, kind, seed, lit, brand, kind, seed, lit, brand, kind, seed, lit, brand);
    this.index.push(base, base + 1, base + 2, base, base + 2, base + 3);
    return this;
  }

  /**
   * A box from its lowest corner. `side` paints its walls, `top` its lid (the walls' paint
   * unless given) in `topColor`.
   */
  box(x, y, z, w, h, d, color, side = PLAIN, top = side, topColor = color) {
    const X = x + w, Y = y + h, Z = z + d;
    // A glowing box glows underneath too; a painted one has a plain underside.
    const under = side[0] === KIND.light ? side : PLAIN;
    this.quad([x, Y, Z], [x, y, Z], [X, y, Z], [X, Y, Z], [0, 0, 1], w, h, color, side);
    this.quad([X, Y, Z], [X, y, Z], [X, y, z], [X, Y, z], [1, 0, 0], d, h, color, side);
    this.quad([X, Y, z], [X, y, z], [x, y, z], [x, Y, z], [0, 0, -1], w, h, color, side);
    this.quad([x, Y, z], [x, y, z], [x, y, Z], [x, Y, Z], [-1, 0, 0], d, h, color, side);
    this.quad([x, Y, z], [x, Y, Z], [X, Y, Z], [X, Y, z], [0, 1, 0], w, d, topColor, top);
    this.quad([x, y, Z], [x, y, z], [X, y, z], [X, y, Z], [0, -1, 0], w, d, color, under);
    return this;
  }

  /** A turned shape round (x, z): rings `[height, radius, color, paint]` from the bottom up. */
  lathe(x, y, z, rings, segments = 12) {
    const at = (a, r, h) => [x + Math.cos(a) * r, y + h, z + Math.sin(a) * r];
    const step = (Math.PI * 2) / segments;
    for (let i = 0; i < rings.length - 1; i++) {
      const [h0, r0, color, paint] = rings[i], [h1, r1] = rings[i + 1];
      for (let k = 0; k < segments; k++) {
        const a = k * step, b = a - step, mid = a - step / 2;
        this.quad(at(a, r1, h1), at(a, r0, h0), at(b, r0, h0), at(b, r1, h1),
          [Math.cos(mid), 0, Math.sin(mid)], Math.max(1, r0 * step), Math.max(1, h1 - h0), color, paint);
      }
    }
    const [h, r, color, paint] = rings[rings.length - 1];
    if (r > 0) {
      for (let k = 0; k < segments; k++) {
        const a = k * step;
        this.quad([x, y + h, z], at(a, r, h), at(a - step, r, h), [x, y + h, z], [0, 1, 0], r, r, color, paint);
      }
    }
    return this;
  }

  /** Turn everything round the up axis by `angle`, then move it to (x, z). */
  place(angle, x, z) {
    const cos = Math.cos(angle), sin = Math.sin(angle);
    for (const [list, dx, dz] of [[this.position, x, z], [this.normal, 0, 0]]) {
      for (let i = 0; i < list.length; i += 3) {
        const a = list[i], b = list[i + 2];
        list[i] = a * cos + b * sin + dx;
        list[i + 2] = b * cos - a * sin + dz;
      }
    }
    return this;
  }

  /** Widen everything across the ground by `f`. */
  scale(f) {
    for (let i = 0; i < this.position.length; i += 3) {
      this.position[i] *= f;
      this.position[i + 2] *= f;
    }
    return this;
  }

  /** Raise everything by `y`. */
  lift(y) {
    for (let i = 1; i < this.position.length; i += 3) this.position[i] += y;
    return this;
  }

  /** Add the quads of `other`. */
  add(other) {
    const base = this.vertices;
    for (const key of ['position', 'normal', 'uv', 'dim', 'color', 'meta']) for (const v of other[key]) this[key].push(v);
    for (const i of other.index) this.index.push(i + base);
    return this;
  }

  /** A ring of small blocks standing upright, `from`..`to` sixteenths of a turn. */
  ring(x, y, z, radius, thick, color, paint, from = 0, to = 16) {
    for (let k = from; k < to; k++) {
      const a = (k / 16) * Math.PI * 2;
      this.box(x + Math.cos(a) * radius - thick / 2, y + Math.sin(a) * radius - thick / 2, z - thick / 2, thick, thick, thick, color, paint);
    }
    return this;
  }
}

/** The same drawing calls with every width and place across the ground scaled by `f`, so
 * windows and doors keep their size. */
export function widened(geo, f) {
  return {
    box(x, y, z, w, h, d, ...rest) { geo.box(x * f, y, z * f, w * f, h, d * f, ...rest); return this; },
    lathe(x, y, z, rings, segments) {
      geo.lathe(x * f, y, z * f, rings.map(([h, r, ...paint]) => [h, r * f, ...paint]), segments);
      return this;
    },
  };
}

export const GREENS = [0x4fae5a, 0x3f9a6a, 0x6fc06a];

/** A small round tree, as stands in a garden or on a roof. */
export function sapling(geo, x, y, z, color) {
  geo.lathe(x, y, z, [[0, 1.6, 0x6b4a2e], [7, 1.6, 0x6b4a2e]], 6);
  geo.lathe(x, y + 6, z, [[0, 3, color], [3, 7, color], [8, 7.5, color], [13, 4.5, color], [15, 0, color]], 8);
}
