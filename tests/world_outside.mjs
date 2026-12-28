// Run with node --test tests/world_outside.mjs. Who the World draws on the island: the view's own
// placing of sprites (view.js imports three.js, so its methods are lifted out of its source).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { describeAgent } from '../src/dashboard_static/world/agentmenu.js';
import { avatarFor } from '../src/dashboard_static/world/avatar.js';
import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import { TILE } from '../src/dashboard_static/world/geo.js';
import { buildIsland, carAt } from '../src/dashboard_static/world/island.js';
import { planIsland, FIGURE } from '../src/dashboard_static/world/layout.js';
import { Strollers } from '../src/dashboard_static/world/stroll.js';
import { createWorld, drainEffects, homeRoom, lower, reduce } from '../src/dashboard_static/world/state.js';

const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const LIFTED = ['placeAgents', 'indoors', 'stroll'];
const View = new Function('homeRoom', 'lower', 'drainEffects', 'avatarFor', 'describeAgent', 'rgb', 'STROLL_MS',
  `return class { ${LIFTED.map(method).join(' ')} };`)(homeRoom, lower, drainEffects, avatarFor, describeAgent, () => [1, 1, 1], 2);

/** A view of the island of `world`, placed; a sprite is just who it shows. With `built`, the
 * scene has the island's greenery and cars, as `buildIsland` makes them. */
function island(world, built = false) {
  const laid = planIsland([...world.rooms.values()]);
  const plots = [...world.rooms.keys()].sort().map(key => {
    const room = world.rooms.get(key);
    return { ...laid.plots.get(key), key, building: buildingFor({ name: room.name, agents: room.members.length }) };
  });
  const scene = { setSprites() {}, moveSprite() {}, setSpriteFlags() {}, setSpriteHeading() {}, commitSprites() {}, fx: [], addFx(fx) { this.fx.push(fx); } };
  if (built) {
    const ground = buildIsland({ ...laid, plots, radius: laid.radius });
    scene.roadCars = ground.cars;
    scene.solid = [...ground.ponds, ...ground.plants.map(p => [p.x, p.z, (p.kind.startsWith('bush') ? 6 : 8) * p.scale])].map(v => v.map(a => a / TILE));
  }
  const view = Object.assign(new View(), {
    world, mode: 'island', plots, plotIndex: new Map(plots.map((p, i) => [p.key, i])), plan: laid, radius: laid.radius,
    op: { x: 0, z: 1 }, opHeading: 0, spots: new Map(), inside: new Map(), stats: {}, strollers: new Strollers(), scene, time: 0, clock: 0,
    dom: { counts: {}, follow: {}, cardStatus: { textContent: '' } }, card: null, blips: { on: false }, toasts: [],
    orbit: { goal: { zoom: 40 }, flyTo(to) { this.to = to; } },
    armFlag: () => 0, fillFollowList() {}, announce() {}, toast(text) { this.toasts.push(text); }, noticeBroadcast() {}, onBubble() {},
    spriteFor: (agent, x, z, heading, extra = 0) => ({ key: agent.key, x, z, flags: (agent.listening ? 1 : 0) | extra }),
  });
  view.placeAgents();
  return view;
}
const drawn = view => view.spriteAt.map(sp => sp.key).sort();

/** Operator and four agents; `rooms` as `[name, members, flags]`. */
function worldOf(rooms) {
  const world = createWorld();
  reduce(world, { type: 'snapshot', data: {
    operator: 'Operator',
    agents: ['Vega', 'Rigel', 'Deneb', 'Altair'].map(agent => ({ agent, listening: true })),
    rooms: rooms.map(([room, members, flags], lot) => ({ room, members, lot, ...flags })),
  } }, 0);
  return world;
}

test('only agents in no room are drawn, with the Operator', () => {
  const world = worldOf([['lobby', ['Operator', 'Vega']], ['vault', ['Rigel'], { secure: true }], ['both', ['Vega', 'Rigel']]]);
  const view = island(world);
  assert.deepEqual(drawn(view), ['altair', 'deneb', 'operator']);
  // Those inside, one of them in a sealed room, start from a door.
  assert.deepEqual([...view.inside.keys()].sort(), ['rigel', 'vega']);
  for (const name of ['vega', 'rigel']) {
    assert.ok(view.inside.get(name).every(Number.isFinite));
    assert.deepEqual(view.spots.get(name), view.inside.get(name));
    assert.ok(view.indoors(name), name);
  }
  assert.equal(view.indoors('deneb'), null);
});

test('joining a first room takes an agent off the island, and leaving the last puts it back', () => {
  const world = worldOf([['lobby', ['Vega']], ['more', []]]);
  const now = () => drawn(island(world));
  reduce(world, { type: 'join', data: { room: 'lobby', agent: 'Deneb' } }, 1);
  assert.deepEqual(now(), ['altair', 'operator', 'rigel']);
  reduce(world, { type: 'join', data: { room: 'more', agent: 'Deneb' } }, 2);
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Deneb' } }, 3);
  assert.ok(!now().includes('deneb'), 'still in a room');
  reduce(world, { type: 'leave', data: { room: 'more', agent: 'Deneb' } }, 4);
  assert.ok(now().includes('deneb'), 'in none');
});

