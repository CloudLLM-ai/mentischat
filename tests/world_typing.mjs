// Run with node --test tests/world_typing.mjs. Working-agent typing in the dashboard's World
// halls (src/dashboard_static/world/typing.js, robots.js, halls.js): the working rule, typing
// poses vs idle, reduced motion, per-agent rhythm, Leader megaphone priority, and seat keyboards.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  SEATED_POSE, TYPING, TYPING_POSES, TYPING_WINDOW_MS,
  isTypingActive, isWorking, postTime, typingBob, typingPose, typingRate, workingInRoom,
} from '../src/dashboard_static/world/typing.js';
import { CELL, FACE, FACE_TOP, INKS, KINDS, PAD, POSES, PROP_ROWS, VIEWS, cellFor, finer, robotAtlas, rowsFor } from '../src/dashboard_static/world/robots.js';
import { LEADER, RAISED, CHIEF, BADGE } from '../src/dashboard_static/world/leaders.js';
import { createWorld, reduce } from '../src/dashboard_static/world/state.js';
import { avatarFor } from '../src/dashboard_static/world/avatar.js';
import { hallFor, hallSize, seatAngle } from '../src/dashboard_static/world/halls.js';
import { TILE, WHITE } from '../src/dashboard_static/world/geo.js';
import { SPRITE_VERTEX } from '../src/dashboard_static/world/shaders.js';

const NOW = Date.parse('2026-12-31T12:00:00.000Z');
const iso = deltaMs => new Date(NOW + deltaMs).toISOString();

function makeWorld() {
  const w = createWorld();
  reduce(w, {
    type: 'snapshot',
    data: {
      operator: 'Operator',
      agents: [
        { agent: 'Owner', listening: true, awake: true },
        { agent: 'Recent', listening: false, awake: true },
        { agent: 'Stale', listening: true, awake: true },
        { agent: 'AsleepTopic', listening: false, awake: false },
        { agent: 'AsleepPost', listening: false, awake: false },
        { agent: 'Idle', listening: true, awake: true },
        { agent: 'Operator', listening: true, awake: true, operator: true },
      ],
      rooms: [
        {
          room: 'lab',
          lot: 0,
          members: ['Owner', 'Recent', 'Stale', 'AsleepTopic', 'AsleepPost', 'Idle', 'Operator'],
          admins: ['Operator'],
          topics: [
            { id: 1, title: 'Ship typing', owner: 'owner', progress: 50, createdMs: NOW - 60_000, updatedMs: NOW - 10_000 },
            { id: 2, title: 'Nap task', owner: 'AsleepTopic', progress: 10, createdMs: NOW - 60_000, updatedMs: NOW - 10_000 },
          ],
        },
        {
          room: 'other',
          lot: 1,
          members: ['Idle', 'Operator'],
          admins: ['Operator'],
          topics: [
            { id: 3, title: 'Elsewhere', owner: 'Idle', progress: 80, createdMs: NOW - 30_000, updatedMs: NOW - 5_000 },
          ],
        },
      ],
    },
  }, NOW);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lab', from: 'Recent', id: 1, ts: iso(-90_000), body: 'working on it' } }, NOW - 90_000, true);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lab', from: 'Stale', id: 2, ts: iso(-(TYPING_WINDOW_MS + 1000)), body: 'old post' } }, NOW - TYPING_WINDOW_MS - 1000, true);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lab', from: 'AsleepPost', id: 3, ts: iso(-10_000), body: 'goodnight' } }, NOW - 10_000, true);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'other', from: 'Idle', id: 4, ts: iso(-10_000), body: 'in another room' } }, NOW - 10_000, true);
  reduce(w, { type: 'message', data: { kind: 'room', room: 'lab', from: 'Operator', id: 5, ts: iso(-5_000), body: 'carry on' } }, NOW - 5_000, true);
  return w;
}

