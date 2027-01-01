// A room's active topics on the big screen of its hall, and in a window over the World: what each
// team is working on, who opened it, and how far along it is. The daemon keeps at most MAX_TOPICS per room and sends them in the
// event stream's snapshot and in `room` events (`change: "topics"`, and with `created`).
//
// The screen is drawn by halls.js; this lays an HTML panel over the part of it `topicScreen` names,
// projected each frame, because text reads far better as HTML than as 3D art. `TopicPanel` is the
// same list opened to be read. The functions are pure (node-testable); the two classes are the only
// parts that touch the DOM.
import { TILE } from './geo.js';

/** The most topics a room holds, and the longest title and note the daemon accepts. */
export const MAX_TOPICS = 8;
export const TITLE_CHARS = 120;
export const NOTE_CHARS = 200;
/** Below this projected width the screen is too far away to read: the panel hides. */
export const MIN_SCREEN_PX = 48;
/** The narrowest a row may be, in text sizes: owner, bar, % and gaps take about 13 (world.css),
 * and the title keeps the rest, at least about 9. */
export const MIN_ROW_EM = 22;
/** Below this size on the page, text is too small to read: the board turns compact (no owner
 * column, larger text, as many topics as fit and "+N more"). */
export const MIN_READ_PX = 9;
/** The narrowest a compact row may be, in text sizes: bar, % and gaps take about 8.3, and the
 * title keeps the rest. */
export const COMPACT_ROW_EM = 15;
/** The panel's own width in CSS pixels before it is laid onto the screen; it is drawn at this size
 * and the screen's projection scales and slants it. About 4.9 for each art unit of TOPIC_AREA's
 * width, which makes it 204 high. */
export const BOARD_PX = 486;
/** The rows a compact board always has room for, which bounds its text size. */
export const COMPACT_ROWS = 4;
/** A row's height, and the heading's with the panel's padding, in text sizes (world.css). */
const ROW_EM = 1.5, HEAD_EM = 2.1;

/** The topics area of the big screen, in art units: across the back wall's face from the middle
 * (`left`, `right`) and up from the floor (`bottom`, `top`); `face` is how far the screen's face
 * stands out from the wall's inner side. halls.js draws the screen round it. */
export const TOPIC_AREA = { left: -50, right: 50, bottom: 17, top: 59, face: 2.6 };

/** The whole big screen, measured as `TOPIC_AREA`, which fills it inside a frame. A click anywhere
 * on it opens the topics. */
export const BIG_SCREEN = { left: -54, right: 54, bottom: 14, top: 62 };

/** `progress` as the daemon allows it: a whole percentage 0..100, or null for none. */
export function progressOf(value) {
  if (value === null || value === undefined || value === '') return null;
  const n = Number(value);
  return Number.isFinite(n) ? Math.min(100, Math.max(0, Math.round(n))) : null;
}

/** Text cut to `limit` characters on one line, with an ellipsis when cut. */
function line(text, limit) {
  const flat = String(text ?? '').replace(/\s+/g, ' ').trim();
  const chars = Array.from(flat);
  return chars.length <= limit ? flat : chars.slice(0, limit - 1).join('').trimEnd() + '…';
}

/** A room's topics from an event or a snapshot, made safe to show: those with an id and a title,
 * sorted by id (the order they were opened), at most MAX_TOPICS, each field of the right type. */
export function normalizeTopics(list) {
  if (!Array.isArray(list)) return [];
  return list
    .filter(t => t && typeof t === 'object' && Number.isFinite(Number(t.id)) && String(t.title ?? '').trim())
    .map(t => ({
      id: Number(t.id),
      title: line(t.title, TITLE_CHARS),
      progress: progressOf(t.progress),
      note: t.note == null || !String(t.note).trim() ? null : line(t.note, NOTE_CHARS),
      owner: String(t.owner ?? ''),
      createdMs: Number(t.createdMs) || 0,
      updatedMs: Number(t.updatedMs) || 0,
    }))
    .sort((a, b) => a.id - b.id)
    .slice(0, MAX_TOPICS);
}

