// Synthesized Conductor footsteps for the World, generated live with WebAudio (no audio files).
// Pure functions decide the surface under (x, z) from the World's layout and surface kinds, drive
// step cadence from walking speed, and derive bounded per-step synthesis parameters (tested without
// WebAudio in tests/world_footsteps.mjs). WorldFootsteps plays them under the World's sound toggle.
import { KIND, TILE } from './geo.js';
import { along, coastAt, FOOTER, KERB, SQUARE } from './layout.js';

/** Reference walking speed in tiles/s (matches WALK_SPEED in view.js). */
export const WALK_SPEED = 7;
/** Target seconds between steps at WALK_SPEED. */
export const STEP_INTERVAL_S = 0.4;
/** Speeds below this (tiles/s) count as standing still (no steps, no turn-in-place spam). */
export const MIN_WALK_SPEED = 0.25;
/** Shortest allowed interval between steps in seconds (prevents burst spam on speed spikes). */
export const MIN_STEP_INTERVAL_S = 0.16;
/** Longest allowed interval between steps in seconds while creeping slowly. */
export const MAX_STEP_INTERVAL_S = 1.2;
/** Master gain for footsteps: quiet, sitting well under Blips's 0.05 square-wave peak. */
export const MASTER_GAIN = 0.032;
/** Base left/right stereo pan magnitude per alternating foot. */
export const PAN_OFFSET = 0.18;
/** Maximum random jitter applied to frequency, duration, gain, and stereo pan. */
export const JITTER_BOUNDS = Object.freeze({
  freq: 0.10,
  dur: 0.12,
  gain: 0.12,
  pan: 0.04,
});

/** Radius of the central fountain's water basin, in tiles (30 art units in island.js). */
export const FOUNTAIN_WATER = 30 / TILE;
/** Width of the sandy beach band outside coastAt(), in tiles (26 art units in island.js). */
export const BEACH_WIDTH = 26 / TILE;

/** Canonical surface names recognized by the footstep synthesizer. */
export const SURFACES = Object.freeze(['grass', 'sand', 'stone', 'boards', 'water', 'default']);

/**
 * Per-surface acoustic profiles: short filtered-noise transient + low resonant thump + optional
 * delayed secondary texture burst (grit, hollow box knock, or water droplets).
 */
