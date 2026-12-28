// Run with node --test tests/world_stroll.mjs. Where those in no room walk on the island
// (src/dashboard_static/world/stroll.js and paths.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import { TILE } from '../src/dashboard_static/world/geo.js';
import { buildIsland, carAt } from '../src/dashboard_static/world/island.js';
import { along, coastAt, planIsland, walkable, FIGURE, FOOTER, OPERATOR_START, SQUARE } from '../src/dashboard_static/world/layout.js';
import { pathSteps } from '../src/dashboard_static/world/paths.js';
import { Strollers, STROLL_SPEED } from '../src/dashboard_static/world/stroll.js';

/** The island of `n` rooms, its greenery and cars, and what a figure walks round, in tiles;
 * made once. */
const made = new Map();
function island(n) {
  if (made.has(n)) return made.get(n);
  const laid = planIsland(Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, lot: i })));
  const plots = [...laid.plots.values()].map((p, i) => ({ ...p, private: i % 4 === 1, height: buildingFor({ name: p.name, agents: 2 }).height }));
  const around = { ...laid, plots };
  const built = buildIsland(around);
  const solid = [...built.ponds, ...built.plants.map(p => [p.x, p.z, (p.kind.startsWith('bush') ? 6 : 8) * p.scale])]
    .map(v => v.map(a => a / TILE));
  made.set(n, { around, cars: built.cars, solid });
  return made.get(n);
}

const names = count => Array.from({ length: count }, (_, i) => `walker-${i}`);

/** Strollers that put everyone out in one placing, however slow the machine. */
function unhurried(Kind = Strollers) {
  const s = new Kind();
  s.placeMs = Infinity;
  return s;
}

/** Place `keys` as the view does, a frame at a time, till none is left waiting: the walkers. */
function placeAll(strollers, keys, ...rest) {
  let list = strollers.place(keys, ...rest);
  for (let frames = 0; strollers.waiting && frames < 1e4; frames++) list = strollers.place(keys, ...rest);
  assert.equal(strollers.waiting, 0);
  return list;
}
/** Half a figure's width, in art units. A leg is probed every tenth of a tile, so it may graze a
 * corner by less than one unit. */
const HALF = (FIGURE / 2) * TILE, GRAZE = 1;
const into = ([x0, z0, x1, z1], x, z) => x > x0 - HALF + GRAZE && x < x1 + HALF - GRAZE && z > z0 - HALF + GRAZE && z < z1 + HALF - GRAZE;
const square = (x, z, r) => [x - r, z - r, x + r, z + r];
/** The tar of a way. */
function tar(w) {
  const [dx] = along(w), half = w.width / 2, across = Math.abs(dx) > 0.5;
  return [Math.min(w.a[0], w.b[0]) - (across ? 0 : half), Math.min(w.a[1], w.b[1]) - (across ? half : 0),
    Math.max(w.a[0], w.b[0]) + (across ? 0 : half), Math.max(w.a[1], w.b[1]) + (across ? half : 0)];
}

/** What `(x, z)`, in tiles, is in that no figure may walk through, or null. */
function shut({ around, solid }, x, z) {
  const u = x * TILE, v = z * TILE;
  if (Math.hypot(u, v) < 34 + HALF - GRAZE) return 'the basin';
  if (Math.hypot(x, z) >= coastAt(Math.atan2(z, x), around.radius)) return 'the sea';
  for (const p of around.plots) if (into(square(p.x * TILE, p.z * TILE, FOOTER), u, v)) return `${p.name}'s footer`;
  for (const [a, b] of around.lamps) if (into(square(a, b, 2.6), u, v)) return 'a lamp';
  for (const [a, b, r] of solid) if (into(square(a * TILE, b * TILE, r * TILE), u, v)) return 'a tree or a pond';
  return null;
}

/** Whether a figure standing at `(x, z)` is on a road, where none may stay. */
function onRoad({ around }, x, z) {
  if (!around.stage) return false;
  const u = x * TILE, v = z * TILE;
  // Round the fountain the pavement covers the ends of the main roads.
  if (Math.max(Math.abs(u), Math.abs(v)) < SQUARE) return Math.hypot(u, v) > 46;
  return around.ways.some(w => into(tar(w), u, v));
}

