// Run with node --test tests/world_music.mjs.
// Pure composer and scheduler tests for the World's 16-bit background music (no WebAudio needed),
// plus WorldMusic lifecycle tests against a minimal mock AudioContext and storage.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  MUSIC_KEY, CROSSFADE_S, LOOKAHEAD_S, MASTER_GAIN,
  MODES, LEAD_VOICES, PAD_VOICES, BASS_VOICES, PERC_PATTERNS,
  roomKey, hashName, midiToFreq, scaleMidi,
  describeTheme, composeSong, collectWindow,
  storedMusic, storeMusic, WorldMusic,
} from '../src/dashboard_static/world/music.js';
import { buildHud } from '../src/dashboard_static/world/hud.js';

const SAMPLE_ROOMS = [
  'general', 'release', 'ops', 'docs', 'design', 'security', 'backend',
  'frontend', 'mobile', 'infra', 'qa', 'marketing', 'finance', 'research',
  'support', 'triage', 'labs', 'sandbox', 'lobby', 'archive',
];

function makeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: k => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    dump: () => Object.fromEntries(map),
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
    currentTime: 1.0,
    sampleRate: 44100,
    destination: { kind: 'destination' },
    resumed: 0,
    suspended: 0,
    closed: 0,
    gains: [],
    delays: [],
    oscillators: [],
    buffers: [],
    periodicWaves: 0,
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
    createDelay(max) {
      const d = connectible({ kind: 'delay', max, delayTime: makeParam(0) });
      state.delays.push(d);
      return d;
    },
    createBiquadFilter() {
      return connectible({ kind: 'filter', type: 'lowpass', frequency: makeParam(350) });
    },
    createPeriodicWave() {
      state.periodicWaves += 1;
      return { kind: 'wave' };
    },
    createBuffer(channels, length, rate) {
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
        wave: null,
        onended: null,
        setPeriodicWave(w) { this.wave = w; },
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
        stoppedAt: null,
        onended: null,
        start(t) { this.startedAt = t; },
        stop(t) { this.stoppedAt = t ?? state.currentTime; },
      });
      state.buffers.push(src);
      return src;
    },
  };
}

test('roomKey normalizes room names and maps empty/null to the island', () => {
  assert.equal(roomKey(null), null);
  assert.equal(roomKey(undefined), null);
  assert.equal(roomKey(''), null);
  assert.equal(roomKey('   '), null);
  assert.equal(roomKey('General'), 'general');
  assert.equal(roomKey('  Release-Room  '), 'release-room');
});

test('midiToFreq and scaleMidi produce accurate pitches across octaves', () => {
  assert.equal(midiToFreq(69), 440);
  assert.ok(Math.abs(midiToFreq(57) - 220) < 1e-9);
  assert.ok(Math.abs(midiToFreq(81) - 880) < 1e-9);
  assert.equal(scaleMidi(60, 'ionian', 0), 60);
  assert.equal(scaleMidi(60, 'ionian', 2), 64);
  assert.equal(scaleMidi(60, 'ionian', 7), 72);
  assert.equal(scaleMidi(60, 'ionian', -1), 59);
  assert.equal(scaleMidi(60, 'dorian', 2), 63);
  assert.equal(scaleMidi(60, 'lydian', 3), 66);
});

test('island theme is deterministic and distinct from room themes', () => {
  assert.deepEqual(describeTheme(null), describeTheme(''));
  assert.equal(describeTheme(null).kind, 'island');
  const a = composeSong(null);
  const b = composeSong('');
  const c = composeSong('   ');
  assert.deepEqual(a, b);
  assert.deepEqual(a, c);
  assert.equal(a.id, 'island');
  assert.equal(a.theme.kind, 'island');
  assert.equal(a.theme.bars, 16);
  assert.equal(a.beats, 64);
  assert.ok(a.events.length > 100);
  for (const name of SAMPLE_ROOMS) {
    const room = composeSong(name);
    assert.equal(room.theme.kind, 'room');
    assert.notDeepEqual(room.events, a.events, `${name} differs from island`);
  }
});