export const SURFACE_PROFILES = Object.freeze({
  grass: Object.freeze({
    gain: 0.68,
    noiseFilter: 'lowpass',
    noiseFreq: 620,
    noiseQ: 0.7,
    noiseAttack: 0.012,
    noiseDur: 0.075,
    noiseGain: 0.52,
    thumpWave: 'sine',
    thumpStartHz: 115,
    thumpEndHz: 52,
    thumpDur: 0.055,
    thumpGain: 0.42,
    tailDelay: 0,
    tailFilter: 'lowpass',
    tailFreq: 0,
    tailQ: 0.7,
    tailDur: 0,
    tailGain: 0,
  }),
  sand: Object.freeze({
    gain: 0.74,
    noiseFilter: 'bandpass',
    noiseFreq: 1650,
    noiseQ: 1.1,
    noiseAttack: 0.014,
    noiseDur: 0.105,
    noiseGain: 0.68,
    thumpWave: 'sine',
    thumpStartHz: 95,
    thumpEndHz: 48,
    thumpDur: 0.048,
    thumpGain: 0.28,
    tailDelay: 0.022,
    tailFilter: 'highpass',
    tailFreq: 2600,
    tailQ: 0.9,
    tailDur: 0.065,
    tailGain: 0.30,
  }),
  stone: Object.freeze({
    gain: 0.76,
    noiseFilter: 'highpass',
    noiseFreq: 2400,
    noiseQ: 1.6,
    noiseAttack: 0.002,
    noiseDur: 0.032,
    noiseGain: 0.78,
    thumpWave: 'triangle',
    thumpStartHz: 260,
    thumpEndHz: 90,
    thumpDur: 0.028,
    thumpGain: 0.52,
    tailDelay: 0,
    tailFilter: 'highpass',
    tailFreq: 0,
    tailQ: 1.0,
    tailDur: 0,
    tailGain: 0,
  }),
  boards: Object.freeze({
    gain: 0.82,
    noiseFilter: 'bandpass',
    noiseFreq: 980,
    noiseQ: 3.4,
    noiseAttack: 0.003,
    noiseDur: 0.045,
    noiseGain: 0.56,
    thumpWave: 'triangle',
    thumpStartHz: 210,
    thumpEndHz: 118,
    thumpDur: 0.068,
    thumpGain: 0.80,
    tailDelay: 0.014,
    tailFilter: 'bandpass',
    tailFreq: 420,
    tailQ: 4.0,
    tailDur: 0.055,
    tailGain: 0.28,
  }),
  water: Object.freeze({
    gain: 0.85,
    noiseFilter: 'bandpass',
    noiseFreq: 1350,
    noiseQ: 0.85,
    noiseAttack: 0.008,
    noiseDur: 0.145,
    noiseGain: 0.80,
    thumpWave: 'sine',
    thumpStartHz: 190,
    thumpEndHz: 320,
    thumpDur: 0.060,
    thumpGain: 0.34,
    tailDelay: 0.035,
    tailFilter: 'bandpass',
    tailFreq: 2900,
    tailQ: 1.4,
    tailDur: 0.115,
    tailGain: 0.42,
  }),
  default: Object.freeze({
    gain: 0.70,
    noiseFilter: 'bandpass',
    noiseFreq: 1100,
    noiseQ: 1.0,
    noiseAttack: 0.006,
    noiseDur: 0.052,
    noiseGain: 0.58,
    thumpWave: 'sine',
    thumpStartHz: 145,
    thumpEndHz: 68,
    thumpDur: 0.045,
    thumpGain: 0.46,
    tailDelay: 0,
    tailFilter: 'bandpass',
    tailFreq: 0,
    tailQ: 1.0,
    tailDur: 0,
    tailGain: 0,
  }),
});

/** Map a `KIND` number from `geo.js` or a surface name string to one of `SURFACES`. */
export function surfaceFromKind(kind) {
  if (typeof kind === 'string') {
    const k = kind.trim().toLowerCase();
    if (k === 'grass') return 'grass';
    if (k === 'sand' || k === 'beach') return 'sand';
    if (k === 'stone' || k === 'path' || k === 'road' || k === 'plaza' || k === 'paved' || k === 'plain' || k === 'flagstones') return 'stone';
    if (k === 'boards' || k === 'wood' || k === 'dock' || k === 'hall' || k === 'planks') return 'boards';
    if (k === 'water' || k === 'pond' || k === 'sea' || k === 'shallow') return 'water';
    return 'default';
  }
  if (typeof kind !== 'number' || !Number.isFinite(kind)) return 'default';
  const base = kind >= KIND.brick ? kind - KIND.brick : kind;
  if (base === KIND.grass) return 'grass';
  if (base === KIND.sand) return 'sand';
  if (base === KIND.boards) return 'boards';
  if (base === KIND.water || base === KIND.sea) return 'water';
  if (base === KIND.plain || base === KIND.roof || base === KIND.wall || base === KIND.upper || base === KIND.vault) return 'stone';
  return 'default';
}

