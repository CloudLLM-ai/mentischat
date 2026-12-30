// Original 16-bit SNES-era RPG background music for the World, generated live with WebAudio.
// Pure functions compose the island overworld theme and deterministic per-room hall themes as
// sorted note events (tested without WebAudio in tests/world_music.mjs). WorldMusic plays them
// with an AudioContext lookahead clock, gentle echo, 1.5 s cross-fades between places, localStorage
// persistence, first-gesture start, and clean teardown on tab hide or dispose.

/** `localStorage` key remembering whether background music is enabled (`'on'` or `'off'`). */
export const MUSIC_KEY = 'mentis-world-music';
/** Cross-fade duration in seconds when moving between the island and a room (or between rooms). */
export const CROSSFADE_S = 1.5;
/** Lookahead horizon in seconds for AudioContext-clock note scheduling. */
export const LOOKAHEAD_S = 0.25;
/** Master gain for background music: intentionally quiet, well under Blips's 0.05 square peak. */
export const MASTER_GAIN = 0.022;

const TICK_MS = 50;
const ECHO_DELAY_S = 0.28;
const ECHO_FEEDBACK = 0.30;
const ECHO_WET = 0.32;

/** Diatonic 7-degree scales used by the composer (semitone offsets from tonic). */
export const MODES = {
  ionian: [0, 2, 4, 5, 7, 9, 11],
  lydian: [0, 2, 4, 6, 7, 9, 11],
  mixolydian: [0, 2, 4, 5, 7, 9, 10],
  dorian: [0, 2, 3, 5, 7, 9, 10],
  aeolian: [0, 2, 3, 5, 7, 8, 10],
};

const MODE_NAMES = Object.keys(MODES);
const FLAT_SEVEN_MODES = new Set(['mixolydian', 'dorian', 'aeolian']);

/** Root keys for room themes: `[midi, label]` centered around middle C. */
const ROOM_KEYS = [
  [57, 'A'],
  [58, 'Bb'],
  [60, 'C'],
  [62, 'D'],
  [63, 'Eb'],
  [64, 'E'],
  [65, 'F'],
  [67, 'G'],
];

/** Available lead timbres. */
export const LEAD_VOICES = ['flute', 'pulse25', 'square', 'bell'];
/** Available pad / accompaniment timbres. */
export const PAD_VOICES = ['harp', 'strings', 'epiano'];
/** Available bass timbres. */
export const BASS_VOICES = ['triangle', 'warmBass'];
/** Available accompaniment patterns. */
export const ARP_PATTERNS = ['arpUp', 'arpWave', 'blockSoft', 'lilt'];
/** Available bass patterns. */
export const BASS_PATTERNS = ['sustained', 'walking', 'pulse'];
/** Available light percussion patterns. */
export const PERC_PATTERNS = ['none', 'softPulse', 'lightWalk', 'shaker'];

/** Six original 8-bar chord progressions as scale-degree roots (0 = I, 4 = V, etc.). */
const PROGRESSIONS = [
  [0, 3, 4, 0, 5, 1, 3, 4],
  [0, 4, 5, 3, 0, 2, 1, 4],
  [0, 1, 0, 4, 3, 2, 1, 4],
  [0, 5, 3, 4, 2, 5, 1, 4],
  [0, 2, 3, 0, 1, 5, 3, 4],
  [0, 6, 3, 0, 5, 3, 1, 4],
];

