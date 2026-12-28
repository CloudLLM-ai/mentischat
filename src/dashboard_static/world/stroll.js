// Those in no room, out on the island: where each is, and its stroll. One that is listening
// picks a far place it can walk to, goes there in straight legs, rests on the way and picks
// another; one that is away stays where it is, asleep. A road is only crossed, straight over,
// and only while no car will come near. Each keeps its place from one placing to the next,
// which is why this holds state: nobody jumps when an agent joins a room or when motion is
// switched off.
//
// No frame does unbounded work here. A newcomer is put at once on a free cell of a coarse grid
// whose cells count who stands on them, so placing one costs about the same however many are
// out, and with every cell taken it shares the open ground nearest. A placing puts newcomers
// for a few milliseconds, at least one; the rest of a big crowd are put by the next placings,
// a frame or two later, and are not out till then. Who stands where is counted again, when
// anyone has walked since, before anyone is put anywhere. The graph walked on is built a few
// milliseconds a frame; until it is there nobody sets off, and one that then turns out to stand
// where the island cannot be walked from is moved, once, before it ever walks. Those who want a
// way are served in turn from a queue for as long as the frame allows, a walker that found none
// going to the back. Nobody is moved for a better place while it is asleep or motion is off:
// only when its ground is taken.
import { TILE } from './geo.js';
import { carAt } from './island.js';
import { FIGURE, OPERATOR_START, ROUND_BASIN, seedOf, scatter, walkable } from './layout.js';
import { STEP, pathSteps } from './paths.js';

/** The pace of a stroll, in tiles a second. */
export const STROLL_SPEED = 1.2;
/** The shortest and longest rest, in seconds, and how far is walked between two, in tiles. */
const REST = [1.5, 4], STRETCH = [2, 4.5];
/** The longest straight leg, and how far off a place to make for should be, in tiles; how many
 * places are tried, and for how many of them that matters. */
const LEG = 6, FAR = 8, TRIES = 8, PICKY = 5;
/** How long to wait after finding nowhere to go, how often to look again at a road, and how
 * long to wait there before going another way, in seconds. */
const STUCK = 1, LOOK = 0.3, PATIENCE = 12;
/** How closely a leg is checked, in tiles, and a crossing, in seconds. */
const PROBE = 0.1, TICK = 0.1;
/** The cells newcomers are put on are every third point of the graph, a little more than a
 * figure apart. */
const CELL = 3 * STEP;
/** How far round the point its name gives, in cells, a newcomer looks for a place before taking
 * any on the island, and how far round it one stands with others once the island is full. */
const NEAR = 4, CROWD = 2;
/** Where on a full cell, in points of the graph, each more stands, so that they are told apart. */
const SHIFTS = [[0, 0], [1, 0], [0, 1], [-1, 0], [0, -1], [1, 1], [-1, 1], [1, -1], [-1, -1]];
/** How long a way, in points of the graph and in how many of eight directions, makes a place one
 * to walk from. */
const STEP_OUT = 4, WAYS_OUT = 3;
/** The built part of the island reaches this far past its outermost building, in tiles, and is
 * at least this far across each way. */
const MARGIN = 4, LEAST = 6;
/** Room kept between a car and a figure on a road, and a car's half length and width, in art
 * units. */
const CAR_CLEAR = (FIGURE / 2) * TILE + 2, CAR_LONG = 10.6, CAR_WIDE = 5;
/** The milliseconds one placing spends putting newcomers, at least one; those left over are put
 * by the next. */
const PLACE_MS = 3;
/** How many stand round the fountain's basin, a figure apart. */
const RING_PLACES = Math.floor((2 * Math.PI * ROUND_BASIN) / (FIGURE + 0.05));
const NONE = [];

/** The greatest common divisor of two positive integers. */
function gcd(a, b) {
  while (b) [a, b] = [b, a % b];
  return a;
}

/** Whether the straight way from `(x, z)` to `(u, v)` is `free` all along. */
function clearLine(free, x, z, u, v) {
  const steps = Math.ceil(Math.hypot(u - x, v - z) / PROBE);
  for (let i = 1; i <= steps; i++) {
    if (!free(x + ((u - x) * i) / steps, z + ((v - z) * i) / steps)) return false;
  }
  return true;
}