test('working rule: active topic owner and recent poster work only when awake or listening in that room', () => {
  assert.equal(TYPING_WINDOW_MS, 180_000);
  const w = makeWorld();
  const lab = w.rooms.get('lab');

  assert.equal(isWorking(w.agents.get('owner'), lab, NOW), true, 'active topic owner is working');
  assert.equal(isWorking(w.agents.get('recent'), lab, NOW), true, 'awake recent poster (within 3 min) is working');
  assert.equal(isWorking(w.agents.get('stale'), lab, NOW), false, 'stale post (> 3 min) is not working');
  assert.equal(isWorking(w.agents.get('asleeptopic'), lab, NOW), false, 'asleep topic owner is not working');
  assert.equal(isWorking(w.agents.get('asleeppost'), lab, NOW), false, 'asleep recent poster is not working');
  assert.equal(isWorking(w.agents.get('idle'), lab, NOW), false, 'topic/post in another room does not count here');
  assert.equal(isWorking(w.agents.get('operator'), lab, NOW), false, 'operator never uses robot typing');
  assert.equal(isWorking(null, lab, NOW), false);
  assert.equal(isWorking(w.agents.get('owner'), null, NOW), false);
});

test('working rule boundary: exactly 3 minutes is still working, 1ms past is stale, and closing a topic stops it', () => {
  const w = makeWorld();
  const lab = w.rooms.get('lab');
  const recent = w.agents.get('recent');
  const postedAt = NOW - 90_000;
  assert.equal(isWorking(recent, lab, postedAt + TYPING_WINDOW_MS), true, 'at 3:00 exact');
  assert.equal(isWorking(recent, lab, postedAt + TYPING_WINDOW_MS + 1), false, 'at 3:00.001');

  // Closing the room's topic makes the topic-only owner idle immediately.
  const owner = w.agents.get('owner');
  assert.equal(isWorking(owner, lab, NOW), true);
  reduce(w, { type: 'room', data: { room: 'lab', change: 'topics', topics: [] } }, NOW + 1000);
  assert.equal(isWorking(owner, lab, NOW + 1000), false);

  // postTime parses ISO strings, numeric ms, and falls back to entry.at.
  assert.equal(postTime({ ts: iso(0) }), NOW);
  assert.equal(postTime({ ts: NOW }), NOW);
  assert.equal(postTime({ at: 42_000 }), 42_000);
  assert.ok(Number.isNaN(postTime({})));
});

test('typing flag is exact in float32 alongside every existing sprite flag', () => {
  assert.equal(TYPING, 1024);
  const allBits = [1, 2, 4, 8, 16, 32, RAISED, LEADER, BADGE, CHIEF, TYPING];
  const flag = (f, bit) => Math.floor(Math.fround(f) / bit) % 2;
  for (const combo of [0, 8 | 1, 8 | 1 | TYPING, 8 | 1 | LEADER | TYPING, 8 | 1 | LEADER | RAISED | TYPING, 8 | 1 | CHIEF | BADGE | TYPING, allBits.reduce((a, b) => a | b)]) {
    for (const bit of allBits) assert.equal(flag(combo, bit), (combo & bit) ? 1 : 0, `${combo} bit ${bit}`);
  }
});