// Each motif is a 4-bar phrase of `[barOffset, beatInBar, durationBeats, chordDegreeOffset]`,
// where `chordDegreeOffset` is added to the bar's chord root in scale degrees (0 = root, 2 = 3rd,
// 4 = 5th, 7 = octave, 1/3/5/6 = diatonic passing/color tones). This guarantees consonant harmony
// across every combination of progression, mode, and key.
const MOTIFS_A = [
  // 0: Lyrical pastoral arch
  [
    [0, 0, 1.5, 4], [0, 1.5, 0.5, 5], [0, 2, 1, 4], [0, 3, 1, 2],
    [1, 0, 1.5, 2], [1, 1.5, 0.5, 3], [1, 2, 2, 4],
    [2, 0, 1, 4], [2, 1, 0.5, 5], [2, 1.5, 1.5, 7], [2, 3, 1, 4],
    [3, 0, 2.5, 2], [3, 3, 1, 0],
  ],
  // 1: Breezy RPG town skip
  [
    [0, 0, 1, 2], [0, 1, 1, 4], [0, 2, 1.5, 7], [0, 3.5, 0.5, 5],
    [1, 0, 1, 4], [1, 1, 1, 2], [1, 2, 2, 0],
    [2, 0, 0.5, 0], [2, 0.5, 0.5, 2], [2, 1, 1, 4], [2, 2, 1, 5], [2, 3, 1, 4],
    [3, 0, 3, 2],
  ],
  // 2: Contemplative study
  [
    [0, 0, 2, 0], [0, 2, 1, 2], [0, 3, 1, 4],
    [1, 0, 1.5, 4], [1, 1.5, 0.5, 2], [1, 2, 2, 0],
    [2, 0, 2, 2], [2, 2, 0.5, 3], [2, 2.5, 0.5, 4], [2, 3, 1, 5],
    [3, 0, 2.5, 4],
  ],
  // 3: Bright lantern lift
  [
    [0, 0, 1.5, 0], [0, 1.5, 0.5, 2], [0, 2, 1, 4], [0, 3, 1, 7],
    [1, 0, 1, 5], [1, 1, 1, 4], [1, 2, 1.5, 2], [1, 3.5, 0.5, 4],
    [2, 0, 1.5, 4], [2, 1.5, 0.5, 5], [2, 2, 2, 7],
    [3, 0, 2, 4], [3, 2, 1, 2],
  ],
  // 4: Gentle hearthside lilt
  [
    [0, 0, 1, 4], [0, 1, 2, 2], [0, 3, 1, 0],
    [1, 0, 1.5, 2], [1, 1.5, 0.5, 4], [1, 2, 2, 4],
    [2, 0, 1, 7], [2, 1, 1, 5], [2, 2, 1, 4], [2, 3, 1, 2],
    [3, 0, 3, 0],
  ],
  // 5: Airy celesta cascade
  [
    [0, 0, 1, 7], [0, 1, 0.5, 5], [0, 1.5, 1.5, 4], [0, 3, 1, 2],
    [1, 0, 1, 4], [1, 1, 1, 2], [1, 2, 1.5, 0],
    [2, 0, 1, 2], [2, 1, 1, 4], [2, 2, 0.5, 5], [2, 2.5, 1.5, 7],
    [3, 0, 2.5, 4],
  ],
];

const MOTIFS_B = [
  // 0: Rising answer into soft cadence
  [
    [0, 0, 1.5, 4], [0, 1.5, 0.5, 5], [0, 2, 1, 7], [0, 3, 1, 4],
    [1, 0, 1.5, 2], [1, 1.5, 0.5, 3], [1, 2, 2, 4],
    [2, 0, 1, 2], [2, 1, 1, 4], [2, 2, 1, 5], [2, 3, 1, 4],
    [3, 0, 1.5, 4], [3, 1.5, 1.5, 2],
  ],
  // 1: Warm echo and turn-around
  [
    [0, 0, 2, 7], [0, 2, 1, 5], [0, 3, 1, 4],
    [1, 0, 1, 2], [1, 1, 1, 4], [1, 2, 2, 2],
    [2, 0, 1.5, 0], [2, 1.5, 0.5, 2], [2, 2, 1, 4], [2, 3, 1, 2],
    [3, 0, 2.5, 0],
  ],
  // 2: Stepwise climb and settle
  [
    [0, 0, 1, 0], [0, 1, 1, 2], [0, 2, 1, 4], [0, 3, 1, 5],
    [1, 0, 2, 4], [1, 2, 1, 2], [1, 3, 1, 0],
    [2, 0, 1.5, 2], [2, 1.5, 0.5, 4], [2, 2, 1, 7], [2, 3, 1, 4],
    [3, 0, 3, 2],
  ],
  // 3: Soft sighing descent
  [
    [0, 0, 1.5, 7], [0, 1.5, 0.5, 4], [0, 2, 2, 2],
    [1, 0, 1.5, 4], [1, 1.5, 0.5, 2], [1, 2, 2, 0],
    [2, 0, 1, 4], [2, 1, 0.5, 5], [2, 1.5, 1.5, 4], [2, 3, 1, 2],
    [3, 0, 2, 2], [3, 2, 1, 0],
  ],
  // 4: Floating syncopation
  [
    [0, 0, 1, 2], [0, 1, 2, 4], [0, 3, 1, 7],
    [1, 0, 1, 4], [1, 1, 1, 2], [1, 2, 1.5, 4],
    [2, 0, 1, 5], [2, 1, 1, 4], [2, 2, 1, 2], [2, 3, 1, 0],
    [3, 0, 2.5, 2],
  ],
  // 5: Gentle hymn-like close
  [
    [0, 0, 2, 4], [0, 2, 2, 2],
    [1, 0, 1.5, 0], [1, 1.5, 0.5, 2], [1, 2, 2, 4],
    [2, 0, 1, 7], [2, 1, 1, 4], [2, 2, 1.5, 2], [2, 3.5, 0.5, 3],
    [3, 0, 3, 4],
  ],
];

