// Run with node --test tests/world_footsteps.mjs.
// Pure surface detection, step cadence, per-surface acoustic profile, and bounded randomization
// tests for the Conductor's footsteps (no WebAudio needed), plus WorldFootsteps lifecycle tests
// against a mock AudioContext and static/runtime wiring checks for view.js, hud.js, and world.rs.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { KIND, TILE } from '../src/dashboard_static/world/geo.js';
import { planIsland, coastAt, OPERATOR_START, FOOTER, SQUARE } from '../src/dashboard_static/world/layout.js';
import {
  WALK_SPEED, STEP_INTERVAL_S, MIN_WALK_SPEED, MIN_STEP_INTERVAL_S, MAX_STEP_INTERVAL_S,
  MASTER_GAIN, PAN_OFFSET, JITTER_BOUNDS, FOUNTAIN_WATER, BEACH_WIDTH,
  SURFACES, SURFACE_PROFILES,
  surfaceFromKind, surfaceAt, stepInterval, createCadence, advanceCadence, stepParams,
  WorldFootsteps,
} from '../src/dashboard_static/world/footsteps.js';

function makeSeededRng(seed = 0x12345678) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function makeParam(initial = 0) {
  const calls = [];
  return {
    value: initial,
    calls,
    setValueAtTime(v, t) { calls.push(['set', v, t]); this.value = v; },
    linearRampToValueAtTime(v, t) { calls.push(['lin', v, t]); this.value = v; },
    exponentialRampToValueAtTime(v, t) { calls.push(['exp', v, t]); this.value = v; },
    cancelScheduledValues(t) { calls.push(['cancel', t]); },
  };
}

function makeMockAudioContext() {
  const state = {
    currentTime: 2.0,
    sampleRate: 44100,
    destination: { kind: 'destination' },
    resumed: 0,
    suspended: 0,
    closed: 0,
    gains: [],
    panners: [],
    filters: [],
    oscillators: [],
    bufferSources: [],
    buffersCreated: 0,
  };
  const connectible = node => ({
    ...node,
    connectedTo: [],
    disconnected: false,
    connect(target) { this.connectedTo.push(target); return target; },
    disconnect() { this.disconnected = true; },
  });
  return {
    get currentTime() { return state.currentTime; },
    set currentTime(v) { state.currentTime = v; },
    get sampleRate() { return state.sampleRate; },
    destination: state.destination,
    _state: state,
    resume() { state.resumed += 1; return Promise.resolve(); },
    suspend() { state.suspended += 1; return Promise.resolve(); },
    close() { state.closed += 1; return Promise.resolve(); },
    createGain() {
      const g = connectible({ kind: 'gain', gain: makeParam(1) });
      state.gains.push(g);
      return g;
    },
    createStereoPanner() {
      const p = connectible({ kind: 'panner', pan: makeParam(0) });
      state.panners.push(p);
      return p;
    },
    createBiquadFilter() {
      const f = connectible({ kind: 'filter', type: 'lowpass', frequency: makeParam(350), Q: makeParam(1) });
      state.filters.push(f);
      return f;
    },
    createBuffer(channels, length, rate) {
      state.buffersCreated += 1;
      const buf = new Float32Array(length);
      return { channels, length, sampleRate: rate, getChannelData: () => buf };
    },
    createOscillator() {
      const osc = connectible({
        kind: 'osc',
        type: 'sine',
        frequency: makeParam(440),
        startedAt: null,
        stoppedAt: null,
        onended: null,
        start(t) { this.startedAt = t; },
        stop(t) { this.stoppedAt = t ?? state.currentTime; },
      });
      state.oscillators.push(osc);
      return osc;
    },
    createBufferSource() {
      const src = connectible({
        kind: 'bufsrc',
        buffer: null,
        startedAt: null,
        offset: null,
        duration: null,
        stoppedAt: null,
        onended: null,
        start(t, off, dur) { this.startedAt = t; this.offset = off; this.duration = dur; },
        stop(t) { this.stoppedAt = t ?? state.currentTime; },
      });
      state.bufferSources.push(src);
      return src;
    },
  };
}

