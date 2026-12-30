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
import { adminKeys, chiefKeys, leadKeys, leaderKeys, BADGE, CHIEF, LEADER, RAISED } from '../src/dashboard_static/world/leaders.js';
import { planIsland, FIGURE } from '../src/dashboard_static/world/layout.js';
import { Strollers } from '../src/dashboard_static/world/stroll.js';
import { createWorld, drainEffects, homeRoom, lower, reduce } from '../src/dashboard_static/world/state.js';

const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const LIFTED = ['onEvent', 'placeAgents', 'raiseMegaphones', 'doorOf', 'rehome', 'indoors', 'spritePos', 'stroll', 'setFollow', 'playEffects', 'showCardStatus'];
const View = new Function('homeRoom', 'lower', 'drainEffects', 'reduce', 'avatarFor', 'describeAgent', 'rgb', 'STROLL_MS', 'BUILD_MS', 'FRAME_MS', 'leaderKeys', 'leadKeys', 'chiefKeys', 'adminKeys', 'LEADER', 'CHIEF', 'BADGE', 'RAISED',
  `return class { ${LIFTED.map(method).join(' ')} };`)(homeRoom, lower, drainEffects, reduce, avatarFor, describeAgent, () => [1, 1, 1], 2, 6, 8, leaderKeys, leadKeys, chiefKeys, adminKeys, LEADER, CHIEF, BADGE, RAISED);

/** A view of the island of `world`, placed; a sprite is just who it shows. With `built`, the
 * scene has the island's greenery and cars, as `buildIsland` makes them. */
function island(world, built = false, hurried = false) {
  const laid = planIsland([...world.rooms.values()]);
  const plots = [...world.rooms.keys()].sort().map(key => {
    const room = world.rooms.get(key);
    return { ...laid.plots.get(key), key, building: buildingFor({ name: room.name, agents: room.members.length }) };
  });
  const scene = {
    setSprites() {}, moveSprite() {}, setSpriteFlags() {}, setSpriteHeading() {}, commitSprites() {}, fx: [], addFx(fx) { this.fx.push(fx); },
    // A changed island, when one is given, is done the next time it is built on.
    buildGround() {
      if (this.next) [this.solid, this.roadCars, this.next] = [this.next.solid, this.next.roadCars, null];
    },
  };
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
    armFlag: () => 0, fillFollowList() {}, noticeReply() {}, announce() {}, toast(text) { this.toasts.push(text); }, noticeBroadcast() {}, onBubble() {},
    spriteFor: (agent, x, z, heading, extra = 0) => ({ key: agent.key, x, z, flags: (agent.listening ? 1 : 0) | extra }),
  });
  // Everyone is put out in one placing, however slow the machine, unless a test is about the
  // crowd that comes over several frames.
  if (!hurried) view.strollers.placeMs = Infinity;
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
    assert.ok(view.inside.get(name).at.every(Number.isFinite));
    assert.deepEqual(view.spots.get(name), view.inside.get(name).at);
    assert.ok(view.indoors(name), name);
  }
  assert.equal(view.indoors('deneb'), null);
});