// Original 16-bar island overworld progression (D ionian) and melody in scale degrees from tonic.
const ISLAND_PROGRESSION = [0, 4, 5, 2, 3, 0, 1, 4, 5, 2, 3, 0, 1, 5, 3, 4];
const ISLAND_MELODY = [
  // Section A (bars 0..7)
  [0, 0, 1.5, 4], [0, 1.5, 0.5, 5], [0, 2, 1, 4], [0, 3, 1, 2],
  [1, 0, 1.5, 1], [1, 1.5, 0.5, 2], [1, 2, 2, 4],
  [2, 0, 1, 5], [2, 1, 0.5, 6], [2, 1.5, 1.5, 7], [2, 3, 1, 5],
  [3, 0, 2.5, 4], [3, 3, 1, 2],
  [4, 0, 1.5, 3], [4, 1.5, 0.5, 4], [4, 2, 1, 5], [4, 3, 1, 3],
  [5, 0, 1.5, 2], [5, 1.5, 0.5, 4], [5, 2, 1, 2], [5, 3, 1, 0],
  [6, 0, 1, 1], [6, 1, 1, 2], [6, 2, 1, 3], [6, 3, 1, 5],
  [7, 0, 3, 4],
  // Section B (bars 8..15)
  [8, 0, 1.5, 7], [8, 1.5, 0.5, 6], [8, 2, 1, 5], [8, 3, 1, 4],
  [9, 0, 1.5, 6], [9, 1.5, 0.5, 5], [9, 2, 2, 4],
  [10, 0, 1, 5], [10, 1, 0.5, 4], [10, 1.5, 1.5, 3], [10, 3, 1, 2],
  [11, 0, 2.5, 4], [11, 3, 1, 2],
  [12, 0, 1.5, 1], [12, 1.5, 0.5, 3], [12, 2, 1, 5], [12, 3, 1, 4],
  [13, 0, 1.5, 5], [13, 1.5, 0.5, 4], [13, 2, 2, 2],
  [14, 0, 1, 3], [14, 1, 1, 4], [14, 2, 1, 5], [14, 3, 1, 7],
  [15, 0, 1.5, 6], [15, 1.5, 1.5, 4],
];

const TRACK_ORDER = { bass: 0, pad: 1, lead: 2, perc: 3 };

/** Normalize a room name to its deterministic key, or `null` for the island overworld. */
export function roomKey(name) {
  if (name == null) return null;
  const trimmed = String(name).trim().toLowerCase();
  return trimmed.length ? trimmed : null;
}

/** Deterministic 32-bit FNV-1a hash of `text`. */
export function hashName(text) {
  let h = 0x811c9dc5;
  const s = String(text);
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}

/** Seeded mulberry32 PRNG returning floats in `[0, 1)`. */
function makeRng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Convert a MIDI note number to frequency in Hz (A4 = 69 = 440 Hz). */
export function midiToFreq(midi) {
  return 440 * (2 ** ((midi - 69) / 12));
}

/** Convert a signed diatonic scale `degree` into a MIDI pitch in `mode` rooted at `rootMidi`. */
export function scaleMidi(rootMidi, mode, degree) {
  const scale = MODES[mode] ?? MODES.ionian;
  const oct = Math.floor(degree / 7);
  const step = ((degree % 7) + 7) % 7;
  return rootMidi + oct * 12 + scale[step];
}

/** Derive the deterministic musical parameters for `roomName` (`null` / empty = island overworld). */
export function describeTheme(roomName = null) {
  const key = roomKey(roomName);
  if (key === null) {
    return {
      id: 'island',
      kind: 'island',
      keyMidi: 62,
      keyName: 'D',
      mode: 'ionian',
      bpm: 104,
      bars: 16,
      beatsPerBar: 4,
      lead: 'pulse25',
      pad: 'harp',
      bass: 'triangle',
      perc: 'lightWalk',
      progression: [...ISLAND_PROGRESSION],
      motifA: -1,
      motifB: -1,
      arp: 'arpWave',
      bassPattern: 'walking',
    };
  }
  const next = makeRng(hashName(`mentis-world-room:${key}`));
  const pick = list => list[Math.floor(next() * list.length)];
  const [keyMidi, keyName] = pick(ROOM_KEYS);
  const mode = pick(MODE_NAMES);
  const bpm = 82 + Math.floor(next() * 17) * 2; // 82..114 BPM in steps of 2
  const lead = pick(LEAD_VOICES);
  const pad = pick(PAD_VOICES);
  const bass = pick(BASS_VOICES);
  const perc = pick(PERC_PATTERNS);
  const arp = pick(ARP_PATTERNS);
  const bassPattern = pick(BASS_PATTERNS);
  const rawProg = pick(PROGRESSIONS);
  const progression = rawProg.map(deg => (deg === 6 && !FLAT_SEVEN_MODES.has(mode) ? 4 : deg));
  const motifA = Math.floor(next() * MOTIFS_A.length);
  const motifB = Math.floor(next() * MOTIFS_B.length);
  return {
    id: key,
    kind: 'room',
    keyMidi,
    keyName,
    mode,
    bpm,
    bars: progression.length,
    beatsPerBar: 4,
    lead,
    pad,
    bass,
    perc,
    progression,
    motifA,
    motifB,
    arp,
    bassPattern,
  };
}