/** Whether `(x, z)` lies inside a zone descriptor (rect `[x0,z0,x1,z1]`, `{x0,z0,x1,z1}`, `{x,z,w,d}`, `{x,z,half}`, or circle `{x,z,r|radius}`). */
function inZone(zone, x, z) {
  if (!zone) return false;
  if (Array.isArray(zone)) {
    if (zone.length === 3) return Math.hypot(x - zone[0], z - zone[1]) <= zone[2];
    if (zone.length >= 4) return x >= Math.min(zone[0], zone[2]) && x <= Math.max(zone[0], zone[2]) && z >= Math.min(zone[1], zone[3]) && z <= Math.max(zone[1], zone[3]);
    return false;
  }
  if (typeof zone.r === 'number' || typeof zone.radius === 'number') {
    const r = zone.radius ?? zone.r;
    return Math.hypot(x - (zone.x ?? 0), z - (zone.z ?? 0)) <= r;
  }
  if (typeof zone.x0 === 'number' && typeof zone.x1 === 'number' && typeof zone.z0 === 'number' && typeof zone.z1 === 'number') {
    return x >= Math.min(zone.x0, zone.x1) && x <= Math.max(zone.x0, zone.x1) && z >= Math.min(zone.z0, zone.z1) && z <= Math.max(zone.z0, zone.z1);
  }
  if (typeof zone.half === 'number') {
    return Math.abs(x - (zone.x ?? 0)) <= zone.half && Math.abs(z - (zone.z ?? 0)) <= zone.half;
  }
  if (typeof zone.w === 'number' && typeof zone.d === 'number') {
    return x >= zone.x && x <= zone.x + zone.w && z >= zone.z && z <= zone.z + zone.d;
  }
  return false;
}

/**
 * Decide which surface lies under `(x, z)` (in tiles) for `layout` (a hall descriptor or an
 * island plan/state with `radius`, `stage`, `ways`, `plots`, `ponds`, `boards`/`docks`, `zones`).
 * Returns one of `SURFACES`: `'grass'`, `'sand'`, `'stone'`, `'boards'`, `'water'`, or `'default'`.
 */
export function surfaceAt(layout, x, z) {
  if (!layout || typeof layout !== 'object' || !Number.isFinite(x) || !Number.isFinite(z)) return 'default';

  // Inside a room's hall: wooden plank floor by default unless explicitly overridden.
  if (layout.mode === 'hall' || layout.hall === true || (typeof layout.hall === 'string' && layout.hall.length > 0)) {
    return layout.floor != null ? surfaceFromKind(layout.floor) : 'boards';
  }

  // Explicit surface zones and wooden docks/boardwalks take priority over underlying ground or water.
  const zones = layout.zones ?? layout.surfaces;
  if (Array.isArray(zones)) {
    for (const zone of zones) {
      if (inZone(zone, x, z)) return surfaceFromKind(zone.surface ?? zone.kind);
    }
  }
  for (const list of [layout.boards, layout.docks]) {
    if (!Array.isArray(list)) continue;
    for (const rect of list) {
      if (inZone(rect, x, z)) return 'boards';
    }
  }

  const hasIsland = typeof layout.radius === 'number' && Number.isFinite(layout.radius) && layout.radius > 0;
  const dist = Math.hypot(x, z);

  // Shallow water: central fountain basin and island ponds.
  if (hasIsland && layout.fountain !== false && dist <= FOUNTAIN_WATER) return 'water';
  if (Array.isArray(layout.ponds)) {
    for (const pond of layout.ponds) {
      if (inZone(pond, x, z)) return 'water';
    }
  }

  // Stone / paved surfaces: central plaza, paths/roads with kerbs, and building footers.
  const stage = layout.stage ?? 0;
  if (hasIsland && layout.plaza !== false) {
    const sq = SQUARE / TILE;
    if (stage > 0 ? (Math.abs(x) <= sq && Math.abs(z) <= sq) : dist <= sq) return 'stone';
  }
  if (Array.isArray(layout.ways)) {
    const ax = x * TILE, az = z * TILE;
    for (const w of layout.ways) {
      if (!w?.a || !w?.b) continue;
      const [dx, dz, len] = along(w);
      if (!(len > 0)) continue;
      const u = (ax - w.a[0]) * dx + (az - w.a[1]) * dz;
      const v = (ax - w.a[0]) * -dz + (az - w.a[1]) * dx;
      const pad = stage > 0 ? KERB : w.width / 2;
      const halfW = w.width / 2 + (stage > 0 ? KERB : 0);
      if (u >= -pad && u <= len + pad && Math.abs(v) <= halfW) {
        return w.surface != null ? surfaceFromKind(w.surface) : 'stone';
      }
    }
  }
  if (layout.plots) {
    const list = layout.plots instanceof Map ? layout.plots.values() : layout.plots;
    const footerHalf = FOOTER / TILE;
    for (const p of list) {
      if (p && Math.abs(x - p.x) <= footerHalf && Math.abs(z - p.z) <= footerHalf) return 'stone';
    }
  }

  // Island terrain from centre to shore: grass, then sandy beach, then shallow coastal water.
  if (hasIsland) {
    const coast = coastAt(Math.atan2(z, x), layout.radius);
    if (dist <= coast) return 'grass';
    if (dist <= coast + BEACH_WIDTH) return 'sand';
    return 'water';
  }

  if (layout.surface != null) return surfaceFromKind(layout.surface);
  if (layout.kind != null) return surfaceFromKind(layout.kind);
  return 'default';
}