/** Whether a car reaches a figure at `(x, z)` at `now`. */
function struck({ cars }, x, z, now) {
  return cars.some(car => {
    const at = carAt(car, now), cos = Math.abs(Math.cos(at.turn)), sin = Math.abs(Math.sin(at.turn));
    return Math.hypot(Math.max(Math.abs(x * TILE - at.x) - 10.6 * cos - 5 * sin, 0), Math.max(Math.abs(z * TILE - at.z) - 10.6 * sin - 5 * cos, 0)) < HALF;
  });
}

/** Walk those of `strollers` for `seconds` of the island's clock from `from`, as the view does a
 * frame at a time, calling `each` after every step of one. */
function walk(strollers, seconds, each = () => {}, from = 0) {
  for (let step = 1; step <= seconds * 10; step++) {
    const now = from + step / 10;
    strollers.work(Infinity, now, OPERATOR_START);
    for (const w of strollers.list) {
      strollers.step(w, 0.1, OPERATOR_START, now);
      each(w, now);
    }
  }
}

/** Walk `strollers` from `now` until one of them is half way over a road away from the
 * fountain's square, at most `seconds`: that one and the clock then, or fail. */
function midCrossing(it, strollers, now = 0, seconds = 600) {
  for (let i = 0; i < seconds * 10; i++) {
    now += 0.1;
    strollers.work(Infinity, now, OPERATOR_START);
    for (const w of strollers.list) {
      strollers.step(w, 0.1, OPERATOR_START, now);
      const square = SQUARE / TILE + 1, out = Math.max(Math.abs(w.x), Math.abs(w.z), Math.abs(w.ox), Math.abs(w.oz)) > square
        && Math.min(Math.max(Math.abs(w.x), Math.abs(w.z)), Math.max(Math.abs(w.tx), Math.abs(w.tz)), Math.max(Math.abs(w.ox), Math.abs(w.oz))) > square;
      if (w.cross && out && onRoad(it, w.x, w.z) && Math.hypot(w.tx - w.x, w.tz - w.z) > 1.2) return { w, now };
    }
  }
  assert.fail(`nobody was half way over a road in ${seconds} s`);
}

/** The graph of `free` on the island `around`, built at once. */
function graphOf(free, around) {
  const steps = pathSteps(free, around.radius, around.stage);
  let step = steps.next();
  while (!step.done) step = steps.next();
  return step.value;
}

/** A car standing still at `(x, z)`, in tiles. */
const parked = (x, z) => ({ x: x * TILE, z: z * TILE, dx: 1, dz: 0, length: 1e-6, lane: 0, offset: 0, color: 0 });

/** Where `w` is, as a test's message. */
const where = w => `${w.key} at ${w.x.toFixed(2)}, ${w.z.toFixed(2)}`;

test('over a long walk they cross the island, never through anything, never resting on a road, and no car reaches them', () => {
  for (const n of [5, 9, 15, 30, 48]) {
    const it = island(n), strollers = unhurried();
    const list = strollers.place(names(6), it.around, it.solid, it.cars);
    const quarters = list.map(() => new Set());
    let walking = 0, crossings = 0, on = new Set();
    walk(strollers, 900, (w, now) => {
      const i = list.indexOf(w), at = `${n} rooms: ${where(w)}`;
      quarters[i].add((w.x > 0) + 2 * (w.z > 0));
      walking += w.walking;
      if (w.cross && !on.has(w)) crossings++;
      on[w.cross ? 'add' : 'delete'](w);
      assert.equal(shut(it, w.x, w.z), null, at);
      if (!w.walking) assert.ok(!onRoad(it, w.x, w.z), `${at}: resting on a road`);
      assert.ok(!struck(it, w.x, w.z, now), `${at}: under a car`);
    });
    assert.ok(quarters.every(q => q.size >= 3), `${n} rooms: ${quarters.map(q => q.size)} quarters visited`);
    const share = walking / (9000 * 6);
    assert.ok(share > 0.4 && share < 0.65, `${n} rooms: walking ${(share * 100).toFixed(0)}% of the time`);
    assert.ok(n < 9 || crossings > 20, `${n} rooms: ${crossings} crossings`);
  }
});

test('many out keep their own destinations and walk at the pace of a stroll', () => {
  const it = island(15), strollers = unhurried();
  const list = strollers.place(names(40), it.around, it.solid, it.cars);
  // Once the graph is there and each has been looked at, nobody jumps.
  strollers.work(Infinity);
  const was = list.map(w => [w.x, w.z]);
  walk(strollers, 60, (w, now) => {
    const i = list.indexOf(w);
    assert.ok(Math.hypot(w.x - was[i][0], w.z - was[i][1]) <= STROLL_SPEED * 0.1 + 1e-9, `${w.key}: faster than a stroll`);
    was[i] = [w.x, w.z];
    assert.ok(!struck(it, w.x, w.z, now), `${w.key} under a car`);
  });
  list.forEach((a, i) => {
    for (const b of list.slice(0, i)) assert.ok(Math.hypot(a.gx - b.gx, a.gz - b.gz) >= FIGURE - 1e-6, `${a.key} and ${b.key} make for one place`);
  });
});

