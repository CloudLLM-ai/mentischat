// Run with node --test tests/world_halls.mjs. The hall interiors of the dashboard's World view
// (src/dashboard_static/world/halls.js) and its looks (looks.js).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { hallFor, hallSize, seatAngle, seatAt, seatHall, tableAway, INTERIORS, TABLE_SEATS } from '../src/dashboard_static/world/halls.js';
import { hallStep } from '../src/dashboard_static/world/layout.js';
import { TILE, KIND } from '../src/dashboard_static/world/geo.js';
import { TYPES, typeFor } from '../src/dashboard_static/world/buildings.js';
import { avatarFor } from '../src/dashboard_static/world/avatar.js';
import { BADGE, CHIEF, LEADER, RAISED, adminKeys, chiefKeys, leadKeys, leaderKeys } from '../src/dashboard_static/world/leaders.js';
import { createWorld, lower, reduce } from '../src/dashboard_static/world/state.js';
import { LOOKS, LOOK_CHOICES, choiceOf, dayNightOf, lookAt, mixLook, drawingFor } from '../src/dashboard_static/world/looks.js';

const colors = n => Array.from({ length: n }, (_, i) => 0x102030 + i);
const hall = (type, room = {}, seats = 4) => hallFor(type, colors(seats), room);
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
    for (const seats of [0, 4, 24, 60, 130]) {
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

test('the agents sit evenly round the table, the first at its head across from the door, clear of its top', () => {
  assert.equal(seatAngle(0, 6), -Math.PI / 2);
  assert.ok(Math.abs(seatAngle(3, 6) - seatAngle(0, 6) - Math.PI) < 1e-9);
  for (const seats of [1, 8, 40]) {
    const { table, chair, half } = hallSize(seats);
    assert.ok(table < chair && chair < half);
  }
});

const names = n => Array.from({ length: n }, (_, i) => `agent${String(i).padStart(3, '0')}`);
const BIG = [11, 20, 21, 37, 100, 300];

test('a table seats at most ten; a bigger room sits at as many tables as it needs', () => {
  assert.equal(TABLE_SEATS, 10);
  for (const n of [0, 1, 6, 10]) assert.equal(hallSize(n).tables.length, 1, `${n}`);
  for (const n of BIG) {
    const size = hallSize(n), seats = seatHall(names(n), new Set());
    assert.equal(size.tables.length, Math.ceil(n / TABLE_SEATS), `${n}`);
    assert.equal(size.cap, TABLE_SEATS);
    const at = new Map();
    for (const seat of seats.values()) at.set(seatAt(size, seat).table, (at.get(seatAt(size, seat).table) ?? 0) + 1);
    assert.ok([...at.values()].every(k => k <= TABLE_SEATS), `${n}: ${[...at.values()]}`);
    assert.equal(new Set(seats.values()).size, n, `${n}: a seat each`);
  }
});

test('no two agents, chairs or tables are too close, and the hall holds them all', () => {
  for (const n of [2, 6, 10, ...BIG]) {
    const size = hallSize(n), spots = [...seatHall(names(n), new Set()).values()].map(seat => seatAt(size, seat));
    // A robot is 0.8 of a tile wide: two seats are two tiles apart or more.
    for (let i = 0; i < spots.length; i++) {
      for (let j = i + 1; j < spots.length; j++) assert.ok(Math.hypot(spots[i].x - spots[j].x, spots[i].z - spots[j].z) >= 2, `${n}: ${i}, ${j}`);
    }
    // Rugs and chairs of two tables do not meet.
    const reach = (size.table * TILE + 34) / TILE;
    size.tables.forEach((a, i) => size.tables.slice(i + 1).forEach(b => assert.ok(Math.hypot(a.x - b.x, a.z - b.z) >= reach * 2, `${n}: tables ${i}`)));
    for (const t of size.tables) assert.ok(Math.max(Math.abs(t.x), Math.abs(t.z)) + reach < size.half, `${n}: within the walls`);
  }
  // Many tables keep the hall far smaller than one ring of them all would.
  assert.ok(hallSize(100).half < 26 && hallSize(300).half < 38, `${hallSize(100).half}, ${hallSize(300).half}`);
});

test('the head table is the one nearest the door, in the middle of the front row', () => {
  for (const n of BIG) {
    const { tables } = hallSize(n), head = tables[0];
    assert.ok(tables.every(t => t.z <= head.z + 1e-9), `${n}: nearest the door`);
    const front = tables.filter(t => Math.abs(t.z - head.z) < 1e-9);
    assert.ok(front.every(t => Math.abs(head.x) <= Math.abs(t.x) + 1e-9), `${n}: in the middle`);
  }
});

test('who sits where holds as agents join and leave', () => {
  const lead = new Set(['agent004']);
  for (const n of [5, 9, 10, 23, 57, 299]) {
    const before = seatHall(names(n), lead);
    assert.deepEqual([...seatHall(names(n).reverse(), lead)].sort(), [...before].sort(), `${n}: by name, not order given`);
    // One joins: nobody else moves, and it takes the lowest free seat.
    const joined = seatHall([...names(n), 'newcomer'], lead, before);
    for (const [key, seat] of before) assert.equal(joined.get(key), seat, `${n}: ${key} stays`);
    assert.equal(joined.get('newcomer'), n);
    // One leaves: nobody else moves while its table is still laid.
    if (n % TABLE_SEATS !== 1 && n > TABLE_SEATS) {
      const left = seatHall(names(n).filter(m => m !== 'agent002'), lead, before);
      for (const [key, seat] of left) assert.equal(seat, before.get(key), `${n}: ${key} stays when one leaves`);
      // The next to come takes the empty seat.
      assert.equal(seatHall([...left.keys(), 'later'], lead, left).get('later'), before.get('agent002'));
    }
  }
  // When a table is no longer needed, only those at it move.
  const eleven = seatHall(names(11), new Set()), ten = seatHall(names(11).filter(m => m !== 'agent000'), new Set(), eleven);
  assert.deepEqual([...ten.values()].sort((a, b) => a - b), names(10).map((_, i) => i));
});

test('leaders sit at the head table, and one promoted changes places with one who does not lead', () => {
  const leaders = new Set(['agent050', 'agent077', 'agent099']);
  const seats = seatHall(names(100), leaders), size = hallSize(100);
  for (const key of leaders) assert.equal(seatAt(size, seats.get(key)).table, 0, key);
  // A leader who joins a full head table changes places with one who does not lead.
  const joined = seatHall([...names(100), 'boss'], new Set([...leaders, 'boss']), seats);
  assert.equal(seatAt(hallSize(101), joined.get('boss')).table, 0);
  const moved = [...seats.keys()].filter(k => joined.get(k) !== seats.get(k));
  assert.equal(moved.length, 1, `${moved}`);
  assert.equal(joined.get(moved[0]), 100, 'into the newcomer\'s seat');
  // A promotion moves only the two who change places.
  const promoted = seatHall(names(100), new Set([...leaders, 'agent088']), seats);
  assert.equal(seatAt(size, promoted.get('agent088')).table, 0);
  assert.equal([...seats.keys()].filter(k => promoted.get(k) !== seats.get(k)).length, 2);
});

test('the Conductor can walk from the door to every table along the aisles', () => {
  for (const n of [6, ...BIG]) {
    const size = hallSize(n), H = size.half, step = 0.25, cells = Math.ceil((H * 2) / step) + 1;
    const free = (x, z) => hallStep(x, z, H) === 'walk' && tableAway(size, x, z) >= size.chair + 0.4;
    const index = (x, z) => Math.round((z + H) / step) * cells + Math.round((x + H) / step);
    const start = [0, H - 1.6];
    assert.ok(free(...start), `${n}: the door is clear`);
    const seen = new Uint8Array(cells * cells), todo = [start], reached = new Set();
    seen[index(...start)] = 1;
    while (todo.length) {
      const [x, z] = todo.pop();
      size.tables.forEach((t, i) => { if (Math.hypot(x - t.x, z - t.z) < size.chair + 1.6) reached.add(i); });
      for (const [dx, dz] of [[step, 0], [-step, 0], [0, step], [0, -step]]) {
        const nx = x + dx, nz = z + dz, k = index(nx, nz);
        if (Math.abs(nx) > H || Math.abs(nz) > H || seen[k] || !free(nx, nz)) continue;
        seen[k] = 1;
        todo.push([nx, nz]);
      }
    }
    assert.equal(reached.size, size.tables.length, `${n}: every table is in reach`);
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
    const size = hallSize(seats), { position } = hall('tower', {}, seats).fixed, table = size.table * TILE;
    // Above the table's top and short of the chairs there is only what is set out on it.
    let count = 0;
    for (let p = 0; p < position.length; p += 3) {
      const out = tableAway(size, position[p] / TILE, position[p + 2] / TILE) * TILE, y = position[p + 1];
      if (y < 13.2 || y > 22 || out > table + 8) continue;
      assert.ok(out <= table - 1, `${seats} seats: ${out} of ${table}`);
      count++;
    }
    assert.ok(count > seats * 8);
  }
});

/** The vertices of wall `w` as [along the wall, up, out from its face], in art units. */
const onWall = (h, w, seats) => {
  const { position } = h.walls[w].geo, half = hallSize(seats).half * TILE, out = [];
  for (let i = 0; i < position.length; i += 3) {
    const [x, y, z] = position.slice(i, i + 3);
    out.push(w === 0 ? [x, y, z + half] : [-z, y, x + half]);
  }
  return out;
};

test('the screen holds only the topics: no mark, rule or padlock stands out from it', () => {
  for (const [type, seats] of [['apartments', 4], ['tower', 23]]) {
    const extra = onWall(hall(type, { private: true }, seats), 0, seats).filter(([x, y, out]) => Math.abs(x) <= 50 && y > 18 && y < 58 && out > 2.7);
    assert.deepEqual(extra, [], type);
  }
});

test('a home hall has no cupboard hung over its counter', () => {
  const seats = 4, far = hallSize(seats).half * TILE - 104, h = hall('apartments', {}, seats);
  for (const [w, at] of [[0, -72 - far], [1, 0]]) {
    assert.ok(onWall(h, w, seats).some(([x, y, out]) => Math.abs(x - at) <= 20.5 && y === 16 && out > 1), 'the counter stands there');
    assert.deepEqual(onWall(h, w, seats).filter(([x, y]) => Math.abs(x - at) <= 20 && y > 25 && y < 55), [], `wall ${w}`);
  }
});

test('a paused room boards its windows, and a private one looks like any other inside', () => {
  const glowing = h => parts(h).reduce((n, geo) => n + geo.meta.filter((v, i) => i % 4 === 0 && v === KIND.light).length, 0);
  const plain = hall('library'), paused = hall('library', { paused: true }), locked = hall('library', { private: true });
  assert.ok(glowing(paused) < glowing(plain), 'no light through boards');
  assert.deepEqual(parts(locked).map(g => g.position), parts(plain).map(g => g.position), 'no padlock');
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

// The view's own seating of a hall (view.js imports three.js, so its methods are lifted out of
// its source).
const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => viewSource.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function('lower', 'leaderKeys', 'leadKeys', 'chiefKeys', 'adminKeys', 'LEADER', 'CHIEF', 'BADGE', 'RAISED', 'hallFor', 'hallSize', 'seatAt', 'seatHall', 'typeFor', 'avatarFor',
  `return class { ${['placeAgents', 'seated', 'seating', 'buildHall', 'raiseMegaphones'].map(method).join(' ')} };`)(
  lower, leaderKeys, leadKeys, chiefKeys, adminKeys, LEADER, CHIEF, BADGE, RAISED, hallFor, hallSize, seatAt, seatHall, typeFor, avatarFor);

function hallView(world, room) {
  const scene = { halls: 0, setMode() {}, setHall() { this.halls++; }, setSprites(list) { this.list = list; } };
  const view = Object.assign(new View(), {
    world, mode: 'hall', hall: room, scene, spots: new Map(), inside: new Map(), stats: {}, dom: { counts: {} }, bubbles: { speaking: () => false },
    op: { x: 0, z: 5 }, opHeading: 0, armFlag: () => 0, fillFollowList() {}, showCardStatus() {},
    spriteFor: (agent, x, z, heading, extra = 0) => ({ key: agent.key, x, z, heading, flags: extra }),
  });
  view.placeAgents();
  return view;
}

test('the view seats a hall as seatHall says: Chiefs, Leads and Admins at the head table with their flags, and lays it again only when they change', () => {
  const world = createWorld(), members = ['Operator', ...names(57)];
  // agent040 and agent013 are admins, agent021 a lead, agent007 lead+admin, agent033 chief, agent034 chief+admin.
  const leads = new Set(['agent021', 'agent007']);
  const chiefs = new Set(['agent033', 'agent034']);
  reduce(world, { type: 'snapshot', data: {
    operator: 'Operator', agents: members.map(agent => ({
      agent, listening: true,
      role: chiefs.has(agent) ? 'chief_of_staff' : leads.has(agent) || agent === 'Operator' ? 'lead' : 'member',
      lead: leads.has(agent) || agent === 'Operator',
    })),
    rooms: [{ room: 'big', lot: 0, members, admins: ['Operator', 'agent040', 'agent013', 'agent007', 'agent034'] }],
  } }, 0);
  const view = hallView(world, 'big'), size = hallSize(57);
  assert.equal(view.scene.halls, 1);
  const at = new Map(view.scene.list.filter(sp => sp.flags & 8).map(sp => [sp.key, sp]));
  const conductor = view.scene.list.find(sp => sp.key === 'operator');
  assert.equal(conductor.flags & (8 | LEADER | CHIEF | BADGE), 0, 'the Conductor stands, and wears no hat, headset nor badge');
  assert.equal(at.size, 57);
  for (const [key, sp] of at) {
    const seat = seatAt(size, view.hallPlan.seats.get(key));
    assert.deepEqual([sp.x, sp.z, sp.heading], [seat.x, seat.z, seat.heading], key);
    assert.equal((sp.flags & BADGE) !== 0, ['agent040', 'agent013', 'agent007', 'agent034'].includes(key), `${key}: badge`);
    assert.equal((sp.flags & LEADER) !== 0, leads.has(key), `${key}: hat`);
    assert.equal((sp.flags & CHIEF) !== 0, chiefs.has(key), `${key}: chief`);
    assert.ok(!((sp.flags & LEADER) && (sp.flags & CHIEF)), `${key}: never both Leader and Chief`);
    if (sp.flags & (LEADER | CHIEF | BADGE)) assert.equal(seat.table, 0, `${key} at the head table`);
  }
  // Only a hat wearer raises a megaphone, never a Chief of Staff.
  assert.deepEqual(view.leaderSprites.map(i => view.scene.list[i].key).sort(), ['agent007', 'agent021']);
  // Placed again with nothing changed: the same hall.
  view.placeAgents();
  assert.equal(view.scene.halls, 1);
  // One joins: the hall is laid again, and nobody else moves.
  reduce(world, { type: 'join', data: { room: 'big', agent: 'newcomer' } }, 1);
  view.placeAgents();
  assert.equal(view.scene.halls, 2);
  const after = new Map(view.scene.list.filter(sp => sp.flags & 8).map(sp => [sp.key, sp]));
  for (const [key, sp] of at) assert.deepEqual([after.get(key).x, after.get(key).z], [sp.x, sp.z], key);
  assert.ok(after.has('newcomer'));
});