test('room themes are deterministic by case-folded room name and vary across rooms', () => {
  assert.deepEqual(composeSong('General'), composeSong('general'));
  assert.deepEqual(composeSong('  Release '), composeSong('release'));
  assert.equal(hashName('alpha'), hashName('alpha'));
  assert.notEqual(hashName('alpha'), hashName('beta'));

  const keys = new Set();
  const modes = new Set();
  const tempos = new Set();
  const leads = new Set();
  const pads = new Set();
  const percs = new Set();
  const signatures = new Set();

  for (const name of SAMPLE_ROOMS) {
    const song = composeSong(name);
    const t = song.theme;
    keys.add(t.keyMidi);
    modes.add(t.mode);
    tempos.add(t.bpm);
    leads.add(t.lead);
    pads.add(t.pad);
    percs.add(t.perc);
    assert.ok(LEAD_VOICES.includes(t.lead), t.lead);
    assert.ok(PAD_VOICES.includes(t.pad), t.pad);
    assert.ok(BASS_VOICES.includes(t.bass), t.bass);
    assert.ok(PERC_PATTERNS.includes(t.perc), t.perc);
    const sig = song.events.slice(0, 24).map(e => `${e.time.toFixed(3)}:${e.voice}:${e.midi}`).join('|');
    assert.ok(!signatures.has(sig), `duplicate opening in ${name}`);
    signatures.add(sig);
  }

  assert.ok(keys.size >= 4, `expected key variety, got ${keys.size}`);
  assert.ok(modes.size >= 3, `expected mode variety, got ${modes.size}`);
  assert.ok(tempos.size >= 5, `expected tempo variety, got ${tempos.size}`);
  assert.ok(leads.size >= 3, `expected lead voice variety, got ${leads.size}`);
  assert.ok(pads.size >= 2, `expected pad voice variety, got ${pads.size}`);
  assert.ok(percs.size >= 2, `expected percussion variety, got ${percs.size}`);
});

test('every composed song has sorted, in-bounds, in-scale, click-free note events', () => {
  assert.ok(MASTER_GAIN > 0 && MASTER_GAIN < 0.05, 'background music master gain stays well below Blips (0.05)');
  for (const name of [null, ...SAMPLE_ROOMS]) {
    const song = composeSong(name);
    const allowedPitchClasses = new Set(
      MODES[song.theme.mode].map(semi => ((song.theme.keyMidi + semi) % 12 + 12) % 12),
    );
    assert.ok(song.duration > 10 && song.duration < 60, `${song.id}: ${song.duration}s`);
    let prevTime = -1;
    let hasLead = false;
    let hasBass = false;
    let hasPad = false;
    for (const ev of song.events) {
      assert.ok(ev.time >= prevTime - 1e-12, `unsorted event in ${song.id}`);
      prevTime = ev.time;
      assert.ok(ev.time >= 0 && ev.time < song.duration, `time out of range in ${song.id}`);
      assert.ok(ev.duration > 0 && ev.time + ev.duration < song.duration, `event overhangs loop in ${song.id}`);
      assert.ok(Number.isFinite(ev.gain) && ev.gain > 0 && ev.gain <= 1, `bad gain in ${song.id}`);
      if (ev.track === 'perc') {
        assert.equal(ev.midi, null);
        assert.equal(ev.freq, null);
        assert.ok(['kick', 'brush', 'hat'].includes(ev.voice), ev.voice);
      } else {
        assert.ok(Number.isInteger(ev.midi), `non-integer midi in ${song.id}`);
        assert.ok(Math.abs(ev.freq - midiToFreq(ev.midi)) < 1e-9);
        assert.ok(allowedPitchClasses.has(((ev.midi % 12) + 12) % 12), `out-of-scale note ${ev.midi} in ${song.id}`);
        if (ev.track === 'lead') { hasLead = true; assert.ok(ev.midi >= 55 && ev.midi <= 88); }
        if (ev.track === 'pad') { hasPad = true; assert.ok(ev.midi >= 40 && ev.midi <= 84); }
        if (ev.track === 'bass') { hasBass = true; assert.ok(ev.midi >= 28 && ev.midi <= 67); }
      }
    }
    assert.ok(hasLead && hasBass && hasPad, `missing voice layer in ${song.id}`);
  }
});