/** Add a note event clipped cleanly inside `[0, totalSec)` so loops never overhang or click. */
function pushNote(events, beatSec, totalSec, beatStart, beatDur, track, voice, midi, gain) {
  const time = beatStart * beatSec;
  if (time < 0 || time >= totalSec) return;
  const maxDur = totalSec - time - 0.008;
  const duration = Math.min(beatDur * beatSec, maxDur);
  if (duration <= 0.01) return;
  events.push({
    time,
    duration,
    track,
    voice,
    midi,
    freq: midi == null ? null : midiToFreq(midi),
    gain,
  });
}

/** Append one bar of accompaniment (arpeggios or soft sustained chords) for `chordRoot`. */
function addPadBar(events, theme, beatSec, totalSec, bar, chordRoot) {
  const b0 = bar * theme.beatsPerBar;
  const padRoot = theme.keyMidi - 12;
  const triad = [
    scaleMidi(padRoot, theme.mode, chordRoot),
    scaleMidi(padRoot, theme.mode, chordRoot + 2),
    scaleMidi(padRoot, theme.mode, chordRoot + 4),
    scaleMidi(padRoot, theme.mode, chordRoot + 7),
  ];
  const { pad, arp } = theme;
  if (arp === 'blockSoft') {
    for (let i = 0; i < 3; i++) {
      pushNote(events, beatSec, totalSec, b0, 3.6, 'pad', pad, triad[i], 0.20);
    }
  } else if (arp === 'lilt') {
    pushNote(events, beatSec, totalSec, b0, 1.4, 'pad', pad, triad[0], 0.24);
    pushNote(events, beatSec, totalSec, b0, 1.4, 'pad', pad, triad[1], 0.20);
    pushNote(events, beatSec, totalSec, b0 + 1.5, 0.45, 'pad', pad, triad[2], 0.22);
    pushNote(events, beatSec, totalSec, b0 + 2, 1.7, 'pad', pad, triad[1], 0.22);
    pushNote(events, beatSec, totalSec, b0 + 2, 1.7, 'pad', pad, triad[2], 0.20);
  } else {
    const order = arp === 'arpUp' ? [0, 1, 2, 3, 2, 1, 2, 3] : [0, 2, 1, 2, 3, 2, 1, 2];
    for (let s = 0; s < 8; s++) {
      const accent = s % 4 === 0 ? 0.28 : 0.21;
      pushNote(events, beatSec, totalSec, b0 + s * 0.5, 0.44, 'pad', pad, triad[order[s]], accent);
    }
  }
}

/** Append one bar of warm bass notes for `chordRoot`. */
function addBassBar(events, theme, beatSec, totalSec, bar, chordRoot) {
  const b0 = bar * theme.beatsPerBar;
  const bassRoot = theme.keyMidi - 24;
  const r = scaleMidi(bassRoot, theme.mode, chordRoot);
  const fifth = scaleMidi(bassRoot, theme.mode, chordRoot + 4);
  const oct = r + 12;
  const { bass, bassPattern } = theme;
  if (bassPattern === 'sustained') {
    pushNote(events, beatSec, totalSec, b0, 1.85, 'bass', bass, r, 0.52);
    pushNote(events, beatSec, totalSec, b0 + 2, 1.85, 'bass', bass, fifth, 0.44);
  } else if (bassPattern === 'walking') {
    pushNote(events, beatSec, totalSec, b0, 0.9, 'bass', bass, r, 0.52);
    pushNote(events, beatSec, totalSec, b0 + 1, 0.9, 'bass', bass, fifth, 0.42);
    pushNote(events, beatSec, totalSec, b0 + 2, 0.9, 'bass', bass, oct, 0.44);
    pushNote(events, beatSec, totalSec, b0 + 3, 0.9, 'bass', bass, fifth, 0.40);
  } else {
    pushNote(events, beatSec, totalSec, b0, 1.35, 'bass', bass, r, 0.52);
    pushNote(events, beatSec, totalSec, b0 + 1.5, 0.45, 'bass', bass, fifth, 0.40);
    pushNote(events, beatSec, totalSec, b0 + 2, 1.8, 'bass', bass, r, 0.46);
  }
}

/** Append one bar of light percussion hits. */
function addPercBar(events, theme, beatSec, totalSec, bar) {
  const { perc } = theme;
  if (perc === 'none') return;
  const b0 = bar * theme.beatsPerBar;
  if (perc === 'softPulse') {
    pushNote(events, beatSec, totalSec, b0, 0.12, 'perc', 'kick', null, 0.24);
    pushNote(events, beatSec, totalSec, b0 + 2, 0.09, 'perc', 'brush', null, 0.14);
  } else if (perc === 'lightWalk') {
    pushNote(events, beatSec, totalSec, b0, 0.12, 'perc', 'kick', null, 0.24);
    pushNote(events, beatSec, totalSec, b0 + 1, 0.06, 'perc', 'hat', null, 0.10);
    pushNote(events, beatSec, totalSec, b0 + 2, 0.09, 'perc', 'brush', null, 0.14);
    pushNote(events, beatSec, totalSec, b0 + 3, 0.06, 'perc', 'hat', null, 0.10);
  } else if (perc === 'shaker') {
    pushNote(events, beatSec, totalSec, b0, 0.12, 'perc', 'kick', null, 0.20);
    for (let s = 0; s < 8; s++) {
      pushNote(events, beatSec, totalSec, b0 + s * 0.5, 0.05, 'perc', 'hat', null, s % 2 === 0 ? 0.10 : 0.06);
    }
  }
}

