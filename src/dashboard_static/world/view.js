// The World view: the chat drawn as a 32-bit role-playing game. The island ("god mode") has a
// building per room and a sprite per agent; a room's hall has its members around a table with
// speech bubbles; the Operator (the crowned figure) walks about and speaks through the
// dashboard's existing signed endpoints.
//
// Data comes from feed.js (live stream, or the polled APIs), goes through state.js, and is
// drawn by scene.js. Everything that comes from the chat (names, texts) reaches the page
// through textContent only.
import { OrbitCamera } from './camera.js';
import { WorldScene, linear } from './scene.js';
import { createWorld, reduce, drainEffects, perMinute, quietFor, homeRoom, lower } from './state.js';
import { layoutRooms, standingSpots, tableRadius, seedOf, PLAZA } from './layout.js';
import { BubbleQueue, LINE_PX, maxBubbleLines } from './bubbles.js';
import { parseInput, requestFor, HELP } from './commands.js';
import { Feed } from './feed.js';
import { avatarFor } from './avatar.js';
import { buildHud, drawMinimap, paintAvatar, paintHead, el, Blips } from './hud.js';
import { agentActions, confirmCopy, actionRequest, resultText, failureText, describeAgent, holdsResult } from './agentmenu.js';

/** Drawn pixels per CSS pixel while the CRT is on. */
const RETRO_RATIO = 0.5;
const MAX_LABELS = 40;
const ATLAS_COLUMNS = 64;
/** Roof colours of the island, picked per room from a hash of its name. */
const ROOFS = [0xb8403a, 0x3a62b8, 0x2f8a4a, 0x8a3ab8, 0x2a9a9a, 0xc0702a, 0xa83a78, 0x5a7a2a, 0x3a3ab0, 0x9a8a2a];
const WALK_SPEED = 7;
const OP_FLAGS = 1 | 2;

export function hasWebGL2() {
  try {
    const gl = document.createElement('canvas').getContext('webgl2');
    gl?.getExtension('WEBGL_lose_context')?.loseContext();
    return !!gl;
  } catch {
    return false;
  }
}

/** Show the World in `root`. `api(path, opts)` is the dashboard's JSON fetch. */
/**
 * Where a bubble `w`×`h` centred at `x` goes: at `want` (its bottom edge) if that covers no bubble
 * in `placed` (`{x, y, w, h}`, y the bottom edge), else the free spot just above or below one of
 * them nearest to `want`, inside [`top`, `bottom`]. With no free spot it stays at `want`.
 */
function freeSpot(placed, x, w, h, want, top, bottom) {
  const covers = y => placed.some(r => x - w / 2 < r.x + r.w / 2 + 4 && r.x - r.w / 2 < x + w / 2 + 4 && y - h < r.y + 10 && r.y - r.h < y + 10);
  const fits = y => y - h >= top && y <= bottom;
  const start = Math.min(bottom, Math.max(top + h, want));
  if (!covers(start)) return start;
  const spots = placed.flatMap(r => [r.y - r.h - 12, r.y + h + 12]).filter(y => fits(y) && !covers(y));
  spots.sort((a, b) => Math.abs(a - want) - Math.abs(b - want));
  return spots[0] ?? start;
}

export function mount(root, { api, room = null }) {
  const view = new WorldView(root, api);
  view.start(room);
  return view;
}

