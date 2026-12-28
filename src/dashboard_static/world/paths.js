// The open ground of one island as a graph to walk on: points a third of a tile apart, each
// joined to its four neighbours, a straight crossing along x or z wherever only road lies
// between two of them, and the ring of places round the fountain once there are roads.
import { FIGURE, ROUND_BASIN } from './layout.js';

/** How far apart the points are, and the longest road crossed in one go, in tiles. */
export const STEP = 0.35, CROSSING = 4.8;
const CLOSED = 0, OPEN = 1, ROAD = 2;
/** How many points one can be joined to. */
const JOINS = 6;

/** The graph of `free`, as `walkable` returns it, on an island of `radius` tiles at `stage`. It
 * yields between small steps, so it can be built over several frames. */
export function* pathSteps(free, radius, stage) {
  const paths = new Paths(free, radius);
  yield* paths.draw();
  if (stage) paths.ring();
  yield* paths.join();
  yield* paths.label();
  return paths;
}

/** The graph of `pathSteps`, built at once. */
export function buildPaths(free, radius, stage) {
  const steps = pathSteps(free, radius, stage);
  let step = steps.next();
  while (!step.done) step = steps.next();
  return step.value;
}

/** How many rows of points, or points, are worked through in one step. */
const ROWS = 12, POINTS = 4000;

export class Paths {
  constructor(free, radius) {
    const half = Math.ceil(((radius + 2) * 1.12) / STEP), n = half * 2 + 1;
    this.half = half;
    this.n = n;
    this.free = free;
    this.kind = new Uint8Array(n * n);
    this.ringAt = [];
    this.searches = 0;
  }

  /** What each point of the grid is: open land, but for the rectangles that are road or shut. */
  *draw() {
    const { half, n, kind, free } = this, margin = FIGURE / 2;
    for (let j = 0; j < n; j++) {
      for (let i = 0; i < n; i++) {
        const x = (i - half) * STEP, z = (j - half) * STEP;
        kind[j * n + i] = free.land(x, z) ? OPEN : CLOSED;
      }
      if (j % ROWS === 0) yield;
    }
    const fill = ([x0, z0, x1, z1], as) => {
      const from = v => Math.max(0, Math.floor((v - margin) / STEP) + 1 + half), to = v => Math.min(n - 1, Math.ceil((v + margin) / STEP) - 1 + half);
      for (let j = from(z0); j <= to(z1); j++) {
        for (let i = from(x0); i <= to(x1); i++) if (kind[j * n + i] !== CLOSED) kind[j * n + i] = as;
      }
    };
    let drawn = 0;
    for (const [rects, as] of [[free.tar, ROAD], [free.shut, CLOSED]]) {
      for (const rect of rects) {
        fill(rect, as);
        if (++drawn % (ROWS * 4) === 0) yield;
      }
    }
    // The fountain's square: its basin is shut, and the rest is crossed, the pavement round the
    // basin being walked by its own points, the ring.
    const reach = Math.ceil(4 / STEP);
    for (let j = half - reach; j <= half + reach; j++) {
      for (let i = half - reach; i <= half + reach; i++) {
        const x = (i - half) * STEP, z = (j - half) * STEP;
        if (i < 0 || j < 0 || i >= n || j >= n) continue;
        if (free.ring(x, z)) kind[j * n + i] = free.road(x, z) ? ROAD : CLOSED;
        else if (Math.hypot(x, z) < ROUND_BASIN && !free(x, z)) kind[j * n + i] = CLOSED;
      }
    }
  }

