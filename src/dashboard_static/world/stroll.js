// Those in no room, out on the island: where each is, and its stroll. One that is listening
// picks a far place anywhere it can walk to, goes there in straight legs, rests on the way and
// picks another; one that is away stays where it is, asleep. A road is only crossed, straight
// over, and only while no car will come near. Each keeps its place from one placing to the
// next, which is why this holds state: nobody jumps when an agent joins a room or when motion
// is switched off.
import { TILE } from './geo.js';
import { carAt } from './island.js';
import { FIGURE, OPERATOR_START, ROUND_BASIN, seedOf, scatter, walkable } from './layout.js';
import { STEP, buildPaths, pathSteps } from './paths.js';

/** The pace of a stroll, in tiles a second. */
export const STROLL_SPEED = 1.2;
/** The shortest and longest rest, in seconds, and how far is walked between two, in tiles. */
export const REST = [1.5, 4];
const STRETCH = [2, 4.5];
/** The longest straight leg, in tiles, and how far off a place to make for should be. */
const LEG = 6, FAR = 8;
/** How long to wait after finding nowhere to go, how often to look again at a road, and how
 * long to wait there before going another way, in seconds. */
const STUCK = 1, LOOK = 0.3, PATIENCE = 12;
/** How closely a leg is checked, in tiles, and a crossing, in seconds. */
const PROBE = 0.1, TICK = 0.1;
/** How far apart they start while there is ground for it, so that each has somewhere to go,
 * and how long a way, in points of the graph and in how many of eight directions, makes a place
 * one to walk from. */
const ELBOW = 2, STEP_OUT = 4, WAYS_OUT = 3;
/** The built part of the island reaches this far past its outermost building, in tiles, and is
 * at least this far across each way. */
const MARGIN = 4, LEAST = 6;
/** Room kept between a car and a figure on a road, and a car's half length and width, in art
 * units. */
const CAR_CLEAR = (FIGURE / 2) * TILE + 2, CAR_LONG = 10.6, CAR_WIDE = 5;
const NONE = [];

/** Whether the straight way from `(x, z)` to `(u, v)` is free all along. */
export function clearLine(free, x, z, u, v) {
  const steps = Math.ceil(Math.hypot(u - x, v - z) / PROBE);
  for (let i = 1; i <= steps; i++) {
    if (!free(x + ((u - x) * i) / steps, z + ((v - z) * i) / steps)) return false;
  }
  return true;
}

export class Strollers {
  constructor() {
    this.byKey = new Map();
    /** In the order they were last given. */
    this.list = [];
    this.free = null;
    this.paths = null;
    /** The graph of a changed island, while it is being built. */
    this.making = null;
    this.cars = NONE;
    /** The clock at the last search. */
    this.searched = 0;
    this.ground = null;
    this.solid = null;
    /** How far the built part reaches from the middle, each way. */
    this.reach = LEAST;
  }