test('collectWindow schedules every looped note once with exact AudioContext timestamps', () => {
  const song = composeSong('release');
  const origin = 2.5;
  const loops = 4;
  const steps = [0.03, 0.11, 0.07, 0.19, 0.04, 0.13];
  const fired = [];
  let cursor = origin;
  const end = origin + song.duration * loops;
  let i = 0;
  while (cursor < end) {
    const next = Math.min(end, cursor + steps[i % steps.length]);
    fired.push(...collectWindow(song, origin, cursor, next));
    cursor = next;
    i += 1;
  }
  assert.equal(fired.length, song.events.length * loops);
  for (let k = 0; k < loops; k++) {
    for (let j = 0; j < song.events.length; j++) {
      const item = fired[k * song.events.length + j];
      const wantTime = origin + k * song.duration + song.events[j].time;
      assert.ok(Math.abs(item.absTime - wantTime) < 1e-9, `drift at loop ${k} event ${j}`);
      assert.equal(item.event, song.events[j]);
    }
  }
  assert.deepEqual(collectWindow(song, origin, 5, 5), []);
  assert.deepEqual(collectWindow(song, origin, 6, 5), []);
});

test('WorldMusic stays off on load, starts on first user gesture if remembered, and persists toggle', () => {
  const storage = makeStorage({ [MUSIC_KEY]: 'on' });
  assert.equal(storedMusic(storage), true);
  let ctxCount = 0;
  let mockCtx = null;
  const states = [];
  const music = new WorldMusic({
    storage,
    onChange: on => states.push(on),
    audioContextFactory: () => { ctxCount += 1; mockCtx = makeMockAudioContext(); return mockCtx; },
  });

  // Off on load: no AudioContext created before a user gesture.
  assert.equal(music.on, false);
  assert.equal(music.pendingGesture, true);
  assert.equal(ctxCount, 0);

  // First user gesture starts playback and notifies UI.
  assert.equal(music.onUserGesture(), true);
  assert.equal(music.on, true);
  assert.equal(music.pendingGesture, false);
  assert.equal(ctxCount, 1);
  assert.deepEqual(states, [true]);
  assert.ok(mockCtx._state.delays.length >= 1, 'uses a DelayNode for gentle echo');
  assert.ok(mockCtx._state.oscillators.length > 0, 'schedules notes ahead on AudioContext clock');
  assert.ok(mockCtx._state.oscillators.every(o => o.startedAt >= mockCtx.currentTime));

  // Second gesture is a no-op.
  assert.equal(music.onUserGesture(), false);

  // Toggling off saves 'off' and stops playback.
  assert.equal(music.toggle(), false);
  assert.equal(storedMusic(storage), false);
  assert.equal(music.on, false);
  assert.deepEqual(states, [true, false]);

  // Toggling back on saves 'on' and resumes.
  assert.equal(music.toggle(), true);
  assert.equal(storedMusic(storage), true);
  assert.equal(music.on, true);

  music.dispose();
  assert.equal(mockCtx._state.closed, 1);
  assert.equal(music.toggle(), false);
});