  /** The points round the fountain, where the grid's rows and columns cross the circle, so
   * that each can be left by a crossing along its row or column. */
  ring() {
    const { half, n } = this, most = Math.floor(ROUND_BASIN / STEP);
    for (let k = -most; k <= most; k++) {
      const along = k * STEP, across = Math.sqrt(ROUND_BASIN ** 2 - along ** 2);
      for (const side of [1, -1]) {
        this.ringAt.push({ x: side * across, z: along, di: side, dj: 0, row: k });
        this.ringAt.push({ x: along, z: side * across, di: 0, dj: side, row: k });
      }
    }
    this.ringAt.sort((a, b) => Math.atan2(a.z, a.x) - Math.atan2(b.z, b.x));
    for (const p of this.ringAt) {
      // Outwards from the first point of the grid beyond it, over road only.
      let i = p.di ? (p.di > 0 ? Math.ceil(p.x / STEP) : Math.floor(p.x / STEP)) : p.row;
      let j = p.dj ? (p.dj > 0 ? Math.ceil(p.z / STEP) : Math.floor(p.z / STEP)) : p.row;
      p.exit = -1;
      for (; Math.hypot(i * STEP - p.x, j * STEP - p.z) <= CROSSING; i += p.di, j += p.dj) {
        const at = (j + half) * n + (i + half);
        if (this.kind[at] === ROAD) continue;
        if (this.kind[at] === OPEN) p.exit = at;
        break;
      }
    }
  }

  /** Join the points: `joins[node * JOINS + k]` is the `k`th joined to `node`, or -1. */
  *join() {
    const { n, kind, ringAt } = this, grid = n * n;
    this.all = grid + ringAt.length;
    this.seen = new Int32Array(this.all);
    this.from = new Int32Array(this.all);
    this.queue = new Int32Array(this.all);
    yield;
    const joins = new Int32Array(this.all * JOINS).fill(-1);
    this.joins = joins;
    const longest = Math.floor(CROSSING / STEP);
    const sides = [[1, 0, 1], [-1, 0, -1], [0, 1, n], [0, -1, -n]];
    for (let j = 1; j < n - 1; j++) {
      for (let i = 1; i < n - 1; i++) {
        const node = j * n + i;
        if (kind[node] !== OPEN) continue;
        for (let s = 0; s < 4; s++) {
          const [di, dj, by] = sides[s];
          let to = node + by, a = i + di, b = j + dj, over = 0;
          // On over the road, to the first point that is none.
          while (kind[to] === ROAD && over < longest && a > 0 && b > 0 && a < n - 1 && b < n - 1) {
            to += by;
            a += di;
            b += dj;
            over++;
          }
          if (kind[to] === OPEN) joins[node * JOINS + s] = to;
        }
      }
      if (j % ROWS === 0) yield;
    }
    ringAt.forEach((p, r) => {
      const node = grid + r, many = ringAt.length;
      joins[node * JOINS] = grid + ((r + 1) % many);
      joins[node * JOINS + 1] = grid + ((r + many - 1) % many);
      if (p.exit < 0) return;
      joins[node * JOINS + 2] = p.exit;
      for (let k = 4; k < JOINS; k++) {
        if (joins[p.exit * JOINS + k] < 0) {
          joins[p.exit * JOINS + k] = node;
          break;
        }
      }
    });
  }

  x(node) {
    return node < this.n * this.n ? ((node % this.n) - this.half) * STEP : this.ringAt[node - this.n * this.n].x;
  }

  z(node) {
    return node < this.n * this.n ? (Math.floor(node / this.n) - this.half) * STEP : this.ringAt[node - this.n * this.n].z;
  }

  /** Whether the way from point `a` to its neighbour `b` is a road crossing. */
  crosses(a, b) {
    const grid = this.n * this.n;
    if (a >= grid && b >= grid) return false;
    if (a >= grid || b >= grid) return true;
    const by = Math.abs(a - b);
    return by !== 1 && by !== this.n;
  }