/**
 * The places a newcomer may be put, over an island of `radius` tiles: cell `c` is the point
 * `x(c)`, `z(c)`, which `free` (as `walkable` returns it) says whether a figure may stand on,
 * and `count[c]` is how many figures stand within a figure's width of it.
 */
class Cells {
  constructor(free, radius) {
    this.half = Math.ceil((radius + 3) / CELL);
    this.n = this.half * 2 + 1;
    this.free = free;
    /** Whether each is free: -1 till asked. */
    this.ok = new Int8Array(this.n * this.n).fill(-1);
    this.count = new Uint16Array(this.n * this.n);
    /** How many have been found free. */
    this.opens = 0;
    // A stride that shares no factor with the number of cells, so that `scan` visits each once.
    const size = this.n * this.n;
    let stride = Math.round(size * 0.618) | 1;
    while (gcd(stride, size) !== 1) stride += 2;
    this.stride = stride;
  }

  x(c) {
    return ((c % this.n) - this.half) * CELL;
  }

  z(c) {
    return (Math.floor(c / this.n) - this.half) * CELL;
  }

  open(c) {
    if (this.ok[c] < 0) {
      this.ok[c] = this.free(this.x(c), this.z(c)) ? 1 : 0;
      this.opens += this.ok[c];
    }
    return this.ok[c] === 1;
  }

  /** The `i`th cell, for `i` from 0 to the number of cells, in an order that visits each once and
   * goes all over the island: a search over the whole island that stops anywhere has still looked
   * everywhere a little. Nothing is listed or sorted. */
  scan(i) {
    const size = this.n * this.n;
    return (i % size) * this.stride % size;
  }

  /** Count, by `by`, a figure at `(x, z)` on each cell it reaches. */
  add(x, z, by = 1) {
    const { half, n } = this, i = Math.round(x / CELL) + half, j = Math.round(z / CELL) + half;
    for (let b = j - 1; b <= j + 1; b++) {
      for (let a = i - 1; a <= i + 1; a++) {
        if (a < 0 || b < 0 || a >= n || b >= n) continue;
        const c = b * n + a;
        if (Math.hypot(this.x(c) - x, this.z(c) - z) < FIGURE) this.count[c] = Math.max(0, this.count[c] + by);
      }
    }
  }

  /** Whether no figure reaches `c` or any cell beside it. */
  alone(c) {
    const { n, count } = this, i = c % n, j = Math.floor(c / n);
    for (let b = Math.max(0, j - 1); b <= Math.min(n - 1, j + 1); b++) {
      for (let a = Math.max(0, i - 1); a <= Math.min(n - 1, i + 1); a++) if (count[b * n + a]) return false;
    }
    return true;
  }

  /** The first cell round `(u, v)`, square by square out to `far` cells, that `good` takes, or
   * -1. */
  seek(u, v, far, good) {
    const { half, n } = this, clamp = t => Math.max(0, Math.min(n - 1, Math.round(t / CELL) + half));
    const ci = clamp(u), cj = clamp(v);
    if (good(cj * n + ci)) return cj * n + ci;
    // No further than the farthest side of the grid.
    const most = Math.min(far, Math.max(ci, cj, n - 1 - ci, n - 1 - cj));
    for (let r = 1; r <= most; r++) {
      // The four sides of the square, each from one corner up to the next.
      for (let side = 0; side < 4; side++) {
        for (let k = -r; k < r; k++) {
          const i = side === 0 ? ci + k : side === 1 ? ci + r : side === 2 ? ci - k : ci - r;
          const j = side === 0 ? cj - r : side === 1 ? cj + k : side === 2 ? cj + r : cj - k;
          if (i >= 0 && j >= 0 && i < n && j < n && good(j * n + i)) return j * n + i;
        }
      }
    }
    return -1;
  }
}

/** Where each walker is making for, by squares a figure wide, to find who makes for a place. */
class Goals {
  constructor() {
    this.at = new Map();
  }

  key(x, z) {
    return (Math.floor(x / FIGURE) + 4096) * 8192 + Math.floor(z / FIGURE) + 4096;
  }

