// Speech bubbles of a room's hall: each new message pops over its speaker, is typed out like an
// RPG text box, stays long enough to read, then fades; newer bubbles of the same speaker push
// older ones up. A bubble holds the WHOLE message: it grows with the text up to MAX_LINES (or
// 40% of the view), and past that its text scrolls inside it, a whole line at a time, so the
// edge always falls between two lines. Pure: the caller passes the clock (ms) and the view's size.

/** Bubbles open at once in one room, and per speaker; the oldest go first. Few long bubbles
 * rather than many cut ones. */
export const BUBBLE_CAP = 5;
export const PER_SPEAKER = 2;
/** Characters of a one-line preview (`clip`), for places that only have room for one line. */
export const BUBBLE_CHARS = 84;
/** Characters typed per second for a short message. */
export const TYPE_RATE = 45;
/** Typing never takes longer than this: a long message is typed faster. */
export const TYPE_MAX_MS = 1800;
/** How long a bubble stays once typed (at least, and at most for a long one), and its fade. */
export const HOLD_MS = 5200;
export const HOLD_MAX_MS = 16000;
/** Reading time a typed character adds to the hold. */
export const READ_MS_PER_CHAR = 55;
export const FADE_MS = 900;
/** The bubble text's line box in CSS pixels (world.css uses the same), and the most lines shown
 * before the text scrolls. */
export const LINE_PX = 16;
export const MAX_LINES = 8;
/** Share of the view's height one bubble's text may take. */
export const MAX_VIEW_SHARE = 0.4;

/** The replay's play button: how long it stays on one message, at least and at most (at 1×). */
export const REPLAY_MIN_MS = 2200;
export const REPLAY_MAX_MS = 12000;
/** The replay speeds the speed button cycles through. */
export const REPLAY_SPEEDS = [1, 2, 4];

/** How long the replay stays on a message of `body` at `speed` before moving on: the time to
 * type it out and then read it (READ_MS_PER_CHAR a character), within REPLAY_MIN_MS and
 * REPLAY_MAX_MS, divided by the speed. A message with no text (a sealed room) gets the minimum. */
export function replayPause(body, speed = 1) {
  const n = [...(body ?? '')].length;
  const typing = n ? (n / typeRate(n)) * 1000 : 0;
  const ms = Math.min(REPLAY_MAX_MS, Math.max(REPLAY_MIN_MS, typing + n * READ_MS_PER_CHAR));
  return ms / (speed > 0 ? speed : 1);
}

/** Where the replay's `message` is now in `log`, which drops its oldest when it is full: a
 * message that has been dropped leaves the replay on the oldest still held. */
export function replayPlace(log, message) {
  return Math.max(0, log.indexOf(message));
}

/** Where Play starts in a log of `length` messages when the replay stands at `at` (null: live):
 * from the message shown, or from the first one when live or already at the last. Null when the
 * log is empty. */
export function replayStart(at, length) {
  if (!length) return null;
  return at === null || at >= length - 1 ? 0 : Math.max(0, at);
}

/** The message after `at`, or null when `at` was the last (the replay then goes back to live). */
export function replayNext(at, length) {
  return at + 1 < length ? at + 1 : null;
}

/** The speed after `speed` in REPLAY_SPEEDS, wrapping round. */
export function nextReplaySpeed(speed) {
  const i = REPLAY_SPEEDS.indexOf(speed);
  return REPLAY_SPEEDS[(i + 1) % REPLAY_SPEEDS.length];
}

/** Cut `text` to one line of at most `limit` characters, with an ellipsis when cut. */
export function clip(text, limit = BUBBLE_CHARS) {
  const flat = String(text ?? '').replace(/\s+/g, ' ').trim();
  const chars = Array.from(flat);
  return chars.length <= limit ? flat : chars.slice(0, limit - 1).join('').trimEnd() + '…';
}