test('surfaceFromKind maps every geo.js KIND and string surface alias cleanly', () => {
  assert.equal(surfaceFromKind(KIND.grass), 'grass');
  assert.equal(surfaceFromKind(KIND.sand), 'sand');
  assert.equal(surfaceFromKind(KIND.boards), 'boards');
  assert.equal(surfaceFromKind(KIND.water), 'water');
  assert.equal(surfaceFromKind(KIND.sea), 'water');
  assert.equal(surfaceFromKind(KIND.plain), 'stone');
  assert.equal(surfaceFromKind(KIND.roof), 'stone');
  assert.equal(surfaceFromKind(KIND.brick + KIND.plain), 'stone');
  assert.equal(surfaceFromKind(KIND.light), 'default');
  assert.equal(surfaceFromKind(null), 'default');
  assert.equal(surfaceFromKind(undefined), 'default');

  assert.equal(surfaceFromKind('grass'), 'grass');
  assert.equal(surfaceFromKind('sand'), 'sand');
  assert.equal(surfaceFromKind('path'), 'stone');
  assert.equal(surfaceFromKind('plaza'), 'stone');
  assert.equal(surfaceFromKind('dock'), 'boards');
  assert.equal(surfaceFromKind('hall'), 'boards');
  assert.equal(surfaceFromKind('shallow'), 'water');
  assert.equal(surfaceFromKind('mystery'), 'default');
});