const two = n => String(n).padStart(2, '0');
function clock(ts) {
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? '' : `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}

class WorldView {
  constructor(root, api) {
    this.root = root;
    this.api = api;
    this.stop = new AbortController();
    this.world = createWorld();
    this.orbit = new OrbitCamera();
    this.mode = 'island';
    this.hall = null;
    this.layoutKey = '';
    this.plots = [];
    this.plotIndex = new Map();
    this.spriteOf = new Map();
    this.spriteAt = [];
    this.opSprite = -1;
    // Where each agent stood when last placed (kept after it goes, for its fade-out), and the
    // agent action card when open: `{ key, name, view, pending, info }`.
    this.spots = new Map();
    this.card = null;
    this.atlasCell = new Map();
    this.focus = -1;
    this.hover = null;
    this.held = new Set();
    this.op = { x: 0, z: PLAZA * 0.4 };
    this.bubbles = new BubbleQueue();
    this.bubbleNodes = new Map();
    this.labelNodes = [];
    this.echoes = [];
    this.lastCrier = -1e9;
    this.followed = null;
    this.dIndex = -1;
    this.scrubAt = null;
    this.time = 0;
    this.frames = [];
    this.stats = { fps: 0, frameMs: 0, rooms: 0, agents: 0, sprites: 0 };
    this.blips = new Blips();
    const motion = matchMedia('(prefers-reduced-motion: reduce)');
    // The dashboard's CRT and Motion switches are data attributes of <html> (theme retro.js),
    // stored under mentis-crt and mentis-motion; read the storage too if the page has none.
    const display = () => {
      const { crt, motion: wanted } = document.documentElement.dataset;
      const stored = key => { try { return localStorage.getItem(key); } catch { return null; } };
      const crtOn = (crt ?? stored('mentis-crt') ?? 'on') !== 'off';
      const motionOn = (wanted ?? stored('mentis-motion') ?? 'on') !== 'off';
      this.reduced = this.orbit.instant = motion.matches || !motionOn;
      this.retro = crtOn;
    };
    display();
    const changed = () => { display(); this.resize(); };
    motion.addEventListener('change', changed, { signal: this.stop.signal });
    const switches = new MutationObserver(changed);
    switches.observe(document.documentElement, { attributes: true, attributeFilter: ['data-crt', 'data-motion'] });
    this.stop.signal.addEventListener('abort', () => switches.disconnect());
  }

  // ── Life ─────────────────────────────────────────────────────────────────

  start(room) {
    const d = this.dom = buildHud(this.root, {
      goTo: key => this.enterRoom(key),
      follow: key => this.setFollow(key),
      back: () => this.leaveRoom(),
      speak: () => this.openSay(),
      dialog: () => this.toggleDialog(),
      sound: () => this.toggleSound(),
      help: on => this.toggleHelp(on),
      send: text => this.send(text),
      scrub: at => this.scrub(at),
    });
    if (!hasWebGL2()) {
      this.status('This browser has no WebGL 2, which the World needs. The Rooms page shows everything.', true);
      return;
    }
    try {
      this.scene = new WorldScene(d.canvas);
    } catch (e) {
      this.status('The 3D view could not start: ' + e.message, true);
      return;
    }
    this.scene.setMode('island');
    this.atlas = document.createElement('canvas');
    this.watchContext();
    this.bindInput();
    const observer = new ResizeObserver(() => this.resize());
    observer.observe(d.stage);
    this.stop.signal.addEventListener('abort', () => observer.disconnect());
    this.resize();
    this.pendingRoom = room;
    this.feed = new Feed({
      api: path => this.api(path),
      onEvent: (event, replay) => this.onEvent(event, replay),
      onMode: mode => this.showMode(mode),
    });
    this.feed.start();
    this.last = performance.now();
    this.request = requestAnimationFrame(t => this.frame(t));
    this.orbit.jump({ x: 0, z: 0, zoom: 70, yaw: 0.55, pitch: 0.82 });
    d.root.focus({ preventScroll: true });
    window.__mentisWorld = this;
  }

  dispose() {
    this.stop.abort();
    cancelAnimationFrame(this.request);
    this.feed?.stop();
    this.scene?.dispose();
    this.blips.dispose();
    this.dom?.root.remove();
    if (window.__mentisWorld === this) delete window.__mentisWorld;
  }

  status(text, fatal = false) {
    const s = this.dom.status;
    s.hidden = !text;
    s.replaceChildren();
    if (!text) return;
    s.append(el('p', { text }));
    if (fatal) s.append(el('p', {}, el('a', { href: '#rooms', text: 'Open the Rooms page' })));
  }

  watchContext() {
    const { canvas } = this.dom, { signal } = this.stop;
    canvas.addEventListener('webglcontextlost', e => {
      e.preventDefault();
      this.lost = true;
      this.status('The graphics context was lost. Waiting for the browser to restore it…');
    }, { signal });
    canvas.addEventListener('webglcontextrestored', () => {
      this.scene.abandon();
      const fresh = el('canvas', { class: 'w3d-canvas', 'aria-hidden': 'true' });
      canvas.replaceWith(fresh);
      this.dom.canvas = fresh;
      this.scene = new WorldScene(fresh);
      this.watchContext();
      this.lost = false;
      this.status(null);
      this.layoutKey = '';
      this.atlasCell.clear();
      this.rebuild(true);
      this.resize();
    }, { signal });
  }

  showMode(mode) {
    const text = { live: 'Live', polling: 'Polling', offline: 'Offline' }[mode] || mode;
    this.dom.mode.textContent = text;
    this.dom.mode.dataset.mode = mode;
    this.dom.mode.title = mode === 'live' ? 'Live event stream' : mode === 'polling' ? 'The live stream is not available: polling the dashboard every few seconds' : 'The daemon does not answer';
  }

  // ── Events ───────────────────────────────────────────────────────────────

  onEvent(event, replay) {
    // A `resync` only marks the model stale: the stream sends a fresh snapshot right after it.
    reduce(this.world, event, performance.now(), replay);
    if (this.world.shape !== this.seenShape) this.shapeDirty = true;
  }

  // ── Building the scene from the model ────────────────────────────────────

  /** Recompute plots, sprites and icons when rooms, membership or presence changed. */
  rebuild(force = false) {
    const w = this.world;
    this.seenShape = w.shape;
    this.shapeDirty = false;
    const rooms = [...w.rooms.values()];
    const key = rooms.map(r => `${r.key}:${r.members.length}:${+r.private}${+r.secure}${+r.paused}`).join('|');
    if (key !== this.layoutKey || force) {
      this.layoutKey = key;
      const { plots, radius } = layoutRooms(rooms.map(r => ({ name: r.name, members: r.members.length })));
      this.radius = radius;
      this.plots = [];
      this.plotIndex = new Map();
      for (const r of rooms.sort((a, b) => (a.key < b.key ? -1 : 1))) {
        const p = plots.get(r.key);
        if (!p) continue;
        this.plotIndex.set(r.key, this.plots.length);
        this.plots.push({ ...p, key: r.key, name: r.name, private: r.private, secure: r.secure, paused: r.paused, height: 1.6 + p.side * 0.38 });
      }
      this.orbit.setBounds(radius + 6, 8, Math.max(80, radius * 3.2));
      // The first time, show the whole island.
      if (!this.fitted && rooms.length) {
        this.fitted = true;
        if (this.mode === 'island') this.orbit.jump({ x: 0, z: 0, zoom: Math.max(40, radius * 2.5 * this.narrow()), yaw: 0.55, pitch: 0.82 });
      }
      if (this.mode === 'island') this.pushIsland();
      this.fillRoomList();
    }
    this.placeAgents();
    if (this.pendingRoom && w.rooms.size) {
      const wanted = this.pendingRoom;
      this.pendingRoom = null;
      this.enterRoom(lower(wanted));
    }
  }

  pushIsland() {
    const s = this.scene;
    if (!s) return;
    s.setMode('island');
    s.u.uIsland.value = this.radius;
    s.u.uPlaza.value = PLAZA;
    s.setBuildings(this.plots.map((p, i) => ({
      x: p.x, z: p.z, side: p.side, height: p.height,
      color: linear(ROOFS[seedOf(p.name) % ROOFS.length]),
      glow: 0, flags: (p.private ? 1 : 0) | (p.paused ? 2 : 0) | (p.secure ? 4 : 0), phase: (seedOf(p.name) % 997) / 997, index: i,
    })));
    const icons = [];
    for (const p of this.plots) {
      const top = p.height + p.side * (p.secure ? 0.06 : 0.42) + 0.9;
      if (p.secure) icons.push({ at: [p.x, top, p.z], kind: 5, size: 1.1 });
      else if (p.private) icons.push({ at: [p.x, top, p.z], kind: 4, size: 1.0 });
      if (p.paused) icons.push({ at: [p.x, p.height * 0.55, p.z + p.side / 2 + 0.6], kind: 6, size: 1.1 });
    }
    s.setIcons(icons);
  }

  /** The atlas cell of an agent's head; draws new heads, grows the atlas when full. */
  cellOf(agent, operator) {
    const key = (operator ? '!' : '') + agent;
    let cell = this.atlasCell.get(key);
    if (cell !== undefined) return cell;
    cell = this.atlasCell.size;
    this.atlasCell.set(key, cell);
    const rows = Math.ceil((cell + 1) / ATLAS_COLUMNS);
    const g0 = this.atlas.getContext('2d', { willReadFrequently: true });
    if (this.atlas.height < rows * 7 || this.atlas.width !== ATLAS_COLUMNS * 7) {
      const old = this.atlas.width ? g0.getImageData(0, 0, this.atlas.width, this.atlas.height) : null;
      this.atlas.width = ATLAS_COLUMNS * 7;
      this.atlas.height = Math.max(7, 2 ** Math.ceil(Math.log2(rows))) * 7;
      if (old) this.atlas.getContext('2d').putImageData(old, 0, 0);
    }
    paintHead(this.atlas.getContext('2d'), cell % ATLAS_COLUMNS, Math.floor(cell / ATLAS_COLUMNS), agent, operator);
    this.atlasDirty = true;
    return cell;
  }

  spriteFor(agent, x, z, extra = 0, y = 0) {
    const operator = agent.operator;
    const a = avatarFor(agent.name, operator);
    const flags = (agent.listening || operator ? 1 : 0) | (operator ? 2 : 0) | (agent.shared ? 4 : 0) | extra;
    return { x, y, z, cell: this.cellOf(agent.key, operator), flags, phase: (a.hash % 1000) / 1000, color: linear(a.rgb), key: agent.key };
  }

  /** Where every agent stands now: around its home building, on the plaza, or in the hall. */
  placeAgents() {
    const s = this.scene;
    if (!s) return;
    const w = this.world;
    const list = [];
    if (this.mode === 'island') {
      const groups = new Map(), loose = [];
      for (const a of w.agents.values()) {
        if (a.operator) continue;
        const home = homeRoom(a);
        if (home && this.plotIndex.has(home)) {
          if (!groups.has(home)) groups.set(home, []);
          groups.get(home).push(a);
        } else loose.push(a);
      }
      for (const [key, members] of groups) {
        const plot = this.plots[this.plotIndex.get(key)];
        members.sort((x, y) => (x.key < y.key ? -1 : 1));
        const spots = standingSpots(plot, members.length);
        members.forEach((a, i) => list.push(this.spriteFor(a, spots[i][0], spots[i][1])));
      }
      loose.sort((x, y) => (x.key < y.key ? -1 : 1));
      loose.forEach((a, i) => {
        const ring = Math.floor(i / 14), k = i % 14;
        const r = PLAZA - 1.2 - ring * 0.9, ang = (k / 14) * Math.PI * 2 + ring * 0.3;
        list.push(this.spriteFor(a, Math.cos(ang) * Math.max(0.8, r), Math.sin(ang) * Math.max(0.8, r)));
      });
    } else {
      const room = w.rooms.get(this.hall);
      const seated = (room?.members || []).filter(m => !w.agents.get(lower(m))?.operator).sort((x, y) => (lower(x) < lower(y) ? -1 : 1));
      const tr = tableRadius(seated.length);
      seated.forEach((name, i) => {
        const a = w.agents.get(lower(name));
        if (!a) return;
        const ang = Math.PI / 2 + ((i + 0.5) / Math.max(1, seated.length)) * Math.PI * 2;
        const r = tr + 0.75;
        list.push(this.spriteFor(a, Math.cos(ang) * r, Math.sin(ang) * r, 8 | (a.listening ? 0 : 16)));
      });
    }
    const operator = w.operator ? w.agents.get(lower(w.operator)) : null;
    if (operator) list.push(this.spriteFor(operator, this.op.x, this.op.z));
    this.spriteAt = list;
    this.spriteOf = new Map(list.map((sp, i) => [sp.key, i]));
    for (const sp of list) this.spots.set(sp.key, [sp.x, sp.y ?? 0, sp.z]);
    this.opSprite = operator ? list.length - 1 : -1;
    if (this.atlasDirty) { s.setAtlas(this.atlas, ATLAS_COLUMNS, this.atlas.height / 7); this.atlasDirty = false; }
    s.setSprites(list);
    this.stats.rooms = w.rooms.size;
    this.stats.agents = w.agents.size;
    this.stats.sprites = list.length;
    this.dom.counts.textContent = `${w.rooms.size} rooms · ${w.agents.size} agents`;
    this.fillFollowList();
  }

  fillRoomList() {
    const sel = this.dom.rooms;
    const rooms = [...this.world.rooms.values()].sort((a, b) => (a.key < b.key ? -1 : 1));
    sel.replaceChildren(el('option', { value: '', text: 'Go to room…' }),
      ...rooms.map(r => el('option', { value: r.key, text: `#${r.name}${r.secure ? ' (sealed)' : r.paused ? ' (paused)' : r.private ? ' (private)' : ''}` })));
  }

  fillFollowList() {
    const sel = this.dom.follow;
    const names = [...this.world.agents.values()].filter(a => !a.operator).map(a => a.name).sort((a, b) => (lower(a) < lower(b) ? -1 : 1));
    const key = names.join('|');
    if (key === this.followKey) return;
    this.followKey = key;
    sel.replaceChildren(el('option', { value: '', text: 'Follow agent…' }), ...names.map(n => el('option', { value: lower(n), text: n })));
    sel.value = this.followed ?? '';
  }

  // ── Rooms: entering and leaving ──────────────────────────────────────────

  enterRoom(key) {
    this.closeCard();
    const room = this.world.rooms.get(key);
    if (!room) { this.toast(`#${key} is gone.`, false); return; }
    if (room.secure) {
      this.toast(`#${room.name} is a sealed vault: end-to-end encrypted. The World shows that it exists and how busy it is, never what is said.`, false);
      const i = this.plotIndex.get(key);
      if (i !== undefined) { this.focus = i; this.orbit.flyTo({ x: this.plots[i].x, z: this.plots[i].z, zoom: 22 }); }
      return;
    }
    this.mode = 'hall';
    this.hall = key;
    this.followed = null;
    this.dom.follow.value = '';
    this.bubbles.clear();
    for (const n of this.bubbleNodes.values()) n.remove();
    this.bubbleNodes.clear();
    this.scrubAt = null;
    this.dIndex = -1;
    const seated = room.members.filter(m => !this.world.agents.get(lower(m))?.operator).length;
    const tr = tableRadius(seated);
    this.hallHalf = Math.ceil(tr + 4);
    this.op = { x: 0, z: this.hallHalf - 1.6 };
    this.buildHall(room, tr);
    this.placeAgents();
    this.orbit.setBounds(this.hallHalf, 6, this.hallHalf * 8);
    this.orbit.jump({ x: 0, z: 0.8, zoom: this.hallHalf * 2.1 * this.narrow(), yaw: 0, pitch: 0.78 });
    this.scene.clearFx();
    this.feed?.focusRoom(room.name);
    this.dom.place.textContent = `#${room.name}`;
    this.dom.back.hidden = false;
    this.dom.log.hidden = false;
    this.dom.scrub.hidden = false;
    for (const n of this.labelNodes) n.hidden = true;
    this.announce(`Entered #${room.name}: ${room.members.length} members. Tab opens the conversation, Enter speaks, Escape goes back.`);
    try { history.replaceState(null, '', `#world/${encodeURIComponent(room.name)}`); } catch { /* sandboxed */ }
  }

  buildHall(room, tr) {
    const s = this.scene, H = this.hallHalf;
    s.setMode('hall');
    s.u.uIsland.value = H;
    s.u.uPlaza.value = tr + 1.6;
    const roof = linear(ROOFS[seedOf(room.name) % ROOFS.length]);
    s.u.uCarpet.value.set(roof[0] * 0.8, roof[1] * 0.8, roof[2] * 0.8);
    const wall = linear(0x4a4258), wood = linear(0x9a6a36), dark = linear(0x4a2a12), gold = linear(0xc89a2a);
    const T = 0.7, WH = 3.2, door = 1.6;
    const boxes = [
      { x: 0, z: -H, sx: H * 2 + T, sy: WH, sz: T, color: wall },
      { x: -H, z: 0, sx: T, sy: WH, sz: H * 2 + T, color: wall },
      { x: H, z: 0, sx: T, sy: WH, sz: H * 2 + T, color: wall },
      { x: -(H + door) / 2, z: H, sx: H - door, sy: WH, sz: T, color: wall },
      { x: (H + door) / 2, z: H, sx: H - door, sy: WH, sz: T, color: wall },
    ];
    // Banners in the room's colour on the back wall, torches between them.
    for (let i = -2; i <= 2; i++) {
      boxes.push({ x: i * (H / 2.6), z: -H + T / 2 + 0.06, sx: 0.9, sy: 2.2, sz: 0.12, color: roof });
      if (i < 2) boxes.push({ x: (i + 0.5) * (H / 2.6), z: -H + T / 2 + 0.12, sx: 0.18, sy: 1.9, sz: 0.18, color: gold });
    }
    const rounds = [{ x: 0, z: 0, sx: tr * 2, sy: 0.85, sz: tr * 2, color: dark }, { x: 0, z: 0, sx: tr * 2 - 0.35, sy: 0.9, sz: tr * 2 - 0.35, color: wood }];
    s.setProps(boxes, rounds);
    s.setIcons([]);
  }

  leaveRoom() {
    if (this.mode !== 'hall') return;
    const key = this.hall;
    this.mode = 'island';
    this.hall = null;
    this.closeCard();
    this.spots.clear();
    this.closeDialog();
    this.bubbles.clear();
    for (const n of this.bubbleNodes.values()) n.remove();
    this.bubbleNodes.clear();
    this.feed?.focusRoom(null);
    const i = this.plotIndex.get(key);
    const p = i !== undefined ? this.plots[i] : null;
    this.op = p ? { x: p.x, z: p.z + p.side / 2 + 1.4 } : { x: 0, z: PLAZA * 0.4 };
    this.focus = i ?? -1;
    this.scene.clearFx();
    this.pushIsland();
    this.placeAgents();
    this.orbit.setBounds(this.radius + 6, 8, Math.max(80, this.radius * 3.2));
    this.orbit.jump({ x: this.op.x, z: this.op.z, zoom: 34 * this.narrow(), yaw: 0, pitch: 0.8 });
    this.dom.place.textContent = 'The island';
    this.dom.back.hidden = true;
    this.dom.log.hidden = true;
    this.dom.scrub.hidden = true;
    this.dom.hint.hidden = true;
    this.announce('Back on the island.');
    try { history.replaceState(null, '', '#world'); } catch { /* sandboxed */ }
  }

  // ── Effects ──────────────────────────────────────────────────────────────

  spritePos(name, lift = 1.6) {
    const i = this.spriteOf.get(lower(name));
    if (i === undefined) return null;
    const sp = this.spriteAt[i];
    const a = this.scene.sprites.arrays.aPlace;
    return [a[i * 4], (sp.y ?? 0) + lift, a[i * 4 + 2]];
  }

  playEffects() {
    const fx = drainEffects(this.world);
    if (!fx.length || !this.scene) return;
    const now = this.time, quick = this.reduced;
    for (const e of fx) {
      if (e.type === 'bubble') { this.noticeBroadcast(e); this.onBubble(e); continue; }
      if (e.type === 'complete') { if (this.mode === 'hall' && e.room === this.hall) this.onComplete(e); continue; }
      if (e.type === 'gone' || (e.type === 'leave' && this.mode === 'hall' && e.room === this.hall)) { this.fadeOut(e.agent, now, quick); continue; }
      if (this.mode !== 'island') continue;
      if (e.type === 'spark') {
        const i = this.plotIndex.get(e.room);
        if (i === undefined) continue;
        const p = this.plots[i];
        const from = this.spritePos(e.from) ?? [0, 1.5, 0];
        const color = linear(avatarFor(e.from, lower(e.from) === lower(this.world.operator)).rgb);
        const flight = quick ? 0.25 : 0.95;
        this.scene.addFx({ from, to: [p.x, 1.0, p.z + p.side / 2], start: now, duration: flight, kind: 0, arc: quick ? 0 : 1.6, size: 0.45, color });
        this.scene.addFx({ from: [p.x, 0, p.z], to: [p.x, 0, p.z], start: now + flight, duration: quick ? 0.3 : 0.9, kind: 2, size: p.side * 0.95, color });
        if (this.blips.on) this.blips.play(avatarFor(e.from, false).colour);
      } else if (e.type === 'plane') {
        const from = this.spritePos(e.from) ?? [0, 1.5, 0];
        const to = (e.to && this.spritePos(e.to)) || [0, 1.5, 0];
        this.scene.addFx({ from, to, start: now, duration: quick ? 0.3 : 1.7, kind: 1, arc: quick ? 0 : 3, size: 0.7, color: [0.8, 0.9, 1.0] });
        if (this.blips.on) this.blips.play(0, 'plane');
      } else if (e.type === 'crier') {
        if (now - this.lastCrier < 4) continue;
        this.crier(e.body);
      }
    }
  }

  /** An agent left the hall or the roster: a puff where it stood, and its card closes. */
  fadeOut(name, now, quick) {
    const key = lower(name);
    const at = this.spots.get(key);
    if (this.card?.key === key && this.card.view !== 'busy') this.closeCard();
    if (!at) return;
    const color = linear(avatarFor(name, false).rgb);
    this.scene.addFx({ from: [at[0], 0.05, at[2]], to: [at[0], 0.05, at[2]], start: now, duration: quick ? 0.3 : 1.1, kind: 2, size: 1.3, color });
    this.scene.addFx({ from: [at[0], at[1] + 1.2, at[2]], to: [at[0], at[1] + 3.4, at[2]], start: now, duration: quick ? 0.3 : 1.2, kind: 0, arc: 0, size: 0.55, color });
  }

  /**
   * The stream reports a broadcast as one room message per room: the operator saying the same
   * thing in three rooms or more within two seconds rings the town crier once.
   */
  noticeBroadcast(e) {
    if (lower(e.from) !== lower(this.world.operator)) return;
    const now = this.time, key = e.body ?? '';
    this.recentOp = (this.recentOp ?? []).filter(x => now - x.at < 2);
    this.recentOp.push({ at: now, room: e.room, key });
    const rooms = new Set(this.recentOp.filter(x => x.key === key).map(x => x.room));
    if (rooms.size >= 3 && now - this.lastCrier > 4 && this.mode === 'island') this.crier(e.body);
  }

  /** The town crier: a bell rings over every building and on the plaza. */
  crier(body) {
    const now = this.time;
    this.lastCrier = now;
    const quick = this.reduced, ring = quick ? 1.2 : 3.4;
    this.scene.addFx({ from: [0, 3.2, 0], to: [0, 3.2, 0], start: now, duration: ring, kind: 3, size: 1.6 });
    for (const p of this.plots) {
      if (p.secure) continue;
      const top = p.height + p.side * 0.42 + 1.6;
      this.scene.addFx({ from: [p.x, top, p.z], to: [p.x, top, p.z], start: now + (quick ? 0 : Math.hypot(p.x, p.z) * 0.012), duration: ring, kind: 3, size: 1.2 });
      this.scene.addFx({ from: [p.x, 0, p.z], to: [p.x, 0, p.z], start: now, duration: quick ? 0.5 : 1.6, kind: 2, size: p.side * 1.3, color: [1, 0.8, 0.3] });
    }
    if (this.blips.on) this.blips.play(0, 'crier');
    if (body) this.toast(`Town crier: ${body}`);
  }

  onBubble(e) {
    if (this.mode !== 'hall' || e.room !== this.hall || this.scrubAt !== null) return;
    const operator = lower(e.from) === lower(this.world.operator);
    if (operator) {
      // Our own message coming back: its bubble is already up.
      // The stream may carry only a preview (the first line, cut): match on its start.
      const head = typeof e.body === 'string' ? e.body.replace(/…$/, '').trim() : null;
      const at = this.echoes.findIndex(x => x.room === e.room && this.time - x.at < 15
        && (x.text === e.body || (head && x.text.replace(/\s+/g, ' ').startsWith(head.replace(/\s+/g, ' ')))));
      if (at >= 0) { this.echoes.splice(at, 1); return; }
    }
    this.bubbles.push({ ...e, operator }, performance.now());
    if (this.blips.on) this.blips.play(avatarFor(e.from, false).colour, operator ? 'operator' : 'say');
  }

  /** The room page brought a message whole: its open bubble shows all of it. */
  onComplete(e) {
    if (this.scrubAt !== null) return;
    this.bubbles.complete(e);
  }

  // ── The frame ────────────────────────────────────────────────────────────

  resize() {
    if (!this.scene) return;
    const { clientWidth: w, clientHeight: h } = this.dom.stage;
    if (!w || !h) return;
    this.scene.resize(w, h, this.retro ? RETRO_RATIO : Math.min(devicePixelRatio || 1, 2), this.retro);
    this.dom.canvas.classList.toggle('w3d-pixels', this.retro);
    this.orbit.aspect = w / h;
  }

  frame(now) {
    this.request = requestAnimationFrame(t => this.frame(t));
    if (!this.scene || this.lost || document.hidden) { this.last = now; return; }
    const dt = Math.min(0.1, Math.max(0, (now - this.last) / 1000));
    this.last = now;
    this.time += dt;
    const s = this.scene, u = s.u;
    if (this.shapeDirty) this.rebuild();
    this.walk(dt);
    if (this.followed && this.mode === 'island') {
      const p = this.spritePos(this.followed, 0);
      if (p) { this.orbit.goal.x = p[0]; this.orbit.goal.z = p[2]; this.orbit.constrain(this.orbit.goal); }
    }
    this.playEffects();
    this.orbit.update(dt);
    u.uTime.value = this.time;
    u.uReduced.value = this.reduced ? 1 : 0;
    u.uFocus.value = this.mode === 'island' ? this.focus : -1;
    if (now - (this.glowAt ?? 0) > 200) { this.glowAt = now; this.updateGlow(now); }
    s.aim(this.orbit, this.mode === 'island' ? this.radius ?? 30 : this.hallHalf ?? 10);
    s.render();
    if (this.mode === 'island') this.placeLabels(); else this.placeBubbles(now);
    if (now - (this.mapAt ?? 0) > 250) { this.mapAt = now; this.drawMap(); this.tick(); }
    if (this.pointer && now - (this.pickAt ?? 0) > 60) { this.pickAt = now; this.updateHover(); }
    this.measure(dt);
  }

  measure(dt) {
    this.frames.push(dt);
    if (this.frames.length > 120) this.frames.shift();
    const avg = this.frames.reduce((a, b) => a + b, 0) / this.frames.length;
    this.stats.fps = avg ? Math.round(1 / avg) : 0;
    this.stats.frameMs = +(avg * 1000).toFixed(2);
  }

  updateGlow(now) {
    if (this.mode !== 'island' || !this.plots.length) return;
    this.glows = this.glows?.length === this.plots.length ? this.glows : new Float32Array(this.plots.length);
    this.plots.forEach((p, i) => {
      const room = this.world.rooms.get(p.key);
      if (!room) return;
      const pm = perMinute(room, now), quiet = quietFor(room, now);
      const g = room.paused ? 0 : Math.max(Math.min(1, pm / 12), 0.9 * Math.exp(-quiet / 4));
      this.glows[i] = g;
      this.scene.setGlow(i, g);
    });
    this.scene.commitGlow();
  }

  // ── Walking the Operator ─────────────────────────────────────────────────

  walk(dt) {
    if (this.opSprite < 0) return;
    let f = 0, side = 0, turn = 0;
    const h = this.held;
    if (h.has('ArrowUp') || h.has('w')) f += 1;
    if (h.has('ArrowDown') || h.has('s')) f -= 1;
    if (h.has('ArrowLeft') || h.has('a')) side -= 1;
    if (h.has('ArrowRight') || h.has('d')) side += 1;
    if (h.has('q')) turn += 1;
    if (h.has('e')) turn -= 1;
    if (turn) { this.orbit.goal.yaw += turn * dt * 1.8; }
    const moving = f || side;
    const sp = this.spriteAt[this.opSprite];
    const flags = OP_FLAGS | (moving ? 32 : 0);
    if (sp.flags !== flags) { sp.flags = flags; this.scene.setSpriteFlags(this.opSprite, flags); this.spritesDirty = true; }
    if (moving) {
      this.followed = null;
      const len = Math.hypot(f, side), yaw = this.orbit.now.yaw;
      const step = (WALK_SPEED * dt) / len;
      const dx = (side * Math.cos(yaw) - f * Math.sin(yaw)) * step, dz = (-side * Math.sin(yaw) - f * Math.cos(yaw)) * step;
      const next = { x: this.op.x + dx, z: this.op.z + dz };
      if (this.mode === 'island') this.walkIsland(next); else this.walkHall(next);
      this.orbit.goal.x = this.op.x;
      this.orbit.goal.z = this.op.z;
      this.orbit.constrain(this.orbit.goal);
    }
    if (moving || this.spritesDirty) {
      this.scene.moveSprite(this.opSprite, this.op.x, 0, this.op.z);
      this.scene.commitSprites();
      this.spritesDirty = false;
    }
  }

  walkIsland(next) {
    if (Math.hypot(next.x, next.z) > this.radius + 1) return;
    for (let i = 0; i < this.plots.length; i++) {
      const p = this.plots[i], half = p.side / 2 + 0.25;
      if (Math.abs(next.x - p.x) < half && Math.abs(next.z - p.z) < half) {
        // Walking into the front door goes in; any other wall stops.
        if (next.z > p.z && Math.abs(next.x - p.x) < Math.max(0.6, p.side * 0.18) && this.op.z >= p.z + p.side / 2) {
          this.held.clear();
          this.enterRoom(p.key);
        }
        return;
      }
    }
    this.op = next;
  }

  walkHall(next) {
    const H = this.hallHalf, room = this.world.rooms.get(this.hall);
    if (next.z > H - 0.3 && Math.abs(next.x) < 1.4) { this.held.clear(); this.leaveRoom(); return; }
    if (Math.abs(next.x) > H - 0.6 || Math.abs(next.z) > H - 0.6) return;
    const seated = room ? room.members.filter(m => !this.world.agents.get(lower(m))?.operator).length : 0;
    const tr = tableRadius(seated);
    if (Math.hypot(next.x, next.z) < tr + 0.5) return;
    this.op = next;
    const near = Math.hypot(next.x, next.z) < tr + 1.8;
    this.dom.hint.hidden = !near;
    if (near) this.dom.hint.textContent = 'A: speak at the table';
  }

  // ── Labels, bubbles, minimap, hover ─────────────────────────────────────

  placeLabels() {
    const layer = this.dom.labels, s = this.scene;
    const { width, height } = s.size;
    const target = this.orbit.now;
    const order = this.plots.map((p, i) => [i, (p.x - target.x) ** 2 + (p.z - target.z) ** 2]).sort((a, b) => a[1] - b[1]);
    let used = 0;
    for (const [i] of order) {
      if (used >= MAX_LABELS) break;
      const p = this.plots[i];
      const at = s.project(p.x, p.height + p.side * 0.42 + (p.private || p.secure ? 2.1 : 1.2), p.z);
      if (!at || at.x < -60 || at.y < -20 || at.x > width + 60 || at.y > height + 20) continue;
      let node = this.labelNodes[used];
      if (!node) { node = el('div', { class: 'w3d-label' }); layer.append(node); this.labelNodes.push(node); }
      if (node.dataset.key !== p.key) {
        node.dataset.key = p.key;
        node.textContent = '#' + p.name;
        node.classList.toggle('w3d-label-secure', !!p.secure);
        node.classList.toggle('w3d-label-paused', !!p.paused);
      }
      node.hidden = false;
      node.style.transform = `translate(${Math.round(at.x)}px, ${Math.round(at.y)}px) translate(-50%, -100%)`;
      node.style.opacity = String(Math.max(0.35, Math.min(1, 40 / Math.max(1, at.depth) + 0.3)));
      used++;
    }
    for (let i = used; i < this.labelNodes.length; i++) this.labelNodes[i].hidden = true;
  }

  placeBubbles(now) {
    const s = this.scene;
    const shown = this.bubbles.frame(now, this.reduced);
    const alive = new Set();
    // A bubble's text shows whole lines only: at most 8, or 40% of the stage, then it scrolls.
    const maxText = maxBubbleLines(s.size.height) * LINE_PX;
    for (const b of shown) {
      alive.add(b.serial);
      let node = this.bubbleNodes.get(b.serial);
      if (!node) node = this.makeBubble(b);
      const text = node.lastChild;
      if (text.style.maxHeight !== `${maxText}px`) text.style.maxHeight = `${maxText}px`;
      // A long text types on past the visible lines and stays at its first line, to be read from
      // the start; the ▾ by the name says there is more.
      if (text.textContent !== b.shown) text.textContent = b.shown;
      node.classList.toggle('w3d-typing', b.typing);
      node.classList.toggle('w3d-scrolls', text.scrollHeight > text.clientHeight + 1);
      node.style.opacity = String(b.alpha);
      if (node.matches(':hover') || node.dataset.read) this.bubbles.keep(b.serial, now);
    }
    // Newest bubble of each speaker right over the head, older ones stacked above it by their
    // real heights, all kept inside the stage and below the replay bar; a bubble that would
    // cover one already placed moves up past it (or below it when there is no room above).
    const above = new Map();
    const placed = [];
    const top = this.bubbleTop();
    for (let i = shown.length - 1; i >= 0; i--) {
      const b = shown[i];
      const node = this.bubbleNodes.get(b.serial);
      const head = (lower(b.from) === lower(this.world.operator) && this.opSprite >= 0)
        ? [this.op.x, 2.4, this.op.z] : this.spritePos(b.from, 2.3) ?? [0, 2.6, this.hallHalf - 1];
      const at = s.project(...head);
      if (!at) { node.hidden = true; continue; }
      node.hidden = false;
      const key = lower(b.from);
      const lift = above.get(key) ?? 0;
      above.set(key, lift + node.offsetHeight + 12);
      const w = node.offsetWidth, h = node.offsetHeight;
      const x = Math.min(Math.max(at.x, w / 2 + 4), s.size.width - w / 2 - 4);
      const y = freeSpot(placed, x, w, h, Math.max(top + h, at.y - lift), top, s.size.height - 4);
      placed.push({ x, y, w, h });
      node.style.transform = `translate(${Math.round(x)}px, ${Math.round(y)}px) translate(-50%, -100%)`;
    }
    for (const [serial, node] of this.bubbleNodes) if (!alive.has(serial)) { node.remove(); this.bubbleNodes.delete(serial); }
  }

  /** The highest a bubble may reach in the stage: under the replay bar when it shows. */
  bubbleTop() {
    const bar = this.dom.scrub;
    if (!bar || bar.hidden) return 6;
    const stage = this.dom.bubbles.getBoundingClientRect();
    const r = bar.getBoundingClientRect();
    return Math.max(6, Math.round(r.bottom - stage.top) + 8);
  }

  /** A bubble's node: a button (click opens the conversation at its message) with the name and
   * a text box that scrolls a whole line per wheel notch. */
  makeBubble(b) {
    const text = el('span', { class: 'w3d-bubble-text' });
    const node = el('button', { type: 'button', class: `w3d-bubble w3d-bubble-${b.kind}`, tabindex: '-1' },
      el('span', { class: 'w3d-bubble-name', text: b.from }), text);
    node.addEventListener('click', () => this.openDialog(b.id));
    node.addEventListener('wheel', e => {
      if (text.scrollHeight <= text.clientHeight + 1) return;
      e.preventDefault();
      e.stopPropagation();
      this.scrollBubble(node, Math.sign(e.deltaY) || 1);
    }, { passive: false });
    this.dom.bubbles.append(node);
    this.bubbleNodes.set(b.serial, node);
    return node;
  }

  /** Scroll a bubble's text by `lines` whole lines; it then stays up while being read. */
  scrollBubble(node, lines) {
    const text = node.lastChild;
    const top = Math.round(text.scrollTop / LINE_PX) + lines;
    const last = Math.max(0, Math.round((text.scrollHeight - text.clientHeight) / LINE_PX));
    text.scrollTop = Math.max(0, Math.min(last, top)) * LINE_PX;
    node.dataset.read = '1';
  }

  /** PageUp/PageDown in a hall: scroll the bubble under the pointer, else the newest that scrolls. */
  scrollNewestBubble(lines) {
    const nodes = [...this.bubbleNodes.values()].filter(n => !n.hidden && n.classList.contains('w3d-scrolls'));
    const node = nodes.find(n => n.matches(':hover')) ?? nodes.at(-1);
    if (!node) return false;
    this.scrollBubble(node, lines);
    return true;
  }

  drawMap() {
    const canvas = this.dom.map;
    if (!canvas.clientWidth) return;
    if (this.mode !== 'island') { canvas.hidden = true; return; }
    canvas.hidden = false;
    const n = this.orbit.now;
    this.mapGeom = drawMinimap(canvas, {
      radius: this.radius ?? 30, plots: this.plots, glows: this.glows ?? [], focus: this.focus,
      operator: [this.op.x, this.op.z], view: [n.x, n.z, this.orbit.visibleWidth(), n.yaw], mode: this.mode,
    });
  }

  async updateHover() {
    const p = this.pointer;
    const hit = await this.scene.pick(p.x, p.y);
    if (hit === undefined || this.stop.signal.aborted) return;
    this.hover = hit;
    const u = this.scene.u.uHover.value;
    u.set(hit?.building ?? -1, hit?.agent ?? -1);
    this.showTip(hit, p);
  }

  showTip(hit, p) {
    const tip = this.dom.tip;
    if (!hit || this.card) { tip.hidden = true; this.dom.canvas.style.cursor = hit ? 'pointer' : ''; return; }
    this.dom.canvas.style.cursor = 'pointer';
    tip.replaceChildren();
    if (hit.building != null && this.mode === 'island') {
      const plot = this.plots[hit.building];
      const room = plot && this.world.rooms.get(plot.key);
      if (!room) { tip.hidden = true; return; }
      const flags = [room.secure ? 'sealed vault (end-to-end encrypted)' : null, room.private ? 'private' : 'public', room.paused ? 'paused' : null].filter(Boolean).join(' · ');
      tip.append(el('strong', { text: '#' + room.name }), el('div', { text: `${room.members.length} members · ${perMinute(room, performance.now())} msg/min` }), el('div', { class: 'w3d-tip-muted', text: flags }),
        el('div', { class: 'w3d-tip-muted', text: room.secure ? 'Its words stay inside.' : 'Click to walk in' }));
    } else if (hit.agent != null) {
      const sp = this.spriteAt[hit.agent];
      const a = sp && this.world.agents.get(sp.key);
      if (!a) { tip.hidden = true; return; }
      const rooms = [...a.rooms].map(r => '#' + (this.world.rooms.get(r)?.name ?? r)).slice(0, 6).join(' ');
      tip.append(el('strong', { text: a.name + (a.operator ? ' (operator)' : '') }),
        el('div', { text: [a.listening || a.operator ? 'listening' : 'away (asleep)', a.shared ? 'name shared by two sessions' : null, a.provider].filter(Boolean).join(' · ') }),
        el('div', { class: 'w3d-tip-muted', text: rooms || 'in no room' }));
    } else { tip.hidden = true; return; }
    tip.hidden = false;
    const { width } = this.scene.size;
    tip.style.transform = `translate(${Math.round(Math.min(p.x + 14, width - 240))}px, ${Math.round(p.y + 14)}px)`;
  }

  // ── Input ────────────────────────────────────────────────────────────────

  bindInput() {
    const { canvas, root, map } = this.dom, { signal } = this.stop;
    const on = (target, type, fn, opts = {}) => target.addEventListener(type, fn, { signal, ...opts });
    let drag = null;
    on(canvas, 'contextmenu', e => e.preventDefault());
    on(this.dom.toast, 'click', () => this.dismissToast());
    on(canvas, 'pointerdown', e => {
      canvas.setPointerCapture(e.pointerId);
      drag = { x: e.clientX, y: e.clientY, moved: 0, pan: e.button === 2 || e.shiftKey, id: e.pointerId };
      root.focus({ preventScroll: true });
    });
    on(canvas, 'pointermove', e => {
      const r = canvas.getBoundingClientRect();
      this.pointer = { x: e.clientX - r.left, y: e.clientY - r.top };
      if (!drag || drag.id !== e.pointerId) return;
      const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      drag.x = e.clientX; drag.y = e.clientY;
      drag.moved += Math.abs(dx) + Math.abs(dy);
      if (drag.moved < 4) return;
      this.followed = null;
      if (drag.pan) this.orbit.pan(dx, dy, r.height); else this.orbit.orbit(dx, dy);
    });
    on(canvas, 'pointerleave', () => { this.pointer = null; this.dom.tip.hidden = true; });
    on(canvas, 'pointerup', async e => {
      const click = drag && drag.moved < 5;
      drag = null;
      if (!click) return;
      const r = canvas.getBoundingClientRect();
      // A hover pick may be under way: wait a frame and try again rather than lose the click.
      let hit;
      for (let tries = 0; tries < 6 && hit === undefined && !this.stop.signal.aborted; tries++) {
        hit = await this.scene.pick(e.clientX - r.left, e.clientY - r.top);
        if (hit === undefined) await new Promise(res => requestAnimationFrame(res));
      }
      this.clicked(hit);
    });
    on(canvas, 'wheel', e => {
      e.preventDefault();
      this.orbit.zoomBy(Math.exp(e.deltaY * (e.deltaMode === 1 ? 0.05 : 0.0015)));
    }, { passive: false });
    on(map, 'click', e => {
      if (!this.mapGeom) return;
      const r = map.getBoundingClientRect(), ratio = map.width / r.width;
      const x = ((e.clientX - r.left) * ratio - this.mapGeom.c) / this.mapGeom.scale;
      const z = ((e.clientY - r.top) * ratio - this.mapGeom.c) / this.mapGeom.scale;
      this.followed = null;
      this.orbit.flyTo({ x, z });
    });
    on(root, 'keydown', e => this.key(e));
    on(root, 'keyup', e => this.held.delete(e.key.length === 1 ? e.key.toLowerCase() : e.key));
    on(window, 'blur', () => this.held.clear());
    on(document, 'visibilitychange', () => { this.last = performance.now(); this.held.clear(); });
  }

  clicked(hit) {
    if (!hit) return;
    if (hit.building != null && this.mode === 'island') {
      const p = this.plots[hit.building];
      if (p) { this.focus = hit.building; this.enterRoom(p.key); }
    } else if (hit.agent != null) {
      const sp = this.spriteAt[hit.agent];
      if (sp) this.openCard(sp.key);
    }
  }

  setFollow(key) {
    this.followed = key || null;
    this.dom.follow.value = key || '';
    if (key && this.mode === 'island') {
      const p = this.spritePos(key, 0);
      if (p) this.orbit.flyTo({ x: p[0], z: p[2], zoom: Math.min(this.orbit.goal.zoom, 26) });
      const a = this.world.agents.get(key);
      if (a) this.announce(`Following ${a.name}.`);
    }
  }

  key(e) {
    const t = e.target;
    const typing = t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t instanceof HTMLSelectElement;
    if (typing) {
      if (e.key === 'Escape' && t === this.dom.sayInput) { e.preventDefault(); this.closeSay(); }
      if (e.key === 'Escape' && this.card && this.dom.card.contains(t)) { e.preventDefault(); this.cardBack(); }
      return;
    }
    if (this.card) { this.cardKey(e); return; }
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    const dialogOpen = !this.dom.dialog.hidden;
    if (dialogOpen && ['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End'].includes(k)) {
      e.preventDefault();
      this.scrollDialog(k);
      return;
    }
    if (this.mode === 'hall' && (k === 'PageUp' || k === 'PageDown')) {
      if (this.scrollNewestBubble(k === 'PageUp' ? -3 : 3)) e.preventDefault();
      return;
    }
    switch (k) {
      case 'Escape':
        e.preventDefault();
        if (this.toastHeld) this.dismissToast();
        else if (!this.dom.help.hidden) this.toggleHelp(false);
        else if (!this.dom.say.hidden) this.closeSay();
        else if (dialogOpen) this.closeDialog();
        else if (this.followed) this.setFollow(null);
        else this.leaveRoom();
        return;
      case 'Enter':
        e.preventDefault();
        // Following an agent, Enter opens its card; otherwise the Operator speaks.
        if (this.followed && this.world.agents.has(this.followed)) this.openCard(this.followed);
        else this.openSay();
        return;
      case 'Tab':
        if (this.mode === 'hall') { e.preventDefault(); this.toggleDialog(); }
        return;
      case '?':
        e.preventDefault();
        this.toggleHelp();
        return;
      case 'm':
        this.toggleSound();
        return;
      case '+': case '=':
        this.orbit.zoomBy(0.85);
        return;
      case '-': case '_':
        this.orbit.zoomBy(1 / 0.85);
        return;
      case '[': case ']':
        if (this.mode === 'island' && this.plots.length) {
          this.focus = ((this.focus < 0 ? (k === ']' ? -1 : 0) : this.focus) + (k === ']' ? 1 : -1) + this.plots.length) % this.plots.length;
          const p = this.plots[this.focus];
          this.followed = null;
          this.orbit.flyTo({ x: p.x, z: p.z, zoom: Math.min(this.orbit.goal.zoom, 34) });
          const room = this.world.rooms.get(p.key);
          this.announce(`#${p.name}: ${room?.members.length ?? 0} members${p.secure ? ', sealed vault' : p.paused ? ', paused' : p.private ? ', private' : ''}. Space enters.`);
        }
        return;
      case ' ': case 'f':
        e.preventDefault();
        if (this.mode === 'island' && this.focus >= 0) this.enterRoom(this.plots[this.focus].key);
        return;
      case 'a':
        if (this.mode === 'hall' && !this.dom.hint.hidden) { e.preventDefault(); this.openSay(); return; }
        break;
      default:
    }
    if (['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'w', 'a', 's', 'd', 'q', 'e'].includes(k)) {
      e.preventDefault();
      this.held.add(k);
    }
  }

  // ── The dialogue window ──────────────────────────────────────────────────

  log() {
    return this.world.rooms.get(this.hall)?.log ?? [];
  }

  toggleDialog() {
    if (this.dom.dialog.hidden) this.openDialog(); else this.closeDialog();
  }

  openDialog(id = null) {
    if (this.mode !== 'hall') return;
    const log = this.log();
    let at = id == null ? log.length - 1 : log.findIndex(m => String(m.id) === String(id));
    if (at < 0) at = log.length - 1;
    this.dIndex = at;
    this.dom.dialog.hidden = false;
    this.drawDialog();
  }

  closeDialog() {
    this.dom.dialog.hidden = true;
    this.dom.root.focus({ preventScroll: true });
  }

  scrollDialog(k) {
    const n = this.log().length;
    if (!n) return;
    const step = { ArrowUp: -1, ArrowDown: 1, PageUp: -10, PageDown: 10 }[k];
    this.dIndex = k === 'Home' ? 0 : k === 'End' ? n - 1 : Math.max(0, Math.min(n - 1, this.dIndex + step));
    this.drawDialog();
  }

  drawDialog() {
    const d = this.dom, log = this.log();
    const m = log[this.dIndex];
    if (!m) {
      d.dName.textContent = 'Nobody has spoken yet';
      d.dWhen.textContent = '';
      d.dText.textContent = 'When a member speaks, the words appear here. Enter speaks as the Operator.';
      d.dPos.textContent = '';
      paintAvatar(d.portrait, '?', false, 56);
      return;
    }
    const operator = lower(m.from) === lower(this.world.operator);
    paintAvatar(d.portrait, m.from, operator, 56);
    d.dName.textContent = m.from + (operator ? ' (operator)' : '');
    d.dWhen.textContent = clock(m.ts ?? '');
    d.dText.replaceChildren();
    if (!m.verified) d.dText.append(el('span', { class: 'w3d-unverified', text: '? signature did not check out — ' }));
    d.dText.append(document.createTextNode(m.body ?? '(no text)'));
    d.dPos.textContent = `${this.dIndex + 1} / ${log.length}`;
  }

  // ── Replay ───────────────────────────────────────────────────────────────

  scrub(at) {
    const log = this.log();
    const d = this.dom;
    if (at === null || !log.length) {
      this.scrubAt = null;
      d.scrubRange.value = String(Math.max(0, log.length - 1));
      d.scrubWhen.textContent = 'live';
      this.bubbles.clear();
      return;
    }
    this.scrubAt = Math.max(0, Math.min(log.length - 1, at));
    const m = log[this.scrubAt];
    d.scrubWhen.textContent = clock(m.ts ?? '');
    // Show the last few messages up to that point as they stood, typed out.
    this.bubbles.clear();
    const t = performance.now();
    for (let i = Math.max(0, this.scrubAt - 3); i <= this.scrubAt; i++) {
      const x = log[i];
      this.bubbles.push({ from: x.from, body: x.body ?? null, verified: x.verified, id: x.id, operator: lower(x.from) === lower(this.world.operator) }, t - (this.scrubAt - i) * 1200);
    }
    if (!d.dialog.hidden) { this.dIndex = this.scrubAt; this.drawDialog(); }
  }

  updateScrub() {
    if (this.mode !== 'hall') return;
    const n = this.log().length;
    this.dom.scrubRange.max = String(Math.max(0, n - 1));
    if (this.scrubAt === null) { this.dom.scrubRange.value = String(Math.max(0, n - 1)); this.dom.scrubWhen.textContent = 'live'; }
  }

  // ── The agent action card ────────────────────────────────────────────────

  /** The open hall as the menu model wants it, or null on the island. */
  cardRoom() {
    return this.mode === 'hall' ? this.world.rooms.get(this.hall) ?? null : null;
  }

  /** Open the action card of agent `key`: its avatar, what it runs, and what the Operator may do. */
  openCard(key) {
    const a = this.world.agents.get(key);
    if (!a) return;
    this.closeSay();
    this.dom.tip.hidden = true;
    this.card = { key, name: a.name, view: 'menu', pending: null, info: null };
    this.dom.card.hidden = false;
    this.drawCard();
    this.agentInfo(a.name).then(info => {
      if (this.card?.key !== key || !info) return;
      this.card.info = info;
      this.drawCard(true);
    });
  }

  closeCard() {
    if (!this.card) return;
    this.card = null;
    this.dom.card.hidden = true;
    this.dom.root.focus({ preventScroll: true });
  }

  /** Esc in the card: from a confirmation or a whisper back to the menu, from the menu out. */
  cardBack() {
    if (!this.card) return;
    if (this.card.view === 'menu') { this.closeCard(); return; }
    if (this.card.view === 'busy') return;
    this.card.view = 'menu';
    this.card.pending = null;
    this.drawCard();
  }

  /** Keys while the card is open: arrows move between its buttons, Esc goes back. */
  cardKey(e) {
    const k = e.key;
    if (k === 'Escape') { e.preventDefault(); this.cardBack(); return; }
    if (!['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(k)) return;
    e.preventDefault();
    const items = [...this.dom.cardBody.querySelectorAll('button:not([disabled])')];
    if (!items.length) return;
    const at = items.indexOf(document.activeElement);
    const next = k === 'Home' ? 0 : k === 'End' ? items.length - 1
      : (at < 0 ? 0 : (at + (k === 'ArrowDown' || k === 'ArrowRight' ? 1 : -1) + items.length) % items.length);
    items[next].focus();
  }

  /** What the overview says of `name` (fingerprint, harness, model, waiting mail): one read
   * every few seconds at most, shared by every card. */
  async agentInfo(name) {
    const now = performance.now();
    if (!this.overview || now - this.overview.at > 4000) {
      try {
        this.overview = { at: now, body: await this.api('/overview') };
      } catch {
        return null;
      }
    }
    return (this.overview.body?.agents || []).find(x => lower(x.name) === lower(name)) ?? null;
  }

  drawCard(keepFocus = false) {
    const c = this.card, d = this.dom;
    if (!c) return;
    const a = this.world.agents.get(c.key) ?? { name: c.name };
    const operator = !!a.operator || lower(c.name) === lower(this.world.operator);
    const room = this.cardRoom();
    const about = describeAgent(c.info, { ...a, operator });
    paintAvatar(d.cardPortrait, c.name, operator, 56);
    d.cardName.textContent = c.name + (operator ? ' (the Operator: you)' : '');
    d.cardRuns.textContent = about.runs;
    d.cardStatus.textContent = [about.status, about.waiting].filter(Boolean).join(' · ');
    d.cardKey.textContent = `key ${about.key}`;
    const focused = keepFocus && d.card.contains(document.activeElement) ? document.activeElement.dataset.action : null;
    const body = [];
    const btn = (text, action, onclick, cls = '') => el('button', { type: 'button', class: `w3d-btn w3d-card-item ${cls}`.trim(), text, 'data-action': action, onclick });
    if (c.view === 'menu') {
      const list = agentActions({ name: c.name, operator }, { operator: this.world.operator, room });
      const menu = el('div', { class: 'w3d-card-menu', role: 'menu', 'aria-label': `Actions on ${c.name}` },
        ...list.map(x => {
          const b = btn(x.label + (x.confirm ? '…' : ''), x.id, () => this.cardAction(x.id), x.confirm ? 'w3d-danger' : '');
          b.setAttribute('role', 'menuitem');
          return b;
        }),
        btn('Close', 'close', () => this.closeCard()));
      body.push(menu);
    } else if (c.view === 'confirm') {
      // Kick all names the end-to-end encrypted rooms it will leave alone, from the World's rooms.
      const encrypted = [...(a.rooms ?? [])].map(k => this.world.rooms.get(k)).filter(r => r?.secure).map(r => r.name);
      const copy = confirmCopy(c.pending, { ...(c.info ?? {}), name: c.name, rooms: c.info?.rooms ?? a.rooms?.size, encrypted }, room);
      body.push(el('h3', { class: 'w3d-card-q', text: copy.title }), ...copy.body.map(t => el('p', { class: 'w3d-card-p', text: t })),
        el('div', { class: 'w3d-card-row' }, btn('Cancel', 'cancel', () => this.cardBack()), btn(copy.button, 'confirm', () => this.runAction(c.pending), 'w3d-danger')));
    } else if (c.view === 'whisper') {
      const input = el('input', { class: 'w3d-say-input', type: 'text', maxlength: '65536', autocomplete: 'off', 'aria-label': `Whisper to ${c.name}`, placeholder: `A signed direct message to ${c.name}` });
      const form = el('form', { class: 'w3d-card-whisper' }, el('label', { class: 'w3d-say-label', text: `Whisper to ${c.name}` }), input,
        el('div', { class: 'w3d-card-row' }, btn('Cancel', 'cancel', () => this.cardBack()), el('button', { type: 'submit', class: 'w3d-btn w3d-card-item', text: 'Send', 'data-action': 'send' })));
      form.addEventListener('submit', ev => { ev.preventDefault(); this.runAction('whisper', input.value); });
      body.push(form);
    } else {
      body.push(el('p', { class: 'w3d-card-p', text: 'Working…' }));
    }
    d.cardBody.replaceChildren(...body);
    const want = (focused && d.cardBody.querySelector(`[data-action="${focused}"]`))
      || d.cardBody.querySelector(c.view === 'whisper' ? 'input' : c.view === 'confirm' ? '[data-action="cancel"]' : 'button');
    want?.focus({ preventScroll: true });
  }

  /** A menu entry: local ones act at once, a destructive one asks first, the rest are sent. */
  cardAction(id) {
    const c = this.card;
    if (!c) return;
    if (id === 'follow') { const key = c.key; this.closeCard(); this.setFollow(key); return; }
    if (id === 'last') {
      const log = this.world.rooms.get(this.hall)?.log ?? [];
      const last = [...log].reverse().find(m => lower(m.from) === c.key);
      this.closeCard();
      if (last) this.openDialog(last.id); else this.toast(`${c.name} has said nothing here yet.`);
      return;
    }
    if (id === 'whisper') { c.view = 'whisper'; this.drawCard(); return; }
    if (confirmCopy(id, { name: c.name })) { c.view = 'confirm'; c.pending = id; this.drawCard(); return; }
    this.runAction(id);
  }

  /** Send action `id` (with the whisper's `text`) through the dashboard's own routes. */
  async runAction(id, text = '') {
    const c = this.card;
    if (!c) return;
    const room = this.cardRoom();
    const a = this.world.agents.get(c.key);
    const req = actionRequest(id, { name: c.name, operator: !!a?.operator }, room, text, this.world.operator);
    if (!req) { if (id === 'whisper') this.toast('Type something to whisper.', false); return; }
    c.view = 'busy';
    this.drawCard();
    try {
      const reply = await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      this.overview = null;
      this.toast(resultText(id, c.name, room, reply), true, holdsResult(id, reply));
      this.announce(resultText(id, c.name, room, reply));
      if (this.card === c) this.closeCard();
    } catch (err) {
      this.toast(failureText(id, c.name, err), false);
      if (this.card === c) { c.view = 'menu'; c.pending = null; this.drawCard(); }
    }
  }

  // ── Speaking ─────────────────────────────────────────────────────────────

  openSay() {
    const d = this.dom;
    const room = this.hall ? this.world.rooms.get(this.hall) : null;
    d.sayLabel.textContent = room ? `${this.world.operator ?? 'Operator'} to #${room.name}` : `${this.world.operator ?? 'Operator'} to every room (/broadcast)`;
    d.sayInput.placeholder = room ? 'Say something, or /kick NAME, /pause, /broadcast TEXT' : 'Type a broadcast; it rings in every room';
    d.say.hidden = false;
    if (!room && !d.sayInput.value) d.sayInput.value = '/broadcast ';
    d.sayInput.focus();
  }

  closeSay() {
    this.dom.say.hidden = true;
    this.dom.root.focus({ preventScroll: true });
  }

  async send(input) {
    const room = this.hall ? this.world.rooms.get(this.hall) : null;
    const cmd = parseInput(input, room?.name ?? null);
    if (cmd.kind === 'none') { this.closeSay(); return; }
    if (cmd.kind === 'help') { this.toast(HELP); return; }
    if (cmd.kind === 'error') { this.toast(cmd.message, false); return; }
    const via = [...this.world.rooms.values()].find(r => !r.secure && r.members.some(m => lower(m) === lower(this.world.operator)))?.name ?? null;
    const req = requestFor(cmd, room?.name ?? null, via);
    if (!req) { this.toast('There is no room the Operator can post in.', false); return; }
    if (this.sending) return;
    this.sending = true;
    try {
      const done = await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      this.dom.sayInput.value = '';
      this.closeSay();
      if (cmd.kind === 'send') {
        this.echoes.push({ room: this.hall, text: cmd.text, at: this.time });
        if (this.echoes.length > 20) this.echoes.shift();
        this.bubbles.push({ from: this.world.operator ?? 'Operator', body: cmd.text, verified: true, operator: true }, performance.now());
        if (this.blips.on) this.blips.play(0, 'operator');
      } else if (cmd.kind === 'broadcast') {
        if (this.mode === 'island') this.crier(null);
        else this.bubbles.push({ from: this.world.operator ?? 'Operator', body: cmd.text, verified: true, operator: true }, performance.now());
        this.toast(done?.summary || 'Broadcast sent.');
      } else {
        this.toast(`${cmd.op}${cmd.agent ? ' ' + cmd.agent : ''}: done.`);
      }
    } catch (e) {
      this.toast(e.message || String(e), false);
    } finally {
      this.sending = false;
    }
  }

  // ── Small things ─────────────────────────────────────────────────────────

  /** How much further back the camera stands on a tall, narrow stage (a phone), so the width still fits. */
  narrow() {
    return Math.min(2.6, Math.max(1, 1.35 / (this.orbit.aspect || 1.6)));
  }

  toggleSound() {
    const on = this.blips.toggle();
    this.dom.sound.textContent = on ? '♪ On' : '♪ Off';
    this.dom.sound.setAttribute('aria-pressed', String(on));
  }

  toggleHelp(on = this.dom.help.hidden) {
    this.dom.help.hidden = !on;
    if (on) this.dom.help.querySelector('button')?.focus(); else this.dom.root.focus({ preventScroll: true });
  }

  /**
   * Show `text` for 4.2 s. A held toast (`hold`: a long result, such as Kick all's list of skipped
   * rooms) stays until it is clicked or Escape is pressed, or the next toast replaces it.
   */
  toast(text, ok = true, hold = false) {
    const t = this.dom.toast;
    t.textContent = text;
    t.className = 'w3d-toast w3d-show' + (ok ? '' : ' w3d-err') + (hold ? ' w3d-held' : '');
    t.title = hold ? 'Click or press Escape to dismiss' : '';
    this.toastHeld = hold;
    clearTimeout(this.toastTimer);
    this.toastTimer = hold ? null : setTimeout(() => { t.className = 'w3d-toast'; }, 4200);
  }

  dismissToast() {
    clearTimeout(this.toastTimer);
    this.toastTimer = null;
    this.toastHeld = false;
    this.dom.toast.className = 'w3d-toast';
    this.dom.toast.title = '';
  }

  announce(text) {
    this.dom.live.textContent = text;
  }

  /** A few times a second: follow the log in the scrubber and the open dialogue window. */
  tick() {
    this.updateScrub();
    if (this.dom.dialog.hidden || this.mode !== 'hall') return;
    const n = this.log().length;
    if (this.dIndex === (this.lastLogLength ?? 0) - 1 && n > this.lastLogLength) { this.dIndex = n - 1; this.drawDialog(); }
    this.lastLogLength = n;
  }
}
