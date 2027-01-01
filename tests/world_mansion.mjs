// Run with node --test tests/world_mansion.mjs. The Chiefs-Mansion system room in the 3D World:
// its designation gating, reserved wide island lot, neoclassical exterior and oval office hall.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';
import { overviewToSnapshot } from '../src/dashboard_static/world/feed.js';
import * as layout from '../src/dashboard_static/world/layout.js';
import { planIsland, isMansion, isStadium, FOOTER, SQUARE, coastAt, walkable, hallStep } from '../src/dashboard_static/world/layout.js';
import { buildingFor, typeFor } from '../src/dashboard_static/world/buildings.js';
import { hallFor, hallSize, seatAt, BIG_SCREEN } from '../src/dashboard_static/world/halls.js';
import { TOPIC_AREA } from '../src/dashboard_static/world/topics.js';
import { CLOCK_HEIGHT } from '../src/dashboard_static/world/clock.js';
import { TILE, GOLD, KIND } from '../src/dashboard_static/world/geo.js';

const system = 'chiefs-mansion';
const mansionRoom = { name: 'chiefs-mansion', system, title: 'Chiefs-Mansion', private: true };
const leagueRoom = { name: 'leaders-league', system: 'leaders-league', title: 'Leaders-League Stadium', private: true };

test('snapshot, polling and creation carry the chiefs-mansion system designation through membership changes', () => {
  const room = { room: 'chiefs-mansion', system, lot: 1, private: true };
  for (const event of [
    { type: 'snapshot', data: { rooms: [room] } },
    { type: 'snapshot', data: overviewToSnapshot({ rooms: [{ ...room, public: false }] }) },
    { type: 'room', data: { ...room, change: 'created' } },
  ]) {
    const world = createWorld();
    reduce(world, event);
    reduce(world, { type: 'room', data: { room: 'chiefs-mansion', change: 'members', members: ['Atlas'] } });
    const r = world.rooms.get('chiefs-mansion');
    assert.deepEqual([r.system, r.lot, r.private, r.members], [system, 1, true, ['Atlas']]);
    reduce(world, { type: 'snapshot', data: { rooms: [{ room: 'chiefs-mansion' }] } });
    assert.equal(world.rooms.get('chiefs-mansion').system, null);
  }
});

test('only the daemon system designation awards the Chiefs-Mansion building', () => {
  assert.equal(isMansion(mansionRoom), true);
  assert.equal(isStadium(mansionRoom), false);
  for (const name of ['chiefs-mansion', 'Chiefs-Mansion', 'white-house']) {
    for (const value of [undefined, null, 'other', 'leaders-league']) {
      const r = { name, title: 'Chiefs-Mansion', system: value };
      assert.equal(isMansion(r), false);
      assert.notEqual(buildingFor(r).type, 'mansion');
    }
  }
  const b = buildingFor(mansionRoom);
  assert.equal(b.type, 'mansion');
  assert.equal(b.sign, 'Chiefs-Mansion');
  assert.equal(b.moving.length, 0);
  assert.equal(b.geo.index.length, (b.geo.vertices / 4) * 6, 'two triangles per quad');
  assert.ok(b.geo.vertices > 1000 && b.geo.vertices < 12000, `vertex budget: ${b.geo.vertices}`);
  assert.ok(b.geo.meta.every((v, i) => i % 4 || v < KIND.brick), 'no brick courses');
  assert.ok(b.geo.position.every(Number.isFinite));
  for (const agents of [0, 5, 25, 500]) {
    assert.deepEqual(buildingFor({ ...mansionRoom, private: false, agents }).geo, b.geo);
  }
});