  /** `w` makes for `(x, z)` now. */
  set(w, x, z) {
    this.drop(w);
    [w.gx, w.gz] = [x, z];
    const key = this.key(x, z);
    if (!this.at.has(key)) this.at.set(key, []);
    this.at.get(key).push(w);
  }

  drop(w) {
    const list = this.at.get(this.key(w.gx, w.gz)), i = list ? list.indexOf(w) : -1;
    if (i >= 0) list.splice(i, 1);
  }

  /** Whether any but `w` makes for somewhere within a figure's width of `(x, z)`. */
  taken(x, z, w) {
    for (let i = -1; i <= 1; i++) {
      for (let j = -1; j <= 1; j++) {
        for (const o of this.at.get(this.key(x + i * FIGURE, z + j * FIGURE)) ?? NONE) {
          if (o !== w && Math.hypot(x - o.gx, z - o.gz) < FIGURE) return true;
        }
      }
    }
    return false;
  }
}

/**
 * The walkers of those in no room. Each walker is `{ key, x, z, heading, walking, ... }`, in
 * tiles and radians; the rest of it is this class's own.
 *
 * Its life, once a frame: `place` when who is out or the island changes (cheap: a newcomer
 * stands at once on a free place; while `waiting` says some are left over, place again next
 * frame), then `work` with the frame's share of time, which builds the graph of a changed island
 * bit by bit and then finds ways for those waiting for one, in turn; then `step` for each
 * walker. Until the graph is ready nobody sets off. `now`, given to `place`, `work` and `step`,
 * is the island's clock in seconds, the one the cars go by (`carAt`): it must stand still
 * whenever the walkers do (motion off, a hall open), so a car never moves onto one.
 */
export class Strollers {
  constructor() {
    this.byKey = new Map();
    /** In the order they were last given. */
    this.list = [];
    /** Whether a figure may be at a place, as `walkable` gives it, and the cells for newcomers. */
    this.free = null;
    this.cells = null;
    /** The graph of the island once built, and its steps while it is being built. */
    this.paths = null;
    this.making = null;
    /** The radius and stage the graph is built for. */
    this.shape = [0, 0];
    this.cars = NONE;
    this.ground = null;
    this.solid = null;
    /** How far the built part reaches from the middle, each way. */
    this.reach = LEAST;
    /** Those waiting for a way, served from `head`. */
    this.queue = [];
    this.head = 0;
    /** The milliseconds one placing spends putting newcomers, and how many it left over. */
    this.placeMs = PLACE_MS;
    this.waiting = 0;
    /** Where those round the fountain stand, and where each is making for. */
    this.round = [];
    this.onRing = 0;
    this.goals = new Goals();
    /** Whether anyone may have moved since `cells` and `round` last counted who stands where. */
    this.stale = true;
  }