/** Seconds between footsteps at `speed` (tiles/s), or `Infinity` when standing still. */
export function stepInterval(speed) {
  if (!Number.isFinite(speed) || speed < MIN_WALK_SPEED) return Infinity;
  const raw = STEP_INTERVAL_S * (WALK_SPEED / speed);
  return Math.max(MIN_STEP_INTERVAL_S, Math.min(MAX_STEP_INTERVAL_S, raw));
}

/** Create a fresh mutable cadence state for `advanceCadence()`. */
export function createCadence() {
  return { phase: 0.7, cooldown: 0, foot: -1 };
}

/**
 * Advance `state` by `dt` seconds at `speed` (tiles/s). Returns `true` when a footstep lands
 * (at most one per call; never while standing still or turning in place), alternating `state.foot`
 * between `-1` (left) and `+1` (right).
 */
export function advanceCadence(state, dt, speed) {
  if (!Number.isFinite(dt) || dt <= 0) return false;
  state.cooldown = Math.max(0, state.cooldown - dt);
  const interval = stepInterval(speed);
  if (!Number.isFinite(interval)) {
    state.phase = 0.7;
    return false;
  }
  state.phase += dt / interval;
  if (state.phase >= 1 && state.cooldown <= 0) {
    state.phase = Math.min(0.25, state.phase - 1);
    state.cooldown = Math.min(interval * 0.75, MIN_STEP_INTERVAL_S);
    state.foot = state.foot < 0 ? 1 : -1;
    return true;
  }
  if (state.phase > 1) state.phase = 1;
  return false;
}

/** Return a bounded value in `[-1, 1]` from `rng()`. */
function signedUnit(rng) {
  const v = Number(rng());
  if (!Number.isFinite(v)) return 0;
  return Math.max(-1, Math.min(1, v * 2 - 1));
}

/**
 * Compute randomized-but-bounded synthesis parameters for one footstep on `surface`, with `foot`
 * (`-1` left, `+1` right) and `rng` returning `[0, 1)`.
 */
export function stepParams(surface, foot = -1, rng = Math.random) {
  const key = Object.prototype.hasOwnProperty.call(SURFACE_PROFILES, surface) ? surface : 'default';
  const base = SURFACE_PROFILES[key];
  const sign = foot >= 0 ? 1 : -1;
  const jitter = (val, bound) => val * (1 + signedUnit(rng) * bound);
  const rawOffset = Number(rng());
  const noiseOffset = Number.isFinite(rawOffset) ? Math.max(0, Math.min(0.25, rawOffset * 0.25)) : 0;
  const pan = Math.max(-0.35, Math.min(0.35, sign * PAN_OFFSET + signedUnit(rng) * JITTER_BOUNDS.pan));

  return {
    surface: key,
    foot: sign,
    pan,
    gain: jitter(base.gain, JITTER_BOUNDS.gain),
    noiseFilter: base.noiseFilter,
    noiseFreq: jitter(base.noiseFreq, JITTER_BOUNDS.freq),
    noiseQ: base.noiseQ,
    noiseAttack: base.noiseAttack,
    noiseDur: jitter(base.noiseDur, JITTER_BOUNDS.dur),
    noiseGain: base.noiseGain,
    noiseOffset,
    thumpWave: base.thumpWave,
    thumpStartHz: jitter(base.thumpStartHz, JITTER_BOUNDS.freq),
    thumpEndHz: jitter(base.thumpEndHz, JITTER_BOUNDS.freq),
    thumpDur: jitter(base.thumpDur, JITTER_BOUNDS.dur),
    thumpGain: base.thumpGain,
    tailDelay: base.tailDelay,
    tailFilter: base.tailFilter,
    tailFreq: base.tailGain > 0 ? jitter(base.tailFreq, JITTER_BOUNDS.freq) : 0,
    tailQ: base.tailQ,
    tailDur: base.tailGain > 0 ? jitter(base.tailDur, JITTER_BOUNDS.dur) : 0,
    tailGain: base.tailGain,
  };
}