test('they start spread over the island, few of them round the fountain and, once it can be walked, none in a pocket', () => {
  for (const n of [5, 15, 30]) {
    const it = island(n);
    for (const count of [6, 20]) {
      const strollers = unhurried(), list = strollers.place(names(count), it.around, it.solid, it.cars);
      const atRing = list.filter(w => strollers.atRing(w.x, w.z)).length;
      assert.ok(atRing <= Math.floor(count / 3), `${n}, ${count}: ${atRing} round the fountain`);
      const check = () => list.forEach((a, i) => {
        assert.equal(shut(it, a.x, a.z) ?? (onRoad(it, a.x, a.z) ? 'a road' : null), null, `${n}: ${a.key} starts on it`);
        for (const b of list.slice(0, i)) assert.ok(Math.hypot(a.x - b.x, a.z - b.z) >= FIGURE - 1e-6, `${a.key} on ${b.key}`);
      });
      check();
      // The graph comes over the next frames; then each is looked at, and none is in a pocket.
      strollers.work(Infinity);
      check();
      const { paths } = strollers;
      for (const a of list) assert.equal(paths.area[paths.near(a.x, a.z, () => true)], paths.largest, `${n}: ${a.key} starts in a pocket`);
      const far = list.map(w => Math.hypot(w.x, w.z)).sort((a, b) => a - b);
      assert.ok(far[Math.floor(count / 2)] > 4, `${n}, ${count}: half within ${far[Math.floor(count / 2)]} of the middle`);
    }
  }
});

test('on an island too small for them all, every one starts on open ground, and those who do not fit share it evenly', () => {
  for (const n of [0, 1]) {
    const it = island(n);
    for (const count of [300, 2000]) {
      // With motion off nobody steps: where they are placed is where they stay.
      const strollers = unhurried(), list = placeAll(strollers, names(count), it.around, it.solid, it.cars);
      for (const w of list) {
        assert.equal(shut(it, w.x, w.z), null, `${n} rooms, ${count}: ${where(w)}`);
        assert.ok(!onRoad(it, w.x, w.z) && strollers.free(w.x, w.z), `${n} rooms, ${count}: ${where(w)} not on open ground`);
      }
      // However many there are, they are shared out: no spot has many more than another.
      const spots = new Map();
      for (const w of list) spots.set(`${w.x.toFixed(3)},${w.z.toFixed(3)}`, (spots.get(`${w.x.toFixed(3)},${w.z.toFixed(3)}`) ?? 0) + 1);
      const most = Math.max(...spots.values());
      assert.ok(most <= 2 * Math.ceil(count / spots.size) + 1, `${n} rooms, ${count}: ${most} on one spot of ${spots.size}`);
      // Once the graph is there and each has been looked at, still all on open ground.
      strollers.work(Infinity);
      for (const w of list) assert.equal(shut(it, w.x, w.z), null, `${n} rooms, ${count}: ${where(w)} after the look`);
    }
  }
});

test('placing is not held up by the graph, which is built a step a call, and not at all for nobody', () => {
  const it = island(48), strollers = unhurried();
  // Nobody out: no graph is made.
  strollers.place([], it.around, it.solid, it.cars);
  for (let i = 0; i < 5; i++) strollers.work(Infinity);
  assert.equal(strollers.paths, null);
  assert.equal(strollers.making, null);
  // A crowd at once: each is placed straight away, on open ground, before any graph.
  const list = placeAll(strollers, names(2000), it.around, it.solid, it.cars);
  assert.equal(strollers.paths, null);
  assert.ok(list.every(w => strollers.free(w.x, w.z)));
  // With no time to spare, the graph still comes, a little each call.
  let calls = 0;
  while (!strollers.paths && calls < 1e5) [calls] = [calls + 1, strollers.work(0)];
  assert.ok(strollers.paths && calls > 10, `${calls} calls`);
  // The island changes while the next graph is still being built, and again: nothing is built at
  // once, and the graph that comes is of the last island.
  const other = island(30);
  placeAll(strollers, names(2000), other.around, other.solid, other.cars);
  strollers.work(0);
  assert.equal(strollers.paths, null);
  strollers.place(names(2000), it.around, it.solid, it.cars);
  assert.equal(strollers.paths, null);
  calls = 0;
  while (!strollers.paths && calls < 1e5) [calls] = [calls + 1, strollers.work(0)];
  assert.ok(strollers.paths, `no graph after ${calls} calls`);
  assert.ok(strollers.list.every(w => strollers.free(w.x, w.z)));
  assert.equal(strollers.paths.n, graphOf(walkable(it.around, it.solid), it.around).n, 'the graph of the last island');
  // Placing the same again, with nobody new, counts nobody again.
  const before = strollers.cells.count.slice();
  strollers.cells.count.fill(7);
  strollers.place(names(2000), it.around, it.solid, it.cars);
  assert.ok(strollers.cells.count.every(c => c === 7));
  strollers.cells.count.set(before);
});