  /**
   * The walkers for `keys`, in that order (null for one not out yet), on the island `around` (as
   * `walkable` takes it) with `solid`, among `cars` (as `buildIsland` gives them) at `now`.
   * Those already out stay where they are while that is still open; one crossing a road goes
   * on, or back, only while that way is still open and clear of the cars, and is otherwise
   * moved, like one whose ground is taken, to the nearest free place. The others get places
   * spread over the island, each in an area that goes by its name, never on anything a figure
   * may not stand on: on an island too small for all of them, those placed last stand together
   * on open ground. Newcomers are put for `placeMs` milliseconds, one at least; the others, as
   * many as `waiting` says, are not out yet (null), and are put by the next placings, which
   * nobody already out notices.
   */
  place(keys, around, solid = NONE, cars = NONE, now = 0) {
    const ground = `${around.stage}|${around.radius}|${(around.plots ?? []).map(p => `${p.x}:${p.z}`).join()}`;
    const changed = ground !== this.ground || solid !== this.solid, fleet = cars !== this.cars;
    this.cars = cars;
    if (changed) {
      [this.ground, this.solid] = [ground, solid];
      this.free = walkable(around, solid);
      this.cells = new Cells(this.free, around.radius ?? 0);
      this.stale = true;
      // The graph of the new island is built in `work`, over the next frames.
      [this.paths, this.making, this.shape] = [null, null, [around.radius ?? 0, around.stage ?? 0]];
      const built = (around.plots ?? []).reduce((far, p) => Math.max(far, Math.abs(p.x) + MARGIN, Math.abs(p.z) + MARGIN), 0);
      this.reach = Math.max(LEAST, built || (around.radius ?? 0) * 0.6);
    }
    const kept = new Map(), moved = new Set();
    for (const key of keys) {
      const w = this.byKey.get(key);
      if (!w) continue;
      if ((changed || fleet) && !this.recheck(w, changed, now)) moved.add(w);
      kept.set(key, w);
    }
    // Those gone make for nowhere.
    for (const [key, w] of this.byKey) if (!kept.has(key)) this.goals.drop(w);
    this.byKey = kept;
    this.list = [...kept.values()];
    this.waiting = 0;
    // With nobody to place, that is all.
    if (!moved.size && kept.size === keys.length) return this.list;
    for (const w of moved) w.lost = true;
    // Those moving are counted again without where they stood.
    if (moved.size) this.stale = true;
    this.occupied();
    const batch = Strollers.batch();
    // Newcomers while the time lasts, one at least; the rest next time.
    const until = performance.now() + this.placeMs;
    let put = 0;
    for (const key of keys) {
      let w = kept.get(key);
      if (w && !moved.has(w)) continue;
      if (!w && put && performance.now() >= until) {
        this.waiting++;
        continue;
      }
      if (w) {
        // Its ground is gone: the nearest free place, looked at again once the graph is there.
        this.settle(w, w.x, w.z, batch);
        [w.cross, w.path, w.fresh, w.lost] = [false, null, true, false];
      } else {
        put++;
        w = {
          key, x: 0, z: 0, tx: 0, tz: 0, ox: 0, oz: 0, cross: false, path: null, at: 0, gx: 0, gz: 0, home: [0, 0],
          wait: 0, waited: 0, walked: 0, stretch: STRETCH[0], rolls: 0, heading: 0, walking: false, queued: false, fresh: true,
          lost: false,
        };
        const own = [this.roll(w), this.roll(w)], wantsRing = this.roll(w) < 0.25;
        w.home = [(own[0] * 2 - 1) * this.reach, (own[1] * 2 - 1) * this.reach];
        // A third of them at most are round the fountain, or the one of a very few.
        const ring = wantsRing && this.onRing < Math.max(1, Math.floor(keys.length / 3));
        this.settle(w, ...w.home, batch, { ring, angle: own[0], spread: true });
        w.heading = Math.atan2(w.x, w.z);
        w.wait = REST[1] * this.roll(w);
        kept.set(key, w);
      }
      // With the graph there it is looked at in turn, to see that it can walk from there; without,
      // when the graph is.
      if (this.paths) this.enqueue(w);
      this.take(w);
    }
    const out = keys.map(key => kept.get(key) ?? null);
    this.list = out.filter(Boolean);
    return out;
  }

  /** What one placing has found full, and how far its searches over the whole island have gone. */
  static batch() {
    return { full: [false, false, false, false], from: [0, 0], turn: 0, none: false };
  }

  /** Make `cells`, `round` and `onRing` count who stands where now, unless nobody has moved since
   * they last did; those whose ground is gone are not counted. */
  occupied() {
    if (!this.stale) return;
    this.stale = false;
    this.cells.count.fill(0);
    [this.round, this.onRing] = [[], 0];
    for (const w of this.byKey.values()) if (!w.lost) this.take(w);
  }

  /** Count `w`, where it is and where it is going, as standing there. */
  take(w) {
    const going = w.tx !== w.x || w.tz !== w.z, near = ROUND_BASIN + FIGURE;
    this.onRing += this.atRing(w.x, w.z);
    this.cells.add(w.x, w.z);
    if (going) this.cells.add(w.tx, w.tz);
    if (Math.hypot(w.x, w.z) < near) this.round.push([w.x, w.z]);
    if (going && Math.hypot(w.tx, w.tz) < near) this.round.push([w.tx, w.tz]);
  }