  /** Sort the points into areas that can be walked from one another: `area[node]`,
   * `areas[area]`, the points of each, and `largest`, the area with the most. */
  *label() {
    const { all, joins, kind } = this, grid = this.n * this.n;
    this.area = new Int32Array(all).fill(-1);
    this.areas = [];
    this.largest = 0;
    const found = this.queue;
    yield;
    let done = 0;
    for (let s = 0; s < all; s++) {
      if (this.area[s] >= 0 || (s < grid && kind[s] !== OPEN)) continue;
      const id = this.areas.length;
      let many = 1;
      found[0] = s;
      this.area[s] = id;
      for (let k = 0; k < many; k++) {
        if (++done % POINTS === 0) yield;
        for (let q = found[k] * JOINS, end = q + JOINS; q < end; q++) {
          const next = joins[q];
          if (next < 0 || this.area[next] >= 0) continue;
          this.area[next] = id;
          found[many++] = next;
        }
      }
      this.areas.push(found.slice(0, many));
      if (many > this.areas[this.largest].length) this.largest = id;
    }
  }

  /** Whether there is open ground straight from point `node` for `steps` points in `ways` of
   * the eight directions: somewhere to walk to. */
  roomy(node, steps, ways) {
    const { n, kind } = this;
    let open = 0;
    for (let i = -1; i <= 1; i++) {
      for (let j = -1; j <= 1; j++) {
        if (!i && !j) continue;
        const by = j * n + i;
        let at = node, s = 0;
        while (s < steps && kind[at + by] === OPEN) [at, s] = [at + by, s + 1];
        if (s === steps && ++open >= ways) return true;
      }
    }
    return false;
  }

  /** The first point of the grid round `(x, z)`, ring by ring out to `far` tiles, that `good`
   * takes, or -1. */
  search(x, z, far, good) {
    const { half, n } = this, clamp = v => Math.max(1 - half, Math.min(half - 1, Math.round(v / STEP))) + half;
    const ci = clamp(x), cj = clamp(z);
    for (let r = 0; r <= far / STEP; r++) {
      for (let k = -r; k <= r; k++) {
        for (const [i, j] of [[ci + k, cj - r], [ci + k, cj + r], [ci - r, cj + k], [ci + r, cj + k]]) {
          if (i < 0 || j < 0 || i >= n || j >= n) continue;
          if (this.kind[j * n + i] === OPEN && good(j * n + i)) return j * n + i;
        }
      }
    }
    return -1;
  }

  /** The nearest point to `(x, z)` that a straight open way reaches, or -1. */
  near(x, z, clear) {
    const { half, n } = this;
    let best = -1, least = Infinity;
    const take = node => {
      const far = Math.hypot(this.x(node) - x, this.z(node) - z);
      if (far < least && clear(x, z, this.x(node), this.z(node))) [best, least] = [node, far];
    };
    if (this.free.ring(x, z)) {
      for (let r = 0; r < this.ringAt.length; r++) take(n * n + r);
      return best;
    }
    const i = Math.round(x / STEP) + half, j = Math.round(z / STEP) + half;
    for (let b = j - 2; b <= j + 2; b++) {
      for (let a = i - 2; a <= i + 2; a++) if (a >= 0 && b >= 0 && a < n && b < n && this.kind[b * n + a] === OPEN) take(b * n + a);
    }
    return best;
  }

  /** The points of a shortest way from `start` to `goal`, both included, or null. */
  route(start, goal) {
    const { seen, from, queue } = this, mark = ++this.searches;
    let head = 0, tail = 0;
    queue[tail++] = start;
    seen[start] = mark;
    const joins = this.joins;
    while (head < tail) {
      const node = queue[head++];
      if (node === goal) {
        const way = [goal];
        while (way[way.length - 1] !== start) way.push(from[way[way.length - 1]]);
        return way.reverse();
      }
      for (let q = node * JOINS, end = q + JOINS; q < end; q++) {
        const next = joins[q];
        if (next < 0 || seen[next] === mark) continue;
        seen[next] = mark;
        from[next] = node;
        queue[tail++] = next;
      }
    }
    return null;
  }
}
