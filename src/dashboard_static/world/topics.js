// A room's active topics on the big screen of its hall: what each team is working on, who opened
// it, and how far along it is. The daemon keeps at most MAX_TOPICS per room and sends them in the
// event stream's snapshot and in `room` events (`change: "topics"`, and with `created`).
//
// The screen is drawn by halls.js; this lays an HTML panel over the part of it `topicScreen` names,
// projected each frame, because text reads far better as HTML than as 3D art. The functions are
// pure (node-testable); `TopicBoard` is the only part that touches the DOM.
import { TILE } from './geo.js';

/** The most topics a room holds, and the longest title and note the daemon accepts. */
export const MAX_TOPICS = 8;
export const TITLE_CHARS = 120;
export const NOTE_CHARS = 200;
/** The panel's text size in CSS pixels: never smaller (it grows past the screen instead), never
 * larger. */
export const MIN_FONT_PX = 10;
export const MAX_FONT_PX = 18;
/** Below this projected width the screen is too far away to read: the panel hides. */
export const MIN_SCREEN_PX = 48;
/** The panel's width at the smallest text size, when the screen is narrower. */
export const MIN_BOARD_PX = 240;
/** The narrowest a row may be, in text sizes: owner, bar, % and gaps take about 13 (world.css),
 * and the title keeps the rest, at least about 9. */
export const MIN_ROW_EM = 22;
/** A row's height, and the heading's with the panel's padding, in text sizes (world.css). */
const ROW_EM = 1.5, HEAD_EM = 2.1;

/** The topics area of the big screen, in art units: across the back wall's face from the middle
 * (`left`, `right`) and up from the floor (`bottom`, `top`); `face` is how far the screen's face
 * stands out from the wall's inner side. halls.js draws the screen round it. */
export const TOPIC_AREA = { left: -24, right: 50, bottom: 17, top: 59, face: 2.6 };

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
 * Where the panel goes on a stage of `stage` `{ width, height }` CSS pixels, given the topics
 * area's corners as projected (`{ x, y }` each, null behind the camera) and how many `rows` it
 * shows: `{ x, y, w, h, font }` (left, top, size and text size in CSS pixels), or null when the
 * screen is out of sight or too far away to read. The text fills the screen between MIN_FONT_PX
 * and MAX_FONT_PX, and is never so large that a row is narrower than MIN_ROW_EM text sizes; where it would be smaller the panel grows past the screen, up from its
 * bottom edge and out from its middle, so it stays readable.
 */
export function boardLayout(corners, stage, rows) {
  if (!Array.isArray(corners) || corners.length < 2 || corners.some(c => !c || !Number.isFinite(c.x) || !Number.isFinite(c.y))) return null;
  const xs = corners.map(c => c.x), ys = corners.map(c => c.y);
  const left = Math.min(...xs), right = Math.max(...xs), top = Math.min(...ys), bottom = Math.max(...ys);
  const w0 = right - left, h0 = bottom - top;
  if (w0 < MIN_SCREEN_PX || h0 <= 0) return null;
  if (right < 0 || bottom < 0 || left > stage.width || top > stage.height) return null;
  const ems = HEAD_EM + Math.max(1, rows) * ROW_EM;
  const font = Math.min(MAX_FONT_PX, h0 / ems, w0 / MIN_ROW_EM);
  if (font >= MIN_FONT_PX) return { x: left, y: top, w: w0, h: h0, font };
  const h = MIN_FONT_PX * ems, w = Math.max(w0, MIN_BOARD_PX, MIN_FONT_PX * MIN_ROW_EM), mid = (left + right) / 2;
  return { x: mid - w / 2, y: bottom - h, w, h, font: MIN_FONT_PX };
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
   * Lay the panel over the screen of the hall drawn by `scene`, whose walls stand `half` tiles
   * from its middle, for `room` (null: none); `reduced` stops the bars from easing.
   */
  frame(scene, half, room, reduced) {
    const back = scene.walls?.[0];
    if (!room || !Number.isFinite(half) || (back && !back.mesh.visible)) { this.hide(); return; }
    const rows = this.fill(room.topics);
    const at = boardLayout(topicScreen(half).map(p => scene.project(...p)), scene.size, rows.length);
    if (!at) { this.hide(); return; }
    const style = this.node.style;
    style.transform = `translate(${Math.round(at.x)}px, ${Math.round(at.y)}px)`;
    style.width = `${Math.round(at.w)}px`;
    style.height = `${Math.round(at.h)}px`;
    style.fontSize = `${at.font.toFixed(1)}px`;
    this.node.classList.toggle('w3d-board-still', !!reduced);
    this.node.hidden = false;
  }

  hide() {
    this.node.hidden = true;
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
