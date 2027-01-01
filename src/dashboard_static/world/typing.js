// Working-agent typing state and animation timing for World room halls. Pure: no DOM, no WebGL,
// so tests/world_typing.mjs runs every rule under node.
//
// In a hall, a seated agent that is awake or listening is working when it owns an active topic in
// that room (`room.topics`, normalized by topics.js) or posted in that room within the last
// TYPING_WINDOW_MS (3 minutes). Working agents sit in typing poses (TYPING_POSES in robots.js)
// with per-agent rhythm and a slight body bob; under reduced motion they hold a still typing pose;
// a Leader speaking through its raised megaphone keeps the speaking pose until its bubble ends.

/** Sprite flag bit (exact in float32 alongside 1..512) for a seated working agent. */
export const TYPING = 1024;

/** How long a post in a room keeps an awake agent working, in milliseconds (3 minutes). */
export const TYPING_WINDOW_MS = 3 * 60 * 1000;

/** Clock-skew allowance for a server timestamp slightly ahead of the browser clock, in ms. */
const FUTURE_SKEW_MS = 60 * 1000;

/** Robot atlas pose indices for seated idle and alternating typing strokes. */
export const SEATED_POSE = 3;
export const TYPING_POSES = [4, 5];

/** Per-agent typing cadence in frames per second (`TYPING_RATE_MIN` to `+ TYPING_RATE_SPAN`),
 * phase spread so agents never start in lockstep, and slight body-bob parameters. */
export const TYPING_RATE_MIN = 7.0;
export const TYPING_RATE_SPAN = 4.0;
export const TYPING_PHASE_SPREAD = 13.0;
export const TYPING_BOB_SCALE = 0.8;
export const TYPING_BOB_AMP = 1.45;

const LISTENING = 1;
const SEATED = 8;
const SLUMPED = 16;
const WALKING = 32;
const RAISED = 64;
const LEADER = 128;

const lower = s => String(s ?? '').toLowerCase();
const fract = x => x - Math.floor(x);

/**
 * Timestamp in ms of a room log entry: uses cached `tsMs` when present, else prefers wall-clock
 * `ts` (ISO string or ms number) so replayed history and live events share one clock, falling
 * back to `at` when `ts` is absent.
 */
export function postTime(entry) {
  if (!entry || typeof entry !== 'object') return NaN;
  if (typeof entry.tsMs === 'number' && Number.isFinite(entry.tsMs)) return entry.tsMs;
  if (typeof entry.ts === 'number' && Number.isFinite(entry.ts)) return entry.ts;
  if (typeof entry.ts === 'string' && entry.ts) {
    const parsed = Date.parse(entry.ts);
    if (Number.isFinite(parsed)) return parsed;
  }
  if (typeof entry.at === 'number' && Number.isFinite(entry.at)) return entry.at;
  return NaN;
}

/**
 * Populate `out` (a `Set`, cleared in place for zero per-tick allocations) with lowercased agent
 * keys that own an active topic in `room` or posted in `room.log` within `TYPING_WINDOW_MS` of
 * `now`. Scans the recent tail once, stopping at the 3-minute cutoff when timestamps are monotonic.
 */
export function workingInRoom(room, now, out = new Set()) {
  out.clear();
  if (!room) return out;
  const topics = room.topics;
  if (Array.isArray(topics)) {
    for (let i = 0; i < topics.length; i++) {
      const owner = topics[i]?.owner;
      if (owner) out.add(lower(owner));
    }
  }
  const log = room.log;
  if (Array.isArray(log) && Number.isFinite(now)) {
    const monotonic = room.logMonotonic === true;
    for (let i = log.length - 1; i >= 0; i--) {
      const entry = log[i];
      if (!entry) continue;
      const at = postTime(entry);
      if (!Number.isFinite(at)) continue;
      const age = now - at;
      if (age > TYPING_WINDOW_MS) {
        if (monotonic) break;
        continue;
      }
      if (age >= -FUTURE_SKEW_MS) {
        const key = entry.fromKey ?? lower(entry.from);
        if (key) out.add(key);
      }
    }
  }
  return out;
}

/**
 * Whether `agent` is working in `room` at time `now` (wall-clock ms):
 * - must be a non-operator agent that is awake or listening;
 * - owns an active topic in `room.topics`, OR posted in `room.log` within the last 3 minutes.
 * Zero per-call allocations on cached log entries (no Sets, Maps or closures).
 */