test('the mansion exterior includes neoclassical facade, both porticos, flagpole, front fountain, lawn and gated fence', () => {
  const b = buildingFor(mansionRoom);
  const { position, meta } = b.geo;
  let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity, minZ = Infinity, maxZ = -Infinity;
  let hasFrontWater = false, hasNorthPortico = false, hasSouthPortico = false;
  for (let i = 0; i < position.length; i += 3) {
    const x = position[i], y = position[i + 1], z = position[i + 2];
    minX = Math.min(minX, x); maxX = Math.max(maxX, x);
    minY = Math.min(minY, y); maxY = Math.max(maxY, y);
    minZ = Math.min(minZ, z); maxZ = Math.max(maxZ, z);
    const kind = meta[(i / 3) * 4];
    if (kind === KIND.water && z > 15) hasFrontWater = true;
    if (z < -34 && y > 20 && Math.abs(x) < 25) hasNorthPortico = true;
    if (z > 6 && z < 16 && y > 18 && Math.abs(x) < 20) hasSouthPortico = true;
    // Front fence gate stays open above the driveway apron for the approach.
    assert.ok(!(z > 43 && y > 2.5 && y < 12 && Math.abs(x) < 8), `gate blocked at (${x}, ${y}, ${z})`);
  }
  assert.ok(minY >= 0, `nothing below ground: ${minY}`);
  assert.ok(maxY > 55, `flagpole rises above roof: ${maxY}`);
  assert.ok(maxX - minX > 130, `wide mansion estate: ${maxX - minX}`);
  assert.ok(hasFrontWater, 'front fountain has water');
  assert.ok(hasNorthPortico, 'north portico with pediment stands on -z');
  assert.ok(hasSouthPortico, 'rounded south portico stands on +z');
});

test('mansion lot clears all rooms, stadium, plaza, paths, roads, lamps and sea across all stages', () => {
  for (const withStadium of [false, true]) {
    const specials = withStadium ? [leagueRoom, mansionRoom] : [mansionRoom];
    for (const n of [1, 2, 3, 5, 6, 7, 14, 15, 24, 25, 80, 400]) {
      if (n < specials.length) continue;
      for (const step of [1, 3]) {
        const normals = Array.from({ length: n - specials.length }, (_, i) => ({ name: 'r' + i, lot: i * step }));
        const rooms = [...normals, ...specials.map((s, idx) => ({ ...s, lot: idx }))];
        const plan = planIsland(rooms);
        assert.equal(plan.plots.size, n);
        const mp = plan.plots.get('chiefs-mansion');
        assert.ok(mp, `mansion placed for n=${n}, withStadium=${withStadium}`);
        const mx = mp.x * TILE, mz = mp.z * TILE, wide = mp.halfWidth;
        assert.ok(wide > FOOTER, 'mansion has a wide footer');
        assert.ok(mz < 0, 'mansion sits in the north near the stadium');
        const clear = (u, v, w, h) => Math.abs(u - mx) >= wide + w || Math.abs(v - mz) >= FOOTER + h;
        assert.ok(clear(0, 0, SQUARE, SQUARE), `clears plaza (n=${n})`);
        for (const r of normals) {
          const q = plan.plots.get(r.name);
          assert.ok(clear(q.x * TILE, q.z * TILE, FOOTER, FOOTER), `clears ${r.name} (n=${n})`);
        }
        if (withStadium) {
          const sp = plan.plots.get('leaders-league');
          assert.ok(clear(sp.x * TILE, sp.z * TILE, sp.halfWidth, FOOTER), `clears stadium (n=${n})`);
          assert.ok(sp.z < 0 && Math.sign(sp.x) !== Math.sign(mp.x), 'mansion sits across from stadium');
        }
        for (const { a, b, width } of plan.ways) {
          const dx = Math.abs(a[0] - b[0]), dz = Math.abs(a[1] - b[1]);
          assert.ok(clear((a[0] + b[0]) / 2, (a[1] + b[1]) / 2, (dx || width) / 2, (dz || width) / 2), `clears way (n=${n})`);
        }
        for (const [u, v] of plan.lamps) assert.ok(clear(u, v, 2.6, 2.6), `clears lamp (n=${n})`);
        for (const u of [mx - wide, mx + wide]) for (const v of [mz - FOOTER, mz + FOOTER]) {
          assert.ok(Math.hypot(u, v) < coastAt(Math.atan2(v, u), plan.radius) * TILE, `ashore (n=${n})`);
        }
        assert.equal(walkable({ ...plan, plots: [...plan.plots.values()] })(mp.x + (wide - 1) / TILE, mp.z), false);
        buildingFor(mansionRoom).geo.position.forEach((v, i) =>
          assert.ok(i % 3 === 1 || Math.abs(v) <= (i % 3 ? FOOTER : wide), `fits footer at axis ${i % 3}: ${v}`));
      }
    }
  }
});

