// Speech bubbles of a room's hall: each new message pops over its speaker, is typed out a few
// characters at a time like an RPG text box, stays a moment, then fades; newer bubbles of the
// same speaker push older ones up. Pure: the caller passes the clock (ms).

/** Bubbles shown at once in one room; the oldest goes first. */
export const BUBBLE_CAP = 8;
/** Characters a bubble shows: about two lines of the bubble's width. */
export const BUBBLE_CHARS = 84;
/** Characters typed per second. */
export const TYPE_RATE = 45;
/** How long a bubble stays once typed, and how long it takes to fade. */
export const HOLD_MS = 5200;
export const FADE_MS = 900;

/** Cut `text` to one line of at most `limit` characters, with an ellipsis when cut. */
export function clip(text, limit = BUBBLE_CHARS) {
  const flat = String(text ?? '').replace(/\s+/g, ' ').trim();
  const chars = Array.from(flat);
  return chars.length <= limit ? flat : chars.slice(0, limit - 1).join('').trimEnd() + '…';
}

export class BubbleQueue {
  constructor(cap = BUBBLE_CAP) {
    this.cap = cap;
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
    else if (typeof message.body === 'string') text = clip(message.body);
    else text = '…';
    if (message.operator && kind === 'say') kind = 'operator';
    const bubble = { serial: ++this.serial, from: String(message.from ?? ''), text, kind, born: now, id: message.id ?? null };
    this.items.push(bubble);
    if (this.items.length > this.cap) this.items.splice(0, this.items.length - this.cap);
    return bubble;
  }

  /**
   * What to draw at `now`: `[{ ...bubble, shown, alpha, stack }]`, oldest first. `shown` is the
   * typed part of the text (all of it with `instant`); `stack` counts the newer bubbles of the
   * same speaker, which sit below it. Bubbles that faded out are dropped.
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
      const typed = instant ? chars.length : Math.min(chars.length, Math.floor((age / 1000) * TYPE_RATE) + 1);
      const fadeAt = this.life(b) - FADE_MS;
      const alpha = age < fadeAt ? 1 : Math.max(0, 1 - (age - fadeAt) / FADE_MS);
      out.push({ ...b, shown: chars.slice(0, typed).join(''), typing: typed < chars.length, alpha, stack });
    }
    return out.reverse();
  }

  /** Milliseconds from birth to gone: typing, holding, fading. */
  life(b) {
    return (Array.from(b.text).length / TYPE_RATE) * 1000 + HOLD_MS + FADE_MS;
  }

  clear() { this.items = []; }
}