/** Deterministic PRNG for filling the reusable white-noise buffer once per AudioContext. */
function makeNoiseRng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * WebAudio footstep player for the Conductor.
 * Plays only when the World's sound toggle is on and the tab is visible; tracks step cadence from
 * walking speed, alternates slight stereo pan left/right, and cleans up on tab hide or dispose.
 */
export class WorldFootsteps {
  constructor({ audioContextFactory = null, rng = Math.random } = {}) {
    this.audioContextFactory = audioContextFactory;
    this.rng = rng;
    this.enabled = false;
    this.hidden = false;
    this.disposed = false;
    this.cadence = createCadence();
    this.ctx = null;
    this.master = null;
    this.noiseBuffer = null;
    this.activeSources = new Set();
  }

  /** Enable or disable footsteps alongside the World's sound toggle (`Blips`). */
  setEnabled(on) {
    if (this.disposed) return false;
    this.enabled = !!on;
    if (!this.enabled) {
      this.stopActive();
      this.reset();
    } else if (!this.hidden && this.ctx) {
      try { this.ctx.resume?.()?.catch?.(() => {}); } catch { /* ignore */ }
    }
    return this.enabled;
  }

  /** Pause and silence footsteps while the tab is hidden; resume cleanly when visible again. */
  setHidden(hidden) {
    const next = !!hidden;
    if (next === this.hidden) return;
    this.hidden = next;
    if (this.disposed) return;
    if (this.hidden) {
      this.stopActive();
      this.reset();
      try { this.ctx?.suspend?.()?.catch?.(() => {}); } catch { /* ignore */ }
    } else if (this.enabled && this.ctx) {
      try { this.ctx.resume?.()?.catch?.(() => {}); } catch { /* ignore */ }
    }
  }

  /** Reset stride timing (for example, after teleporting into or out of a hall). */
  reset() {
    this.cadence.phase = 0.7;
    this.cadence.cooldown = 0;
  }

  /**
   * Advance footsteps by `dt` seconds at `speed` (tiles/s). `surface` may be a surface name or a
   * function `() => surface` evaluated only when a step triggers. Returns the played step params
   * or `null`.
   */
  update(dt, speed, surface = 'default') {
    if (this.disposed || this.hidden) return null;
    const due = advanceCadence(this.cadence, dt, speed);
    if (!due || !this.enabled) return null;
    const kind = typeof surface === 'function' ? surface() : surface;
    return this.playStep(kind, this.cadence.foot);
  }