test('oval office interior has oval walls, tall windows behind desk, round rug, facing sofas, screen and clock', () => {
  const CASING = [0x20 / 255, 0x23 / 255, 0x38 / 255];
  const isCasing = (geo, v) => CASING.every((c, k) => Math.abs(geo.color[3 * v + k] - c) < 1e-6);
  const cased = ({ geo }) => Array.from({ length: geo.vertices }, (_, v) => v).some(v => isCasing(geo, v));

  for (const n of [0, 1, 4, 10, 23]) {
    const colors = Array(n).fill(GOLD);
    const size = hallSize(n, mansionRoom);
    const half = size.half * TILE;
    assert.ok(size.stands > 0, 'curved walls reserve walkable margin');
    assert.equal(hallStep(0, size.half, size.half, size.stands), 'leave');
    assert.equal(hallStep(size.half - 1, 0, size.half, size.stands), 'blocked');
    assert.equal(hallStep(size.half - 2, 0, size.half, size.stands), 'walk');

    // View passes typeFor(room.name, false); hallFor must still select the Oval Office from room.system.
    const oval = hallFor(typeFor(mansionRoom.name, false), colors, mansionRoom);
    const plain = hallFor(typeFor(mansionRoom.name, false), colors, { name: 'chiefs-mansion', private: true });
    assert.notEqual(oval.fixed.vertices, plain.fixed.vertices, 'only designated room gets oval interior');
    assert.equal(oval.walls.length, 4);
    assert.deepEqual(oval.walls.map(w => [Math.round(w.x) || 0, Math.round(w.z) || 0]), [[0, 1], [1, 0], [0, -1], [-1, 0]]);

    const totalVerts = oval.fixed.vertices + oval.walls.reduce((sum, w) => sum + w.geo.vertices, 0);
    assert.ok(totalVerts < 18000, `interior vertex budget (${n} seats): ${totalVerts}`);
    for (const geo of [oval.fixed, ...oval.walls.map(w => w.geo)]) {
      assert.ok(geo.position.every(Number.isFinite));
      assert.equal(geo.index.length, (geo.vertices / 4) * 6);
    }

    // Back wall holds the big screen at exact TOPIC_AREA z without obstruction.
    const back = oval.walls[0].geo;
    let nearest = -Infinity;
    for (let i = 0; i < back.position.length; i += 3) {
      const [x, y, z] = back.position.slice(i, i + 3);
      if (x > TOPIC_AREA.left && x < TOPIC_AREA.right && y > TOPIC_AREA.bottom && y < TOPIC_AREA.top) {
        nearest = Math.max(nearest, z);
      }
    }
    assert.ok(nearest <= -half + TOPIC_AREA.face + 1e-6, `nothing blocks screen: ${nearest}`);
    assert.ok(back.position.includes(-half + 2.6), 'back wall carries screen face');

    // Clock sits sensibly on the back wall above the screen, with casing only on wall 0.
    assert.equal(oval.clock.wall, 0);
    assert.equal(oval.clock.turn, 0);
    assert.ok(oval.clock.at[1] - CLOCK_HEIGHT / 2 > BIG_SCREEN.top);
    assert.deepEqual(oval.walls.map(cased), [true, false, false, false]);

    // Oval walls curve inward near corners (distinct x/z values along wall 1).
    const leftXs = new Set();
    for (let i = 0; i < oval.walls[1].geo.position.length; i += 3) {
      if (oval.walls[1].geo.position[i + 1] > 20) leftXs.add(Math.round(oval.walls[1].geo.position[i]));
    }
    assert.ok(leftXs.size >= 4, `left wall curves as an oval: ${leftXs.size} distinct x levels`);

    // Every agent seat has chair geometry at its coordinates.
    colors.forEach((_, i) => {
      const { x, z } = seatAt(size, i);
      assert.ok(
        oval.fixed.position.some((v, k, a) => k % 3 === 0 && Math.abs(v - x * TILE) < 10 && a[k + 1] === 6 && Math.abs(a[k + 2] - z * TILE) < 10),
        `seat ${i} has chair support`,
      );
    });
  }

  // Tall bay windows behind the desk glow when open and board up when paused.
  const litVerts = h => h.walls[1].geo.meta.filter((v, i) => i % 4 === 0 && v === KIND.light).length;
  const openOval = hallFor('apartments', [], mansionRoom);
  const pausedOval = hallFor('apartments', [], { ...mansionRoom, paused: true });
  assert.ok(litVerts(openOval) > 0, 'tall windows glow when open');
  assert.ok(litVerts(pausedOval) < litVerts(openOval), 'windows board up when paused');
});