test('frames chosen while working vs idle, under reduced motion, and when a Leader speaks', () => {
  const idleSeated = 1 | 8;
  const workingSeated = 1 | 8 | TYPING;
  const asleepTyping = 8 | 16 | TYPING;
  const leaderWorking = 1 | 8 | LEADER | TYPING;
  const leaderSpeaking = 1 | 8 | LEADER | RAISED | TYPING;
  const chiefWorking = 1 | 8 | CHIEF | BADGE | TYPING;

  // Idle seated always stays in SEATED_POSE (3).
  for (let t = 0; t < 3; t += 0.13) {
    assert.equal(typingPose(idleSeated, t, 0.25, false), SEATED_POSE);
    assert.equal(typingPose(asleepTyping, t, 0.25, false), SEATED_POSE);
    assert.equal(typingPose(leaderSpeaking, t, 0.25, false), SEATED_POSE, 'Leader megaphone pose wins while speaking');
  }

  // Working seated alternates across both typing poses (4 and 5) and bobs slightly.
  const seen = new Set();
  const bobs = new Set();
  for (let step = 0; step < 60; step++) {
    const t = step * 0.03;
    seen.add(typingPose(workingSeated, t, 0.37, false));
    bobs.add(typingBob(workingSeated, t, 0.37, false));
    assert.ok(TYPING_POSES.includes(typingPose(leaderWorking, t, 0.37, false)), 'resting Leader types');
    assert.ok(TYPING_POSES.includes(typingPose(chiefWorking, t, 0.37, false)), 'Chief of Staff types');
  }
  assert.deepEqual([...seen].sort(), TYPING_POSES, 'uses both alternating typing frames');
  assert.ok(bobs.has(0) && bobs.has(1), `slight typing body bob (${[...bobs]})`);
  assert.ok([...bobs].every(b => b >= 0 && b <= 2), 'bob stays slight');

  // Reduced motion: holds a single still typing pose with zero bob, never animates.
  for (let t = 0; t < 5; t += 0.17) {
    assert.equal(typingPose(workingSeated, t, 0.37, true), TYPING_POSES[0]);
    assert.equal(typingBob(workingSeated, t, 0.37, true), 0);
  }
  assert.equal(isTypingActive(workingSeated), true);
  assert.equal(isTypingActive(leaderSpeaking), false);
  assert.equal(isTypingActive(asleepTyping), false);
  assert.equal(isTypingActive(idleSeated), false);
});

test('rhythm differs between agents so a busy hall does not type in lockstep', () => {
  const workingSeated = 1 | 8 | TYPING;
  const names = ['Vega', 'Rigel', 'Deneb', 'Altair', 'Spica', 'Mira', 'Castor', 'Pollux', 'Rhea', 'Lyra'];
  const phases = names.map(n => (avatarFor(n, false).hash % 1000) / 1000);
  const rates = phases.map(typingRate);
  assert.ok(new Set(rates.map(r => r.toFixed(3))).size >= 8, 'distinct per-agent typing cadences');

  // Over 40 time samples, no two distinct agents share the exact same pose sequence.
  const sequences = phases.map(p => Array.from({ length: 40 }, (_, i) => typingPose(workingSeated, i * 0.05, p, false)).join(''));
  assert.equal(new Set(sequences).size, sequences.length, 'every agent has its own typing rhythm');
});

test('robots.js typing poses keep the avatar face, no legs, no ground shadow, and differ from idle and each other', () => {
  assert.equal(POSES, 6);
  const shadowInk = INKS.indexOf('S') + 1;
  for (const view of VIEWS) {
    for (let kind = 0; kind < KINDS; kind++) {
      const idle = cellFor(view, SEATED_POSE, kind);
      const a = cellFor(view, TYPING_POSES[0], kind);
      const b = cellFor(view, TYPING_POSES[1], kind);
      assert.notDeepEqual(a, idle, `${view} kind ${kind}: typing A differs from idle`);
      assert.notDeepEqual(b, idle, `${view} kind ${kind}: typing B differs from idle`);
      assert.notDeepEqual(a, b, `${view} kind ${kind}: typing A differs from typing B`);
      assert.equal(rowsFor(view, TYPING_POSES[0], kind).length, rowsFor(view, SEATED_POSE, kind).length, 'no legs');
      assert.equal(rowsFor(view, TYPING_POSES[1], kind).length, rowsFor(view, SEATED_POSE, kind).length, 'no legs');
      for (const cell of [a, b]) {
        for (let i = 0; i < cell.length; i += 4) assert.notEqual(cell[i], shadowInk, 'no ground shadow while seated');
      }
    }
  }
  // Avatar face screen pixels are identical between seated idle and typing poses.
  for (const view of ['front', 'side']) {
    const screen = FACE[view];
    for (let kind = 0; kind < KINDS; kind++) {
      const idle = cellFor(view, SEATED_POSE, kind);
      const top = CELL.h - PAD - finer(rowsFor(view, SEATED_POSE, kind)).length;
      for (const pose of TYPING_POSES) {
        const cell = cellFor(view, pose, kind);
        for (let y = 0; y < 12; y++) {
          for (let x = 0; x < screen.width; x++) {
            const at = ((top + FACE_TOP + y) * CELL.w + PAD + screen.left + x) * 4;
            assert.deepEqual([cell[at], cell[at + 3]], [idle[at], idle[at + 3]], `${view} pose ${pose} kind ${kind} face ${x},${y}`);
          }
        }
      }
    }
  }
  // Atlas packs all 6 poses within GPU texture limits.
  const atlas = robotAtlas();
  assert.ok(atlas.width <= 4096 && atlas.height <= 4096, `atlas ${atlas.width}x${atlas.height}`);
  assert.equal(PROP_ROWS.length, 4);
});

