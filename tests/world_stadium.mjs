import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';
import { overviewToSnapshot } from '../src/dashboard_static/world/feed.js';
import { planIsland, FOOTER, SQUARE, coastAt, walkable, hallStep } from '../src/dashboard_static/world/layout.js';
import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import { hallFor, hallSize, seatAt } from '../src/dashboard_static/world/halls.js';
import { TILE, GOLD, KIND } from '../src/dashboard_static/world/geo.js';

const system = 'leaders-league', league = { name: 'league', system, private: true };

test('snapshot, polling and creation carry the system designation through membership changes', () => {
  const room = { room: 'league', system, lot: 2, private: true };
  for (const event of [
    { type: 'snapshot', data: { rooms: [room] } },
    { type: 'snapshot', data: overviewToSnapshot({ rooms: [{ ...room, public: false }] }) },
    { type: 'room', data: { ...room, change: 'created' } },
  ]) {
    const world = createWorld();
    reduce(world, event);
    reduce(world, { type: 'room', data: { room: 'league', change: 'members', members: ['Atlas'] } });
    const r = world.rooms.get('league');
    assert.deepEqual([r.system, r.lot, r.private, r.members], [system, 2, true, ['Atlas']]);
    reduce(world, { type: 'snapshot', data: { rooms: [{ room: 'league' }] } });
    assert.equal(world.rooms.get('league').system, null);
  }
});

test('only the system room gets the fixed stadium, with no private fence or moving parts', () => {
  for (const name of [system, 'Leaders-League Stadium']) {
    for (const value of [undefined, null, 'other']) assert.notEqual(buildingFor({ name, system: value }).type, 'stadium');
  }
  const b = buildingFor({ ...league, title: 'Leaders-League Stadium' });
  assert.equal(b.type, 'stadium');
  assert.equal(b.sign, 'Leaders-League Stadium');
  assert.equal(b.moving.length, 0);
  assert.ok(b.geo.vertices < 12000);
  assert.ok(b.geo.meta.every((v, i) => i % 4 || v < KIND.brick));
  for (const agents of [0, 5, 25, 500]) assert.deepEqual(buildingFor({ ...league, private: false, agents }).geo, b.geo);
});

test('stadium and its wide pavement clear all lots, plaza, paths, roads and lamps', () => {
  for (const n of [1, 2, 5, 6, 7, 14, 15, 24, 25, 80, 400]) for (const step of [1, 3]) {
    const rooms = Array.from({ length: n - 1 }, (_, i) => ({ name: 'r' + i, lot: i * step }));
    const plan = planIsland([...rooms, { ...league, lot: 0 }]);
    const p = plan.plots.get('league'), x = p.x * TILE, z = p.z * TILE, wide = p.halfWidth;
    assert.equal(plan.plots.size, n);
    assert.ok(wide > FOOTER);
    const clear = (u, v, w, h) => Math.abs(u - x) >= wide + w || Math.abs(v - z) >= FOOTER + h;
    assert.ok(clear(0, 0, SQUARE, SQUARE));
    for (const r of rooms) {
      const q = plan.plots.get(r.name);
      assert.ok(clear(q.x * TILE, q.z * TILE, FOOTER, FOOTER));
    }
    for (const { a, b, width } of plan.ways) {
      const dx = Math.abs(a[0] - b[0]), dz = Math.abs(a[1] - b[1]);
      assert.ok(clear((a[0] + b[0]) / 2, (a[1] + b[1]) / 2, (dx || width) / 2, (dz || width) / 2), String(n));
    }
    for (const [u, v] of plan.lamps) assert.ok(clear(u, v, 2.6, 2.6));
    for (const u of [x - wide, x + wide]) for (const v of [z - FOOTER, z + FOOTER]) {
      assert.ok(Math.hypot(u, v) < coastAt(Math.atan2(v, u), plan.radius) * TILE);
    }
    assert.equal(walkable({ ...plan, plots: [...plan.plots.values()] })(p.x + (wide - 1) / TILE, p.z), false);
    buildingFor(league).geo.position.forEach((v, i) => assert.ok(i % 3 === 1 || Math.abs(v) <= (i % 3 ? FOOTER : wide)));
  }
});

test('arena has its own floor, lit seat platforms and the shared back screen', () => {
  const mark = { runs: [[0, 0, 1]], width: 1, height: 1 };
  for (const n of [0, 6, 10, 23]) {
    const colors = Array(n).fill(GOLD), size = hallSize(n, league);
    assert.equal(hallStep(0, size.half, size.half, size.stands), 'leave');
    assert.equal(hallStep(size.half - 1, 0, size.half, size.stands), 'blocked');
    assert.equal(hallStep(size.half - 2, 0, size.half, size.stands), 'walk');
    const arena = hallFor('stadium', colors, league, mark);
    const office = hallFor('tower', colors, { private: true }, mark);
    assert.notEqual(arena.fixed.vertices, office.fixed.vertices);
    assert.equal(arena.walls.length, 4);
    for (const { geo } of arena.walls) assert.ok(geo.position.every(Number.isFinite));
    assert.ok(arena.walls[0].geo.position.includes(-size.half * TILE + 2.6));
    colors.forEach((_, i) => {
      const { x, z } = seatAt(size, i);
      assert.ok(arena.fixed.position.some((v, k, a) => k % 3 === 0 && Math.abs(v - x * TILE) < 1 && a[k + 1] === 6 && Math.abs(a[k + 2] - z * TILE) < 1));
    });
  }
});
