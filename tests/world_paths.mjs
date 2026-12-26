// Run with node --test tests/world_paths.mjs. The paths of the dashboard's World view
// (src/dashboard_static/world/paths.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { ways, lay, CORE } from '../src/dashboard_static/world/paths.js';
import { Geo, TILE } from '../src/dashboard_static/world/geo.js';
import { layoutRooms, CITY_ROOMS } from '../src/dashboard_static/world/layout.js';

/** `n` rooms in art units, of `members` agents each. */
function rooms(n, members) {
  const names = Array.from({ length: n }, (_, i) => ({ name: `room-${i}`, members }));
  const { plots } = layoutRooms(names);
  return names.map(r => ({ name: r.name, x: plots.get(r.name).x * TILE, z: plots.get(r.name).z * TILE }));
}

const run = steps => { let step = steps.next(); while (!step.done) step = steps.next(); return step.value; };

/** How deep `(x, z)` is inside the core of `room`: positive inside. */
const inside = (room, x, z) => CORE - Math.max(Math.abs(x - room.x), Math.abs(z - room.z));

test('every room has a way from the plaza, without a gap, that crosses no building', () => {
  // Small rooms stand closest together, large ones farthest out.
  for (const members of [1, 8, 30]) {
    for (const n of [1, 7, CITY_ROOMS - 1, CITY_ROOMS, 48, 200]) {
      const all = rooms(n, members), town = n >= CITY_ROOMS, lines = run(ways(all, town));
      assert.equal(lines.length, all.length);
      lines.forEach((line, i) => {
        const room = all[i], at = `${room.name} of ${n} with ${members}`;
        assert.deepEqual(line.at(-1), [0, 0], `${at} reaches the plaza`);
        const [x, z] = line[0];
        if (town) assert.equal(Math.hypot(x - room.x, z - room.z), 40, `${at} ends at its block`);
        else assert.deepEqual([x, z], [room.x, room.z + 14], `${at} ends at its door`);
        for (let k = 1; k < line.length; k++) {
          const [a, b] = line[k - 1], [c, d] = line[k];
          assert.ok(Math.hypot(c - a, d - b) <= 36, `${at}: a gap at ${k}`);
          for (const other of all) {
            if (other !== room) assert.ok(inside(other, (a + c) / 2, (b + d) / 2) < 4, `${at} crosses ${other.name}`);
          }
        }
      });
    }
  }
});

test('the same rooms give the same ways, and no rooms give none', () => {
  assert.deepEqual(run(ways(rooms(12, 4), false)), run(ways(rooms(12, 4), false)));
  assert.deepEqual(run(ways([], false)), []);
});

test('the paving is laid once over each square, and nothing grows on it', () => {
  for (const town of [false, true]) {
    const g = new Geo(), taken = [];
    run(lay(g, { take: (x, z, half) => taken.push([x, z, half]) }, rooms(20, 4), town));
    assert.ok(taken.length > 20);
    const squares = new Set();
    for (let q = 0; q < g.vertices; q += 4) {
      const xs = [0, 1, 2, 3].map(k => g.position[(q + k) * 3]), zs = [0, 1, 2, 3].map(k => g.position[(q + k) * 3 + 2]);
      const ys = [0, 1, 2, 3].map(k => g.position[(q + k) * 3 + 1]);
      // Paving is flat: a row of squares, five units a side; the rest are lamps.
      const long = Math.max(...xs) - Math.min(...xs);
      if (Math.max(...ys) > 1 || long % 5 !== 0 || Math.max(...zs) - Math.min(...zs) !== 5) continue;
      for (let x = Math.min(...xs); x < Math.max(...xs); x += 5) {
        const key = `${x},${Math.min(...zs)}`;
        assert.ok(!squares.has(key), `two squares at ${key}`);
        squares.add(key);
      }
    }
    assert.ok(squares.size > 100);
  }
});

test('an island without rooms has no paving', () => {
  const g = new Geo();
  run(lay(g, { take: () => assert.fail('nothing to take') }, [], false));
  assert.equal(g.vertices, 0);
});
