// Run with node --test tests/world_islandview.mjs. The island is found as it was left after a visit
// to a hall (world/view.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { OrbitCamera, FOV } from '../src/dashboard_static/world/camera.js';

// view.js imports three.js, so its methods are lifted out of its source.
const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const METHODS = ['rebuild', 'enterRoom', 'leaveRoom', 'frameHall', 'walk', 'keepInView', 'farthest'];
const constants = {
  FOV, HALL_YAW: 0.62, HALL_PITCH: 0.62, TILE: 16, PHONE_WIDTH: 640, OPERATOR_START: { x: 0, z: 8 },
  MIN_ISLAND: 24, WALK_SPEED: 7, OP_FLAGS: 0, lower: s => s.toLowerCase(), history: { replaceState() {} },
};
const View = new Function(...Object.keys(constants), `return class { ${METHODS.map(method).join(' ')} };`)(...Object.values(constants));

// Whatever the methods touch that is not the camera: any property, any call.
const stub = () => new Proxy(function () {}, {
  get: (kept, key) => (key === Symbol.toPrimitive ? () => '' : (kept[`_${String(key)}`] ??= stub())),
  apply: () => stub(),
});

const room = (key, extra = {}) => ({ key, name: key, members: [], topics: [], ...extra });

function world({ shown = true } = {}) {
  const fits = [];
  const base = Object.assign(new View(), {
    orbit: new OrbitCamera(), mode: 'island', hall: null, islandView: null, fitted: shown, layoutKey: null, made: null,
    world: { shape: 0, rooms: new Map([['lobby', room('lobby')], ['lab', room('lab')]]), agents: new Map() },
    plots: [], plotIndex: new Map(), pendingRoom: null, radius: 30, held: new Set(), op: { x: 0, z: 8 }, opSprite: 0,
    spriteAt: [{ flags: 0 }], bubbleNodes: new Map(), bubbles: new Map(), spots: new Map(),
    planFor: () => ({ plots: new Map(), radius: 30 }), seating: () => ({ size: { half: 10 } }),
    panelRoom: () => ({ right: 0, bottom: 0 }), narrow: () => 1, armFlag: () => 0,
    fitIsland() { fits.push(this.mode); this.orbit.jump({ x: 0, z: 0, zoom: 90, yaw: 0.8, pitch: 0.5 }); },
  });
  const view = new Proxy(base, {
    get: (target, key, self) => (key in target ? Reflect.get(target, key, self) : (target[key] = stub())),
  });
  view.orbit.setBounds(36, 8, 200);
  view.fits = fits;
  return view;
}

const LOOKING = { x: 5, z: -7, zoom: 48, yaw: 2.1, pitch: 1.1, roll: 0.4 };
const where = view => ({ ...view.orbit.now });

test('the island is as it was left: place, zoom, turn, tilt and roll', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.enterRoom('lobby');
  assert.notDeepEqual(where(view), LOOKING, 'the hall has its own view');
  view.leaveRoom();
  assert.deepEqual(where(view), LOOKING);
  assert.deepEqual(view.orbit.goal, LOOKING, 'and nothing glides on from there');
});

test('entering during a flight comes back to where it was going', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.orbit.flyTo({ x: -10, z: 4, zoom: 22 });
  view.orbit.update(0.05);
  const to = { ...view.orbit.goal };
  view.enterRoom('lobby');
  view.leaveRoom();
  assert.deepEqual(where(view), to);
});

test('walking out through the door leaves the restored view alone', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.enterRoom('lobby');
  view.held.add('s');
  view.walkHall = () => view.leaveRoom();
  view.walk(0.05);
  assert.equal(view.mode, 'island');
  assert.deepEqual(view.orbit.goal, LOOKING);
});

test('going from hall to hall keeps the island view from before the first', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.enterRoom('lobby');
  view.orbit.zoomBy(0.5);
  view.enterRoom('lab');
  view.leaveRoom();
  assert.deepEqual(where(view), LOOKING);
});

test('a roll stays where it was made', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.enterRoom('lobby');
  assert.equal(view.orbit.now.roll, 0, 'the hall opens level');
  view.orbit.jump({ roll: -0.7 });
  view.enterRoom('lab');
  assert.equal(view.orbit.now.roll, 0, 'so does the next one');
  view.orbit.jump({ roll: -0.7 });
  view.leaveRoom();
  assert.equal(view.orbit.now.roll, LOOKING.roll);
});

test('a hall opened before the island was shown is left for the whole island, level', () => {
  const view = world({ shown: false });
  view.pendingRoom = 'Lobby';
  view.rebuild();
  assert.deepEqual([view.mode, view.hall], ['hall', 'lobby']);
  view.orbit.jump({ roll: 0.5 });
  view.fits.length = 0;
  view.leaveRoom();
  assert.deepEqual(view.fits, ['island']);
  assert.equal(view.orbit.now.roll, 0);
});

test('a room the address asks for while the island is up is left for the view before it', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.pendingRoom = 'lobby';
  view.rebuild();
  assert.equal(view.mode, 'hall');
  view.leaveRoom();
  assert.deepEqual(where(view), LOOKING);
  assert.deepEqual(view.fits, []);
});

test('a resize in the hall, or the room being deleted, changes nothing on the way back', () => {
  const view = world();
  view.orbit.jump(LOOKING);
  view.enterRoom('lobby');
  view.orbit.aspect = 0.5;
  view.frameHall();
  view.world.rooms.delete('lobby');
  view.rebuild();
  view.leaveRoom();
  assert.deepEqual(where(view), LOOKING);
});