export function isWorking(agent, room, now) {
  if (!agent || !room || agent.operator) return false;
  if (!(agent.listening || agent.awake)) return false;
  const key = agent.key || lower(agent.name);
  if (!key) return false;

  const topics = room.topics;
  if (Array.isArray(topics)) {
    for (let i = 0; i < topics.length; i++) {
      const topic = topics[i];
      if (topic && lower(topic.owner) === key) return true;
    }
  }

  const log = room.log;
  if (Array.isArray(log) && Number.isFinite(now)) {
    const monotonic = room.logMonotonic === true;
    for (let i = log.length - 1; i >= 0; i--) {
      const entry = log[i];
      if (!entry) continue;
      const at = postTime(entry);
      if (!Number.isFinite(at)) continue;
      const age = now - at;
      if (age > TYPING_WINDOW_MS) {
        if (monotonic) break;
        continue;
      }
      if (age >= -FUTURE_SKEW_MS && (entry.fromKey ?? lower(entry.from)) === key) return true;
    }
  }
  return false;
}

/**
 * Whether sprite `flags` show the typing pose: seated, awake/listening, not slumped, marked
 * `TYPING`, and not a Leader currently speaking with its megaphone raised.
 */
export function isTypingActive(flags) {
  return (flags & SEATED) !== 0
    && (flags & LISTENING) !== 0
    && (flags & SLUMPED) === 0
    && (flags & TYPING) !== 0
    && !((flags & LEADER) !== 0 && (flags & RAISED) !== 0);
}

/** Typing frame rate (frames per second) for an agent's `phase` in `[0, 1)`. */
export function typingRate(phase) {
  return TYPING_RATE_MIN + fract(phase) * TYPING_RATE_SPAN;
}

/**
 * Robot atlas pose index for sprite `flags` at `time` (seconds), `phase` (`[0, 1)`), and
 * `reduced` motion. Matches `SPRITE_VERTEX` in shaders.js:
 * - seated + typing active + reduced motion -> still typing pose (`TYPING_POSES[0]`, 4);
 * - seated + typing active -> fast alternating poses 4 and 5 with per-agent rhythm;
 * - seated idle / slumped / Leader speaking with megaphone -> `SEATED_POSE` (3);
 * - standing/walking -> 0, or 1/2 while walking.
 */
export function typingPose(flags, time, phase, reduced = false) {
  if ((flags & SEATED) !== 0) {
    if (!isTypingActive(flags)) return SEATED_POSE;
    if (reduced) return TYPING_POSES[0];
    const step = Math.floor(time * typingRate(phase) + fract(phase) * TYPING_PHASE_SPREAD);
    return TYPING_POSES[((step % TYPING_POSES.length) + TYPING_POSES.length) % TYPING_POSES.length];
  }
  if ((flags & WALKING) !== 0) {
    const t = reduced ? 0 : time;
    const step = Math.floor(t * 5.0);
    return 1 + (((step % 2) + 2) % 2);
  }
  return 0;
}

/**
 * Vertical body bob in whole art pixels for sprite `flags` at `time` (seconds), `phase`, and
 * `reduced` motion. Matches `SPRITE_VERTEX` in shaders.js: typing adds a brisk slight body bob
 * (0 under reduced motion); non-typing sprites keep their exact existing idle/walk bob.
 */
export function typingBob(flags, time, phase, reduced = false) {
  if (isTypingActive(flags)) {
    if (reduced) return 0;
    const raw = Math.abs(Math.sin(time * typingRate(phase) * TYPING_BOB_SCALE + phase * 6.283)) * TYPING_BOB_AMP;
    return Math.floor(raw + 0.5);
  }
  const listening = (flags & LISTENING) !== 0 ? 1 : 0;
  const slumped = (flags & SLUMPED) !== 0 ? 1 : 0;
  const walking = (flags & WALKING) !== 0;
  const t = reduced ? 0 : time;
  const raw = listening * (1 - slumped) * Math.abs(Math.sin(t * (walking ? 9.0 : 2.2) + phase * 6.283)) * (walking ? 2.0 : 1.0);
  return Math.floor(raw + 0.5);
}