  /** After the island or its cars changed: whether `w` may stay where it is. One crossing a road
   * goes on, or else back, if that way is open on the island as it is now and clear of the cars
   * from `now`; one on the ground stays if that is still open (`ground` says whether the ground
   * changed, not only the cars) and looks for a new way. */
  recheck(w, ground, now) {
    if (w.cross) {
      if (!this.way(w.x, w.z, w.tx, w.tz, now)) {
        if (!this.way(w.x, w.z, w.ox, w.oz, now)) return false;
        // Back where it came from, and from there another way.
        [w.tx, w.tz, w.ox, w.oz, w.path] = [w.ox, w.oz, w.tx, w.tz, null];
      }
      if (ground) w.path = null;
      return true;
    }
    if (!ground) return true;
    if (!this.free(w.x, w.z)) return false;
    this.halt(w);
    w.path = null;
    return true;
  }

  /** Whether one at `(x, z)` may walk straight to `(u, v)`, setting off at `now`: over open
   * ground or road all the way, to open ground, and with no car coming near. */
  way(x, z, u, v, now) {
    const { free } = this, on = (a, b) => free(a, b) || free.road(a, b);
    return free(u, v) && on(x, z) && clearLine(on, x, z, u, v) && this.clearRoad(x, z, u, v, now);
  }

  /** Put `w` on a free place near `(u, v)`: with `spread`, first one with room round it, in the
   * built part and in view, from which the island can be walked; then open ground off the plaza
   * from which it can be walked; then, unless `better`, any free place; and with `ring`, first by
   * the fountain from its own `angle` (0 to 1). Each is looked for near `(u, v)` first and then
   * over the whole island. With no free place left it stands where the fewest already are near
   * `(u, v)`, on open ground, and with no open ground at all on the island where the Operator
   * starts. `batch` notes, for one placing, what is full. Returns whether it was put anywhere:
   * with `better` it is left where it is if there is no place the island can be walked from. */
  settle(w, u, v, batch, { ring = false, angle = 0, spread = false, better = false } = {}) {
    const { cells, paths, reach } = this, { count } = cells;
    const walks = c => !paths || paths.areaAt(cells.x(c), cells.z(c)) === paths.largest;
    const plain = c => {
      const x = cells.x(c), z = cells.z(c);
      return !this.atRing(x, z) && Math.hypot(x - OPERATOR_START.x, z - OPERATOR_START.z) >= FIGURE;
    };
    const roomy = c => count[c] === 0 && cells.open(c) && cells.alone(c) && plain(c)
      && Math.max(Math.abs(cells.x(c)), Math.abs(cells.z(c))) <= reach && walks(c)
      && this.roomy(cells.x(c), cells.z(c)) && !this.free.hidden(cells.x(c), cells.z(c));
    const tries = [spread && roomy, c => count[c] === 0 && cells.open(c) && plain(c) && walks(c), !better && (c => count[c] === 0 && cells.open(c))];
    // Round the fountain; once that is full, nobody more is put there in this placing.
    const round = () => {
      const spot = batch.full[3] ? null : this.ringSpot(angle);
      batch.full[3] = !spot;
      return spot;
    };
    let at = -1, spot = ring ? round() : null;
    for (let k = 0; k < tries.length && !spot && at < 0; k++) {
      if (!tries[k] || batch.full[k]) continue;
      at = cells.seek(u, v, NEAR, tries[k]);
      if (at >= 0) continue;
      if (!k) {
        // Nowhere near has room round it: the island is getting full.
        batch.full[k] = true;
        continue;
      }
      // Over the whole island, in an order of its own, from where the last such search ended:
      // what was taken then is still taken.
      const size = cells.n * cells.n;
      while (batch.from[k - 1] < size && !tries[k](cells.scan(batch.from[k - 1]))) batch.from[k - 1]++;
      if (batch.from[k - 1] < size) at = cells.scan(batch.from[k - 1]);
      else batch.full[k] = true;
    }
    if (better && at < 0) return false;
    if (at < 0 && !spot) spot = round();
    if (at < 0 && !spot) at = this.crowd(u, v, batch);
    if (at >= 0) {
      // On a cell where others stand already, a little to one side, where that is free too.
      const x = cells.x(at), z = cells.z(at), sides = SHIFTS.filter(([i, j]) => this.free(x + i * STEP, z + j * STEP));
      const [i, j] = sides[count[at] % sides.length];
      spot = [x + i * STEP, z + j * STEP];
    }
    [w.x, w.z] = spot ?? [OPERATOR_START.x, OPERATOR_START.z];
    [w.tx, w.tz] = [w.x, w.z];
    this.goals.set(w, w.x, w.z);
    return true;
  }