  /** Synthesize and schedule one footstep immediately on `surface` for `foot` (`-1` or `+1`). */
  playStep(surface = 'default', foot = this.cadence.foot) {
    if (this.disposed || !this.enabled || this.hidden) return null;
    const ctx = this.ensureContext();
    if (!ctx) return null;
    try { ctx.resume?.()?.catch?.(() => {}); } catch { /* ignore */ }

    const params = stepParams(surface, foot, this.rng);
    const now = ctx.currentTime;

    let out = this.master;
    if (typeof ctx.createStereoPanner === 'function') {
      const panner = ctx.createStereoPanner();
      panner.pan.setValueAtTime(params.pan, now);
      panner.connect(this.master);
      out = panner;
    }

    if (this.noiseBuffer && params.noiseGain > 0 && typeof ctx.createBufferSource === 'function') {
      this.scheduleNoiseBurst(ctx, out, now, params.noiseFilter, params.noiseFreq, params.noiseQ,
        params.noiseAttack, params.noiseDur, params.gain * params.noiseGain, params.noiseOffset);
    }

    if (params.thumpGain > 0 && typeof ctx.createOscillator === 'function') {
      const osc = ctx.createOscillator();
      osc.type = params.thumpWave;
      osc.frequency.setValueAtTime(params.thumpStartHz, now);
      osc.frequency.exponentialRampToValueAtTime(Math.max(20, params.thumpEndHz), now + params.thumpDur);
      const env = ctx.createGain();
      const peak = Math.max(0.0002, params.gain * params.thumpGain);
      const attackEnd = now + 0.003;
      const end = now + params.thumpDur;
      env.gain.setValueAtTime(0.0001, now);
      env.gain.linearRampToValueAtTime(peak, attackEnd);
      env.gain.exponentialRampToValueAtTime(0.0001, Math.max(attackEnd + 0.004, end));
      osc.connect(env);
      env.connect(out);
      this.trackSource(osc);
      osc.start(now);
      osc.stop(end + 0.015);
    }

    if (this.noiseBuffer && params.tailGain > 0 && typeof ctx.createBufferSource === 'function') {
      const offset = (params.noiseOffset + 0.13) % 0.25;
      this.scheduleNoiseBurst(ctx, out, now + params.tailDelay, params.tailFilter, params.tailFreq,
        params.tailQ, 0.006, params.tailDur, params.gain * params.tailGain, offset);
    }

    return params;
  }

  /** Stop all active transients and close the `AudioContext`. */
  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    this.enabled = false;
    this.stopActive();
    try { this.master?.disconnect?.(); } catch { /* ignore */ }
    try { this.ctx?.close?.()?.catch?.(() => {}); } catch { /* ignore */ }
    this.ctx = null;
    this.master = null;
    this.noiseBuffer = null;
  }

  scheduleNoiseBurst(ctx, out, at, filterType, freq, q, attack, dur, peakGain, offset) {
    const src = ctx.createBufferSource();
    src.buffer = this.noiseBuffer;
    const filter = ctx.createBiquadFilter();
    filter.type = filterType;
    filter.frequency.setValueAtTime(freq, at);
    if (filter.Q) filter.Q.setValueAtTime(q, at);
    const env = ctx.createGain();
    const peak = Math.max(0.0002, peakGain);
    const attackEnd = at + attack;
    const end = at + dur;
    env.gain.setValueAtTime(0.0001, at);
    env.gain.linearRampToValueAtTime(peak, attackEnd);
    env.gain.exponentialRampToValueAtTime(0.0001, Math.max(attackEnd + 0.004, end));
    src.connect(filter);
    filter.connect(env);
    env.connect(out);
    this.trackSource(src);
    src.start(at, offset, dur + 0.01);
    src.stop(end + 0.015);
  }

  trackSource(src) {
    this.activeSources.add(src);
    src.onended = () => { this.activeSources.delete(src); };
  }

  stopActive() {
    for (const src of this.activeSources) {
      try { src.stop(0); } catch { /* already stopped */ }
      try { src.disconnect(); } catch { /* ignore */ }
    }
    this.activeSources.clear();
  }

  ensureContext() {
    if (this.ctx) return this.ctx;
    let ctx = null;
    try {
      if (this.audioContextFactory) {
        ctx = this.audioContextFactory();
      } else {
        const Ctx = typeof window !== 'undefined' && (window.AudioContext || window.webkitAudioContext);
        if (Ctx) ctx = new Ctx();
      }
    } catch {
      return null;
    }
    if (!ctx) return null;
    this.ctx = ctx;

    const master = ctx.createGain();
    master.gain.value = MASTER_GAIN;
    master.connect(ctx.destination);
    this.master = master;

    if (typeof ctx.createBuffer === 'function') {
      const rate = ctx.sampleRate || 44100;
      const len = Math.max(1, Math.round(rate * 0.5));
      const buf = ctx.createBuffer(1, len, rate);
      const data = buf.getChannelData(0);
      const next = makeNoiseRng(0x2f6e2b1d);
      for (let i = 0; i < len; i++) data[i] = next() * 2 - 1;
      this.noiseBuffer = buf;
    }
    return ctx;
  }
}
