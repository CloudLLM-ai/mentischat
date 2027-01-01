// Run with node --test tests/world_labels.mjs. Every room's name tag on the island, and its click
// target, belongs to the building of that room (world/view.js, layout.js): the tag is pinned on
// its own building, not floating over the one behind it, with the Leaders-League and the
// Chiefs-Mansion among the rooms and without them.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import * as layout from '../src/dashboard_static/world/layout.js';
import { buildingFor, sizeFor } from '../src/dashboard_static/world/buildings.js';
import { TILE } from '../src/dashboard_static/world/geo.js';

// view.js imports three.js, so its methods are lifted out of its source.
const source = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const METHODS = ['rebuild', 'planFor', 'pushIsland', 'placeLabels'];
const node = () => ({ dataset: {}, style: {}, hidden: true, classList: { toggle() {} }, replaceChildren() {} });
const constants = {
  planIsland: layout.planIsland, labelAnchor: layout.labelAnchor, MIN_ISLAND: layout.MIN_ISLAND,
  buildingFor, sizeFor, MAX_LABELS: 40, lower: s => String(s).toLowerCase(), el: node,
};
const View = new Function(...Object.keys(constants), `return class { ${METHODS.map(method).join(' ')} };`)(...Object.values(constants));

/** A scene that draws nothing and keeps what it was asked: the buildings laid, from which the
 * click targets are made, and each point projected, at (x, z) on a screen as wide as the island. */
function scene() {
  return {
    size: { width: 1e6, height: 1e6 }, projected: [], buildings: [],
    setMode() {}, setIsland() {},
    setBuildings(list) { this.buildings = list; },
    project(x, y, z) { this.projected.push([x, y, z]); return { x: 5e5 + x, y: 5e5 + z, depth: 1 }; },
  };
}

function view(rooms) {
  const v = Object.assign(new View(), {
    world: { shape: 0, operator: 'Operator', agents: new Map(), rooms: new Map(rooms.map(r => [r.key, r])) },
    mode: 'island', fitted: true, time: 0, made: null, scene: scene(),
    dom: { labels: { append() {} } }, labelNodes: [],
    orbit: { now: { x: 0, z: 0 }, setBounds() {} },
    farthest: () => 0, placeAgents() {}, fillRoomList() {},
  });
  v.rebuild();
  v.placeLabels();
  return v;
}

const room = (name, extra = {}) => ({ key: name, name, members: [], topics: [], ...extra });
const PROJECTS = ['orbit-api', 'harbor-infra', 'lumen-docs', 'atlas-research', 'nova-lab', 'release-train', 'design-desk',
  'billing', 'ops-status', 'bug-watch', 'general', 'kappa', 'lambda', 'mu', 'nu', 'xi', 'omicron', 'pi', 'rho', 'sigma',
  'tau', 'upsilon', 'phi', 'chi', 'psi', 'omega', 'alpha', 'beta', 'gamma'];
const LEAGUE = room('leaders-league', { system: 'leaders-league', title: 'Leaders-League Stadium', private: true });
const MANSION = room('chiefs-mansion', { system: 'chiefs-mansion', title: 'Chiefs-Mansion', private: true });

/** The highest point of the building drawn for `plot`, in tiles. */
function top(plot) {
  const { position } = plot.building.geo;
  let most = 0;
  for (let i = 1; i < position.length; i += 3) most = Math.max(most, position[i]);
  return most / TILE;
}

function islands() {
  const out = [];
  for (const count of [0, 1, 4, 5, 6, 12, 22, 29]) {
    for (const system of [[], [LEAGUE], [MANSION], [LEAGUE, MANSION]]) {
      const projects = PROJECTS.slice(0, count).map((name, lot) => room(name, { lot, members: ['a', 'b', 'c'].slice(0, lot % 4) }));
      out.push([`${count} project rooms${system.map(r => ` + ${r.key}`).join('')}`, [...projects, ...system.map(r => ({ ...r }))]]);
    }
  }
  return out;
}

test('every name tag is pinned on its own building, not above it where the building behind shows', () => {
  for (const [what, rooms] of islands()) {
    const v = view(rooms);
    const shown = v.labelNodes.filter(n => !n.hidden);
    assert.equal(shown.length, rooms.length, `${what}: one tag per room`);
    assert.deepEqual(shown.map(n => n.dataset.key).sort(), rooms.map(r => r.key).sort(), `${what}: every room tagged once`);
    shown.forEach((tag, i) => {
      const plot = v.plots[v.plotIndex.get(tag.dataset.key)];
      assert.equal(plot.key, tag.dataset.key, `${what}: ${tag.dataset.key} has its own plot`);
      const [x, y, z] = v.scene.projected[i];
      assert.deepEqual([x, z], [plot.x, plot.z], `${what}: ${plot.key}'s tag stands over its own plot`);
      assert.ok(y > 0 && y <= top(plot), `${what}: ${plot.key}'s tag rests on its own building (at ${y.toFixed(2)}, top ${top(plot).toFixed(2)})`);
      assert.equal(tag.style.transform, `translate(${Math.round(5e5 + x)}px, ${Math.round(5e5 + z)}px) translate(-50%, -100%)`);
    });
  }
});

test('the Chiefs-Mansion tag rests on the mansion, below its flagpole, the stadium tag below its masts', () => {
  const v = view([...PROJECTS.slice(0, 4).map((name, lot) => room(name, { lot })), { ...LEAGUE }, { ...MANSION }]);
  for (const key of ['chiefs-mansion', 'leaders-league']) {
    const plot = v.plots[v.plotIndex.get(key)];
    const [, y] = layout.labelAnchor(plot);
    assert.ok(y < plot.height, `${key}: not at the flag or mast tip`);
    assert.ok(y > plot.height / 2, `${key}: on the roof, not down at the door`);
  }
});

test('each click target, building and tag of a room stand on the plot planned for that room', () => {
  for (const [what, rooms] of islands()) {
    const v = view(rooms);
    const planned = layout.planIsland(rooms).plots;
    assert.equal(v.scene.buildings.length, rooms.length, `${what}: one building, and so one click target, per room`);
    for (const b of v.scene.buildings) {
      const p = planned.get(b.key);
      assert.deepEqual([b.x, b.z], [p.x, p.z], `${what}: ${b.key}'s building stands on its plot`);
      assert.equal(v.plots[v.plotIndex.get(b.key)].key, b.key, `${what}: ${b.key} is found by its own key`);
    }
    // No two rooms share a plot, so a tag or a click cannot land on a building of two rooms.
    const spots = new Set(v.scene.buildings.map(b => `${b.x},${b.z}`));
    assert.equal(spots.size, rooms.length, `${what}: every room on a plot of its own`);
  }
});

test('the system buildings are the ones drawn on their plots, whichever order the rooms come in', () => {
  const rooms = [{ ...MANSION }, ...PROJECTS.slice(0, 4).map((name, lot) => room(name, { lot })), { ...LEAGUE }];
  for (const order of [rooms, [...rooms].reverse()]) {
    const v = view(order);
    const kind = key => v.scene.buildings.find(b => b.key === key).building.type;
    assert.equal(kind('chiefs-mansion'), 'mansion');
    assert.equal(kind('leaders-league'), 'stadium');
    for (const name of PROJECTS.slice(0, 4)) assert.ok(!['mansion', 'stadium'].includes(kind(name)), `${name} is a project building`);
  }
});