test('one placed in a pocket is not moved while it is asleep or motion is off, and is moved to open ground once both are on', () => {
  const it = island(15), strollers = unhurried();
  const list = strollers.place(names(6), it.around, it.solid, it.cars);
  // Built for the island once, to find a pocket: a point of the graph off the largest area.
  const probe = unhurried();
  probe.place(['probe'], it.around, it.solid, it.cars);
  probe.work(Infinity);
  const { paths } = probe;
  const pocket = paths.areas.flatMap((area, i) => (i === paths.largest ? [] : area)).find(node => node < paths.n * paths.n && probe.free(paths.x(node), paths.z(node)));
  assert.ok(pocket !== undefined, 'no pocket on the island');
  // The first of them stands in it, just placed, before the graph is there.
  const w = list[0], at = [paths.x(pocket), paths.z(pocket)];
  [w.x, w.z, w.tx, w.tz] = [...at, ...at];
  const still = () => assert.deepEqual([w.x, w.z], at);
  // Motion off: the graph comes and everyone is served, and it stays.
  for (let i = 0; i < 5; i++) strollers.work(Infinity, 0, OPERATOR_START, false);
  assert.ok(strollers.paths);
  still();
  // Motion on but it is asleep: it stays, through the frames.
  w.awake = false;
  walk(strollers, 5);
  still();
  // Awake, with motion on: moved, before it ever walks, to where the island can be walked from.
  w.awake = true;
  let first = null;
  walk(strollers, 30, o => { if (o === w && !first && (w.x !== at[0] || w.z !== at[1])) first = [w.x, w.z, w.walking]; });
  assert.ok(first, 'it never left the pocket');
  assert.equal(strollers.paths.areaAt(first[0], first[1]), strollers.paths.largest);
  assert.ok(strollers.free(first[0], first[1]));
});

test('one placed later never stands on another: who stands where is counted again since they walked and the island changed', () => {
  const it = island(15), strollers = unhurried(), list = strollers.place(names(40), it.around, it.solid, it.cars);
  const clear = (w, why) => {
    for (const o of strollers.list) {
      if (o !== w && !o.walking) assert.ok(Math.hypot(w.x - o.x, w.z - o.z) >= FIGURE - 1e-6, `${why}: ${where(w)} on ${where(o)}`);
    }
  };
  walk(strollers, 60);
  // Put again by one standing still, after all have walked.
  const [w, ...others] = list;
  for (const o of others.filter(o => !o.walking).slice(0, 10)) {
    strollers.move(w, o.x, o.z, true);
    clear(w, 'after a walk');
  }
  // The island changes, taking nobody's ground (a bush far out at sea), so nobody is placed then;
  // later one is put by another again.
  const solid = [...it.solid, [1e4, 1e4, 1]];
  strollers.place(names(40), it.around, solid, it.cars);
  for (const o of others.filter(o => !o.walking).slice(0, 10)) {
    strollers.move(w, o.x, o.z, true);
    clear(w, 'after the island changed');
  }
});