  /** On a full island, the open cell near `(u, v)` with the fewest on it, or, with none near, the
   * next of all the open cells in turn; -1 with none at all. */
  crowd(u, v, batch) {
    const { cells } = this, { n, half, count } = cells;
    const ci = Math.round(u / CELL) + half, cj = Math.round(v / CELL) + half;
    let best = -1;
    for (let j = Math.max(0, cj - CROWD); j <= Math.min(n - 1, cj + CROWD); j++) {
      for (let i = Math.max(0, ci - CROWD); i <= Math.min(n - 1, ci + CROWD); i++) {
        const c = j * n + i;
        if (cells.open(c) && (best < 0 || count[c] < count[best])) best = c;
      }
    }
    if (best >= 0 || batch.none) return best;
    // Every open cell in turn: with none at all, nobody more looks in this placing.
    const size = n * n;
    for (let i = 0; i < size; i++) {
      const c = cells.scan(batch.turn++);
      if (cells.open(c)) return c;
    }
    batch.none = true;
    return -1;
  }

  /** A free place round the fountain, a figure from anyone there, nearest to `angle` (0 to 1)
   * either way, or null. */
  ringSpot(angle) {
    const from = Math.round(angle * RING_PLACES);
    for (let i = 0; i < RING_PLACES; i++) {
      const a = ((from + (i % 2 ? (i + 1) / 2 : -i / 2)) / RING_PLACES) * Math.PI * 2;
      const x = Math.cos(a) * ROUND_BASIN, z = Math.sin(a) * ROUND_BASIN;
      if (!this.free(x, z) || Math.hypot(x - OPERATOR_START.x, z - OPERATOR_START.z) < FIGURE) continue;
      if (this.round.some(([p, q]) => Math.hypot(x - p, z - q) < FIGURE)) continue;
      if (this.paths && this.paths.areaOf(this.paths.near(x, z, (...line) => clearLine(this.free, ...line))) !== this.paths.largest) continue;
      return [x, z];
    }
    return null;
  }

  /** Whether there is open ground straight from `(x, z)` for `STEP_OUT` points of the graph in
   * `WAYS_OUT` of the eight directions: somewhere to walk to. */
  roomy(x, z) {
    let open = 0;
    for (let i = -1; i <= 1; i++) {
      for (let j = -1; j <= 1; j++) {
        if (!i && !j) continue;
        let s = 1;
        while (s <= STEP_OUT && this.free(x + i * s * STEP, z + j * s * STEP)) s++;
        if (s > STEP_OUT && ++open >= WAYS_OUT) return true;
      }
    }
    return false;
  }

  /**
   * Spend about `ms` milliseconds: on the graph of a changed island while it is not ready, and
   * then on ways for those waiting, in turn, at least one a call; with motion off (`moving`
   * false) nobody is moved or given a way. `now` is the island's clock, in seconds, and `op`
   * where the Operator stands, which nobody makes for.
   */
  work(ms, now = 0, op = null, moving = true) {
    const until = performance.now() + ms;
    if (!this.paths) {
      // Nobody out, no graph.
      if (!this.list.length) return;
      this.making ??= pathSteps(this.free, ...this.shape);
      let step = this.making.next();
      while (!step.done && performance.now() < until) step = this.making.next();
      if (!step.done) return;
      [this.paths, this.making] = [step.value, null];
      // Each placed before it is looked at in turn: can it walk the island from there?
      for (const w of this.list) if (w.fresh) this.enqueue(w);
    }
    for (let served = 0; this.head < this.queue.length && (!served || performance.now() < until); served++) {
      const w = this.queue[this.head++];
      w.queued = false;
      if (this.byKey.get(w.key) === w) this.serve(w, op, now, moving);
    }
    if (this.head > 64 && this.head * 2 > this.queue.length) [this.queue, this.head] = [this.queue.slice(this.head), 0];
  }