test('WorldMusic cross-fades over 1.5 s between island and rooms, and stops on tab hide', () => {
  const storage = makeStorage();
  storeMusic(false, storage);
  let mockCtx = null;
  const music = new WorldMusic({
    storage,
    audioContextFactory: () => { mockCtx = makeMockAudioContext(); return mockCtx; },
  });

  // Not remembered on -> first gesture does not start it.
  assert.equal(music.onUserGesture(), false);
  assert.equal(music.on, false);

  music.toggle();
  assert.equal(music.channels.length, 1);
  assert.equal(music.channels[0].song.id, 'island');

  // Entering a room cross-fades over CROSSFADE_S (1.5 s).
  mockCtx.currentTime = 5.0;
  music.setPlace('Release');
  assert.equal(music.channels.length, 2);
  const [oldCh, newCh] = music.channels;
  assert.equal(oldCh.fadingOut, true);
  assert.equal(oldCh.fadeEnd, 5.0 + CROSSFADE_S);
  assert.equal(newCh.song.id, 'release');
  assert.ok(oldCh.gain.gain.calls.some(([op, v, t]) => op === 'lin' && v === 0 && t === 5.0 + CROSSFADE_S));
  assert.ok(newCh.gain.gain.calls.some(([op, v, t]) => op === 'lin' && v === 1 && t === 5.0 + CROSSFADE_S));

  // Same room (different case) does not restart or add a channel.
  music.setPlace('release');
  assert.equal(music.channels.length, 2);

  // After the fade finishes, pump() disconnects and drops the old channel.
  mockCtx.currentTime = 5.0 + CROSSFADE_S + 0.1;
  music.pump();
  assert.equal(music.channels.length, 1);
  assert.equal(music.channels[0].song.id, 'release');
  assert.equal(oldCh.gain.disconnected, true);

  // Tab hidden stops playback and suspends context; visible resumes cleanly.
  music.setHidden(true);
  assert.equal(music.channels.length, 0);
  assert.equal(mockCtx._state.suspended, 1);
  assert.equal(music.on, true);

  mockCtx.currentTime = 10.0;
  music.setHidden(false);
  assert.equal(music.channels.length, 1);
  assert.equal(music.channels[0].song.id, 'release');
  assert.ok(mockCtx._state.resumed >= 2);

  // Leaving back to the island cross-fades back to island theme.
  mockCtx.currentTime = 12.0;
  music.setPlace(null);
  assert.equal(music.channels.length, 2);
  assert.equal(music.channels[1].song.id, 'island');

  music.dispose();
  assert.equal(music.channels.length, 0);
  assert.equal(mockCtx._state.closed, 1);
  assert.equal(LOOKAHEAD_S > 0, true);
});

test('hud.js, view.js, and world.rs wire the Music button, N key, help entry, and asset', () => {
  const hud = readFileSync(new URL('../src/dashboard_static/world/hud.js', import.meta.url), 'utf8');
  assert.match(hud, /d\.music = button\('Music Off'/);
  assert.match(hud, /handlers\.music\(\)/);
  assert.match(hud, /d\.sound, d\.music/);
  assert.match(hud, /\['N', 'background music on or off'\]/);

  const view = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.match(view, /import \{ WorldMusic \} from '\.\/music\.js'/);
  assert.match(view, /music: \(\) => this\.toggleMusic\(\)/);
  assert.match(view, /case 'n':/);
  assert.match(view, /this\.music\.dispose\(\)/);
  assert.match(view, /this\.music\.setHidden\(document\.hidden\)/);
  assert.match(view, /this\.music\.setPlace\(room\.name\)/);
  assert.match(view, /this\.music\.setPlace\(null\)/);

  const worldRs = readFileSync(new URL('../src/dashboard/world.rs', import.meta.url), 'utf8');
  assert.match(worldRs, /world_asset!\("music\.js", "music\.js", JS, false\)/);
});

/** Minimal fake DOM element for exercising buildHud() and view.js event hooks in Node. */
class FakeElement {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.attrs = new Map();
    this.listeners = new Map();
    this.textContent = '';
    this.className = '';
    this.hidden = false;
    this.value = '';
    this.checked = false;
    this.classList = {
      _set: new Set(),
      toggle(name, on) { if (on) this._set.add(name); else this._set.delete(name); },
      contains(name) { return this._set.has(name); },
    };
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n == null) continue;
      if (typeof n === 'object') n.parent = this;
      this.children.push(n);
    }
  }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  getAttribute(k) { return this.attrs.get(k) ?? null; }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  dispatch(type, event = {}) {
    const ev = { type, target: this, preventDefault() {}, stopPropagation() {}, ...event };
    for (const fn of this.listeners.get(type) ?? []) fn(ev);
    return ev;
  }
  click() { this.dispatch('click'); }
  contains(node) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parent ?? null;
    }
    return false;
  }
  remove() {}
  focus() {}
}