/** What the board shows for each topic: its title and owner, the progress as a label (`40%`, or
 * `—` with no estimate) and as the bar's filled share (null: no bar). */
export function topicRows(topics) {
  return normalizeTopics(topics).map(t => ({
    id: t.id,
    title: t.title,
    owner: t.owner,
    note: t.note,
    pct: t.progress,
    label: t.progress === null ? '—' : `${t.progress}%`,
    fill: t.progress === null ? null : t.progress / 100,
  }));
}

/** The corners of `area` (the topics area, or the whole `BIG_SCREEN`) in a hall whose walls stand
 * `half` tiles from its middle, in world coordinates (tiles): on the back wall, facing the room. */
export function topicScreen(half, area = TOPIC_AREA) {
  const z = -half + TOPIC_AREA.face / TILE, { left, right, bottom, top } = area;
  return [[left, bottom], [right, bottom], [right, top], [left, top]].map(([x, y]) => [x / TILE, y / TILE, z]);
}

/** The projective transform that takes the rectangle `w` x `h` (top left at 0, 0) onto the
 * four-sided shape `tl`, `tr`, `br`, `bl` (CSS pixels), as a CSS `matrix3d` with its origin at the
 * top left: the panel then lies on the screen as the camera sees it. */
export function quadMatrix(w, h, tl, tr, br, bl) {
  const dx1 = tr.x - br.x, dx2 = bl.x - br.x, dx3 = tl.x - tr.x + br.x - bl.x;
  const dy1 = tr.y - br.y, dy2 = bl.y - br.y, dy3 = tl.y - tr.y + br.y - bl.y;
  let g = 0, k = 0;
  if (Math.abs(dx3) > 1e-9 || Math.abs(dy3) > 1e-9) {
    const den = dx1 * dy2 - dx2 * dy1;
    if (Math.abs(den) < 1e-12) return null;
    g = (dx3 * dy2 - dx2 * dy3) / den;
    k = (dx1 * dy3 - dx3 * dy1) / den;
  }
  // The unit square onto the shape, then the panel's rectangle onto the unit square.
  const a = (tr.x - tl.x + g * tr.x) / w, b = (bl.x - tl.x + k * bl.x) / h;
  const d = (tr.y - tl.y + g * tr.y) / w, e = (bl.y - tl.y + k * bl.y) / h;
  const values = [a, d, 0, g / w, b, e, 0, k / h, 0, 0, 1, 0, tl.x, tl.y, 0, 1];
  if (values.some(v => !Number.isFinite(v))) return null;
  return `matrix3d(${values.map(v => +v.toPrecision(10)).join(',')})`;
}

/**
 * How the panel lies on the screen, given the topics area's corners as projected (`{ x, y }`
 * each, in topicScreen's order: bottom left, bottom right, top right, top left; null behind the
 * camera), a stage of `stage` `{ width, height }` CSS pixels, and how many `rows` it shows:
 * `{ w, h, font, transform, compact, shown, more }`: the panel's own size and text size, the CSS
 * transform that lays it on the screen corner on corner, whether it is compact (the screen is so
 * small on the page that full rows would be unreadable: no owner column and larger text), how many
 * topics it shows and how many more there are past those. Null when the screen is behind the
 * camera, seen from behind, off the stage or too far away to read.
 */