/** Keep room melodies inside a comfortable, warm singing range `[minMidi, maxMidi]`. */
function fitLeadRange(midi, minMidi = 58, maxMidi = 84) {
  let m = midi;
  while (m < minMidi) m += 12;
  while (m > maxMidi) m -= 12;
  return m;
}

/** Compose the complete loopable song (sorted note events) for `roomName` (`null` = island). */
export function composeSong(roomName = null) {
  const theme = describeTheme(roomName);
  const beats = theme.bars * theme.beatsPerBar;
  const beatSec = 60 / theme.bpm;
  const duration = beats * beatSec;
  const events = [];

  for (let bar = 0; bar < theme.bars; bar++) {
    const chordRoot = theme.progression[bar];
    addBassBar(events, theme, beatSec, duration, bar, chordRoot);
    addPadBar(events, theme, beatSec, duration, bar, chordRoot);
    addPercBar(events, theme, beatSec, duration, bar);
  }

  if (theme.kind === 'island') {
    for (const [bar, beat, dur, deg] of ISLAND_MELODY) {
      const midi = scaleMidi(theme.keyMidi, theme.mode, deg);
      pushNote(events, beatSec, duration, bar * 4 + beat, dur * 0.92, 'lead', theme.lead, midi, 0.62);
    }
  } else {
    const halves = [
      [0, MOTIFS_A[theme.motifA]],
      [4, MOTIFS_B[theme.motifB]],
    ];
    for (const [barBase, motif] of halves) {
      for (const [barOff, beat, dur, degOff] of motif) {
        const bar = barBase + barOff;
        const chordRoot = theme.progression[bar];
        const midi = fitLeadRange(scaleMidi(theme.keyMidi, theme.mode, chordRoot + degOff));
        pushNote(events, beatSec, duration, bar * 4 + beat, dur * 0.90, 'lead', theme.lead, midi, 0.58);
      }
    }
  }

  events.sort((a, b) => (a.time - b.time) || ((TRACK_ORDER[a.track] ?? 9) - (TRACK_ORDER[b.track] ?? 9)));
  return { id: theme.id, theme, bpm: theme.bpm, beats, duration, events };
}

/**
 * Pure lookahead window collector: return every `{ absTime, event }` occurrence of `song`
 * looped from `loopOrigin` whose timestamp lies in `[fromTime, toTime)`.
 */
export function collectWindow(song, loopOrigin, fromTime, toTime) {
  if (!song || !song.events.length || song.duration <= 0 || toTime <= fromTime) return [];
  const out = [];
  const dur = song.duration;
  const firstLoop = Math.max(0, Math.floor((fromTime - loopOrigin) / dur));
  const lastLoop = Math.floor((toTime - loopOrigin) / dur);
  for (let k = firstLoop; k <= lastLoop; k++) {
    const base = loopOrigin + k * dur;
    for (const event of song.events) {
      const absTime = base + event.time;
      if (absTime >= fromTime && absTime < toTime) out.push({ absTime, event });
    }
  }
  return out;
}

/** Read whether background music was last turned on in `storage` (off by default). */
export function storedMusic(storage = defaultStorage()) {
  try { return storage?.getItem?.(MUSIC_KEY) === 'on'; } catch { return false; }
}

/** Persist the background music toggle in `storage`. */
export function storeMusic(on, storage = defaultStorage()) {
  try { storage?.setItem?.(MUSIC_KEY, on ? 'on' : 'off'); } catch { /* storage unavailable */ }
}

function defaultStorage() {
  try { return typeof localStorage !== 'undefined' ? localStorage : null; } catch { return null; }
}

