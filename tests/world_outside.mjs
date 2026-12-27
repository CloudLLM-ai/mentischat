// Run with node --test tests/world_outside.mjs. Who the World draws on the island: the view's own
// placing of sprites (view.js imports three.js, so its methods are lifted out of its source).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { buildingFor } from '../src/dashboard_static/world/buildings.js';
import { loiterSpots, planIsland } from '../src/dashboard_static/world/layout.js';
import { createWorld, homeRoom, lower, reduce } from '../src/dashboard_static/world/state.js';

const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function('homeRoom', 'lower', 'loiterSpots',
  `return class { ${method('placeAgents')} ${method('indoors')} };`)(homeRoom, lower, loiterSpots);

/** A view of the island of `world`, placed; a sprite is just who it shows. */
function island(world) {
  const laid = planIsland([...world.rooms.values()]);
  const plots = [...world.rooms.keys()].sort().map(key => {
    const room = world.rooms.get(key);
    return { ...laid.plots.get(key), key, building: buildingFor({ name: room.name, agents: room.members.length }) };
  });
  const view = Object.assign(new View(), {
    world, mode: 'island', plots, plotIndex: new Map(plots.map((p, i) => [p.key, i])), plan: laid, radius: laid.radius,
    op: { x: 0, z: 1 }, opHeading: 0, spots: new Map(), stats: {}, dom: { counts: {} },
    scene: { setSprites() {} }, armFlag: () => 0, fillFollowList() {},
    spriteFor: (agent, x, z) => ({ key: agent.key, x, z }),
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