  /** Wait in the queue for a way, unless already waiting. */
  enqueue(w) {
    if (w.queued) return;
    w.queued = true;
    this.queue.push(w);
  }

  /** `w`'s turn in the queue: one just placed is moved if it stands where the island cannot be
   * walked from and there is a better place; one ready to go is given a way, or waits and goes to
   * the back. One asleep, or any with motion off (`moving` false), is not moved, nor given a way:
   * it comes back to the queue when it next wants to go somewhere. */
  serve(w, op, now, moving = true) {
    if (w.awake === false || !moving) return;
    if (w.fresh) {
      w.fresh = false;
      if (this.paths.areaOf(this.start(w)) !== this.paths.largest) this.move(w, ...w.home, true);
    }
    if (w.wait > 0 || w.walking || (w.path && w.at < w.path.length - 1)) return;
    if (!this.setOut(w, op)) {
      w.wait = STUCK;
      return;
    }
    this.next(w, op, now);
  }

  /** The point of the graph `w` can walk to straight from where it stands, or -1. */
  start(w) {
    return this.paths.near(w.x, w.z, (...line) => clearLine(this.free, ...line));
  }

  /** Put `w`, standing, on a free place near `(u, v)`, counting who stands where first if anyone
   * has moved; with `better` only on open ground from which the island can be walked (where it
   * is known), and not at all if there is none. */
  move(w, u, v, better = false) {
    this.occupied();
    this.cells.add(w.x, w.z, -1);
    if (this.settle(w, u, v, Strollers.batch(), { spread: better, better })) [w.cross, w.path] = [false, null];
    this.cells.add(w.x, w.z);
  }

  /** Whether `(x, z)` is on the plaza's pavement, round the fountain. */
  atRing(x, z) {
    return Math.hypot(x, z) < ROUND_BASIN + FIGURE / 2;
  }

  /** The next of `w`'s own numbers, 0 to 1: the same for the same name and turn. */
  roll(w) {
    return scatter((seedOf(w.key) + Math.imul(++w.rolls, 0x9e3779b9)) | 0);
  }

  /** End `w`'s leg where it is. */
  halt(w) {
    [w.tx, w.tz, w.cross] = [w.x, w.z, false];
  }

  /** Move `w`, one of those placed, on by `dt` seconds of the island's clock, which then reads
   * `now`. `op` is where the Operator stands. One that is away only finishes crossing a road. */
  step(w, dt, op, now = 0) {
    if (w.awake === false && !w.cross) {
      w.walking = false;
      return;
    }
    // Who stands where is to be counted again before anyone is placed.
    this.stale = true;
    const to = Math.hypot(w.tx - w.x, w.tz - w.z);
    w.walking = to > 0;
    if (!w.walking) {
      if ((w.wait -= dt) <= 0) this.next(w, op, now);
      return;
    }
    const pace = STROLL_SPEED * dt;
    w.walked += Math.min(pace, to);
    w.heading = Math.atan2(w.tx - w.x, w.tz - w.z);
    if (pace < to) {
      w.x += ((w.tx - w.x) / to) * pace;
      w.z += ((w.tz - w.z) / to) * pace;
      return;
    }
    [w.x, w.z, w.cross] = [w.tx, w.tz, false];
    this.arrive(w);
  }

  /** `w` is at the end of a leg: it rests after a good stretch, or goes straight on. It never
   * rests on a road, where another is standing or, but at the end, out of sight. */
  arrive(w) {
    const there = !w.path || w.at >= w.path.length - 1;
    if (!there && (w.walked < w.stretch || this.free.hidden(w.x, w.z))) return;
    if (!this.free(w.x, w.z) || this.list.some(o => o !== w && !o.walking && Math.hypot(w.x - o.x, w.z - o.z) < FIGURE)) return;
    w.wait = REST[0] + (REST[1] - REST[0]) * this.roll(w);
    w.stretch = STRETCH[0] + (STRETCH[1] - STRETCH[0]) * this.roll(w);
    w.walked = 0;
  }