/** Lift a method body from view.js by name so we test the real view.js hook code without three.js. */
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

test('HUD Music button, N key, gesture unlock, visibilitychange, and dispose hooks work end-to-end', t => {
  const prevDoc = globalThis.document;
  const prevInput = globalThis.HTMLInputElement;
  const prevArea = globalThis.HTMLTextAreaElement;
  const prevSelect = globalThis.HTMLSelectElement;
  class FakeInput extends FakeElement { constructor() { super('input'); } }
  class FakeArea extends FakeElement { constructor() { super('textarea'); } }
  class FakeSelect extends FakeElement { constructor() { super('select'); } }
  const docListeners = new Map();
  globalThis.HTMLInputElement = FakeInput;
  globalThis.HTMLTextAreaElement = FakeArea;
  globalThis.HTMLSelectElement = FakeSelect;
  globalThis.document = {
    hidden: false,
    createElement: tag => (tag === 'input' ? new FakeInput() : tag === 'textarea' ? new FakeArea() : tag === 'select' ? new FakeSelect() : new FakeElement(tag)),
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    dispatch(type) { for (const fn of docListeners.get(type) ?? []) fn({ type }); },
  };
  t.after(() => {
    if (prevDoc === undefined) delete globalThis.document; else globalThis.document = prevDoc;
    if (prevInput === undefined) delete globalThis.HTMLInputElement; else globalThis.HTMLInputElement = prevInput;
    if (prevArea === undefined) delete globalThis.HTMLTextAreaElement; else globalThis.HTMLTextAreaElement = prevArea;
    if (prevSelect === undefined) delete globalThis.HTMLSelectElement; else globalThis.HTMLSelectElement = prevSelect;
  });

  const viewSrc = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  const toggleMusic = liftMethod(viewSrc, 'toggleMusic');
  const paintMusic = liftMethod(viewSrc, 'paintMusic');
  const keyHandler = liftMethod(viewSrc, 'key');

  const storage = makeStorage();
  let mockCtx = null;
  let ctxCreated = 0;

  const mountView = () => {
    const view = {
      dom: null,
      mode: 'island',
      card: null,
      trayOpen: false,
      held: new Set(),
      music: null,
      toggleMusic,
      paintMusic,
      key: keyHandler,
    };
    view.music = new WorldMusic({
      storage,
      onChange: on => view.paintMusic(on),
      audioContextFactory: () => { ctxCreated += 1; mockCtx = makeMockAudioContext(); return mockCtx; },
    });
    const rootHost = new FakeElement('div');
    view.dom = buildHud(rootHost, {
      goTo() {}, follow() {}, controls() {}, back() {}, speak() {}, dialog() {},
      sound() {}, music: () => view.toggleMusic(), help() {}, send() {}, look() {},
      scrub() {}, play() {}, speed() {}, replies() {}, tips() {},
    });
    // Wire the same unlockMusic guard and visibilitychange hook as view.js bindInput().
    const unlockMusic = e => {
      if (!view.music.pendingGesture) return;
      if (view.dom.music.contains(e.target)) return;
      if (e.type === 'keydown' && !e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'n') return;
      view.music.onUserGesture();
    };
    globalThis.document.addEventListener('visibilitychange', () => view.music.setHidden(globalThis.document.hidden));
    return { view, unlockMusic };
  };

  // 1. Fresh load: Music button is beside ♪ in the menu, off on load, ARIA attributes set.
  const first = mountView();
  const { d } = { d: first.view.dom };
  const soundIdx = d.menu.children.indexOf(d.sound);
  const musicIdx = d.menu.children.indexOf(d.music);
  assert.ok(soundIdx >= 0 && musicIdx === soundIdx + 1, 'Music button sits right next to ♪ in d.menu');
  assert.equal(d.music.textContent, 'Music Off');
  assert.equal(d.music.getAttribute('aria-pressed'), 'false');
  assert.equal(d.music.getAttribute('aria-keyshortcuts'), 'N');
  assert.equal(ctxCreated, 0);

  // Help card documents N key.
  const helpText = d.help.children.flatMap(c => c.children ?? []).map(c => c.textContent);
  assert.ok(helpText.includes('N') && helpText.includes('background music on or off'));

  // 2. Clicking the Music button turns music on, updates button & ARIA, persists 'on'.
  d.music.click();
  assert.equal(first.view.music.on, true);
  assert.equal(d.music.textContent, 'Music On');
  assert.equal(d.music.getAttribute('aria-pressed'), 'true');
  assert.equal(storedMusic(storage), true);
  assert.equal(ctxCreated, 1);

  // 3. Pressing N toggles music off; pressing N while typing in sayInput is ignored.
  first.view.key({ key: 'n', target: d.root, ctrlKey: false, metaKey: false, altKey: false, preventDefault() {} });
  assert.equal(first.view.music.on, false);
  assert.equal(d.music.textContent, 'Music Off');
  assert.equal(d.music.getAttribute('aria-pressed'), 'false');
  assert.equal(storedMusic(storage), false);

  first.view.key({ key: 'n', target: d.sayInput, ctrlKey: false, metaKey: false, altKey: false, preventDefault() {} });
  assert.equal(first.view.music.on, false, 'typing n in sayInput does not toggle music');

  // Press Shift+N (uppercase N) to turn it back on and persist 'on' for reload test.
  first.view.key({ key: 'N', target: d.root, ctrlKey: false, metaKey: false, altKey: false, preventDefault() {} });
  assert.equal(first.view.music.on, true);
  assert.equal(d.music.textContent, 'Music On');
  assert.equal(storedMusic(storage), true);

  // Dispose stops music and closes the fake AudioContext.
  first.view.music.dispose();
  assert.equal(mockCtx._state.closed, 1);
  assert.equal(first.view.music.on, false);

  // 4. Reload with localStorage === 'on': still off on load, starts on first user gesture.
  docListeners.clear();
  const second = mountView();
  assert.equal(second.view.music.on, false);
  assert.equal(second.view.music.pendingGesture, true);
  assert.equal(second.view.dom.music.textContent, 'Music Off');
  assert.equal(second.view.dom.music.getAttribute('aria-pressed'), 'false');
  assert.equal(ctxCreated, 1, 'no AudioContext created on load even when remembered on');

  // Clicking the Music button as the first gesture must NOT double-toggle (unlockMusic ignores it).
  second.unlockMusic({ type: 'pointerdown', target: second.view.dom.music });
  assert.equal(second.view.music.pendingGesture, true);
  assert.equal(second.view.music.on, false);
  second.view.dom.music.click();
  assert.equal(second.view.music.on, true);
  assert.equal(second.view.dom.music.textContent, 'Music On');
  assert.equal(second.view.dom.music.getAttribute('aria-pressed'), 'true');
  second.view.music.dispose();

  // 5. Reload with localStorage === 'on': a canvas pointerdown unlocks music automatically.
  docListeners.clear();
  const third = mountView();
  assert.equal(third.view.music.on, false);
  third.unlockMusic({ type: 'pointerdown', target: third.view.dom.canvas });
  assert.equal(third.view.music.on, true);
  assert.equal(third.view.dom.music.textContent, 'Music On');
  assert.equal(third.view.dom.music.getAttribute('aria-pressed'), 'true');

  // Cross-fade into a hall and back to the island.
  mockCtx.currentTime = 4.0;
  third.view.music.setPlace('ops');
  assert.equal(third.view.music.channels.length, 2);
  assert.equal(third.view.music.channels[1].song.id, 'ops');

  // Tab hidden suspends & clears channels; tab visible resumes.
  globalThis.document.hidden = true;
  globalThis.document.dispatch('visibilitychange');
  assert.equal(third.view.music.channels.length, 0);
  assert.equal(mockCtx._state.suspended, 1);

  globalThis.document.hidden = false;
  mockCtx.currentTime = 8.0;
  globalThis.document.dispatch('visibilitychange');
  assert.equal(third.view.music.channels.length, 1);
  assert.equal(third.view.music.channels[0].song.id, 'ops');

  third.view.music.dispose();
  assert.equal(mockCtx._state.closed, 1);
});
