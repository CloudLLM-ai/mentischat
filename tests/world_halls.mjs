// Run with node --test tests/world_halls.mjs. The hall interiors of the dashboard's World view
// (src/dashboard_static/world/halls.js) and its looks (looks.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { hallFor, hallSize, seatAngle, INTERIORS } from '../src/dashboard_static/world/halls.js';
import { TILE, KIND } from '../src/dashboard_static/world/geo.js';
import { TYPES } from '../src/dashboard_static/world/buildings.js';
import { LOOKS, LOOK_CHOICES, choiceOf, dayNightOf, lookAt, mixLook, drawingFor } from '../src/dashboard_static/world/looks.js';

const MARK = { runs: [[0, 0, 4], [2, 3, 6]], width: 56, height: 36 };
const colors = n => Array.from({ length: n }, (_, i) => 0x102030 + i);
const hall = (type, room = {}, seats = 4) => hallFor(type, colors(seats), room, MARK);
const parts = h => [h.fixed, ...h.walls.map(w => w.geo)];

test('every building type that can be entered has a room, and the brick ones share the home of apartments', () => {
  const entered = Object.keys(TYPES).filter(t => t !== 'vault');
  assert.deepEqual(Object.keys(INTERIORS).sort(), entered.sort());
  const homes = ['loft', 'rowhouse', 'walkup', 'corner', 'school', 'deco'];
  for (const type of homes) assert.equal(JSON.stringify(hall(type)), JSON.stringify(hall('apartments')), type);
  const rooms = entered.filter(type => !homes.includes(type)).map(type => JSON.stringify(hall(type)));
  assert.equal(new Set(rooms).size, rooms.length);
});

test('four walls stand round the room, each facing its middle', () => {
  const { walls } = hall('library');
  assert.deepEqual(walls.map(w => [Math.round(w.x) || 0, Math.round(w.z) || 0]), [[0, 1], [1, 0], [0, -1], [-1, 0]]);
});

test('a hall grows with its agents and keeps everything within its walls', () => {
  assert.equal(hallSize(0).half, hallSize(8).half);
  assert.ok(hallSize(60).half > hallSize(12).half);
  for (const type of Object.keys(INTERIORS)) {
    for (const seats of [0, 4, 24, 60]) {
      // A wall is as thick as this beyond the floor it stands round.
      const reach = hallSize(seats).half * TILE + 7;
      for (const geo of parts(hall(type, { private: true, paused: true }, seats))) {
        for (let i = 0; i < geo.position.length; i += 3) {
          const [x, y, z] = geo.position.slice(i, i + 3);
          assert.ok(Number.isFinite(x + y + z) && Math.max(Math.abs(x), Math.abs(z)) <= reach, `${type}, ${seats}: ${x}, ${y}, ${z}`);
        }
      }
    }
  }
});

test('the agents sit evenly round the table, the first before it, clear of its top', () => {
  assert.equal(seatAngle(0, 6), Math.PI / 2);
  assert.ok(Math.abs(seatAngle(3, 6) - seatAngle(0, 6) - Math.PI) < 1e-9);
  for (const seats of [1, 8, 40]) {
    const { table, chair, half } = hallSize(seats);
    assert.ok(table < chair && chair < half);
  }
});

test('each agent has a chair and a laptop in its colour', () => {
  const none = hall('tower', {}, 0).fixed.vertices, one = hall('tower', {}, 1).fixed, two = hall('tower', {}, 2).fixed;
  assert.equal(two.vertices - one.vertices, one.vertices - none);
  const lit = one.color.some((v, i) => i % 3 === 0 && v === 0x10 / 255 && one.color[i + 1] === 0x20 / 255 && one.color[i + 2] === 0x30 / 255);
  assert.ok(lit, 'the laptop shows the colour');
});

// The points of one colour on the table before seat `i` of `seats`, as distances from the middle.
function onTable(seats, i, hex) {
  const { position, color } = hall('tower', {}, seats).fixed, table = hallSize(seats).table * TILE;
  const a = seatAngle(i, seats), rgb = [hex >> 16, (hex >> 8) & 255, hex & 255], found = [];
  for (let p = 0; p < position.length; p += 3) {
    if (!rgb.every((v, k) => Math.abs(color[p + k] - v / 255) < 1e-6)) continue;
    const along = position[p] * Math.cos(a) + position[p + 2] * Math.sin(a);
    const aside = position[p + 2] * Math.cos(a) - position[p] * Math.sin(a);
    if (along > 0 && along < table && position[p + 1] >= 13.2 && Math.abs(aside) < 5.1) found.push(along);
  }
  assert.ok(found.length, `seat ${i} has ${hex.toString(16)}`);
  return found;
}
const mean = found => found.reduce((sum, v) => sum + v, 0) / found.length;
const KEYS = 0x1a2148, LID = 0x2a3464;

test('a laptop is open toward its agent: the screen stands on the far side of the keys', () => {
  const seats = 5;
  colors(seats).forEach((screen, i) => assert.ok(mean(onTable(seats, i, screen)) < mean(onTable(seats, i, KEYS)), `seat ${i}`));
});