/** The message as a bubble shows it: blanks and tabs collapsed, at most one empty line in a row. */
export function tidy(text) {
  return String(text ?? '')
    .replace(/\r\n?/g, '\n')
    .replace(/[^\S\n]+/g, ' ')
    .replace(/ *\n */g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

/**
 * Wrap `text` into lines of at most `perLine` characters: on spaces, at the sender's line
 * breaks, and inside a word only when the word alone is longer than a line.
 */
export function wrapLines(text, perLine) {
  const width = Math.max(1, Math.floor(perLine));
  const out = [];
  for (const para of String(text ?? '').split('\n')) {
    let line = [];
    for (const word of para.split(' ').filter(w => w.length)) {
      let w = Array.from(word);
      if (line.length && line.length + 1 + w.length > width) { out.push(line.join('')); line = []; }
      while (w.length > width) {
        if (line.length) { out.push(line.join('')); line = []; }
        out.push(w.slice(0, width).join(''));
        w = w.slice(width);
      }
      line = line.length ? [...line, ' ', ...w] : w;
    }
    out.push(line.join(''));
  }
  return out;
}

/** The most lines one bubble shows in a view `viewHeight` pixels tall: 40% of it, 2 to 8. */
export function maxBubbleLines(viewHeight) {
  const fit = Math.floor((Math.max(0, viewHeight) * MAX_VIEW_SHARE) / LINE_PX);
  return Math.max(2, Math.min(MAX_LINES, fit));
}

/**
 * The size of a bubble's text: `{ lines, rows, textHeight, scrolls }`. `rows` lines are visible
 * (`textHeight` = rows × LINE_PX, so the edge never halves a line) and `scrolls` says the text
 * has more. `perLine` is how many characters fit across the bubble.
 */
export function bubbleLayout(text, { perLine, viewHeight }) {
  const lines = wrapLines(text, perLine);
  const rows = Math.min(lines.length, maxBubbleLines(viewHeight));
  return { lines, rows, textHeight: rows * LINE_PX, scrolls: lines.length > rows };
}

/** Characters typed per second for a text of `length` characters: TYPE_RATE, faster when the
 * whole text would take longer than TYPE_MAX_MS. */
export function typeRate(length) {
  return Math.max(TYPE_RATE, length / (TYPE_MAX_MS / 1000));
}

export class BubbleQueue {
  constructor(cap = BUBBLE_CAP, perSpeaker = PER_SPEAKER) {
    this.cap = cap;
    this.perSpeaker = perSpeaker;
    this.items = [];
    this.serial = 0;
  }

  /**
   * Add a bubble: `{ from, body, verified, secure, operator }`. A secure room's message never
   * shows text, and one with a signature that does not check out shows a red question mark.
   * Returns the bubble.
   */
  push(message, now) {
    let kind = 'say', text;
    if (message.secure) { kind = 'sealed'; text = '…'; }
    else if (message.verified === false) { kind = 'unverified'; text = '?'; }
    else if (typeof message.body === 'string') text = tidy(message.body) || '…';
    else text = '…';
    if (message.operator && kind === 'say') kind = 'operator';
    const bubble = { serial: ++this.serial, from: String(message.from ?? ''), text, kind, born: now, id: message.id ?? null };
    this.items.push(bubble);
    this.trim();
    return bubble;
  }

  /**
   * The room page brought message `{ from, id, body, verified }` whole: the bubble that showed
   * its preview shows all of it (or the red question mark if the signature does not check out).
   * Returns whether a bubble changed.
   */
  complete(message) {
    if (message.id == null) return false;
    const from = String(message.from ?? '').toLowerCase();
    const b = this.items.find(x => x.id != null && String(x.id) === String(message.id) && x.from.toLowerCase() === from);
    if (!b || b.kind === 'sealed') return false;
    if (message.verified === false) { b.kind = 'unverified'; b.text = '?'; return true; }
    if (typeof message.body === 'string' && b.kind !== 'unverified') b.text = tidy(message.body) || b.text;
    return true;
  }

  /** Drop the oldest bubbles past the room's cap and past each speaker's. */
  trim() {
    const seen = new Map();
    const keep = [];
    for (let i = this.items.length - 1; i >= 0; i--) {
      const b = this.items[i];
      const key = b.from.toLowerCase();
      const n = seen.get(key) ?? 0;
      if (n >= this.perSpeaker || keep.length >= this.cap) continue;
      seen.set(key, n + 1);
      keep.push(b);
    }
    this.items = keep.reverse();
  }

  /**
   * What to draw at `now`: `[{ ...bubble, shown, typing, alpha, stack }]`, oldest first. `shown`
   * is the typed part of the text (all of it with `instant`); `stack` counts the newer bubbles
   * of the same speaker, which sit below it. Bubbles that faded out are dropped.
   */
  frame(now, instant = false) {
    this.items = this.items.filter(b => now - b.born < this.life(b));
    const counts = new Map();
    const out = [];
    for (let i = this.items.length - 1; i >= 0; i--) {
      const b = this.items[i];
      const key = b.from.toLowerCase();
      const stack = counts.get(key) ?? 0;
      counts.set(key, stack + 1);
      const age = now - b.born;
      const chars = Array.from(b.text);
      const typed = instant ? chars.length : Math.min(chars.length, Math.floor((age / 1000) * typeRate(chars.length)) + 1);
      const fadeAt = this.life(b) - FADE_MS;
      const alpha = age < fadeAt ? 1 : Math.max(0, 1 - (age - fadeAt) / FADE_MS);
      out.push({ ...b, shown: chars.slice(0, typed).join(''), typing: typed < chars.length, alpha, stack });
    }
    return out.reverse();
  }

  /** Milliseconds from birth to gone: typing, holding (longer for a longer text), fading. */
  life(b) {
    const n = Array.from(b.text).length;
    const typing = (n / typeRate(n)) * 1000;
    const hold = Math.min(HOLD_MAX_MS, Math.max(HOLD_MS, n * READ_MS_PER_CHAR));
    return typing + hold + FADE_MS;
  }

  /** Keep bubble `serial` up (the pointer is on it, or its text is being scrolled): its hold
   * starts again at `now`, fully opaque and typed. */
  keep(serial, now) {
    const b = this.items.find(x => x.serial === serial);
    if (!b) return;
    const n = Array.from(b.text).length;
    const typing = (n / typeRate(n)) * 1000;
    if (now - b.born > typing) b.born = now - typing;
  }

  /** Whether `name` has a bubble up at `now`. */
  speaking(name, now) {
    const key = String(name ?? '').toLowerCase();
    return this.items.some(b => b.from.toLowerCase() === key && now - b.born < this.life(b));
  }

  clear() { this.items = []; }
}

/** Whether the Operator's arms are up at `now`: in a hall exactly while a bubble of theirs shows,
 * on the island, which has no bubbles, for HOLD_MS after they broadcast (at `broadcastAt`). */
export function armUp(mode, bubbles, name, now, broadcastAt) {
  return mode === 'island' ? now - broadcastAt < HOLD_MS : bubbles.speaking(name, now);
}