  /** The walkers for `keys`, in that order, on the island `around` (as `walkable` takes it)
   * with `solid`, among `cars` (as `buildIsland` gives them). Those already out stay where
   * they are while that is still open; the others get places spread over the island, each in an
   * area that goes by its name. */
  place(keys, around, solid = NONE, cars = NONE) {
    this.cars = cars;
    const ground = `${around.stage}|${around.radius}|${(around.plots ?? []).map(p => `${p.x}:${p.z}`).join()}`;
    const changed = ground !== this.ground || solid !== this.solid;
    if (changed) {
      [this.ground, this.solid] = [ground, solid];
      this.free = walkable(around, solid);
      // The first graph is built at once; that of a changed island over the next frames.
      this.making = this.paths ? pathSteps(this.free, around.radius ?? 0, around.stage ?? 0) : null;
      this.paths = this.making ? null : buildPaths(this.free, around.radius ?? 0, around.stage ?? 0);
      const built = (around.plots ?? []).reduce((far, p) => Math.max(far, Math.abs(p.x) + MARGIN, Math.abs(p.z) + MARGIN), 0);
      this.reach = Math.max(LEAST, built || (around.radius ?? 0) * 0.6);
    }
    const kept = new Map();
    for (const key of keys) {
      const w = this.byKey.get(key);
      if (!w) continue;
      if (changed) {
        // One on a road finishes crossing it; any other stays, and looks for a new way.
        const crossing = w.cross && this.free(w.tx, w.tz);
        if (!crossing && !this.free(w.x, w.z)) continue;
        if (!crossing) this.halt(w);
        w.path = null;
      }
      kept.set(key, w);
    }
    this.byKey = kept;
    const taken = [...kept.values()];
    for (const key of keys) {
      if (kept.has(key)) continue;
      // A newcomer needs the graph now.
      this.work(Infinity);
      const w = {
        key, x: 0, z: 0, tx: 0, tz: 0, ox: 0, oz: 0, cross: false, since: 0, gone: 0, path: null, at: 0, gx: 0, gz: 0,
        wait: 0, waited: 0, walked: 0, stretch: STRETCH[0], rolls: 0, heading: 0, walking: false,
      };
      const onRing = taken.filter(o => this.atRing(o.x, o.z)).length;
      // A third of them at most are round the fountain, or the one of a very few.
      this.settle(w, taken, onRing < Math.max(1, Math.floor(keys.length / 3)));
      w.wait = REST[1] * this.roll(w);
      kept.set(key, w);
      taken.push(w);
    }
    this.list = keys.map(key => kept.get(key));
    return this.list;
  }

  /** Carry on for `ms` with the graph of a changed island. */
  work(ms) {
    if (!this.making) return;
    const until = performance.now() + ms;
    let step = this.making.next();
    while (!step.done && performance.now() < until) step = this.making.next();
    if (step.done) [this.paths, this.making] = [step.value, null];
  }

  /** Whether `(x, z)` is on the plaza's pavement, round the fountain. */
  atRing(x, z) {
    return Math.hypot(x, z) < ROUND_BASIN + FIGURE / 2;
  }

  /** Give `w` a place to start, apart from those `taken`. It is one of the few round the
   * fountain only if `mayRing` and its name says so, or no other ground is left. */
  settle(w, taken, mayRing) {
    const { paths } = this;
    const apart = (x, z, gap) => taken.every(o => Math.hypot(x - o.x, z - o.z) >= gap && Math.hypot(x - o.tx, z - o.tz) >= gap);
    const own = [this.roll(w), this.roll(w)], wantsRing = this.roll(w) < 0.25;
    // Nobody starts in a pocket while the largest area, from which the island can be walked,
    // has room.
    const open = (x, z) => !this.atRing(x, z) && Math.hypot(x - OPERATOR_START.x, z - OPERATOR_START.z) >= FIGURE;
    const ring = () => {
      for (let i = 0; i < 64; i++) {
        // From its own angle, either way in turn.
        const a = (own[0] + (i % 2 ? i + 1 : -i) / 128) * Math.PI * 2;
        const x = Math.cos(a) * ROUND_BASIN, z = Math.sin(a) * ROUND_BASIN;
        if (!this.free(x, z) || !apart(x, z, FIGURE)) continue;
        const node = paths.near(x, z, (...way) => clearLine(this.free, ...way));
        if (node >= 0 && paths.area[node] === paths.largest) return [x, z];
      }
      return null;
    };
    // The nearest to the point its name gives, in the built part: first with room round it and
    // in view, then any free place.
    const [u, v] = [(own[0] * 2 - 1) * this.reach, (own[1] * 2 - 1) * this.reach];
    const near = (far, gap, good) => {
      const node = paths.search(u, v, far, at => {
        const x = paths.x(at), z = paths.z(at);
        return open(x, z) && apart(x, z, gap) && good(at, x, z);
      });
      return node < 0 ? null : [paths.x(node), paths.z(node)];
    };
    const large = at => paths.area[at] === paths.largest;
    const spot = (mayRing && wantsRing && ring())
      || near(this.reach, ELBOW, (at, x, z) => large(at) && Math.max(Math.abs(x), Math.abs(z)) <= this.reach
        && paths.roomy(at, STEP_OUT, WAYS_OUT) && !this.free.hidden(x, z))
      || near(this.reach * 3, FIGURE, large)
      || near(this.reach * 3, FIGURE, () => true)
      || ring();
    // With the land full there is no free place left: it stands where its name puts it.
    [w.x, w.z] = spot ?? [u, v];
    [w.tx, w.tz, w.gx, w.gz, w.heading] = [w.x, w.z, w.x, w.z, Math.atan2(w.x, w.z)];
  }