test('the agent\'s colour is only on the side of the lid that faces the agent', () => {
  const seats = 5;
  colors(seats).forEach((screen, i) => {
    const front = Math.max(...onTable(seats, i, LID));
    assert.ok(Math.min(...onTable(seats, i, screen)) >= front - 1e-6, `seat ${i}`);
  });
});

test('everything set out on the table stays on it', () => {
  for (const seats of [1, 8, 60]) {
    const { position } = hall('tower', {}, seats).fixed, table = hallSize(seats).table * TILE;
    // Above the table's top and short of the chairs there is only what is set out on it.
    let count = 0;
    for (let p = 0; p < position.length; p += 3) {
      const out = Math.hypot(position[p], position[p + 2]), y = position[p + 1];
      if (y < 13.2 || y > 22 || out > table + 8) continue;
      assert.ok(out <= table - 1, `${seats} seats: ${out} of ${table}`);
      count++;
    }
    assert.ok(count > seats * 8);
  }
});

test('a paused room boards its windows and a private one hangs a padlock', () => {
  const count = h => parts(h).reduce((n, geo) => n + geo.vertices, 0);
  const glowing = h => parts(h).reduce((n, geo) => n + geo.meta.filter((v, i) => i % 4 === 0 && v === KIND.light).length, 0);
  const plain = hall('library'), paused = hall('library', { paused: true }), locked = hall('library', { private: true });
  assert.ok(glowing(paused) < glowing(plain), 'no light through boards');
  assert.ok(count(locked) > count(plain));
});

test('every look defines the same colours, and there are two', () => {
  assert.deepEqual(Object.keys(LOOKS), ['mentis', 'mnight']);
  const keys = Object.keys(LOOKS.mentis).sort();
  const color = c => Number.isInteger(c) && c >= 0 && c <= 0xffffff;
  for (const [name, look] of Object.entries(LOOKS)) {
    assert.deepEqual(Object.keys(look).sort(), keys, name);
    for (const c of [look.land, look.sand, look.water, ...look.ramp, ...look.sky]) assert.ok(color(c), `${name}: ${c}`);
    for (const key of ['amb', 'lift']) assert.ok(look[key].length === 3 && look[key].every(Number.isFinite), `${name}.${key}`);
    assert.ok(look.glow > 0, `${name}: traffic glow still shows`);
  }
});

test('the choices are listed with the default first, and anything else means it', () => {
  assert.deepEqual(LOOK_CHOICES, [['mentis', 'Mentis'], ['mnight', 'Mentis night']]);
  for (const [value] of LOOK_CHOICES) assert.equal(choiceOf(value), value);
  for (const value of [null, undefined, '', 'day', 'mday', '__proto__']) assert.equal(choiceOf(value), 'mentis');
});

test('Day & Night is off unless stored on', () => {
  assert.equal(dayNightOf('on'), true);
  for (const value of [null, undefined, '', 'off', 'true', '1']) assert.equal(dayNightOf(value), false);
});

test('with Day & Night on the look follows the clock: Mentis from 07:00 to 19:00', () => {
  const at = (hour, minute) => lookAt('mnight', true, new Date(2026, 0, 1, hour, minute).getHours());
  assert.equal(at(6, 59), 'mnight');
  assert.equal(at(7, 0), 'mentis');
  assert.equal(at(18, 59), 'mentis');
  assert.equal(at(19, 0), 'mnight');
});

test('with Day & Night off the chosen look holds at any hour', () => {
  for (const hour of [0, 7, 12, 23]) assert.equal(lookAt('mnight', false, hour), 'mnight');
  assert.equal(lookAt('dusk', false, 12), 'mentis');
});

test('a fade runs from one look to the other', () => {
  const { mentis, mnight } = LOOKS;
  assert.deepEqual(mixLook(mentis, mnight, 0), mentis);
  assert.deepEqual(mixLook(mentis, mnight, 1), mnight);
  const half = mixLook({ ...mentis, sand: 0x000000 }, { ...mentis, sand: 0x8040ff }, 0.5);
  assert.equal(half.sand, 0x402080);
});

test('the World is drawn in pixels whatever the CRT switch and the display say', () => {
  assert.deepEqual(drawingFor(1440, 900), { canvas: [1440, 900], picture: [720, 450] });
  assert.deepEqual(drawingFor(391, 597), { canvas: [391, 597], picture: [195, 298] });
  assert.deepEqual(drawingFor(1, 1), { canvas: [1, 1], picture: [1, 1] });
  // The view and the scene, which need a browser, take the size from there alone.
  for (const file of ['view.js', 'scene.js']) {
    const source = readFileSync(new URL(`../src/dashboard_static/world/${file}`, import.meta.url), 'utf8');
    assert.doesNotMatch(source, /devicePixelRatio|mentis-crt|data-crt|dataset\.crt/, file);
  }
});