/** Build warm custom waveforms and a reusable noise buffer for one `AudioContext`. */
function createPalette(ctx) {
  const mkWave = (real, imag) => {
    if (typeof ctx.createPeriodicWave !== 'function') return null;
    return ctx.createPeriodicWave(new Float32Array(real), new Float32Array(imag));
  };
  // 25% duty pulse with gentle high-frequency rolloff (warm SNES synth lead)
  const pReal = new Array(13).fill(0);
  const pImag = new Array(13).fill(0);
  for (let n = 1; n <= 12; n++) {
    pImag[n] = (2 / (n * Math.PI)) * Math.sin(n * Math.PI * 0.25) / (1 + n * 0.12);
  }
  // Soft hollow square (odd harmonics, rolled off)
  const sReal = new Array(11).fill(0);
  const sImag = new Array(11).fill(0);
  for (let n = 1; n <= 9; n += 2) {
    sImag[n] = 1 / (n ** 1.35);
  }
  // Warm string pad (gentle saw harmonics)
  const stReal = new Array(9).fill(0);
  const stImag = new Array(9).fill(0);
  for (let n = 1; n <= 8; n++) {
    stImag[n] = 1 / (n ** 1.55);
  }
  // Soft celesta/bell overtones
  const bReal = [0, 0, 0, 0, 0];
  const bImag = [0, 1, 0.26, 0.12, 0.04];

  let noise = null;
  if (typeof ctx.createBuffer === 'function') {
    const len = Math.max(1, Math.round((ctx.sampleRate || 44100) * 0.25));
    noise = ctx.createBuffer(1, len, ctx.sampleRate || 44100);
    const data = noise.getChannelData(0);
    const next = makeRng(0x5a17c3d1);
    for (let i = 0; i < len; i++) data[i] = next() * 2 - 1;
  }

  return {
    pulse25: mkWave(pReal, pImag),
    square: mkWave(sReal, sImag),
    strings: mkWave(stReal, stImag),
    bell: mkWave(bReal, bImag),
    noise,
  };
}

/**
 * WebAudio background music player for the World.
 * Off on load (respecting autoplay rules), remembers the choice in `localStorage`, unlocks on the
 * first user gesture if previously enabled, schedules notes ahead on the `AudioContext` clock,
 * cross-fades across island/room transitions, and stops cleanly when hidden or disposed.
 */
export class WorldMusic {
  constructor({ onChange = null, storage = defaultStorage(), audioContextFactory = null } = {}) {
    this.onChange = onChange;
    this.storage = storage;
    this.audioContextFactory = audioContextFactory;
    this.wanted = storedMusic(storage);
    this.pendingGesture = this.wanted;
    this.on = false;
    this.hidden = false;
    this.disposed = false;
    this.place = null;
    this.placeId = 'island';
    this.ctx = null;
    this.palette = null;
    this.master = null;
    this.echoSend = null;
    this.channels = [];
    this.timer = null;
  }

  /** Toggle background music on or off, persisting the choice. */
  toggle() {
    if (this.disposed) return false;
    this.pendingGesture = false;
    if (this.on) {
      this.wanted = false;
      this.on = false;
      storeMusic(false, this.storage);
      this.stopPlayback(0.12);
      this.onChange?.(false);
      return false;
    }
    this.wanted = true;
    this.on = true;
    storeMusic(true, this.storage);
    if (!this.hidden) this.startPlayback();
    this.onChange?.(true);
    return true;
  }

  /** Start music on the first user gesture if the stored preference was `'on'`. */
  onUserGesture() {
    if (this.disposed || !this.pendingGesture) return false;
    this.pendingGesture = false;
    if (!this.wanted || this.hidden) return false;
    this.on = true;
    this.startPlayback();
    this.onChange?.(true);
    return true;
  }

  /** Switch to `roomName` (`null` for the island), cross-fading over `CROSSFADE_S` if playing. */
  setPlace(roomName) {
    const key = roomKey(roomName);
    const nextId = key ?? 'island';
    if (nextId === this.placeId) return;
    this.place = key;
    this.placeId = nextId;
    if (!this.on || this.hidden || this.disposed || !this.ctx) return;
    this.crossfadeTo(composeSong(this.place), CROSSFADE_S);
  }

  /** Stop playback while the tab is hidden and resume smoothly when visible again. */
  setHidden(hidden) {
    const next = !!hidden;
    if (next === this.hidden) return;
    this.hidden = next;
    if (this.disposed) return;
    if (this.hidden) {
      this.stopPlayback(0.03);
      try { this.ctx?.suspend?.()?.catch?.(() => {}); } catch { /* ignore */ }
    } else if (this.on) {
      this.startPlayback(0.35);
    }
  }

  /** Stop everything immediately and close the `AudioContext`. */
  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    this.pendingGesture = false;
    this.on = false;
    this.clearTimer();
    for (const ch of this.channels) this.teardownChannel(ch, true);
    this.channels = [];
    try { this.ctx?.close?.()?.catch?.(() => {}); } catch { /* ignore */ }
    this.ctx = null;
    this.palette = null;
    this.master = null;
    this.echoSend = null;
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
    this.palette = createPalette(ctx);

    const master = ctx.createGain();
    master.gain.value = MASTER_GAIN;
    master.connect(ctx.destination);
    this.master = master;

    // Gentle SNES-like darkened delay echo
    const echoSend = ctx.createGain();
    echoSend.gain.value = 1;
    const delay = ctx.createDelay(1.0);
    delay.delayTime.value = ECHO_DELAY_S;
    const tone = ctx.createBiquadFilter();
    tone.type = 'lowpass';
    tone.frequency.value = 1800;
    const feedback = ctx.createGain();
    feedback.gain.value = ECHO_FEEDBACK;
    const wet = ctx.createGain();
    wet.gain.value = ECHO_WET;