test('a crowd too big to place in one frame is put over the next ones, and nobody already out moves for those who come later', () => {
  const it = island(48), strollers = unhurried(), keys = names(300);
  // No time at all for placing: one newcomer a placing.
  strollers.placeMs = 0;
  let list = strollers.place(keys, it.around, it.solid, it.cars), frames = 1;
  assert.equal(list.filter(Boolean).length, 1);
  assert.equal(strollers.waiting, 299);
  for (; strollers.waiting && frames < 1000; frames++) {
    strollers.work(0, 0, OPERATOR_START);
    const out = list.filter(Boolean), at = out.map(w => [w.x, w.z]);
    list = strollers.place(keys, it.around, it.solid, it.cars);
    out.forEach((w, i) => assert.deepEqual([w.x, w.z], at[i], `${w.key} moved for one come later`));
    assert.equal(strollers.list.length, list.filter(Boolean).length);
  }
  assert.equal(frames, 300);
  assert.ok(list.every(Boolean));
  // All of them as if put at once: on open ground, none on another, a third at most round the
  // fountain, and once the island can be walked, none in a pocket.
  strollers.work(Infinity);
  const { paths } = strollers;
  assert.ok(list.filter(w => strollers.atRing(w.x, w.z)).length <= 100);
  list.forEach((a, i) => {
    assert.equal(shut(it, a.x, a.z) ?? (onRoad(it, a.x, a.z) ? 'a road' : null), null, where(a));
    assert.equal(paths.area[paths.near(a.x, a.z, () => true)], paths.largest, `${where(a)} in a pocket`);
    for (const b of list.slice(0, i)) assert.ok(Math.hypot(a.x - b.x, a.z - b.z) >= FIGURE - 1e-6, `${where(a)} on ${where(b)}`);
  });
});

test('the walkers waiting for a way are served in turn: the last gets one in bounded frames while the others keep finding none', () => {
  const it = island(15);
  /** Those of the first 49 never find a way. */
  class Stuck extends Strollers {
    setOut(w, op) {
      return w.key === 'walker-49' ? super.setOut(w, op) : (w.path = null, false);
    }
  }
  const strollers = unhurried(Stuck), list = strollers.place(names(50), it.around, it.solid, it.cars);
  for (const w of list) w.wait = 0;
  let now = 0;
  // One way looked for a frame, the least `work` does.
  for (let frame = 0; frame < 200 && !list[49].path; frame++) {
    now += 1 / 60;
    strollers.work(0, now, OPERATOR_START);
    for (const w of list) strollers.step(w, 1 / 60, OPERATOR_START, now);
  }
  assert.ok(list[49].path, 'the last never got a way');
});

test('one that goes away mid-crossing gets to the other side, then stays', () => {
  const it = island(15), strollers = unhurried();
  strollers.place(names(6), it.around, it.solid, it.cars);
  let { w: crossing, now } = midCrossing(it, strollers);
  crossing.awake = false;
  for (let i = 0; i < 100; i++) strollers.step(crossing, 0.1, OPERATOR_START, (now += 0.1));
  assert.ok(!crossing.walking && !onRoad(it, crossing.x, crossing.z));
  const stayed = [crossing.x, crossing.z];
  for (let i = 0; i < 100; i++) strollers.step(crossing, 0.1, OPERATOR_START, (now += 0.1));
  assert.deepEqual([crossing.x, crossing.z], stayed);
});

test('a crossing through what a changed island puts in its way turns back, or else leaves the road', () => {
  const it = island(15), strollers = unhurried();
  strollers.place(names(6), it.around, it.solid, it.cars);
  const { w, now } = midCrossing(it, strollers);
  const back = [w.ox, w.oz], ahead = [w.tx, w.tz];
  // A bush comes up on the road a little ahead of it; the far side stays open.
  const len = Math.hypot(ahead[0] - w.x, ahead[1] - w.z), bush = [w.x + ((ahead[0] - w.x) / len) * 0.8, w.z + ((ahead[1] - w.z) / len) * 0.8, 0.15];
  const changed = { ...it, solid: [...it.solid, bush] };
  assert.ok(walkable(changed.around, changed.solid)(...ahead), 'the far side is open');
  strollers.place(names(6), changed.around, changed.solid, it.cars, now);
  assert.ok(w.cross, 'it goes back over the road');
  assert.deepEqual([w.tx, w.tz], back);
  walk(strollers, 30, (o, at) => {
    assert.equal(shut(changed, o.x, o.z), null, where(o));
    assert.ok(!struck(it, o.x, o.z, at), `${where(o)}: under a car`);
  }, now);
  // With bushes both ways it is moved off the road to the nearest open ground.
  const again = unhurried();
  again.place(names(6), it.around, it.solid, it.cars);
  const { w: v, now: then } = midCrossing(it, again);
  const toward = (p, by) => { const l = Math.hypot(p[0] - v.x, p[1] - v.z); return [v.x + ((p[0] - v.x) / l) * by, v.z + ((p[1] - v.z) / l) * by, 0.15]; };
  const shut2 = { ...it, solid: [...it.solid, toward([v.tx, v.tz], 0.8), toward([v.ox, v.oz], 0.8)] };
  again.place(names(6), shut2.around, shut2.solid, it.cars, then);
  assert.ok(!v.cross && again.free(v.x, v.z) && !onRoad(it, v.x, v.z), where(v));
  assert.equal(shut(shut2, v.x, v.z), null, where(v));
});