test('the card and Follow say where an agent inside is', () => {
  assert.match(source, /home && `inside #\$\{home\}`/);
  assert.match(source, /this\.toast\(`\$\{a\.name\} is inside #\$\{home\}\.`\)/);
});

/** Where each drawn agent is, the Operator apart. */
const places = view => Object.fromEntries(view.spriteAt.filter(sp => sp.key !== 'operator').map(sp => [sp.key, [sp.x, sp.z]]));
const run = (view, seconds) => { for (let t = 0; t < seconds; t += 0.1) view.stroll(0.1); };

test('those listening stroll, those away and everyone with motion off stand still', () => {
  const world = worldOf([['lobby', ['Vega']]]);
  reduce(world, { type: 'presence', data: { agent: 'Deneb', listening: false } }, 1);
  const view = island(world);
  const start = places(view);
  view.reduced = true;
  run(view, 30);
  assert.deepEqual(places(view), start);
  view.reduced = false;
  run(view, 30);
  const walked = places(view);
  assert.deepEqual(walked.deneb, start.deneb, 'away');
  assert.notDeepEqual(walked.altair, start.altair);
  // Sprites, the places effects start from and the walkers agree.
  for (const sp of view.spriteAt.filter(sp => sp.key !== 'operator')) assert.deepEqual(view.spots.get(sp.key), [sp.x, 0, sp.z]);
  // Switched off mid-walk, each stays where it is, not in a walking pose.
  view.reduced = true;
  run(view, 10);
  assert.deepEqual(places(view), walked);
  assert.ok(view.spriteAt.every(sp => !(sp.flags & 32)));
  view.placeAgents();
  assert.deepEqual(places(view), walked);
});

test('an agent going indoors or coming out moves no other', () => {
  const world = worldOf([['lobby', ['Vega']]]);
  const view = island(world);
  run(view, 20);
  const before = places(view);
  reduce(world, { type: 'join', data: { room: 'lobby', agent: 'Altair' } }, 1);
  view.placeAgents();
  assert.deepEqual(places(view), { deneb: before.deneb, rigel: before.rigel });
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Altair' } }, 2);
  view.placeAgents();
  const after = places(view);
  assert.deepEqual([after.deneb, after.rigel], [before.deneb, before.rigel]);
  assert.ok(after.altair);
});


/** Whether a car reaches a figure at `(x, z)`, in tiles, at `now` on the island's clock. */
function struck(cars, x, z, now) {
  const half = (FIGURE / 2) * TILE;
  return cars.some(car => {
    const at = carAt(car, now), cos = Math.abs(Math.cos(at.turn)), sin = Math.abs(Math.sin(at.turn));
    return Math.hypot(Math.max(Math.abs(x * TILE - at.x) - 10.6 * cos - 5 * sin, 0), Math.max(Math.abs(z * TILE - at.z) - 10.6 * sin - 5 * cos, 0)) < half;
  });
}

test('the island clock the cars go by stands still with the walkers: with motion off, in a hall, and after', () => {
  // Fifteen empty rooms, so there are roads and cars, and the four agents out.
  const world = worldOf(Array.from({ length: 15 }, (_, i) => [`room-${i}`, []]));
  const view = island(world, true), cars = view.scene.roadCars;
  const frame = () => { view.stroll(0.05); view.scene.clock = view.clock; };
  const walkers = () => view.strollers.list;
  const safe = when => {
    for (const w of walkers()) assert.ok(!struck(cars, w.x, w.z, view.scene.clock), `${w.key} at ${w.x}, ${w.z} under a car ${when}`);
  };
  // Walk until one is on a road.
  let crossing = null;
  for (let i = 0; i < 20000 && !crossing; i++) {
    frame();
    safe('walking');
    crossing = walkers().find(w => w.cross) ?? null;
  }
  assert.ok(crossing, 'nobody crossed a road');
  frame();
  const was = () => walkers().map(w => [w.x, w.z]);
  for (const pause of [() => { view.reduced = true; }, () => { view.mode = 'hall'; }]) {
    const clock = view.clock, at = was();
    pause();
    // The paused frames themselves, cars drawn by the same clock.
    for (let i = 0; i < 200; i++) {
      frame();
      assert.equal(view.clock, clock);
      safe('while paused');
    }
    assert.deepEqual(was(), at);
    [view.reduced, view.mode] = [false, 'island'];
    // The first frame back and on: the crossing goes on from where it was, and no car reaches it.
    for (let i = 0; i < 400; i++) {
      frame();
      safe('after the pause');
    }
    assert.ok(view.clock > clock);
  }
});