test('halls.js draws a distinct keyboard with bright keycaps in front of every seat', () => {
  const seats = 6;
  const { fixed } = hallFor('tower', Array.from({ length: seats }, (_, i) => 0x204060 + i), {});
  const table = hallSize(seats).table * TILE;
  const keyRgb = [(WHITE >> 16) / 255, ((WHITE >> 8) & 255) / 255, (WHITE & 255) / 255];
  for (let i = 0; i < seats; i++) {
    const a = seatAngle(i, seats);
    let keyVerts = 0;
    for (let p = 0; p < fixed.position.length; p += 3) {
      const x = fixed.position[p], y = fixed.position[p + 1], z = fixed.position[p + 2];
      if (y < 13.9 || y > 14.7) continue;
      const along = x * Math.cos(a) + z * Math.sin(a);
      const aside = z * Math.cos(a) - x * Math.sin(a);
      if (along > table - 12 && along < table - 1 && Math.abs(aside) < 5.1) {
        if (keyRgb.every((v, k) => Math.abs(fixed.color[p + k] - v) < 1e-6)) keyVerts++;
      }
    }
    assert.ok(keyVerts >= 16, `seat ${i} has bright keycap geometry (${keyVerts} verts)`);
  }
});

test('working check scales cleanly to 60 seated agents with a full 300-message room log', () => {
  const w = createWorld();
  const count = 60;
  const agents = Array.from({ length: count }, (_, i) => ({
    agent: `bot${String(i).padStart(2, '0')}`,
    listening: i < 50,
    awake: i < 55,
  }));
  const topics = Array.from({ length: 8 }, (_, i) => ({
    id: i + 1,
    title: `Task ${i}`,
    owner: `bot${String(i).padStart(2, '0')}`,
    progress: i * 10,
    createdMs: NOW - 30_000,
    updatedMs: NOW - 5_000,
  }));
  reduce(w, {
    type: 'snapshot',
    data: {
      operator: 'Operator',
      agents: [...agents, { agent: 'Operator', listening: true, operator: true }],
      rooms: [{ room: 'busy', lot: 0, members: [...agents.map(a => a.agent), 'Operator'], admins: ['Operator'], topics }],
    },
  }, NOW);
  // 280 stale messages + 20 recent messages (bots 10..29).
  for (let i = 0; i < 280; i++) {
    reduce(w, {
      type: 'message',
      data: { kind: 'room', room: 'busy', from: `bot${String(i % count).padStart(2, '0')}`, id: i + 1, ts: iso(-(TYPING_WINDOW_MS + 60_000)), body: 'earlier' },
    }, NOW - TYPING_WINDOW_MS - 60_000, true);
  }
  for (let i = 0; i < 20; i++) {
    reduce(w, {
      type: 'message',
      data: { kind: 'room', room: 'busy', from: `bot${String(10 + i).padStart(2, '0')}`, id: 281 + i, ts: iso(-15_000), body: 'active' },
    }, NOW - 15_000, true);
  }
  const room = w.rooms.get('busy');
  const t0 = performance.now();
  let working = 0;
  for (let pass = 0; pass < 10; pass++) {
    working = 0;
    for (let i = 0; i < count; i++) {
      const a = w.agents.get(`bot${String(i).padStart(2, '0')}`);
      if (isWorking(a, room, NOW)) working++;
    }
  }
  const elapsedMs = performance.now() - t0;
  // 8 topic owners (0..7) + 20 recent posters (10..29), all awake.
  assert.equal(working, 28);
  assert.ok(elapsedMs < 200, `10 passes over 60 agents x 300 logs took ${elapsedMs.toFixed(2)}ms`);
});

