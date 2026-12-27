// What comes back to the Operator in the World: the messages that answer it, and the tray that
// keeps them. A message answers the Operator when it is
//   * a room message by someone else in a room that got the Operator's /broadcast, at most
//     REPLY_WINDOW_MS after it;
//   * a direct message to the Operator;
//   * any message whose text names the Operator (`Operator`, `@Operator`, any case).
// view.js flies an envelope from whoever answered to the Operator for each new one (at most
// MAX_FLIGHTS at once) and drops it in the Replies tray. Pure, no DOM and no clock of its own:
// tests/world_replies.mjs checks every rule.

/** How long after a broadcast a message in one of its rooms counts as an answer. */
export const REPLY_WINDOW_MS = 10 * 60 * 1000;
/** Envelopes in the air at once; past that a reply only counts on the badge. */
export const MAX_FLIGHTS = 12;
/** Replies the tray keeps, newest first. */
export const TRAY_CAP = 100;
/** Broadcasts remembered (each for REPLY_WINDOW_MS). */
const BROADCASTS_KEPT = 32;
/** The Operator saying the same thing in two rooms or more within this is a broadcast. */
const SAME_BROADCAST_MS = 2000;

const lower = s => String(s ?? '').toLowerCase();
const escapeRe = s => String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/**
 * Whether `text` names `operator` as a word: `Operator`, `@operator`, `Operator,` or
 * `Operator.` at the end of a sentence, but not `Operators` or `Operator.bot`.
 */
export function namesOperator(text, operator) {
  if (typeof text !== 'string' || !operator) return false;
  const re = new RegExp(`(?:^|[^A-Za-z0-9_.-])@?${escapeRe(operator)}(?![A-Za-z0-9_-]|\\.[A-Za-z0-9])`, 'i');
  return re.test(text);
}

/**
 * Why `msg` answers the Operator: `'broadcast'`, `'direct'` or `'named'`; null when it does not.
 * `msg` is `{ kind: 'room' | 'direct', room?, from, to?, body?, at }` with `at` in ms;
 * `broadcasts` is `[{ at, rooms }]` with lowercase room names.
 */
export function replyReason(msg, operator, broadcasts = []) {
  if (!operator || !msg || !msg.from) return null;
  const op = lower(operator);
  if (lower(msg.from) === op) return null;
  if (msg.kind === 'direct' && lower(msg.to) === op) return 'direct';
  if (msg.kind === 'room' && msg.room != null) {
    const room = lower(msg.room);
    const after = broadcasts.some(b => b.rooms.includes(room) && msg.at >= b.at && msg.at - b.at <= REPLY_WINDOW_MS);
    if (after) return 'broadcast';
  }
  return namesOperator(msg.body, operator) ? 'named' : null;
}

/** The first line of `text`, cut to `max` characters with `…` when anything was left out. */
export function firstLine(text, max = 80) {
  if (typeof text !== 'string') return '';
  const trimmed = text.trim();
  const line = trimmed.split('\n')[0].trimEnd();
  const chars = [...line];
  const cut = chars.length > max || line.length < trimmed.length;
  return chars.slice(0, max).join('') + (cut && !line.endsWith('…') ? '…' : '');
}

/** The Operator's broadcasts and the replies to it, as the tray shows them. */
export class Replies {
  constructor() {
    this.broadcasts = [];
    this.items = [];
    this.ids = new Set();
    /** Replies that arrived since the tray was last opened. */
    this.unseen = 0;
    this.recentOp = [];
  }

  /** The Operator broadcast to `rooms` at `at` (ms). Returns the record, whose rooms may be
   * corrected when the daemon says which rooms took it. */
  noteBroadcast(rooms, at) {
    const record = { at, rooms: [...new Set((rooms || []).map(lower))] };
    this.broadcasts.push(record);
    this.broadcasts = this.broadcasts.filter(b => at - b.at <= REPLY_WINDOW_MS).slice(-BROADCASTS_KEPT);
    if (!this.broadcasts.includes(record)) this.broadcasts.push(record);
    return record;
  }

  /**
   * One of the Operator's own room messages, seen on the stream: the same text in two rooms or
   * more within SAME_BROADCAST_MS is a broadcast made elsewhere (the Rooms page, a terminal).
   */
  noteOperatorMessage(room, body, at) {
    if (typeof body !== 'string' || !body || room == null) return;
    this.recentOp = this.recentOp.filter(x => at - x.at <= SAME_BROADCAST_MS);
    this.recentOp.push({ room: lower(room), body, at });
    const same = this.recentOp.filter(x => x.body === body);
    const rooms = [...new Set(same.map(x => x.room))];
    if (rooms.length < 2) return;
    const start = Math.min(...same.map(x => x.at));
    const known = this.broadcasts.find(b => Math.abs(b.at - start) <= SAME_BROADCAST_MS && rooms.some(r => b.rooms.includes(r)));
    if (known) known.rooms = [...new Set([...known.rooms, ...rooms])];
    else this.noteBroadcast(rooms, start);
  }

  /**
   * A message event's data (`{ kind, room?, from, to?, id, ts, body?, partial? }`) seen at `at`.
   * Returns the new tray item when it answers the Operator, else null. A message already in the
   * tray only completes its text. `quiet` (history, not live) adds it without counting it unseen.
   */
  offer(data, operator, at, quiet = false) {
    if (!data) return null;
    const kind = data.kind === 'direct' ? 'direct' : 'room';
    const body = typeof data.body === 'string' ? data.body : null;
    const reason = replyReason({ kind, room: data.room, from: data.from, to: data.to, body, at }, operator, this.broadcasts);
    if (!reason) return null;
    const id = data.id == null ? null : String(data.id);
    if (id !== null && this.ids.has(id)) {
      const item = this.items.find(i => i.id === id);
      if (item && body !== null && (item.body === null || item.partial) && !data.partial) {
        item.body = body;
        item.partial = false;
      }
      return null;
    }
    const item = {
      id, kind, reason, at, from: String(data.from), room: data.room ?? null, to: data.to ?? null,
      ts: data.ts ?? null, body, partial: !!data.partial, verified: data.verified !== false,
    };
    this.items.unshift(item);
    if (id !== null) this.ids.add(id);
    if (this.items.length > TRAY_CAP) {
      for (const gone of this.items.splice(TRAY_CAP)) if (gone.id !== null) this.ids.delete(gone.id);
    }
    if (!quiet) this.unseen++;
    return item;
  }

  /** The tray was opened: every reply has been seen. */
  seen() {
    this.unseen = 0;
  }
}

/**
 * Where an envelope is at `t` (0..1) of its flight: from `from` up over an arc to `op` (the
 * Operator, by 75% of the way), then down into `tray`. Points are `{x, y}` in stage pixels; a
 * missing `op` flies straight to the tray.
 */
export function flightPoint(t, from, op, tray) {
  const k = Math.min(1, Math.max(0, t));
  const lerp = (a, b, u) => ({ x: a.x + (b.x - a.x) * u, y: a.y + (b.y - a.y) * u });
  const arc = (a, b, u, h) => { const p = lerp(a, b, u); if (u > 0 && u < 1) p.y -= Math.sin(Math.PI * u) * h; return p; };
  if (!op) return arc(from, tray, k, 60);
  if (k <= 0.75) return arc(from, op, k / 0.75, 80);
  return lerp(op, tray, (k - 0.75) / 0.25);
}