test('surfaceAt detects every surface kind on fixture island layouts and the hall floor', () => {
  // 1. Hall floor returns wooden boards by default, and honours explicit floor override.
  assert.equal(surfaceAt({ mode: 'hall', hall: 'general' }, 0, 0), 'boards');
  assert.equal(surfaceAt({ mode: 'hall', hall: 'ops' }, 3.2, -2.5), 'boards');
  assert.equal(surfaceAt({ hall: true }, 0, 0), 'boards');
  assert.equal(surfaceAt({ mode: 'hall', floor: 'flagstones' }, 0, 0), 'stone');

  // 2. Stage-0 island layout from planIsland (paths, plaza, fountain, building footers, grass, beach, shore).
  const rooms = [
    { name: 'general', lot: 0 },
    { name: 'release', lot: 1 },
    { name: 'ops', lot: 2 },
  ];
  const plan = planIsland(rooms);
  const coastEast = coastAt(0, plan.radius);
  const fixture = {
    mode: 'island',
    ...plan,
    ponds: [[0, -8, 1.1]],
    docks: [{ x0: coastEast - 0.5, z0: -1, x1: coastEast + 3, z1: 1 }],
  };

  // Central fountain water & pond water
  assert.equal(surfaceAt(fixture, 0, 0), 'water');
  assert.equal(surfaceAt(fixture, FOUNTAIN_WATER * 0.5, 0), 'water');
  assert.equal(surfaceAt(fixture, 0, -8), 'water');

  // Plaza around fountain (including OPERATOR_START)
  assert.equal(surfaceAt(fixture, OPERATOR_START.x, OPERATOR_START.z), 'stone');
  assert.equal(surfaceAt(fixture, SQUARE / TILE - 0.2, 0), 'stone');

  // Stone path midpoint from planIsland
  const firstWay = plan.ways[0];
  const midX = (firstWay.a[0] + firstWay.b[0]) / 2 / TILE;
  const midZ = (firstWay.a[1] + firstWay.b[1]) / 2 / TILE;
  assert.equal(surfaceAt(fixture, midX, midZ), 'stone');

  // Building footer
  const plot = plan.plots.get('general');
  assert.equal(surfaceAt(fixture, plot.x + (FOOTER / TILE) * 0.8, plot.z), 'stone');

  // Open grass on the island (south-west open field, clear of paths/plots/pond)
  const grassAngle = Math.PI * 0.75;
  const grassR = coastAt(grassAngle, plan.radius) * 0.65;
  const gx = Math.cos(grassAngle) * grassR;
  const gz = Math.sin(grassAngle) * grassR;
  // Verify on a clean grass-only island fixture as well
  assert.equal(surfaceAt({ mode: 'island', radius: 14, stage: 0, ways: [], plots: [] }, 6, 6), 'grass');
  assert.equal(surfaceAt({ mode: 'island', radius: plan.radius, stage: 0, ways: [], plots: [] }, gx, gz), 'grass');

  // Sand beach just outside coastAt (at north-east angle away from the east dock)
  const sandAngle = Math.PI / 2;
  const coastSouth = coastAt(sandAngle, plan.radius);
  assert.equal(surfaceAt(fixture, 0, coastSouth + BEACH_WIDTH * 0.5), 'sand');

  // Shallow water past the beach
  assert.equal(surfaceAt(fixture, 0, coastSouth + BEACH_WIDTH + 0.8), 'water');

  // Wooden dock extending over sand and shallow water takes priority over sand/water
  assert.equal(surfaceAt(fixture, coastEast + 0.4, 0), 'boards');
  assert.equal(surfaceAt(fixture, coastEast + 2.2, 0), 'boards');

  // Stage-2 road island with square plaza and kerb pavements
  const bigPlan = planIsland(Array.from({ length: 16 }, (_, i) => ({ name: `room-${i}`, lot: i })));
  assert.ok(bigPlan.stage >= 2);
  assert.equal(surfaceAt(bigPlan, SQUARE / TILE - 0.1, SQUARE / TILE - 0.1), 'stone');
  const roadWay = bigPlan.ways[0];
  assert.equal(surfaceAt(bigPlan, (roadWay.a[0] + roadWay.b[0]) / 2 / TILE, (roadWay.a[1] + roadWay.b[1]) / 2 / TILE), 'stone');

  // Explicit zones using geo.js KIND constants
  const zoned = {
    zones: [
      { kind: KIND.grass, x0: 0, z0: 0, x1: 2, z1: 2 },
      { kind: KIND.sand, x0: 3, z0: 0, x1: 5, z1: 2 },
      { kind: KIND.plain, x0: 6, z0: 0, x1: 8, z1: 2 },
      { kind: KIND.boards, x0: 9, z0: 0, x1: 11, z1: 2 },
      { kind: KIND.water, x0: 12, z0: 0, x1: 14, z1: 2 },
    ],
  };
  assert.equal(surfaceAt(zoned, 1, 1), 'grass');
  assert.equal(surfaceAt(zoned, 4, 1), 'sand');
  assert.equal(surfaceAt(zoned, 7, 1), 'stone');
  assert.equal(surfaceAt(zoned, 10, 1), 'boards');
  assert.equal(surfaceAt(zoned, 13, 1), 'water');
  assert.equal(surfaceAt(zoned, 20, 20), 'default');

  // Null / empty / invalid inputs fall back to default
  assert.equal(surfaceAt(null, 0, 0), 'default');
  assert.equal(surfaceAt({}, 0, 0), 'default');
  assert.equal(surfaceAt(fixture, Number.NaN, 0), 'default');
});

