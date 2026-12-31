// A room's active topics on the big screen of its hall: what each team is working on, who opened
// it, and how far along it is. The daemon keeps at most MAX_TOPICS per room and sends them in the
// event stream's snapshot and in `room` events (`change: "topics"`, and with `created`).
//
// The screen is drawn by halls.js; this lays an HTML panel on the part of it `topicScreen` names,
// because text reads far better as HTML than as 3D art. The panel has one size and layout, and each
// frame is turned and scaled onto the wall. The functions are pure (node-testable); `TopicBoard` is
// the only part that touches the DOM.
import { FOV } from './camera.js';
import { TILE } from './geo.js';

/** The most topics a room holds, and the longest title and note the daemon accepts. */
export const MAX_TOPICS = 8;
export const TITLE_CHARS = 120;
export const NOTE_CHARS = 200;
/** A screen covering less than a square half this wide and this high, in CSS pixels, is too small
 * to draw on. */
export const MIN_SCREEN_PX = 48;
/** The narrowest a row may be, in text sizes: owner, bar, % and gaps take about 13 (world.css),
 * and the title keeps the rest, at least about 9. */
export const MIN_ROW_EM = 22;
/** A row's height with its title on one line and on two, and the heading's with the panel's
 * padding, in text sizes (world.css). */
const ROW_EM = 1.5, WRAP_ROW_EM = 2.5, HEAD_EM = 2.1;
/** The pitch the screen is faced at, in radians: the camera cannot stand level. */
export const SCREEN_PITCH = 0.25;
/** The share of the free part of the stage that the faced screen fills. */
const FILL = 0.94;

/** The topics area of the big screen, in art units: across the back wall's face from the middle
 * (`left`, `right`) and up from the floor (`bottom`, `top`); `face` is how far the screen's face
 * stands out from the wall's inner side. halls.js draws the screen round it. */
export const TOPIC_AREA = { left: -24, right: 50, bottom: 17, top: 59, face: 2.6 };

/** The panel's own size in CSS pixels, before it is laid on the wall: the topics area's shape. */
export const BOARD = { width: (TOPIC_AREA.right - TOPIC_AREA.left) * 10, height: (TOPIC_AREA.top - TOPIC_AREA.bottom) * 10 };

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

/** The corners of the topics area in a hall whose walls stand `half` tiles from its middle, in
 * world coordinates (tiles): on the back wall, facing the room. */
export function topicScreen(half) {
  const z = -half + TOPIC_AREA.face / TILE, { left, right, bottom, top } = TOPIC_AREA;
  return [[left, bottom], [right, bottom], [right, top], [left, top]].map(([x, y]) => [x / TILE, y / TILE, z]);
}

/**
 * How the panel lies on a stage of `stage` `{ width, height }` CSS pixels, given the topics area's
 * corners as projected (`topicScreen`'s order; `{ x, y }` each, null behind the camera) and how
 * many `rows` it shows: `{ w, h, font, lines, m }`, its size and text size in its own pixels, the
 * lines a title may take (two where every row has room for two, else one) and the CSS `matrix()`
 * that puts its corners on the screen's. The camera is orthographic, so the screen is
 * always a parallelogram and one matrix fits it exactly. Null when the screen is out of sight,
 * seen from behind, or too small to draw on.
 */
export function boardLayout(corners, stage, rows) {
  if (!Array.isArray(corners) || corners.length < 4 || corners.some(c => !c || !Number.isFinite(c.x) || !Number.isFinite(c.y))) return null;
  const [bl, br, tr, tl] = corners, xs = corners.map(c => c.x), ys = corners.map(c => c.y);
  if (Math.max(...xs) < 0 || Math.max(...ys) < 0 || Math.min(...xs) > stage.width || Math.min(...ys) > stage.height) return null;
  const across = [tr.x - tl.x, tr.y - tl.y], down = [bl.x - tl.x, bl.y - tl.y];
  if (across[0] * down[1] - across[1] * down[0] < MIN_SCREEN_PX * MIN_SCREEN_PX / 2) return null;
  const { width: w, height: h } = BOARD;
  const shown = Math.max(1, rows), font = Math.min(h / (HEAD_EM + shown * ROW_EM), w / MIN_ROW_EM);
  const lines = (HEAD_EM + shown * WRAP_ROW_EM) * font <= h ? 2 : 1;
  return { w, h, font, lines, m: [across[0] / w, across[1] / w, down[0] / h, down[1] / h, tl.x, tl.y] };
}

/** Whether the stage point `{ x, y }` is on the panel as `layout` lays it. */
export function onBoard(layout, { x, y }) {
  const [a, b, c, d, e, f] = layout.m, det = a * d - b * c;
  const u = (d * (x - e) - c * (y - f)) / det, v = (a * (y - f) - b * (x - e)) / det;
  return u >= 0 && u <= layout.w && v >= 0 && v <= layout.h;
}

/**
 * The camera view that faces the screen of a hall of `half` tiles and fills with it what `panel`
 * `{ right, bottom }` leaves free of a stage of `stage` `{ width, height }` CSS pixels, with the
 * zoom inside `bounds` `{ minZoom, maxZoom }`.
 */
export function screenView(half, stage, panel, bounds) {
  const { left, right, bottom, top, face } = TOPIC_AREA;
  const halfTan = Math.tan((FOV * Math.PI) / 360), cos = Math.cos(SCREEN_PITCH), sin = Math.sin(SCREEN_PITCH);
  const perPxToFit = Math.max(((right - left) / TILE) / (Math.max(1, stage.width - panel.right) * FILL),
    (((top - bottom) / TILE) * cos) / (Math.max(1, stage.height - panel.bottom) * FILL));
  const zoom = Math.min(bounds.maxZoom, Math.max(bounds.minZoom, (perPxToFit * stage.height) / (2 * halfTan)));
  const perPx = (2 * zoom * halfTan) / stage.height;
  // The camera looks at a point of the floor: behind the wall, so that the screen is where the free
  // part's middle is.
  const y = (bottom + top) / 2 / TILE, below = (panel.bottom / 2) * perPx;
  return {
    x: (left + right) / 2 / TILE + (panel.right / 2) * perPx,
    z: -half + face / TILE - (y * cos - below) / sin,
    zoom, yaw: 0, pitch: SCREEN_PITCH,
  };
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
    this.node.append(this.head, this.list);
    before.before(this.node);
    this.key = null;
    this.at = null;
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
   * Lay the panel on the screen of the hall drawn by `scene`, whose walls stand `half` tiles
   * from its middle, for `room` (null: none); `reduced` stops the bars from easing.
   */
  frame(scene, half, room, reduced) {
    const back = scene.walls?.[0];
    if (!room || !Number.isFinite(half) || (back && !back.mesh.visible)) { this.hide(); return; }
    const rows = this.fill(room.topics);
    const at = boardLayout(topicScreen(half).map(p => scene.project(...p)), scene.size, rows.length);
    if (!at) { this.hide(); return; }
    this.at = at;
    const style = this.node.style;
    style.transform = `matrix(${at.m.map(v => +v.toFixed(5)).join(', ')})`;
    style.width = `${at.w}px`;
    style.height = `${at.h}px`;
    style.fontSize = `${at.font.toFixed(1)}px`;
    this.node.classList.toggle('w3d-board-still', !!reduced);
    this.node.classList.toggle('w3d-board-wrap', at.lines > 1);
    this.node.hidden = false;
  }

  hide() {
    this.node.hidden = true;
    this.at = null;
  }

  /** Whether the panel is shown at the stage point `at`. */
  covers(at) {
    return !!this.at && onBoard(this.at, at);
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