export function boardPlacement(corners, stage, rows) {
  if (!Array.isArray(corners) || corners.length !== 4 || corners.some(c => !c || !Number.isFinite(c.x) || !Number.isFinite(c.y))) return null;
  const [bl, br, tr, tl] = corners;
  const xs = corners.map(c => c.x), ys = corners.map(c => c.y);
  if (Math.max(...xs) - Math.min(...xs) < MIN_SCREEN_PX) return null;
  if (Math.max(...xs) < 0 || Math.max(...ys) < 0 || Math.min(...xs) > stage.width || Math.min(...ys) > stage.height) return null;
  // Facing the camera: top left, top right, bottom right, bottom left turn clockwise on the page.
  const ring = [tl, tr, br, bl];
  const turn = ring.reduce((sum, p, i) => { const q = ring[(i + 1) % 4]; return sum + p.x * q.y - q.x * p.y; }, 0);
  if (turn <= 0) return null;
  const { left, right, bottom, top } = TOPIC_AREA;
  const w = BOARD_PX, h = Math.round((BOARD_PX * (top - bottom)) / (right - left));
  const transform = quadMatrix(w, h, tl, tr, br, bl);
  if (!transform) return null;
  const count = Math.max(1, rows);
  const full = Math.min(w / MIN_ROW_EM, h / (HEAD_EM + count * ROW_EM));
  // How many page pixels a panel pixel takes, from the screen's top and bottom edges.
  const scale = (Math.hypot(tr.x - tl.x, tr.y - tl.y) + Math.hypot(br.x - bl.x, br.y - bl.y)) / (2 * w);
  if (full * scale >= MIN_READ_PX) return { w, h, font: full, transform, compact: false, shown: rows, more: 0 };
  const font = Math.min(w / COMPACT_ROW_EM, h / (HEAD_EM + COMPACT_ROWS * ROW_EM), Math.max(full, MIN_READ_PX / scale));
  const fit = Math.max(1, Math.floor((h / font - HEAD_EM) / ROW_EM + 1e-9));
  const shown = rows <= fit ? rows : Math.max(1, fit - 1);
  return { w, h, font, transform, compact: true, shown, more: rows - shown };
}

/** Whether the stage point `{ x, y }` is inside the convex four-sided shape `corners`, given in
 * order round it, either way. */
export function inQuad(corners, { x, y }) {
  let turn = 0;
  for (let i = 0; i < 4; i++) {
    const a = corners[i], b = corners[(i + 1) % 4], side = Math.sign((b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x));
    if (side && turn && side !== turn) return false;
    turn ||= side;
  }
  return turn !== 0;
}

/** A key that changes whenever what the board shows changes. */
export const rowsKey = rows => JSON.stringify(rows);

/** The panel over a hall's big screen. `before` is the node it is put in front of in the stage
 * (the bubbles' layer, so bubbles stay on top). */
export class TopicBoard {
  constructor(before) {
    const doc = before.ownerDocument;
    this.doc = doc;
    this.node = doc.createElement('section');
    this.node.className = 'w3d-board';
    this.node.setAttribute('aria-label', 'Active topics');
    this.node.hidden = true;
    this.head = this.make('div', 'w3d-board-head', 'Active topics');
    this.list = this.make('ol', 'w3d-board-list');
    this.more = this.make('div', 'w3d-board-more');
    this.more.hidden = true;
    this.mark = this.make('span', 'w3d-board-mark', '\u2922');
    this.mark.setAttribute('aria-hidden', 'true');
    this.node.append(this.head, this.list, this.more, this.mark);
    before.before(this.node);
    this.key = null;
    this.screen = null;
  }