test('step cadence scales with walking speed, stops when still, and prevents turn/lag spam', () => {
  // Pure interval calculation
  assert.equal(stepInterval(0), Infinity);
  assert.equal(stepInterval(MIN_WALK_SPEED * 0.5), Infinity);
  assert.equal(stepInterval(-3), Infinity);
  assert.equal(stepInterval(Number.NaN), Infinity);
  assert.ok(Math.abs(stepInterval(WALK_SPEED) - STEP_INTERVAL_S) < 1e-9);
  assert.ok(Math.abs(stepInterval(WALK_SPEED / 2) - STEP_INTERVAL_S * 2) < 1e-9);
  assert.ok(Math.abs(stepInterval(WALK_SPEED * 2) - STEP_INTERVAL_S / 2) < 1e-9);
  assert.equal(stepInterval(WALK_SPEED * 50), MIN_STEP_INTERVAL_S);
  assert.equal(stepInterval(MIN_WALK_SPEED), MAX_STEP_INTERVAL_S);

  // Standing still or turning on the spot (speed = 0): zero steps ever
  const still = createCadence();
  let stillSteps = 0;
  for (let i = 0; i < 300; i++) {
    if (advanceCadence(still, 1 / 60, 0)) stillSteps += 1;
  }
  assert.equal(stillSteps, 0);

  // Walking at WALK_SPEED: step about every 0.4 s, alternating left/right feet
  const walk = createCadence();
  const times = [];
  const feet = [];
  const dt = 0.01;
  for (let i = 1; i <= 400; i++) {
    if (advanceCadence(walk, dt, WALK_SPEED)) {
      times.push(i * dt);
      feet.push(walk.foot);
    }
  }
  assert.ok(times.length >= 9 && times.length <= 11, `expected ~10 steps in 4s, got ${times.length}`);
  for (let i = 1; i < times.length; i++) {
    const gap = times[i] - times[i - 1];
    assert.ok(Math.abs(gap - STEP_INTERVAL_S) < 0.025, `step gap ${gap} should be ~${STEP_INTERVAL_S}s`);
    assert.equal(feet[i], -feet[i - 1], 'feet alternate left and right');
  }

  // Slower walk (half speed) produces about half as many steps
  const slow = createCadence();
  let slowSteps = 0;
  for (let i = 0; i < 400; i++) {
    if (advanceCadence(slow, dt, WALK_SPEED / 2)) slowSteps += 1;
  }
  assert.ok(slowSteps >= 4 && slowSteps <= 6, `expected ~5 slow steps in 4s, got ${slowSteps}`);
  assert.ok(slowSteps < times.length);

  // Lag spike emits at most one step, and rapid stop/start tapping cannot spam faster than cooldown
  const spike = createCadence();
  assert.equal(advanceCadence(spike, 5.0, WALK_SPEED), true);
  assert.equal(advanceCadence(spike, 0.01, 0), false);
  assert.equal(advanceCadence(spike, 0.01, WALK_SPEED), false, 'cooldown prevents immediate re-trigger spam');
});

test('per-surface sound profiles are distinct, quiet under Blips, and reflect each texture', () => {
  assert.ok(MASTER_GAIN > 0 && MASTER_GAIN < 0.05, 'master gain stays under Blips 0.05 peak');

  const signatures = new Set();
  for (const name of SURFACES) {
    const p = SURFACE_PROFILES[name];
    assert.ok(p, `profile exists for ${name}`);
    assert.ok(p.gain > 0 && p.gain <= 1);
    assert.ok(p.noiseFreq > 0 && p.noiseDur > 0 && p.noiseGain > 0);
    assert.ok(p.thumpStartHz > 0 && p.thumpEndHz > 0 && p.thumpDur > 0 && p.thumpGain > 0);
    // Even with maximum positive jitter, effective peak stays strictly below Blips (0.05)
    const maxPeak = MASTER_GAIN * p.gain * (1 + JITTER_BOUNDS.gain) * Math.max(p.noiseGain, p.thumpGain, p.tailGain);
    assert.ok(maxPeak < 0.05, `${name} maxPeak ${maxPeak} must stay under Blips 0.05`);

    const sig = [
      p.noiseFilter, p.noiseFreq, p.noiseQ, p.noiseDur,
      p.thumpWave, p.thumpStartHz, p.thumpEndHz, p.tailGain,
    ].join('|');
    assert.ok(!signatures.has(sig), `duplicate sound signature for ${name}`);
    signatures.add(sig);
  }
  assert.equal(signatures.size, SURFACES.length);

  // Texture characteristics
  assert.equal(SURFACE_PROFILES.grass.noiseFilter, 'lowpass');
  assert.ok(SURFACE_PROFILES.grass.noiseFreq < SURFACE_PROFILES.stone.noiseFreq, 'grass is more muffled than stone');
  assert.equal(SURFACE_PROFILES.stone.noiseFilter, 'highpass');
  assert.ok(SURFACE_PROFILES.stone.noiseDur < SURFACE_PROFILES.sand.noiseDur, 'stone click is crisper than sand crunch');
  assert.ok(SURFACE_PROFILES.sand.tailGain > 0, 'sand has granular crunch tail');
  assert.ok(SURFACE_PROFILES.boards.thumpGain > SURFACE_PROFILES.grass.thumpGain, 'boards have stronger hollow knock');
  assert.ok(SURFACE_PROFILES.boards.noiseQ > 2, 'boards have woody resonance');
  assert.ok(SURFACE_PROFILES.water.noiseDur > SURFACE_PROFILES.stone.noiseDur * 3, 'water splash lasts longer than stone click');
  assert.ok(SURFACE_PROFILES.water.thumpEndHz > SURFACE_PROFILES.water.thumpStartHz, 'water has rising bubble plop');
  assert.ok(SURFACE_PROFILES.water.tailGain > 0, 'water has droplet spray tail');
});