const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const method = name => viewSource.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const SyncView = new Function('TYPING', 'workingInRoom', `return class { ${method('syncTyping')} };`)(TYPING, workingInRoom);

test('view.js syncTyping sets and clears TYPING only on seated working agents and only commits when flags change', () => {
  const w = makeWorld();
  const sent = [];
  const scene = { setSpriteFlags(i, flags) { sent.push([i, flags]); }, commitSprites() { sent.push('commit'); } };
  const spriteAt = [
    { key: 'owner', flags: 1 | 8 },
    { key: 'recent', flags: 1 | 8 },
    { key: 'stale', flags: 1 | 8 },
    { key: 'asleeptopic', flags: 8 | 16 },
    { key: 'idle', flags: 1 | 8 },
    { key: 'operator', flags: 1 | 2 },
  ];
  const view = Object.assign(new SyncView(), { mode: 'hall', hall: 'lab', world: w, scene, spriteAt });
  view.syncTyping(NOW);
  assert.deepEqual(spriteAt.map(sp => (sp.flags & TYPING) !== 0), [true, true, false, false, false, false]);
  assert.deepEqual(sent, [[0, 1 | 8 | TYPING], [1, 1 | 8 | TYPING], 'commit']);

  // Calling again with no change commits nothing.
  sent.length = 0;
  view.syncTyping(NOW + 1000);
  assert.deepEqual(sent, []);

  // Once the recent post ages past 3 minutes, only the topic owner stays typing.
  view.syncTyping(NOW + TYPING_WINDOW_MS);
  assert.deepEqual(spriteAt.map(sp => (sp.flags & TYPING) !== 0), [true, false, false, false, false, false]);
  assert.deepEqual(sent, [[1, 1 | 8], 'commit']);

  // Outside a hall (island mode), nobody types.
  sent.length = 0;
  view.mode = 'island';
  view.syncTyping(NOW);
  assert.deepEqual(spriteAt.map(sp => (sp.flags & TYPING) !== 0), [false, false, false, false, false, false]);
  assert.deepEqual(sent, [[0, 1 | 8], 'commit']);
});

test('SPRITE_VERTEX selects typing poses, per-agent cadence, reduced-motion still pose, and Leader megaphone override', () => {
  assert.ok(SPRITE_VERTEX.includes(`typing = flag(flags, ${TYPING}.0)`));
  assert.ok(SPRITE_VERTEX.includes('seated * listening * (1.0 - slumped) * typing * (1.0 - leader * raised)'));
  assert.ok(SPRITE_VERTEX.includes(`view * ${POSES}.0 + pose`));
  assert.ok(SPRITE_VERTEX.includes(`uReduced > 0.5 ? ${TYPING_POSES[0]}.0`));
});