test('a crossing that a changed fleet of cars would meet turns back, or else leaves the road', () => {
  const it = island(15), strollers = unhurried();
  strollers.place(names(6), it.around, it.solid, it.cars);
  const { w, now } = midCrossing(it, strollers);
  const back = [w.ox, w.oz], ahead = [w.tx, w.tz];
  // The same island, but a car now stands on the road a little ahead.
  const car = parked(w.x + (ahead[0] - w.x) * 0.6, w.z + (ahead[1] - w.z) * 0.6), cars = [car];
  strollers.place(names(6), it.around, it.solid, cars, now);
  assert.ok(w.cross);
  assert.deepEqual([w.tx, w.tz], back, 'it goes back');
  // The car stands where no lane runs: only the one that was crossing is watched.
  walk(strollers, 20, (o, at) => assert.ok(o !== w || !struck({ cars }, o.x, o.z, at), `${where(o)}: under the car`), now);
  // A car on it: it is moved off the road.
  const again = unhurried();
  again.place(names(6), it.around, it.solid, it.cars);
  const { w: v, now: then } = midCrossing(it, again);
  const on = [parked(v.x, v.z)];
  again.place(names(6), it.around, it.solid, on, then);
  assert.ok(!v.cross && again.free(v.x, v.z) && !onRoad(it, v.x, v.z), where(v));
});

test('a pause in the middle of a road changes nothing: the clock the cars go by stands still with the walkers', () => {
  const it = island(30), strollers = unhurried();
  strollers.place(names(6), it.around, it.solid, it.cars);
  const { w, now } = midCrossing(it, strollers);
  // However long motion is off or a hall open, neither the walkers nor the clock move; after,
  // the crossing goes on from the same moment, and no car reaches it, the first step included.
  const was = [w.x, w.z];
  assert.ok(!struck(it, w.x, w.z, now), 'under a car as it stands');
  walk(strollers, 20, (o, at) => assert.ok(!struck(it, o.x, o.z, at), `${where(o)}: under a car at ${at}`), now);
  assert.notDeepEqual([w.x, w.z], was);
});

test('the same names on the same island walk the same way', () => {
  const it = island(5);
  const once = () => {
    const strollers = unhurried(), list = strollers.place(names(3), it.around, it.solid, it.cars);
    walk(strollers, 50);
    return list.map(w => [w.x, w.z]);
  };
  assert.deepEqual(once(), once());
});

test('a name starts in the same area whoever else is out', () => {
  const it = island(15);
  const alone = unhurried().place(['walker-3'], it.around, it.solid)[0];
  const among = unhurried().place(names(12), it.around, it.solid)[3];
  assert.ok(Math.hypot(alone.x - among.x, alone.z - among.z) < 4, `${[alone.x, alone.z]} and ${[among.x, among.z]}`);
});

test('a changed island moves only those whose ground it takes', () => {
  const small = island(4), large = island(9);
  const strollers = unhurried();
  const before = strollers.place(names(20), small.around, small.solid, small.cars).map(w => [w.x, w.z]);
  const after = strollers.place(names(20), large.around, large.solid, large.cars);
  strollers.work(Infinity);
  after.forEach((w, i) => {
    assert.equal(shut(large, w.x, w.z), null, w.key);
    if (strollers.free(...before[i])) assert.deepEqual([w.x, w.z], before[i], w.key);
  });
});

test('a crossing in the graph runs along x or z', () => {
  const it = island(30), paths = graphOf(walkable(it.around, it.solid), it.around);
  let many = 0;
  for (const area of paths.areas) {
    for (const node of area) {
      for (let q = node * 6; q < node * 6 + 6; q++) {
        const to = paths.joins[q];
        if (to < 0 || !paths.crosses(node, to)) continue;
        many++;
        assert.ok(Math.abs(paths.x(node) - paths.x(to)) < 1e-9 || Math.abs(paths.z(node) - paths.z(to)) < 1e-9, `${node} to ${to}`);
      }
    }
  }
  assert.ok(many > 100, `${many} crossings`);
});