test('per-step randomization stays strictly within bounds and varies consecutive steps', () => {
  const rng = makeSeededRng(0xc0ffee42);
  const checkBounds = (actual, base, bound, label) => {
    const lo = base * (1 - bound) - 1e-9;
    const hi = base * (1 + bound) + 1e-9;
    assert.ok(actual >= lo && actual <= hi, `${label}: ${actual} outside [${lo}, ${hi}]`);
  };

  for (const name of SURFACES) {
    const base = SURFACE_PROFILES[name];
    const seenFreqs = new Set();
    const seenGains = new Set();

    // Test both extreme RNG outputs and 100 seeded samples
    const probes = [
      stepParams(name, -1, () => 0),
      stepParams(name, 1, () => 1),
      stepParams(name, -1, () => Number.NaN),
    ];
    for (let i = 0; i < 100; i++) {
      probes.push(stepParams(name, i % 2 === 0 ? -1 : 1, rng));
    }

    for (const s of probes) {
      assert.equal(s.surface, name);
      checkBounds(s.gain, base.gain, JITTER_BOUNDS.gain, `${name}.gain`);
      checkBounds(s.noiseFreq, base.noiseFreq, JITTER_BOUNDS.freq, `${name}.noiseFreq`);
      checkBounds(s.noiseDur, base.noiseDur, JITTER_BOUNDS.dur, `${name}.noiseDur`);
      checkBounds(s.thumpStartHz, base.thumpStartHz, JITTER_BOUNDS.freq, `${name}.thumpStartHz`);
      checkBounds(s.thumpEndHz, base.thumpEndHz, JITTER_BOUNDS.freq, `${name}.thumpEndHz`);
      checkBounds(s.thumpDur, base.thumpDur, JITTER_BOUNDS.dur, `${name}.thumpDur`);
      if (base.tailGain > 0) {
        checkBounds(s.tailFreq, base.tailFreq, JITTER_BOUNDS.freq, `${name}.tailFreq`);
        checkBounds(s.tailDur, base.tailDur, JITTER_BOUNDS.dur, `${name}.tailDur`);
      }
      assert.ok(s.noiseOffset >= 0 && s.noiseOffset <= 0.25);
      if (s.foot < 0) {
        assert.ok(s.pan < 0 && s.pan >= -(PAN_OFFSET + JITTER_BOUNDS.pan) - 1e-9 && s.pan <= -(PAN_OFFSET - JITTER_BOUNDS.pan) + 1e-9);
      } else {
        assert.ok(s.pan > 0 && s.pan >= (PAN_OFFSET - JITTER_BOUNDS.pan) - 1e-9 && s.pan <= (PAN_OFFSET + JITTER_BOUNDS.pan) + 1e-9);
      }
      seenFreqs.add(s.noiseFreq.toFixed(4));
      seenGains.add(s.gain.toFixed(6));
    }
    assert.ok(seenFreqs.size > 40, `expected varied frequencies on ${name}`);
    assert.ok(seenGains.size > 40, `expected varied gains on ${name}`);
  }

  // Unknown surface falls back to default
  assert.equal(stepParams('lava', -1, rng).surface, 'default');
});