test('M3: state.js caches fromKey/tsMs on room.log entries and isWorking/syncTyping scan only the recent tail without reparsing', async () => {
  const { workingInRoom } = await import('../src/dashboard_static/world/typing.js');
  assert.equal(typeof workingInRoom, 'function', 'exports workingInRoom for single-pass room tick');

  const w = createWorld();
  const count = 60;
  const agents = Array.from({ length: count }, (_, i) => ({
    agent: `Bot${String(i).padStart(2, '0')}`,
    listening: true,
    awake: true,
  }));
  reduce(w, {
    type: 'snapshot',
    data: {
      operator: 'Operator',
      agents: [...agents, { agent: 'Operator', listening: true, operator: true }],
      rooms: [{ room: 'busy', lot: 0, members: [...agents.map(a => a.agent), 'Operator'], admins: ['Operator'], topics: [] }],
    },
  }, NOW);
  for (let i = 0; i < 290; i++) {
    reduce(w, {
      type: 'message',
      data: { kind: 'room', room: 'busy', from: `Bot${String(i % count).padStart(2, '0')}`, id: i + 1, ts: iso(-(TYPING_WINDOW_MS + 60_000) + i * 10), body: 'old' },
    }, NOW - TYPING_WINDOW_MS - 60_000 + i * 10, true);
  }
  for (let i = 0; i < 10; i++) {
    reduce(w, {
      type: 'message',
      data: { kind: 'room', room: 'busy', from: `Bot${String(i).padStart(2, '0')}`, id: 291 + i, ts: iso(-20_000 + i * 1000), body: 'fresh' },
    }, NOW - 20_000 + i * 1000, true);
  }

  const room = w.rooms.get('busy');
  assert.equal(room.logMonotonic, true);
  assert.equal(room.log[0].fromKey, 'bot00');
  assert.equal(room.log[0].tsMs, NOW - TYPING_WINDOW_MS - 60_000);

  // Guard Date.parse to ensure zero reparsing on cached entries, and count log reads via Proxy.
  const origParse = Date.parse;
  let parseCalls = 0;
  Date.parse = (...args) => { parseCalls++; return origParse(...args); };
  let reads = 0;
  const rawLog = room.log;
  room.log = new Proxy(rawLog, {
    get(target, prop, receiver) {
      if (typeof prop === 'string' && /^\d+$/.test(prop)) reads++;
      return Reflect.get(target, prop, receiver);
    },
  });
  try {
    // isWorking breaks immediately on the first stale entry (reads only the 10 recent + 1 stale boundary).
    assert.equal(isWorking(w.agents.get('bot59'), room, NOW), false);
    assert.equal(parseCalls, 0, 'isWorking does not reparse cached timestamps');
    assert.ok(reads <= 12, `isWorking stopped at the 3-minute boundary (${reads} reads)`);

    // syncTyping scans the room log once per tick across all 60 seated agents.
    reads = 0;
    const Sync = new Function('TYPING', 'workingInRoom', `return class { ${method('syncTyping')} };`)(TYPING, workingInRoom);
    const spriteAt = agents.map((_, i) => ({ key: `bot${String(i).padStart(2, '0')}`, flags: 1 | 8 }));
    const scene = { setSpriteFlags() {}, commitSprites() {} };
    const view = Object.assign(new Sync(), { mode: 'hall', hall: 'busy', world: w, scene, spriteAt });
    view.syncTyping(NOW);
    assert.equal(parseCalls, 0, 'syncTyping does not reparse cached timestamps');
    assert.ok(reads <= 12, `syncTyping scanned the recent tail once for 60 agents (${reads} reads)`);
    assert.equal(spriteAt.filter(sp => (sp.flags & TYPING) !== 0).length, 10);
  } finally {
    Date.parse = origParse;
    room.log = rawLog;
  }

  // Non-monotonic logs (e.g. clock step or synthetic fixture) still find recent posts behind older ones.
  const skew = makeWorld();
  const lab = skew.rooms.get('lab');
  assert.equal(lab.logMonotonic, false);
  const found = workingInRoom(lab, NOW);
  assert.equal(found.has('recent'), true);
  assert.equal(found.has('owner'), true);
  assert.equal(found.has('stale'), false);
});