  /** Start `w`'s next leg towards the place it is making for; with none, it joins the queue. */
  next(w, op, now) {
    if (!w.path || w.at >= w.path.length - 1) {
      this.enqueue(w);
      return;
    }
    const { path } = w, { paths } = this;
    let to = w.at + 1;
    if (w.at >= 0 && paths.crosses(path[w.at], path[to])) {
      const x = paths.x(path[to]), z = paths.z(path[to]);
      if (!this.clearRoad(w.x, w.z, x, z, now)) {
        // It waits at the kerb, and in the end goes another way.
        w.wait = LOOK;
        if ((w.waited += LOOK) > PATIENCE) [w.path, w.waited] = [null, 0];
        return;
      }
      [w.ox, w.oz, w.cross, w.waited] = [w.x, w.z, true, 0];
    } else {
      // As far along the way as one straight open leg reaches.
      while (to + 1 < path.length && !paths.crosses(path[to], path[to + 1])) {
        const x = paths.x(path[to + 1]), z = paths.z(path[to + 1]);
        if (Math.hypot(x - w.x, z - w.z) > LEG || !clearLine(this.free, w.x, w.z, x, z)) break;
        to++;
      }
    }
    [w.at, w.tx, w.tz] = [to, paths.x(path[to]), paths.z(path[to])];
  }

  /** Give `w` a place to make for, far off and in another quarter of the island where there is
   * one, and the way there. One that can reach no point of the graph from where it stands is first moved to the
   * nearest place that can. */
  setOut(w, op) {
    const { paths } = this;
    let start = this.start(w);
    w.path = null;
    if (start < 0) {
      this.move(w, w.x, w.z);
      start = this.start(w);
      if (start < 0) return false;
    }
    const area = paths.areas[paths.area[start]];
    for (let i = 0; i < TRIES; i++) {
      const goal = area[Math.floor(this.roll(w) * area.length)], x = paths.x(goal), z = paths.z(goal);
      // At first only a place in view, far off and in another quarter of the island.
      const across = (x > 0) !== (w.x > 0) || (z > 0) !== (w.z > 0);
      if (i < PICKY && (Math.hypot(x - w.x, z - w.z) < FAR || !across || this.free.hidden(x, z))) continue;
      if (op && Math.hypot(x - op.x, z - op.z) < FIGURE) continue;
      if (this.goals.taken(x, z, w)) continue;
      [w.path, w.at] = [paths.route(start, goal), -1];
      this.goals.set(w, x, z);
      return true;
    }
    return false;
  }

  /** Whether no car comes near one walking from `(x, z)` to `(u, v)`, setting off at `now`. */
  clearRoad(x, z, u, v, now) {
    const long = Math.hypot(u - x, v - z), takes = long / STROLL_SPEED;
    const mx = ((x + u) / 2) * TILE, mz = ((z + v) / 2) * TILE, reach = (long / 2) * TILE + 48;
    for (const car of this.cars) {
      // Only a car whose road passes by, or round the fountain, can come near.
      const s = Math.max(0, Math.min(car.length, (mx - car.x) * car.dx + (mz - car.z) * car.dz));
      if (Math.hypot(mx - car.x - car.dx * s, mz - car.z - car.dz * s) > reach && Math.hypot(mx, mz) > 120) continue;
      for (let t = 0; t < takes + TICK; t += TICK) {
        const by = Math.min(t, takes) / (takes || 1), at = carAt(car, now + t);
        const cos = Math.abs(Math.cos(at.turn)), sin = Math.abs(Math.sin(at.turn));
        const dx = Math.max(Math.abs((x + (u - x) * by) * TILE - at.x) - CAR_LONG * cos - CAR_WIDE * sin, 0);
        const dz = Math.max(Math.abs((z + (v - z) * by) * TILE - at.z) - CAR_LONG * sin - CAR_WIDE * cos, 0);
        if (Math.hypot(dx, dz) < CAR_CLEAR) return false;
      }
    }
    return true;
  }
}