  /** The next of `w`'s own numbers, 0 to 1: the same for the same name and turn. */
  roll(w) {
    return scatter((seedOf(w.key) + Math.imul(++w.rolls, 0x9e3779b9)) | 0);
  }

  /** End `w`'s leg where it is. */
  halt(w) {
    [w.tx, w.tz, w.cross] = [w.x, w.z, false];
  }

  /** Move `w`, one of those placed, on by `dt` seconds. `op` is where the Operator stands, and
   * `now` the clock the cars go by. One that is away only finishes crossing a road. */
  step(w, dt, op, now = 0) {
    if (w.awake === false && !w.cross) {
      w.walking = false;
      return;
    }
    const left = Math.hypot(w.tx - w.x, w.tz - w.z);
    w.walking = left > 0;
    if (!w.walking) {
      if ((w.wait -= dt) <= 0) this.next(w, op, now);
      return;
    }
    if (w.cross) this.watch(w, now);
    const to = Math.hypot(w.tx - w.x, w.tz - w.z), pace = STROLL_SPEED * dt;
    w.walked += Math.min(pace, to);
    w.gone += dt;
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

  /** Start `w`'s next leg, towards the place it is making for or a new one. */
  next(w, op, now) {
    if (!this.paths) return;
    if (!w.path || w.at >= w.path.length - 1) {
      // One search to a frame: the others look again in the next.
      if (now && now === this.searched) return;
      this.searched = now;
      if (!this.setOut(w, op)) {
        w.wait = STUCK;
        return;
      }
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
      [w.ox, w.oz, w.cross, w.since, w.gone, w.waited] = [w.x, w.z, true, now, 0, 0];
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

  /** Give `w` a place to make for, far off where there is one, and the way there. */
  setOut(w, op) {
    const { paths } = this, clear = (a, b, c, d) => clearLine(this.free, a, b, c, d);
    const start = paths.near(w.x, w.z, clear);
    w.path = null;
    if (start < 0) return false;
    const area = paths.areas[paths.area[start]];
    for (let i = 0; i < 8; i++) {
      const goal = area[Math.floor(this.roll(w) * area.length)], x = paths.x(goal), z = paths.z(goal);
      if (i < 5 && (Math.hypot(x - w.x, z - w.z) < FAR || this.free.hidden(x, z))) continue;
      if (op && Math.hypot(x - op.x, z - op.z) < FIGURE) continue;
      if (this.list.some(o => o !== w && Math.hypot(x - o.gx, z - o.gz) < FIGURE)) continue;
      [w.path, w.at, w.gx, w.gz] = [paths.route(start, goal), -1, x, z];
      return true;
    }
    return false;
  }

  /** After a pause in the middle of a road (motion off, or a look into a hall) the cars are
   * not where they were reckoned: go back if the way on is no longer clear and the way back is. */
  watch(w, now) {
    if (Math.abs(now - w.since - w.gone) < 0.25) return;
    if (!this.clearRoad(w.x, w.z, w.tx, w.tz, now) && this.clearRoad(w.x, w.z, w.ox, w.oz, now)) {
      [w.tx, w.tz, w.ox, w.oz, w.path] = [w.ox, w.oz, w.tx, w.tz, null];
    }
    [w.since, w.gone] = [now, 0];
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