    echoSend.connect(delay);
    delay.connect(tone);
    tone.connect(feedback);
    feedback.connect(delay);
    tone.connect(wet);
    wet.connect(master);
    this.echoSend = echoSend;
    return ctx;
  }

  startPlayback(fadeInS = 0.25) {
    const ctx = this.ensureContext();
    if (!ctx) return;
    try { ctx.resume?.()?.catch?.(() => {}); } catch { /* ignore */ }
    this.crossfadeTo(composeSong(this.place), fadeInS);
    if (!this.timer) {
      this.timer = setInterval(() => this.pump(), TICK_MS);
    }
  }

  stopPlayback(fadeOutS = 0.1) {
    this.clearTimer();
    const ctx = this.ctx;
    if (!ctx || !this.channels.length) {
      for (const ch of this.channels) this.teardownChannel(ch, true);
      this.channels = [];
      return;
    }
    const now = ctx.currentTime;
    const fading = this.channels;
    this.channels = [];
    for (const ch of fading) {
      const cur = this.channelLevelAt(ch, now);
      ch.gain.gain.cancelScheduledValues(now);
      ch.gain.gain.setValueAtTime(cur, now);
      ch.gain.gain.linearRampToValueAtTime(0, now + fadeOutS);
      const stopAt = now + fadeOutS + 0.02;
      for (const src of ch.sources) {
        try { src.stop(stopAt); } catch { /* already stopped */ }
      }
      setTimeout(() => this.teardownChannel(ch, false), Math.ceil((fadeOutS + 0.06) * 1000));
    }
  }

  crossfadeTo(song, fadeS) {
    const ctx = this.ctx;
    if (!ctx) return;
    const now = ctx.currentTime;
    for (const ch of this.channels) {
      const cur = this.channelLevelAt(ch, now);
      ch.fadeStart = now;
      ch.fadeEnd = now + fadeS;
      ch.fadeFrom = cur;
      ch.fadeTo = 0;
      ch.fadingOut = true;
      ch.gain.gain.cancelScheduledValues(now);
      ch.gain.gain.setValueAtTime(cur, now);
      ch.gain.gain.linearRampToValueAtTime(0, ch.fadeEnd);
    }
    const gain = ctx.createGain();
    gain.gain.setValueAtTime(0, now);
    gain.gain.linearRampToValueAtTime(1, now + fadeS);
    gain.connect(this.master);
    gain.connect(this.echoSend);

    const channel = {
      song,
      gain,
      loopOrigin: now + 0.04,
      cursor: now,
      fadeStart: now,
      fadeEnd: now + fadeS,
      fadeFrom: 0,
      fadeTo: 1,
      fadingOut: false,
      sources: new Set(),
    };
    this.channels.push(channel);
    this.pump();
  }

  channelLevelAt(ch, now) {
    if (now <= ch.fadeStart) return ch.fadeFrom;
    if (now >= ch.fadeEnd) return ch.fadeTo;
    const t = (now - ch.fadeStart) / Math.max(0.0001, ch.fadeEnd - ch.fadeStart);
    return ch.fadeFrom + (ch.fadeTo - ch.fadeFrom) * t;
  }

  pump() {
    if (this.disposed || this.hidden || !this.ctx) return;
    const now = this.ctx.currentTime;
    const horizon = now + LOOKAHEAD_S;
    const kept = [];
    for (const ch of this.channels) {
      if (ch.fadingOut && now >= ch.fadeEnd + 0.05) {
        this.teardownChannel(ch, true);
        continue;
      }
      const limit = ch.fadingOut ? Math.min(horizon, ch.fadeEnd) : horizon;
      if (limit > ch.cursor) {
        const due = collectWindow(ch.song, ch.loopOrigin, ch.cursor, limit);
        for (const item of due) this.scheduleEvent(ch, item.event, item.absTime);
        ch.cursor = limit;
      }
      kept.push(ch);
    }
    this.channels = kept;
    if (!this.channels.length) this.clearTimer();
  }

  scheduleEvent(ch, ev, at) {
    if (ev.track === 'perc') {
      this.schedulePerc(ch, ev, at);
      return;
    }
    const ctx = this.ctx;
    const osc = ctx.createOscillator();
    const filter = ctx.createBiquadFilter();
    const env = ctx.createGain();
    filter.type = 'lowpass';

    let attack = 0.015;
    let sustainRatio = 0.72;
    let plucked = false;

    if (ev.voice === 'flute') {
      osc.type = 'triangle';
      filter.frequency.value = 2100;
      attack = 0.025;
      sustainRatio = 0.85;
    } else if (ev.voice === 'pulse25') {
      if (this.palette?.pulse25) osc.setPeriodicWave(this.palette.pulse25);
      else osc.type = 'square';
      filter.frequency.value = 1700;
      attack = 0.014;
      sustainRatio = 0.70;
    } else if (ev.voice === 'square') {
      if (this.palette?.square) osc.setPeriodicWave(this.palette.square);
      else osc.type = 'square';
      filter.frequency.value = 1500;
      attack = 0.015;
      sustainRatio = 0.68;
    } else if (ev.voice === 'bell') {
      if (this.palette?.bell) osc.setPeriodicWave(this.palette.bell);
      else osc.type = 'triangle';
      filter.frequency.value = 2500;
      attack = 0.008;
      plucked = true;
    } else if (ev.voice === 'harp') {
      osc.type = 'triangle';
      filter.frequency.value = 1600;
      attack = 0.008;
      plucked = true;
    } else if (ev.voice === 'strings') {
      if (this.palette?.strings) osc.setPeriodicWave(this.palette.strings);
      else osc.type = 'triangle';
      filter.frequency.value = 1050;
      attack = 0.07;
      sustainRatio = 0.85;
    } else if (ev.voice === 'epiano') {
      osc.type = 'sine';
      filter.frequency.value = 1400;
      attack = 0.014;
      sustainRatio = 0.58;
    } else if (ev.voice === 'warmBass') {
      if (this.palette?.square) osc.setPeriodicWave(this.palette.square);
      else osc.type = 'triangle';
      filter.frequency.value = 480;
      attack = 0.012;
      sustainRatio = 0.78;
    } else {
      // 'triangle' bass and fallback
      osc.type = 'triangle';
      filter.frequency.value = 560;
      attack = 0.012;
      sustainRatio = 0.80;
    }

    osc.frequency.setValueAtTime(ev.freq, at);
    const dur = Math.max(0.025, ev.duration);
    const a = Math.min(attack, dur * 0.35);
    const peak = Math.max(0.0002, ev.gain);
    const end = at + dur;

    env.gain.setValueAtTime(0.0001, at);
    env.gain.linearRampToValueAtTime(peak, at + a);
    if (plucked) {
      env.gain.exponentialRampToValueAtTime(0.0001, end);
    } else {
      const releaseStart = Math.max(at + a, end - Math.min(0.08, dur * 0.3));
      env.gain.linearRampToValueAtTime(peak * sustainRatio, releaseStart);
      env.gain.exponentialRampToValueAtTime(0.0001, end);
    }
    env.gain.linearRampToValueAtTime(0, end + 0.005);

    osc.connect(filter);
    filter.connect(env);
    env.connect(ch.gain);

    ch.sources.add(osc);
    osc.onended = () => {
      ch.sources.delete(osc);
      try { osc.disconnect(); filter.disconnect(); env.disconnect(); } catch { /* ignore */ }
    };
    osc.start(at);
    osc.stop(end + 0.01);
  }

  schedulePerc(ch, ev, at) {
    const ctx = this.ctx;
    if (ev.voice === 'kick') {
      const osc = ctx.createOscillator();
      const env = ctx.createGain();
      osc.type = 'sine';
      osc.frequency.setValueAtTime(112, at);
      osc.frequency.exponentialRampToValueAtTime(46, at + 0.075);
      env.gain.setValueAtTime(0.0001, at);
      env.gain.linearRampToValueAtTime(ev.gain, at + 0.006);
      env.gain.exponentialRampToValueAtTime(0.0001, at + 0.095);
      env.gain.linearRampToValueAtTime(0, at + 0.10);
      osc.connect(env);
      env.connect(ch.gain);
      ch.sources.add(osc);
      osc.onended = () => {
        ch.sources.delete(osc);
        try { osc.disconnect(); env.disconnect(); } catch { /* ignore */ }
      };
      osc.start(at);
      osc.stop(at + 0.105);
      return;
    }
    if (!this.palette?.noise) return;
    const src = ctx.createBufferSource();
    src.buffer = this.palette.noise;
    const filter = ctx.createBiquadFilter();
    const env = ctx.createGain();
    const isBrush = ev.voice === 'brush';
    filter.type = isBrush ? 'bandpass' : 'highpass';
    filter.frequency.value = isBrush ? 2600 : 6200;
    const len = isBrush ? 0.055 : 0.025;
    env.gain.setValueAtTime(0.0001, at);
    env.gain.linearRampToValueAtTime(ev.gain, at + 0.004);
    env.gain.exponentialRampToValueAtTime(0.0001, at + len);
    env.gain.linearRampToValueAtTime(0, at + len + 0.005);
    src.connect(filter);
    filter.connect(env);
    env.connect(ch.gain);
    ch.sources.add(src);
    src.onended = () => {
      ch.sources.delete(src);
      try { src.disconnect(); filter.disconnect(); env.disconnect(); } catch { /* ignore */ }
    };
    src.start(at);
    src.stop(at + len + 0.01);
  }

  teardownChannel(ch, stopSources) {
    if (stopSources) {
      for (const src of ch.sources) {
        try { src.stop(); } catch { /* ignore */ }
      }
    }
    ch.sources.clear();
    try { ch.gain.disconnect(); } catch { /* ignore */ }
  }

  clearTimer() {
    if (this.timer !== null) {
      clearInterval(this.timer);
      this.timer = null;
    }
  }
}