  make(tag, cls, text) {
    const node = this.doc.createElement(tag);
    node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  /** Show `topics` (the room's list as the world state holds it). */
  fill(topics) {
    const rows = topicRows(topics), key = rowsKey(rows);
    if (key === this.key) return rows;
    this.key = key;
    if (!rows.length) {
      this.list.replaceChildren(this.make('li', 'w3d-board-empty', 'No active topics'));
      return rows;
    }
    this.list.replaceChildren(...rows.map(r => {
      const item = this.make('li', 'w3d-board-row');
      item.title = r.note ? `${r.title} (${r.owner}): ${r.note}` : `${r.title} (${r.owner})`;
      const bar = this.make('span', r.fill === null ? 'w3d-board-bar w3d-board-bar-none' : 'w3d-board-bar');
      const fillNode = this.make('span', 'w3d-board-fill');
      fillNode.style.width = `${Math.round((r.fill ?? 0) * 100)}%`;
      bar.append(fillNode);
      bar.setAttribute('role', 'progressbar');
      bar.setAttribute('aria-label', r.title);
      bar.setAttribute('aria-valuemin', '0');
      bar.setAttribute('aria-valuemax', '100');
      if (r.pct !== null) bar.setAttribute('aria-valuenow', String(r.pct));
      item.append(this.make('span', 'w3d-board-title', r.title), this.make('span', 'w3d-board-owner', r.owner), bar,
        this.make('span', 'w3d-board-pct', r.label));
      return item;
    }));
    return rows;
  }

  /**
   * Lay the panel over the screen of the hall drawn by `scene`, whose walls stand `half` tiles
   * from its middle, for `room` (null: none); `reduced` stops the bars from easing.
   */
  frame(scene, half, room, reduced) {
    const back = scene.walls?.[0];
    if (!room || !Number.isFinite(half) || (back && !back.mesh.visible)) { this.hide(); return; }
    const rows = this.fill(room.topics);
    const at = boardPlacement(topicScreen(half).map(p => scene.project(...p)), scene.size, rows.length);
    if (!at) { this.hide(); return; }
    this.screen = topicScreen(half, BIG_SCREEN).map(p => scene.project(...p));
    const style = this.node.style;
    style.transform = at.transform;
    style.width = `${at.w}px`;
    style.height = `${at.h}px`;
    style.fontSize = `${Math.floor(at.font * 10) / 10}px`;
    this.node.classList.toggle('w3d-board-compact', at.compact);
    if (rows.length) Array.from(this.list.children, (item, i) => { item.hidden = i >= at.shown; });
    this.more.hidden = !at.more;
    this.more.textContent = at.more ? `+${at.more} more` : '';
    this.node.classList.toggle('w3d-board-still', !!reduced);
    this.node.hidden = false;
  }

  hide() {
    this.node.hidden = true;
    this.point(false);
  }

  /** Whether the stage point `at` is on the big screen, while the topics are shown on it. */
  covers(at) {
    return !this.node.hidden && this.screen.every(Boolean) && inQuad(this.screen, at);
  }

  /** Light the panel's edge while the pointer is on the screen. */
  point(on) {
    this.node.classList.toggle('w3d-board-hover', on);
  }
}

/** A hall's topics as a window over the World's stage: each title whole, with its owner, progress
 * and note. It keeps the focus until its Close button, Escape or T closes it. */
export class TopicPanel {
  /** `before` is the stage's node the window goes in front of; `home` takes the focus back when
   * what had it is gone; `onToggle(open)` hears of every opening and closing. */
  constructor(before, { home, onToggle }) {
    const doc = before.ownerDocument;
    Object.assign(this, { doc, home, onToggle, key: null, opener: null });
    this.node = this.make('section', 'w3d-topics');
    this.node.setAttribute('role', 'dialog');
    this.node.setAttribute('aria-label', 'Active topics');
    this.node.setAttribute('tabindex', '-1');
    this.node.hidden = true;
    this.closer = this.make('button', 'w3d-btn w3d-close', '✕');
    this.closer.setAttribute('type', 'button');
    this.closer.setAttribute('aria-label', 'Close');
    this.closer.setAttribute('title', 'Close the list of topics (Esc)');
    this.closer.addEventListener('click', () => this.close());
    const head = this.make('div', 'w3d-topics-head');
    head.append(this.make('h2', 'w3d-topics-heading', 'Active topics'), this.closer);
    this.list = this.make('ol', 'w3d-topics-list');
    this.list.setAttribute('tabindex', '0');
    this.list.setAttribute('aria-label', 'Topics');
    this.node.append(head, this.list);
    this.node.addEventListener('keydown', e => this.press(e));
    before.before(this.node);
  }