test('on the island a leader is indoors with its room: nobody drawn out there wears the hat or the badge, nor the Conductor', () => {
  const world = worldOf([['lobby', ['Operator', 'Vega', 'Deneb'], { admins: ['Operator', 'Vega'] }]]);
  const view = island(world);
  assert.deepEqual(drawn(view), ['altair', 'operator', 'rigel']);
  assert.ok(view.spriteAt.every(sp => (sp.flags & (LEADER | CHIEF | BADGE)) === 0));
  assert.deepEqual(view.leaderSprites, []);
  // Out of its last room it leads nothing, and walks bareheaded.
  reduce(world, { type: 'leave', data: { room: 'lobby', agent: 'Vega' } }, 1);
  const out = island(world);
  assert.ok(drawn(out).includes('vega'));
  assert.ok(out.spriteAt.every(sp => (sp.flags & (LEADER | CHIEF | BADGE)) === 0));
  // A Chief of Staff strolling on the island wears its CHIEF look (never LEADER).
  reduce(world, { type: 'agent', data: { agent: 'Altair', change: 'updated', role: 'chief_of_staff' } }, 2);
  const withChief = island(world);
  const altair = withChief.spriteAt.find(sp => sp.key === 'altair');
  assert.equal(altair.flags & (CHIEF | LEADER), CHIEF);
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

test('Follow, the sparks and the card agree on the building an agent is inside, as it speaks and leaves', () => {
  const world = worldOf([['alpha', ['Vega', 'Rigel']], ['beta', ['Vega']]]);
  const view = island(world);
  const door = room => { const p = view.plots[view.plotIndex.get(room)]; return [p.x, p.z + p.building.ground.z1]; };
  /** Where the camera makes for, where a spark from Vega starts, and what its card says. */
  const seen = () => {
    view.setFollow('vega');
    view.onEvent({ type: 'message', data: { kind: 'room', room: 'alpha', from: 'Vega', id: ++id, body: 'hi' } }, false);
    view.scene.fx = [];
    view.playEffects();
    const spark = view.scene.fx.find(fx => fx.kind === 0);
    return { camera: [view.orbit.to.x, view.orbit.to.z], spark: [spark.from[0], spark.from[2]], card: view.dom.cardStatus.textContent };
  };
  let id = 0;
  view.card = { key: 'vega', name: 'Vega', view: 'menu', info: null };
  view.showCardStatus();
  assert.match(view.dom.cardStatus.textContent, /inside the room alpha$/);
  // Its first room by name, until it speaks in the other.
  let now = seen();
  assert.deepEqual(now.camera, door('alpha'));
  assert.deepEqual(now.spark, door('alpha'));
  assert.match(now.card, /inside the room alpha$/);
  view.toasts = [];
  // It speaks in beta: it is inside beta now, with no new placing of the island.
  const placed = view.placeAgents;
  view.placeAgents = () => assert.fail('placed again for a message');
  view.onEvent({ type: 'message', data: { kind: 'room', room: 'beta', from: 'Vega', id: ++id, body: 'over here' } }, false);
  view.playEffects();
  view.placeAgents = placed;
  assert.match(view.dom.cardStatus.textContent, /inside the room beta$/, 'the open card follows');
  assert.deepEqual(view.inside.get('vega').at.filter((_, i) => i !== 1), door('beta'));
  view.setFollow('vega');
  assert.deepEqual([view.orbit.to.x, view.orbit.to.z], door('beta'));
  assert.deepEqual(view.toasts, ['Vega is inside the room beta.']);
  assert.deepEqual(view.spritePos('vega', 0).filter((_, i) => i !== 1), door('beta'));
  // It leaves beta: back inside alpha, and the open card says so.
  reduce(world, { type: 'leave', data: { room: 'beta', agent: 'Vega' } }, ++id);
  view.placeAgents();
  assert.match(view.dom.cardStatus.textContent, /inside the room alpha$/);
  now = seen();
  assert.deepEqual(now.camera, door('alpha'));
  assert.deepEqual(now.spark, door('alpha'));
  // And alpha: out on the island, and the card says nothing of a room.
  reduce(world, { type: 'leave', data: { room: 'alpha', agent: 'Vega' } }, ++id);
  view.placeAgents();
  assert.doesNotMatch(view.dom.cardStatus.textContent, /inside/);
  assert.equal(view.indoors('vega'), null);
  const sprite = view.spriteAt.find(sp => sp.key === 'vega');
  assert.deepEqual(view.spots.get('vega'), [sprite.x, 0, sprite.z]);
});

test('an agent that speaks in another room is inside it at once, however many messages come before the next frame', () => {
  const world = worldOf([['alpha', ['Vega', 'Rigel']], ['beta', ['Vega']]]);
  const view = island(world);
  const door = room => { const p = view.plots[view.plotIndex.get(room)]; return [p.x, p.z + p.building.ground.z1]; };
  view.card = { key: 'vega', name: 'Vega', view: 'menu', info: null };
  view.showCardStatus();
  let id = 0;
  const say = (from, room) => view.onEvent({ type: 'message', data: { kind: 'room', room, from, id: ++id, body: 'hi' } }, false);
  // Vega speaks in beta; then, with no frame drawn, Rigel speaks so often in alpha that the
  // effects of Vega's message are dropped from the queue before they are played.
  say('Vega', 'beta');
  for (let i = 0; i < 1000; i++) say('Rigel', 'alpha');
  view.playEffects();
  assert.ok(!view.scene.fx.some(fx => fx.from[0] === door('beta')[0] && fx.from[2] === door('beta')[1]), 'the spark from beta was kept');
  assert.match(view.dom.cardStatus.textContent, /inside the room beta$/, 'the open card');
  assert.deepEqual(view.inside.get('vega').at.filter((_, i) => i !== 1), door('beta'));
  view.setFollow('vega');
  assert.deepEqual([view.orbit.to.x, view.orbit.to.z], door('beta'), 'Follow');
  assert.deepEqual(view.spritePos('vega', 0).filter((_, i) => i !== 1), door('beta'));
  // A replayed message does not move it.
  view.onEvent({ type: 'message', data: { kind: 'room', room: 'alpha', from: 'Vega', id: ++id, body: 'old' } }, true);
  assert.deepEqual(view.inside.get('vega').at.filter((_, i) => i !== 1), door('beta'));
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


test('in the frame a changed island\'s greenery is done, those it lands on are drawn off it', () => {
  const world = worldOf(Array.from({ length: 15 }, (_, i) => [`room-${i}`, []]));
  const view = island(world, true);
  run(view, 5);
  // A bush comes up on each of two strollers.
  const [a, b] = view.strollers.list, bushes = [a, b].map(w => [w.x, w.z, 0.6]);
  const solid = [...view.scene.solid, ...bushes];
  view.scene.next = { solid, roadCars: view.scene.roadCars };
  const blocked = (x, z) => bushes.some(([p, q, r]) => Math.hypot(x - p, z - q) < r + FIGURE / 2);
  assert.ok(blocked(a.x, a.z) && blocked(b.x, b.z));
  view.stroll(0.05);
  // The bushes are there now, and the sprites drawn this frame stand clear of them.
  assert.equal(view.scene.solid, solid);
  assert.equal(view.strollers.solid, solid);
  for (const sp of view.spriteAt.filter(sp => sp.key !== 'operator')) {
    assert.ok(!blocked(sp.x, sp.z), `${sp.key} drawn in a bush at ${sp.x}, ${sp.z}`);
    assert.ok(view.strollers.free(sp.x, sp.z), `${sp.key} at ${sp.x}, ${sp.z}`);
  }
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

test('with motion off, a crowd of agents in no room all stand on open ground, on an island of none or one room', () => {
  for (const rooms of [[], [['lobby', ['Operator']]]]) {
    const world = worldOf(rooms);
    reduce(world, { type: 'snapshot', data: {
      operator: 'Operator', agents: Array.from({ length: 2000 }, (_, i) => ({ agent: `agent-${i}`, listening: i % 3 > 0 })),
      rooms: rooms.map(([room, members], lot) => ({ room, members, lot })),
    } }, 0);
    const view = island(world, true, true);
    view.reduced = true;
    // Those of the crowd not out at once come over the next frames, one a frame at least.
    for (let i = 0; i < 2000 && view.strollers.waiting; i++) view.stroll(0.1);
    assert.equal(view.strollers.waiting, 0);
    const at = view.spriteAt.filter(sp => sp.key !== 'operator').map(sp => [sp.x, sp.z]);
    assert.equal(at.length, 2000);
    for (let i = 0; i < 30; i++) view.stroll(0.1);
    for (const [k, sp] of view.spriteAt.filter(sp => sp.key !== 'operator').entries()) {
      assert.deepEqual([sp.x, sp.z], at[k]);
      assert.ok(view.strollers.free(sp.x, sp.z), `${sp.key} at ${sp.x}, ${sp.z}`);
    }
  }
});