test('a reserved system block missing from the nearest places never takes another place', () => {
  const { takeReservedBlock } = layout;
  assert.equal(typeof takeReservedBlock, 'function', 'layout.js exports takeReservedBlock');
  const place = (s, r, b) => ({ s, r, b, x: 100 + b, z: -60 - r, cost: b });
  // Present: the stadium (west) and mansion (east) blocks come out, the rest stay in order.
  const places = [place(1, 0, 0), place(-1, -1, 0), place(1, -1, 0), place(-1, 0, 1)];
  assert.deepEqual(takeReservedBlock(places, -1, -99), place(-1, -1, 0));
  assert.deepEqual(takeReservedBlock(places, 1, -99), place(1, -1, 0));
  assert.deepEqual(places, [place(1, 0, 0), place(-1, 0, 1)]);
  // Missing: splice(-1, 1) would have dropped the last place; now nothing is taken and the block
  // is made where it stands.
  const none = [place(1, 0, 0), place(-1, 0, 1)];
  for (const s of [-1, 1]) {
    const block = takeReservedBlock(none, s, -99);
    assert.deepEqual(block, { s, r: -1, b: 0, x: 0, z: -99, cost: 0 });
    assert.deepEqual(none, [place(1, 0, 0), place(-1, 0, 1)], 'no place is dropped');
  }
});

test('the reserved blocks still sit where they did on every grid stage, with both system rooms', () => {
  for (const count of [7, 15, 25, 40]) {
    const rooms = [mansionRoom, leagueRoom, ...Array.from({ length: count }, (_, i) => ({ name: `r${i}`, title: `r${i}`, lot: i }))];
    const { plots, stage } = planIsland(rooms);
    assert.ok(stage >= 1, `${count}: a grid stage`);
    assert.equal(plots.size, rooms.length, `${count}: one plot per room`);
    assert.ok([...plots.values()].every(p => Number.isFinite(p.x) && Number.isFinite(p.z)), `${count}: every plot placed`);
    const mansion = plots.get('chiefs-mansion'), league = plots.get('leaders-league');
    assert.ok(mansion.x > 0 && league.x < 0, `${count}: the mansion east, the stadium west`);
    assert.equal(mansion.z, league.z, `${count}: both on the first row north of Main`);
    assert.equal(mansion.x, -league.x, `${count}: mirrored across the plaza`);
  }
});