  make(tag, cls, text) {
    const node = this.doc.createElement(tag);
    node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  get isOpen() {
    return !this.node.hidden;
  }

  open(topics) {
    this.opener = this.doc.activeElement;
    this.fill(topics);
    this.node.hidden = false;
    this.list.scrollTop = 0;
    this.closer.focus();
    this.onToggle(true);
  }

  /** Hide the window. The focus goes back to what had it, or to `home` when that is out of sight;
   * a focus that is already elsewhere stays where it is. */
  close(opts = {}) {
    if (!this.isOpen) return;
    const held = this.node.contains(this.doc.activeElement);
    this.node.hidden = true;
    this.onToggle(false, opts);
    if (!held) return;
    const back = this.opener, seen = back && this.home.contains(back) && back.getClientRects().length;
    (seen ? back : this.home).focus({ preventScroll: true });
  }

  /** Keys stay in the window: none of them walks or turns the World behind it. */
  press(e) {
    e.stopPropagation();
    const t = e.key.toLowerCase() === 't' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.repeat;
    if (e.key === 'Escape' || t) { e.preventDefault(); this.close(); return; }
    if (e.key !== 'Tab') return;
    e.preventDefault();
    const stops = [this.closer, this.list], at = stops.indexOf(e.target);
    stops[at < 0 ? 0 : (at + 1) % stops.length].focus();
  }

  /** Show `topics` (the room's list as the world state holds it). */
  fill(topics) {
    const rows = topicRows(topics), key = rowsKey(rows);
    if (key === this.key) return;
    this.key = key;
    if (!rows.length) {
      this.list.replaceChildren(this.make('li', 'w3d-topics-empty', 'No active topics'));
      return;
    }
    this.list.replaceChildren(...rows.map(r => {
      const item = this.make('li', 'w3d-topics-row'), progress = this.make('div', 'w3d-topics-progress');
      if (r.pct === null) progress.append(this.make('span', 'w3d-topics-none', 'No estimate'));
      else {
        const bar = this.make('span', 'w3d-topics-bar'), fill = this.make('span', 'w3d-topics-fill');
        fill.style.width = `${r.pct}%`;
        bar.append(fill);
        bar.setAttribute('role', 'progressbar');
        bar.setAttribute('aria-label', r.title);
        bar.setAttribute('aria-valuemin', '0');
        bar.setAttribute('aria-valuemax', '100');
        bar.setAttribute('aria-valuenow', String(r.pct));
        progress.append(bar, this.make('span', 'w3d-topics-pct', r.label));
      }
      item.append(this.make('h3', 'w3d-topics-title', r.title), this.make('div', 'w3d-topics-owner', r.owner), progress);
      if (r.note) item.append(this.make('p', 'w3d-topics-note', r.note));
      return item;
    }));
  }
}

/**
 * The dashboard room page's list of `topics`, as HTML: each topic's title, owner, progress (a bar
 * and its %, or "No estimate") and note, and with `closable` a Close button
 * (`data-act="closetopic"`, `data-topic` its id). `esc` escapes text for HTML; every text the
 * agents wrote goes through it.
 */
export function topicsHtml(topics, esc, closable) {
  const rows = topicRows(topics);
  if (!rows.length) return '<p class="muted">No active topics.</p>';
  const items = rows.map(r => {
    const progress = r.fill === null
      ? '<small class="muted">No estimate</small>'
      : `<span class="topic-bar" role="progressbar" aria-label="${esc(`Progress of ${r.title}`)}" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${r.pct}"`
        + ' style="display:inline-block;width:8em;height:0.6em;vertical-align:middle;border-radius:2px;overflow:hidden;background:rgba(127,127,127,0.25)">'
        + `<span style="display:block;height:100%;width:${r.pct}%;background:currentColor"></span></span> <small>${esc(r.label)}</small>`;
    const close = closable
      ? `<button class="btn btn-sm" type="button" data-act="closetopic" data-topic="${r.id}" data-confirm="${esc(`Close the topic "${r.title}" opened by ${r.owner}?`)}">Close</button>`
      : '';
    return `<li class="topic" data-topic-id="${r.id}"><span class="grow"><strong>${esc(r.title)}</strong> <small class="muted">by ${esc(r.owner)}</small>`
      + `<br>${progress}${r.note ? `<br><small class="muted">${esc(r.note)}</small>` : ''}</span>${close}</li>`;
  });
  return `<ul class="people topics">${items.join('')}</ul>`;
}