test('WorldFootsteps plays only when sound is on, pans left/right, and stops on hidden/dispose', () => {
  let ctxCreated = 0;
  let mockCtx = null;
  let surfaceQueries = 0;
  const rng = makeSeededRng(0x98765432);
  const player = new WorldFootsteps({
    rng,
    audioContextFactory: () => { ctxCreated += 1; mockCtx = makeMockAudioContext(); return mockCtx; },
  });

  // 1. Off by default: walking creates no AudioContext and skips surface lookup.
  for (let i = 0; i < 60; i++) {
    assert.equal(player.update(0.05, WALK_SPEED, () => { surfaceQueries += 1; return 'grass'; }), null);
  }
  assert.equal(ctxCreated, 0);
  assert.equal(surfaceQueries, 0);

  // 2. Enable sound: walking produces footsteps with filtered noise + thump + stereo pan.
  player.setEnabled(true);
  const played = [];
  for (let i = 0; i < 30; i++) {
    mockCtx && (mockCtx.currentTime += 0.05);
    const res = player.update(0.05, WALK_SPEED, () => { surfaceQueries += 1; return i < 15 ? 'stone' : 'boards'; });
    if (res) played.push(res);
  }
  assert.equal(ctxCreated, 1);
  assert.ok(played.length >= 3, `expected >= 3 steps, got ${played.length}`);
  assert.equal(surfaceQueries, played.length);
  assert.ok(mockCtx._state.buffersCreated === 1, 'reuses one noise buffer');
  assert.ok(mockCtx._state.bufferSources.length >= played.length, 'plays filtered noise transients');
  assert.ok(mockCtx._state.oscillators.length >= played.length, 'plays low thump transients');
  assert.ok(mockCtx._state.panners.length === played.length, 'applies stereo pan per step');
  assert.equal(mockCtx._state.gains[0].gain.value, MASTER_GAIN);
  for (let i = 1; i < played.length; i++) {
    assert.equal(Math.sign(played[i].pan), -Math.sign(played[i - 1].pan), 'alternates stereo pan left/right');
  }

  // 3. Standing still produces no additional footsteps.
  const countBeforeStill = mockCtx._state.oscillators.length;
  for (let i = 0; i < 50; i++) {
    assert.equal(player.update(0.05, 0, 'grass'), null);
  }
  assert.equal(mockCtx._state.oscillators.length, countBeforeStill);

  // 4. Tab hidden stops active sources, suspends AudioContext, and blocks new steps until visible.
  const activeBeforeHide = player.activeSources.size;
  assert.ok(activeBeforeHide > 0);
  player.setHidden(true);
  assert.equal(player.activeSources.size, 0);
  assert.equal(mockCtx._state.suspended, 1);
  for (let i = 0; i < 30; i++) {
    assert.equal(player.update(0.05, WALK_SPEED, 'water'), null);
  }
  assert.equal(mockCtx._state.oscillators.length, countBeforeStill);

  // Visible again resumes and plays on water (noise + thump + droplet tail = 2 bufferSources + 1 osc)
  player.setHidden(false);
  assert.ok(mockCtx._state.resumed >= 2);
  const bufsBeforeWater = mockCtx._state.bufferSources.length;
  const waterStep = player.playStep('water', 1);
  assert.equal(waterStep.surface, 'water');
  assert.equal(mockCtx._state.bufferSources.length, bufsBeforeWater + 2, 'water splash plays main burst + droplet tail');

  // 5. Turning sound off stops active sources and silences footsteps.
  player.setEnabled(false);
  assert.equal(player.activeSources.size, 0);
  assert.equal(player.playStep('grass'), null);

  // 6. Dispose closes AudioContext and prevents any future playback.
  player.setEnabled(true);
  player.playStep('sand', -1);
  assert.ok(player.activeSources.size > 0);
  player.dispose();
  assert.equal(player.activeSources.size, 0);
  assert.equal(mockCtx._state.closed, 1);
  assert.equal(player.setEnabled(true), false);
  assert.equal(player.playStep('stone'), null);
  assert.equal(player.update(0.5, WALK_SPEED, 'stone'), null);
});

/** Lift a method body from view.js by name so we test the real hook code without three.js. */
function liftMethod(source, name) {
  const start = source.indexOf(`\n  ${name}(`);
  assert.ok(start >= 0, `could not find ${name}() in view.js`);
  const brace = source.indexOf('{', start);
  let depth = 0;
  let end = brace;
  for (; end < source.length; end++) {
    if (source[end] === '{') depth += 1;
    else if (source[end] === '}' && --depth === 0) break;
  }
  const sig = source.slice(start + 3, brace).trim();
  const params = sig.slice(sig.indexOf('(') + 1, sig.lastIndexOf(')'));
  const body = source.slice(brace + 1, end);
  return new Function(params, body);
}

test('view.js, hud.js, and world.rs wire WorldFootsteps cleanly under the sound toggle', () => {
  const view = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.match(view, /import \{ WorldFootsteps, surfaceAt \} from '\.\/footsteps\.js'/);
  assert.match(view, /this\.footsteps = new WorldFootsteps\(\)/);
  assert.match(view, /this\.footsteps\.dispose\(\)/);
  assert.match(view, /this\.footsteps\.setHidden\(document\.hidden\)/);
  assert.match(view, /this\.footsteps\.setEnabled\(on\)/);
  assert.match(view, /this\.footsteps\.update\(/);
  assert.match(view, /this\.footsteps\.reset\(\)/);

  // Exercise the real toggleSound() from view.js so sound toggle controls both Blips and WorldFootsteps.
  const toggleSound = liftMethod(view, 'toggleSound');
  let blipsOn = false;
  let mockCtx = null;
  const attrs = new Map();
  const fakeView = {
    blips: { toggle() { blipsOn = !blipsOn; return blipsOn; } },
    footsteps: new WorldFootsteps({ audioContextFactory: () => (mockCtx = makeMockAudioContext()) }),
    dom: {
      sound: {
        textContent: '♪ Off',
        setAttribute(k, v) { attrs.set(k, v); },
      },
    },
    toggleSound,
  };
  fakeView.toggleSound();
  assert.equal(fakeView.footsteps.enabled, true);
  assert.equal(fakeView.dom.sound.textContent, '♪ On');
  assert.equal(attrs.get('aria-pressed'), 'true');
  assert.ok(fakeView.footsteps.playStep('boards') !== null);
  assert.ok(mockCtx !== null);

  fakeView.toggleSound();
  assert.equal(fakeView.footsteps.enabled, false);
  assert.equal(fakeView.dom.sound.textContent, '♪ Off');
  assert.equal(attrs.get('aria-pressed'), 'false');
  assert.equal(fakeView.footsteps.playStep('boards'), null);
  fakeView.footsteps.dispose();

  const hud = readFileSync(new URL('../src/dashboard_static/world/hud.js', import.meta.url), 'utf8');
  assert.match(hud, /footsteps/i);

  const worldRs = readFileSync(new URL('../src/dashboard/world.rs', import.meta.url), 'utf8');
  assert.match(worldRs, /world_asset!\("footsteps\.js", "footsteps\.js", JS, false\)/);
});
