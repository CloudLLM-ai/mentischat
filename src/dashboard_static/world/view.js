// The World view: the chat drawn as a 32-bit role-playing game. The island ("god mode") has a
// building per room and a sprite per agent; a room's hall has its members around a table with
// speech bubbles; the Conductor (the operator, a person in white tie and tails) walks about and
// speaks through the dashboard's existing signed endpoints. The World calls the operator the
// Conductor in everything it shows; its agent name and the requests stay the operator's.
//
// Data comes from feed.js (live stream, or the polled APIs), goes through state.js, and is
// drawn by scene.js. Everything that comes from the chat (names, texts) reaches the page
// through textContent only.
import { cameraPad, worldKeys } from './controls.js';
import { OrbitCamera, FOV } from './camera.js';
import { TILE } from './geo.js';
import * as THREE from './vendor/three.module.min.js';
import { wallClock } from './clock.js';
import { WorldScene, rgb } from './scene.js';
import { createWorld, reduce, drainEffects, perMinute, quietFor, homeRoom, lower } from './state.js';
import { planIsland, hallStep, coastAt, labelAnchor, MIN_ISLAND, OPERATOR_START } from './layout.js';
import { LOOKS, LOOK_KEY, DAY_NIGHT_KEY, lookAt, mixLook, storedLook, storeLook } from './looks.js';
import { hallFor, hallSize, seatAt, seatHall, tableAway } from './halls.js';
import { robotFor } from './robots.js';
import { buildingFor, sizeFor, typeFor, entersDoor, solidHalf } from './buildings.js';
import { BubbleQueue, LINE_PX, maxBubbleLines, armUp, replayPause, replayStart, replayNext, replayPlace, nextReplaySpeed } from './bubbles.js';
import { parseInput, requestFor, formatAction, HELP, SYSTEM_ROOM_REFUSAL } from './commands.js';
import { attachPalette } from './palette.js';
import { Feed } from './feed.js';
import { avatarFor } from './avatar.js';
import { providerOf } from './providers.js';
import { Strollers } from './stroll.js';
import { RoomPanel } from './roompanel.js';
import { buildHud, drawMinimap, paintAvatar, el, Blips } from './hud.js';
import { WorldMusic } from './music.js';
import { WorldFootsteps, surfaceAt } from './footsteps.js';
import { Replies, MAX_FLIGHTS, firstLine, flightPoint } from './replies.js';
import { TIPS, fits, takeTip } from './tips.js';
import { agentRole, bindRoleTips, roleBadges, roleResultText } from './roleaction.js';
import { agentActionSections, confirmCopy, actionRequest, resultText, failureText, describeAgent, presenceText, holdsResult } from './agentmenu.js';
import { CONDUCTOR, worldName } from './operator.js';
import { TopicBoard, TopicPanel } from './topics.js';
import { adminKeys, chiefKeys, insigniaCells, leadKeys, leaderKeys, qualifications, BADGE, CHIEF, LEADER, RAISED } from './leaders.js';
import { TYPING, workingInRoom } from './typing.js';

/** The milliseconds a frame spends at most on the graph the strollers walk on and their ways. */
const STROLL_MS = 2;
/** The milliseconds a frame spends at most building a changed island. */
const BUILD_MS = 6;
/** The milliseconds a frame's work on the island comes to, at most, as far as it can be put off:
 * what a changed island takes to build, its placing and the strollers' ways. */
const FRAME_MS = 8;
const MAX_LABELS = 40;
const WALK_SPEED = 7;
/** A stage this narrow or narrower opens no conversation by itself. */
const PHONE_WIDTH = 640;
/** Where the World sizes itself to what is visible. */
const SMALL_SCREEN = '(max-width: 900px), (max-height: 600px)';
/** How near, in stage pixels, a click must come to a figure too small to hit. */
const TAP_REACH = 22;
/** The zoom past which the island is seen from afar. */
const FAR_ZOOM = 30;
/** Up to this many rooms, a narrow stage opens on all their buildings. */
const FEW_ROOMS = 12;
/** How long one tip stays up, in milliseconds. */
const TIP_MS = 12000;
/** `localStorage` key: `off` hides the tips until the help card shows them again. */
const TIPS_KEY = 'mentis-world-tips';
/** The island is seen from here: a quarter turn, thirty degrees down. */
const HOME_YAW = Math.PI / 4, HOME_PITCH = Math.PI / 6;
/** A hall is seen from a corner above. */
const HALL_YAW = 0.62, HALL_PITCH = 0.62;
const OP_FLAGS = 1 | 2;
const OP_ARM_UP = 64;
/** Messages of a log drawn at once. */
const LOG_SHOWN = 100;
/** How long one look takes to fade into another. */
const FADE_MS = 1500;
/** How long a reply's envelope takes from whoever answered to the Replies tray. */
const FLIGHT_MS = 1800;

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

/** `systemRooms` is the dashboard's table of the daemon's own rooms (ui/agents.js). */
export function mount(root, { api, room = null, systemRooms = {}, onPlaceChange = null }) {
  const view = new WorldView(root, api, systemRooms, onPlaceChange);
  view.start(room);
  return view;
}

const two = n => String(n).padStart(2, '0');
function clock(ts) {
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? '' : `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}

/** BubbleQueue that detects `/me TEXT` on the raw message body before `tidy` normalizes whitespace. */
class ActionBubbleQueue extends BubbleQueue {
  push(message, now) {
    const action = !message.secure && message.verified !== false
      ? formatAction(message.body, message.from, Boolean(message.operator))
      : null;
    const bubble = super.push(action ? { ...message, body: action } : message, now);
    if (action) bubble.action = true;
    return bubble;
  }

  complete(message) {
    if (message.id == null) return false;
    const from = lower(message.from);
    const existing = this.items.find(x => x.id != null && String(x.id) === String(message.id) && lower(x.from) === from);
    if (!existing || existing.kind === 'sealed') return false;
    if (message.verified === false) {
      existing.action = false;
      return super.complete(message);
    }
    if (typeof message.body === 'string' && existing.kind !== 'unverified') {
      const action = formatAction(message.body, message.from, existing.kind === 'operator');
      existing.action = Boolean(action);
      return super.complete(action ? { ...message, body: action } : message);
    }
    return super.complete(message);
  }
}

/** What a drawing of the log depends on. */
const logState = log => log.map(m => `${m.id}:${m.body?.length ?? -1}:${+m.verified}`).join();

class WorldView {
  constructor(root, api, systemRooms = {}, onPlaceChange = null) {
    this.root = root;
    this.api = api;
    this.systemRooms = systemRooms;
    this.onPlaceChange = onPlaceChange;
    this.stop = new AbortController();
    this.world = createWorld(systemRooms);
    this.orbit = new OrbitCamera();
    this.mode = 'island';
    this.tips = [];
    this.hall = null;
    this.overlayStack = [];
    this.historySeq = 0;
    this.ignoringPops = 0;
    this.overlayEntries = [];
    this.afterPops = [];
    this.popTimer = null;
    this.reloadDepth = 0;
    this._suppressOverlayBack = false;
    this._fromHistory = false;
    this._pendingFromHistory = false;
    this.cardOpener = null;
    this.helpOpener = null;
    this.trayOpener = null;
    this.sayOpener = null;
    this.dialogOpener = null;
    this.dialogUserOpened = false;
    // The island's view to come back to from a hall; null when the island has not been shown.
    this.islandView = null;
    this.layoutKey = null;
    // When each building began to rise; rooms already there at the first build do not.
    this.made = null;
    this.plots = [];
    this.plotIndex = new Map();
    this.spriteOf = new Map();
    this.spriteAt = [];
    /** Those inside a building on the island, who are not drawn: the room each is in and where
     * what starts from it starts, its door, `{ room, at: [x, y, z] }`. Follow, sparks, planes
     * and the card all go by this. */
    this.inside = new Map();
    this.opSprite = -1;
    // Where each agent stood when last placed (kept after it goes, for its fade-out), and the
    // agent action card when open: `{ key, name, view, pending, info }`.
    this.spots = new Map();
    /** Those in no room, out on the island. */
    this.strollers = new Strollers();
    this.card = null;
    this.focus = -1;
    this.hover = null;
    this.held = new Set();
    this.op = { ...OPERATOR_START };
    this.opHeading = 0;
    this.bubbles = new ActionBubbleQueue();
    this.bubbleNodes = new Map();
    this.labelNodes = [];
    this.echoes = [];
    this.lastCrier = -1e9;
    this.broadcastAt = -1e9;   // ms, when the Operator last broadcast
    // What answered the Operator (replies.js), the envelopes on their way to the tray, and the tray.
    this.replies = new Replies();
    this.flights = [];
    this.trayOpen = false;
    this.trayReading = null;
    this.followed = null;
    this.dIndex = -1;
    this.scrubAt = null;
    this.replayTimer = null;   // the play button's timer while the replay plays by itself
    this.replaySpeed = 1;
    this.time = 0;
    /** The island's clock, in seconds: the cars and those strolling go by it, and it stands still
     * while motion is off or a hall is open, so that neither moves without the other. */
    this.clock = 0;
    this.frames = [];
    this.stats = { fps: 0, frameMs: 0, rooms: 0, agents: 0, sprites: 0 };
    this.blips = new Blips();
    this.music = new WorldMusic({ onChange: on => this.paintMusic(on) });
    this.footsteps = new WorldFootsteps();
    const motion = matchMedia('(prefers-reduced-motion: reduce)');
    // The dashboard's Motion switch is a data attribute of <html> (theme retro.js), stored under
    // mentis-motion; read the storage too if the page has none.
    const display = () => {
      const stored = () => { try { return localStorage.getItem('mentis-motion'); } catch { return null; } };
      const motionOn = (document.documentElement.dataset.motion ?? stored() ?? 'on') !== 'off';
      this.reduced = this.orbit.instant = motion.matches || !motionOn;
    };
    display();
    motion.addEventListener('change', display, { signal: this.stop.signal });
    const switches = new MutationObserver(display);
    switches.observe(document.documentElement, { attributes: true, attributeFilter: ['data-motion'] });
    this.stop.signal.addEventListener('abort', () => switches.disconnect());
  }

  // ── Life ─────────────────────────────────────────────────────────────────

  start(room) {
    const d = this.dom = buildHud(this.root, {
      goTo: key => this.enterRoom(key),
      follow: key => this.setFollow(key),
      controls: () => { this.held.clear(); this.roomPanel.open(this.hall, this.world.rooms.get(this.hall)?.title); },
      back: () => this.leaveRoom(),
      topics: () => this.toggleTopics(),
      speak: () => this.openSay(),
      dialog: () => this.toggleDialog(),
      sound: () => this.toggleSound(),
      music: () => this.toggleMusic(),
      help: on => this.toggleHelp(on),
      send: text => this.send(text),
      look: (choice, dayNight) => this.setLook(choice, dayNight),
      scrub: at => this.scrub(at),
      play: () => this.togglePlay(),
      speed: () => this.cycleSpeed(),
      replies: on => this.toggleTray(on),
      tips: on => { if (on) this.toggleHelp(false); this.setTips(on); if (on) this.announce('Tips are on.'); },
      closeCard: () => this.closeCard(),
      closeSay: () => this.closeSay(),
      closeTip: () => this.closeTip(),
    });
    this.roomPanel = new RoomPanel(d.root, this.api, this.systemRooms, {
      home: d.root,
      onToggle: (open, opts) => {
        if (open) this.pushOverlayHistory('roomPanel');
        else this.popOverlayHistory('roomPanel', Boolean(opts?.fromHistory));
      },
    });
    // Compact role badges sit beside the agent's name in the card head (created here so hud.js stays untouched).
    d.cardBadges = el('span', { class: 'role-badges w3d-card-badges', hidden: true });
    if (d.cardName?.parentElement) {
      const row = el('div', { class: 'w3d-card-name-row' });
      d.cardName.parentElement.insertBefore(row, d.cardName);
      row.append(d.cardName, d.cardBadges);
    }
    // When World runs standalone without index.html, attach the shared role tooltip overlay once.
    if (!document.__mentisRoleTips) {
      const tip = document.getElementById('role-tip') || el('div', { id: 'role-tip', class: 'role-tip w3d-role-tip', role: 'tooltip', hidden: true });
      if (!tip.parentNode) document.body.append(tip);
      document.__hideRoleTip = bindRoleTips(document, tip);
    } else {
      this.bindHostedRoleTip();
    }
    // The room's active topics, over the big screen of its hall, under the bubbles.
    this.board = new TopicBoard(d.bubbles);
    this.topicPanel = new TopicPanel(d.toast, {
      home: d.root,
      onToggle: (open, opts) => {
        d.topics.setAttribute('aria-expanded', String(open));
        if (open) this.pushOverlayHistory('topics');
        else this.popOverlayHistory('topics', Boolean(opts?.fromHistory));
      },
    });
    this.palette = attachPalette(d.sayInput, {
      anchor: d.say,
      context: () => this.paletteContext(this.hall ? this.world.rooms.get(this.hall) : null),
    });
    if (!hasWebGL2()) {
      this.status('This browser has no WebGL 2, which the World needs. The Rooms page shows everything.', true);
      return;
    }
    try {
      this.scene = new WorldScene(d.canvas);
      this.applyLook();
    } catch (e) {
      this.status('The 3D view could not start: ' + e.message, true);
      return;
    }
    this.scene.setMode('island');
    this.watchContext();
    this.watchLook();
    this.watchHeight();
    this.bindInput();
    const observer = new ResizeObserver(() => this.resize());
    observer.observe(d.stage);
    this.stop.signal.addEventListener('abort', () => observer.disconnect());
    this.resize();
    this.initHistory(room);
    this.bindHistory();
    this.pendingRoom = room;
    this._pendingFromHistory = Boolean(room);
    this.feed = new Feed({
      api: (path, opts) => this.api(path, opts),
      onEvent: (event, replay) => this.onEvent(event, replay),
      onMode: mode => this.showMode(mode),
      showsLatest: () => this.scrubAt === null,
    });
    this.feed.start();
    this.last = performance.now();
    this.request = requestAnimationFrame(t => this.frame(t));
    this.orbit.jump({ x: 0, z: 0, zoom: 70, yaw: HOME_YAW, pitch: HOME_PITCH });
    let tips = null;
    try { tips = localStorage.getItem(TIPS_KEY); } catch { /* storage is off: show them */ }
    if (tips !== 'off') this.setTips(true);
    d.root.focus({ preventScroll: true });
    window.__mentisWorld = this;
  }

  dispose() {
    this._suppressOverlayBack = true;
    this.overlayStack.length = 0;
    if (this.popTimer) clearTimeout(this.popTimer);
    this.popTimer = null;
    this.palette?.dispose();
    this.roomPanel?.close();
    document.__hideRoleTip?.();
    const tip = document.getElementById?.('role-tip');
    if (tip) {
      tip.classList?.remove?.('w3d-role-tip');
      if (document.body && tip.parentNode !== document.body) document.body.appendChild?.(tip);
    }
    this.stopPlay();
    clearTimeout(this.tipTimer);
    this.stop.abort();
    cancelAnimationFrame(this.request);
    this.feed?.stop();
    this.wallClock?.dispose();
    this.scene?.dispose();
    this.blips.dispose();
    this.music.dispose();
    this.footsteps.dispose();
    this.dom?.root.remove();
    if (window.__mentisWorld === this) delete window.__mentisWorld;
  }

  /** When hosted inside index.html (which owns #role-tip), attach a top-right X close button
   * whenever a World role badge opens #role-tip, keeping tip.textContent clean and returning
   * focus to the badge on close. */
  bindHostedRoleTip() {
    const { signal } = this.stop;
    let badgeOpener = null;
    const decorate = e => {
      const badge = e.target?.closest?.('.w3d-role-badge[data-role-tip]');
      if (!badge || !this.dom?.root?.contains(badge)) return;
      const tip = document.getElementById('role-tip');
      if (!tip || tip.hidden) return;
      badgeOpener = badge;
      tip.classList.add('w3d-role-tip');
      if (!tip.querySelector('.w3d-role-tip-close')) {
        const text = tip.textContent;
        const span = el('span', { class: 'w3d-role-tip-text', text });
        const closeBtn = el('button', {
          type: 'button',
          class: 'w3d-btn w3d-close w3d-role-tip-close',
          'aria-label': 'Close',
          title: 'Close (Esc)',
        });
        closeBtn.addEventListener('pointerdown', ev => { ev.preventDefault(); ev.stopPropagation(); });
        closeBtn.addEventListener('click', ev => {
          ev.preventDefault();
          ev.stopPropagation();
          const back = badgeOpener;
          badgeOpener = null;
          document.__hideRoleTip?.();
          this.returnFocus(back);
        });
        tip.replaceChildren(span, closeBtn);
      }
    };
    for (const type of ['pointerover', 'pointerdown', 'focusin']) {
      document.addEventListener(type, decorate, { signal });
    }
  }

  /** Return keyboard focus to `opener` if it is still connected and visible, else to the World root. */
  returnFocus(opener) {
    const seen = opener && opener.isConnected !== false && !opener.hidden && (!opener.getClientRects || opener.getClientRects().length > 0);
    if (seen && typeof opener.focus === 'function') opener.focus({ preventScroll: true });
    else this.dom?.root?.focus?.({ preventScroll: true });
  }

  // ── Browser history ──────────────────────────────────────────────────────

  roomFromLocation() {
    const m = /^#world\/(.+)$/.exec(typeof location !== 'undefined' ? (location.hash || '') : '');
    if (!m) return null;
    try { return decodeURIComponent(m[1]); } catch { return null; }
  }

  /** Seed browser history when the World mounts: a deep link or restored `#world/ROOM` gets an
   * island `#world` entry underneath so Back returns to the island instead of leaving the
   * dashboard; a reload whose `history.state` already marks this hall does not duplicate it. A
   * reload on a floating window's entry finds no window open: `bindHistory` then steps back to
   * the place beneath that window's entries, so Back never lands on a dead one. */
  initHistory(room) {
    if (typeof history === 'undefined' || typeof history.replaceState !== 'function') return;
    try {
      const existing = history.state?.mentisWorld;
      if (existing) this.historySeq = Math.max(this.historySeq, Number(existing.id) || 0);
      if (existing?.overlay) {
        this.reloadDepth = Math.max(1, Math.floor(Number(existing.depth)) || 1);
        return;
      }
      if (room) {
        if (existing?.mode === 'hall' && lower(existing.room ?? '') === lower(room)) {
          this.historySeq = Math.max(this.historySeq, Number(existing.id) || 0);
          return;
        }
        history.replaceState({ mentisWorld: { mode: 'island', room: null, id: ++this.historySeq } }, '', '#world');
        if (typeof history.pushState === 'function') {
          history.pushState({ mentisWorld: { mode: 'hall', room, id: ++this.historySeq } }, '', `#world/${encodeURIComponent(room)}`);
        }
      } else {
        history.replaceState({ mentisWorld: { mode: 'island', room: null, id: ++this.historySeq } }, '', '#world');
      }
    } catch { /* sandboxed */ }
  }

  bindHistory() {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return;
    window.addEventListener('popstate', e => this.onPopState(e), { signal: this.stop.signal });
    const depth = this.reloadDepth;
    this.reloadDepth = 0;
    if (depth > 0 && typeof history !== 'undefined') this.stepBack(depth);
  }

  /** Go `n` entries back in browser history as one traversal, and ignore the popstate it fires;
   * `then` runs once it lands. */
  stepBack(n, then = null) {
    this.expectPop(then);
    try {
      if (n > 1 && typeof history.go === 'function') history.go(-n);
      else history.back();
    } catch {
      this.settlePops(false);
    }
  }

  /** Count on the next popstate being one this view caused, and run `then` when it arrives. A
   * traversal that fires nothing (Back at the start of history, a sandboxed frame) must not
   * swallow the person's next Back: after a short grace the expectation lapses and `then` runs. */
  expectPop(then = null) {
    this.ignoringPops = (this.ignoringPops || 0) + 1;
    if (then) (this.afterPops ??= []).push(then);
    if (typeof setTimeout !== 'function') return;
    if (this.popTimer) clearTimeout(this.popTimer);
    this.popTimer = setTimeout(() => { this.popTimer = null; this.settlePops(true); }, 800);
  }

  /** One expected popstate arrived (`lapsed` false), or the grace ran out (`lapsed` true): once
   * none is awaited, the callbacks waiting for them run. */
  settlePops(lapsed) {
    this.ignoringPops = lapsed ? 0 : Math.max(0, (this.ignoringPops || 0) - 1);
    if (this.ignoringPops > 0) return;
    if (this.popTimer) clearTimeout(this.popTimer);
    this.popTimer = null;
    const waiting = this.afterPops ?? [];
    this.afterPops = [];
    for (const fn of waiting) fn();
  }

  /** Record entering `mode` (and `room`) in browser history. `replace` puts it in place of the
   * current entry, which a floating window open at the time had pushed: when several windows
   * had entries, history first steps back to the oldest of them, so none is left behind for
   * Back to land on. */
  pushPlaceHistory(mode, room = null, replace = false) {
    const url = mode === 'hall' && room ? `#world/${encodeURIComponent(room)}` : '#world';
    const write = swap => {
      const state = { mentisWorld: { mode, room: mode === 'hall' ? room : null, id: ++this.historySeq } };
      try {
        if (swap || typeof history.pushState !== 'function') history.replaceState(state, '', url);
        else history.pushState(state, '', url);
      } catch { /* sandboxed */ }
    };
    if (replace && (this.overlayEntries?.length ?? 0) > 1) this.unwindOverlayHistory(1, () => write(true));
    else write(replace);
    this.overlayEntries = [];
    this.onPlaceChange?.(mode === 'hall' ? room : null);
  }

  /** A floating window opened: it goes on top of the stack, and its browser history entry lets
   * Back close it. A window already on the stack moves to the top and keeps its one entry. */
  pushOverlayHistory(kind) {
    this.overlayStack ??= [];
    const at = this.overlayStack.indexOf(kind);
    if (at >= 0) {
      this.overlayStack.splice(at, 1);
      this.overlayStack.push(kind);
      return;
    }
    this.overlayStack.push(kind);
    if (typeof history === 'undefined' || typeof history.pushState !== 'function') return;
    const push = () => {
      const room = this.mode === 'hall' ? (this.world.rooms.get(this.hall)?.name ?? this.hall) : null;
      const url = (typeof location !== 'undefined' && location.hash) || (room ? `#world/${encodeURIComponent(room)}` : '#world');
      const entries = (this.overlayEntries ??= []);
      const id = ++this.historySeq;
      try {
        history.pushState({ mentisWorld: { mode: this.mode, room, overlay: kind, depth: entries.length + 1, id } }, '', url);
        entries.push(id);
      } catch { /* sandboxed */ }
    };
    // A window that has just closed may still be stepping back, and that step would land past an
    // entry pushed now. The push waits for it, and is dropped if the window has closed by then.
    if (this.ignoringPops > 0) (this.afterPops ??= []).push(() => { if ((this.overlayEntries?.length ?? 0) < this.overlayStack.length) push(); });
    else push();
  }

  /** A floating window closed. Unless Back closed it, history steps back until there are as many
   * window entries as windows still open, so closing a window under another one leaves no entry
   * for a dead Back press. */
  popOverlayHistory(kind, fromHistory = false) {
    if (!this.overlayStack) return;
    const at = this.overlayStack.lastIndexOf(kind);
    if (at < 0) return;
    this.overlayStack.splice(at, 1);
    if (fromHistory || this._suppressOverlayBack) return;
    this.unwindOverlayHistory(this.overlayStack.length);
  }

  /** Step browser history back, in one traversal, past this view's floating window entries
   * until `keep` remain; `then` runs once it lands, or at once when there is nothing to undo.
   * Only when the newest of those entries is the current one: anything else means history moved
   * on without this view, and stepping back would undo what the person did. */
  unwindOverlayHistory(keep = 0, then = null) {
    const entries = (this.overlayEntries ??= []);
    const extra = entries.length - keep;
    const current = typeof history === 'undefined' ? undefined : history.state?.mentisWorld?.id;
    if (extra <= 0 || current === undefined || current !== entries.at(-1) || typeof history.back !== 'function') {
      if (extra > 0) entries.length = keep;
      then?.();
      return false;
    }
    entries.length = keep;
    this.stepBack(extra, then);
    return true;
  }

  hasOpenOverlay() {
    if (this.overlayStack?.length) return true;
    return Boolean(
      this.roomPanel?.dialog?.open
      || this.topicPanel?.isOpen
      || this.card
      || (this.dom?.help && !this.dom.help.hidden)
      || this.trayOpen
      || (this.dom?.say && !this.dom.say.hidden && this.mode !== 'hall')
      || (this.dialogUserOpened && this.dom?.dialog && !this.dom.dialog.hidden)
    );
  }

  closeTopOverlay(fromHistory = false) {
    const prev = this._fromHistory;
    this._fromHistory = fromHistory;
    try {
      while (this.overlayStack?.length) {
        const top = this.overlayStack.at(-1);
        if (top === 'roomPanel' && this.roomPanel?.dialog?.open) { this.roomPanel.close({ fromHistory }); return true; }
        if (top === 'topics' && this.topicPanel?.isOpen) { this.topicPanel.close({ fromHistory }); return true; }
        if (top === 'help' && this.dom?.help && !this.dom.help.hidden) { this.toggleHelp(false); return true; }
        if (top === 'card' && this.card) { this.closeCard(); return true; }
        if (top === 'tray' && this.trayOpen) { this.toggleTray(false); return true; }
        if (top === 'say' && this.dom?.say && !this.dom.say.hidden && this.mode !== 'hall') { this.closeSay(); return true; }
        if (top === 'dialog' && this.dom?.dialog && !this.dom.dialog.hidden) { this.closeDialog(); return true; }
        this.overlayStack.pop();
      }
      if (this.roomPanel?.dialog?.open) { this.roomPanel.close({ fromHistory }); return true; }
      if (this.topicPanel?.isOpen) { this.topicPanel.close({ fromHistory }); return true; }
      if (this.dom?.help && !this.dom.help.hidden) { this.toggleHelp(false); return true; }
      if (this.card) { this.closeCard(); return true; }
      if (this.trayOpen) { this.toggleTray(false); return true; }
      if (this.dom?.say && !this.dom.say.hidden && this.mode !== 'hall') { this.closeSay(); return true; }
      if (this.dialogUserOpened && this.dom?.dialog && !this.dom.dialog.hidden) { this.closeDialog(); return true; }
      return false;
    } finally {
      this._fromHistory = prev;
    }
  }

  onPopState() {
    // A traversal this view started is its own, wherever it lands.
    if (this.ignoringPops > 0) { this.settlePops(false); return; }
    const hash = typeof location !== 'undefined' ? (location.hash || '') : '';
    if (hash !== '#world' && !hash.startsWith('#world/')) return;
    // Window entries above the one Back (or Forward) landed on are behind the person now.
    const landed = Number(history.state?.mentisWorld?.id);
    if (Number.isFinite(landed) && this.overlayEntries?.length) this.overlayEntries = this.overlayEntries.filter(id => id <= landed);
    if (this.hasOpenOverlay()) {
      this.closeTopOverlay(true);
      return;
    }
    const room = this.roomFromLocation();
    if (room) {
      if (this.mode !== 'hall' || lower(room) !== this.hall) {
        this._fromHistory = true;
        try { this.visit(room); } finally { this._fromHistory = false; }
      }
    } else if (this.mode === 'hall') {
      this.leaveRoom({ fromHistory: true });
    }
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
      // A replaced canvas reports its own loss when `abandon` gives it up.
      if (canvas !== this.dom.canvas) return;
      this.lost = true;
      this.status('The graphics context was lost. Waiting for the browser to restore it…');
    }, { signal });
    canvas.addEventListener('webglcontextrestored', () => {
      this.scene.abandon();
      const fresh = el('canvas', { class: 'w3d-canvas', 'aria-hidden': 'true' });
      canvas.replaceWith(fresh);
      this.dom.canvas = fresh;
      this.scene = new WorldScene(fresh);
      this.paint(this.shownLook);
      this.watchContext();
      this.lost = false;
      this.status(null);
      this.layoutKey = null;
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
    this.roomPanel?.onEvent(event);
    if (this.world.shape !== this.seenShape) this.shapeDirty = true;
    if (event.type !== 'message') return;
    const d = event.data || {};
    // One inside a building is inside the one it last spoke in: from now, not from when the
    // effects of its message are played, which a busy stream may drop first.
    if (!replay && d.room != null && d.from != null) this.rehome(d.from);
    this.noticeReply(d, replay);
  }

  // ── Replies to the Operator ──────────────────────────────────────────────

  /**
   * A message that answers the Operator (replies.js) goes in the Replies tray; a live one flies
   * there as an envelope. History filling a hall, and anything while the replay is scrubbed, only
   * goes in the tray: replayed messages never fly.
   */
  noticeReply(d, replay) {
    const op = this.world.operator;
    if (!op) return;
    const at = replay ? (Date.parse(d.ts) || Date.now()) : Date.now();
    if (!replay && d.room != null && lower(d.from) === lower(op)) this.replies.noteOperatorMessage(d.room, d.body, at);
    const item = this.replies.offer(d, op, at, replay);
    if (item && !replay && this.scrubAt === null) this.fly(item);
    if (item || this.trayOpen) this.drawTray();
  }

  /** The rooms a broadcast from here reaches: those the Operator sits in that are not secure. */
  operatorRooms() {
    const op = lower(this.world.operator);
    return [...this.world.rooms.values()].filter(r => !r.secure && r.members.some(m => lower(m) === op)).map(r => r.key);
  }

  /** Send `item`'s envelope from whoever answered towards the Operator and into the tray; with
   * reduced motion, or MAX_FLIGHTS already in the air, it only counts on the badge. */
  fly(item) {
    if (this.reduced || !this.scene || this.flights.length >= MAX_FLIGHTS) { this.landed(); return; }
    const node = el('div', { class: 'w3d-envelope', text: '✉' });
    this.dom.envelopes.append(node);
    this.flights.push({ item, node, start: performance.now(), from: this.flightSource(item) });
  }

  /** Where an envelope starts: the robot that answered, else its room's building on the island;
   * null (the stage's top corner) when neither is in view. */
  flightSource(item) {
    const robot = this.spritePos(item.from, 1.6);
    if (robot) return robot;
    if (this.mode === 'island' && item.room != null) {
      const i = this.plotIndex.get(lower(item.room));
      if (i !== undefined) { const p = this.plots[i]; return [p.x, p.height + 1, p.z]; }
    }
    return null;
  }

  /** Move the envelopes in the air; each one that arrives lands in the tray. */
  moveFlights(now) {
    if (!this.flights.length) return;
    const s = this.scene, d = this.dom;
    const stage = d.stage.getBoundingClientRect(), b = d.repliesBtn.getBoundingClientRect();
    const tray = { x: b.left - stage.left + b.width / 2, y: b.top - stage.top + b.height / 2 };
    const head = this.opSprite >= 0 ? s.project(...s.figureTop(this.op.x, 0, this.op.z, true, false)) : null;
    const op = head ? { x: head.x, y: head.y } : null;
    this.flights = this.flights.filter(f => {
      const t = (now - f.start) / FLIGHT_MS;
      if (t >= 1) { f.node.remove(); this.landed(); return false; }
      const seen = f.from ? s.project(...f.from) : null;
      const from = seen ? { x: seen.x, y: seen.y } : { x: s.size.width - 24, y: 24 };
      const p = flightPoint(t, from, op, tray);
      f.node.style.transform = `translate(${Math.round(p.x)}px, ${Math.round(p.y)}px) translate(-50%, -50%)`;
      return true;
    });
  }

  /** A reply reached the tray: the badge counts it and the button blinks once. */
  landed() {
    this.drawTray();
    const btn = this.dom.repliesBtn;
    if (!this.reduced) { btn.classList.remove('w3d-replies-new'); void btn.offsetWidth; btn.classList.add('w3d-replies-new'); }
    if (this.blips.on) this.blips.play(0, 'plane');
  }

  /** The badge (replies not seen yet, not counting those still in the air) and, while it is
   * open, the tray's list. */
  drawTray() {
    const d = this.dom;
    if (!d) return;
    if (this.trayOpen) this.replies.seen();
    const n = Math.max(0, this.replies.unseen - this.flights.length);
    d.repliesCount.hidden = n === 0;
    d.repliesCount.textContent = n > 99 ? '99+' : String(n);
    d.repliesBtn.setAttribute('aria-label', `Replies to the Conductor${n ? `, ${n} new` : ''} (R)`);
    if (!this.trayOpen || this.trayReading) return;
    const items = this.replies.items;
    const focused = d.trayList.contains(document.activeElement) ? document.activeElement.dataset.id : null;
    d.trayEmpty.hidden = items.length > 0;
    d.trayList.hidden = false;
    d.trayList.replaceChildren(...items.map(item => el('li', {},
      el('button', { type: 'button', class: 'w3d-tray-item', 'data-id': item.id ?? '', title: 'Read the whole message', onclick: () => this.readReply(item) },
        el('span', { class: 'w3d-tray-who', text: item.from }),
        el('span', { class: 'w3d-tray-when', text: clock(item.ts ?? item.at) }),
        el('span', { class: 'w3d-tray-where', text: item.room != null ? this.world.rooms.get(lower(item.room))?.title ?? item.room : 'direct to you' }),
        el('span', { class: 'w3d-tray-line', text: this.replyLine(item) })))));
    if (focused != null) [...d.trayList.querySelectorAll('button')].find(x => x.dataset.id === focused)?.focus({ preventScroll: true });
  }

  replyLine(item) {
    if (typeof item.body === 'string') return firstLine(item.body);
    if (item.room != null && this.world.rooms.get(lower(item.room))?.secure) return 'Sealed: end-to-end encrypted.';
    return 'Text hidden (message previews are off).';
  }

  /** Open or close the tray (`on`), or toggle it. */
  toggleTray(on = !this.trayOpen) {
    const d = this.dom;
    const was = this.trayOpen;
    const fromHistory = Boolean(this._fromHistory);
    if (on && !was) this.trayOpener = typeof document !== 'undefined' ? document.activeElement : null;
    this.trayOpen = on;
    this.trayReading = null;
    d.tray.hidden = !on;
    d.trayRead.hidden = true;
    d.repliesBtn.setAttribute('aria-expanded', String(on));
    this.drawTray();
    if (on) {
      if (!was) this.pushOverlayHistory?.('tray');
      (d.trayList.querySelector('button') ?? d.tray.querySelector('button'))?.focus({ preventScroll: true });
    } else if (was) {
      this.popOverlayHistory?.('tray', fromHistory);
      const back = this.trayOpener;
      this.trayOpener = null;
      if (this.returnFocus) this.returnFocus(back);
      else d.root.focus({ preventScroll: true });
    }
  }

  /** One reply whole, in the tray: the text fetched from the dashboard, put in as text. */
  async readReply(item) {
    const d = this.dom;
    this.trayReading = item;
    d.trayList.hidden = true;
    d.trayEmpty.hidden = true;
    d.trayRead.hidden = false;
    const text = el('pre', { class: 'w3d-tray-text', text: item.body ?? '' });
    const note = el('p', { class: 'w3d-tray-note', text: 'Loading the whole message…' });
    const back = el('button', { type: 'button', class: 'w3d-btn', text: '◀ Replies', title: 'Back to the list (Esc)', onclick: () => this.trayBack() });
    const room = item.room != null ? this.world.rooms.get(lower(item.room)) : null;
    const enter = room ? el('button', { type: 'button', class: 'w3d-btn', text: `Enter ${room.title}`, title: 'Walk into the room in the World', onclick: () => { this.enterRoom(room.key); } }) : null;
    // The dashboard's page for it, with the message marked (index.html reads `#rooms/ROOM/ID`, `#mail/AGENT/ID`).
    const href = item.id == null ? null : item.room != null ? `#rooms/${encodeURIComponent(item.room)}/${item.id}`
      : item.reason === 'direct' ? `#mail/${encodeURIComponent(item.from)}/${item.id}` : null;
    const page = href ? el('a', { class: 'w3d-btn', href, text: item.room != null ? `Open in ${this.world.rooms.get(lower(item.room))?.title ?? item.room}` : 'Open in Mail', title: 'Open it on the dashboard page, marked' }) : null;
    d.trayRead.replaceChildren(
      el('div', { class: 'w3d-tray-actions' }, back, enter, page),
      el('div', { class: 'w3d-d-head' }, el('span', { class: 'w3d-d-name', text: item.from }),
        el('span', { class: 'w3d-d-when', text: `${item.room != null ? this.world.rooms.get(lower(item.room))?.title ?? item.room : `to ${item.to == null || lower(item.to) === lower(this.world.operator) ? 'you' : item.to}`} · ${clock(item.ts ?? item.at)}` })),
      text, note);
    back.focus({ preventScroll: true });
    if (item.id == null) { note.textContent = 'This message has no id to fetch it by.'; return; }
    try {
      const m = await this.api(`/messages/${encodeURIComponent(item.id)}${item.room != null ? `?room=${encodeURIComponent(item.room)}` : ''}`);
      if (this.trayReading !== item) return;
      if (typeof m?.text === 'string') {
        text.textContent = item.body = m.text;
        item.partial = false;
        note.hidden = true;
      } else {
        text.hidden = !item.body;
        note.textContent = m?.encrypted ? 'End-to-end encrypted: only the room\'s members can read it.'
          : m?.hidden ? 'The text is hidden while message previews are off (Settings).' : 'There is no text to show.';
      }
    } catch (e) {
      if (this.trayReading === item) note.textContent = e.code === 'message_gone' ? 'The daemon no longer holds this message.' : (e.message || String(e));
    }
  }

  /** From one reply back to the list. */
  trayBack() {
    const id = this.trayReading?.id;
    this.trayReading = null;
    this.dom.trayRead.hidden = true;
    this.drawTray();
    const btn = [...this.dom.trayList.querySelectorAll('button')].find(x => x.dataset.id === String(id ?? ''));
    (btn ?? this.dom.tray.querySelector('button'))?.focus({ preventScroll: true });
  }

  /** Keep both controls as the CRT and Motion switches are kept; this view hears of it too. */
  setLook(choice, dayNight) {
    storeLook(choice, dayNight);
    // Without storage the event reads the default back: show what was chosen.
    this.applyLook({ choice, dayNight });
  }

  /** Show the controls as they stand now, fading over from the colours on screen. */
  applyLook({ choice, dayNight } = storedLook()) {
    this.looked = { choice, dayNight };
    this.dom.look.value = choice;
    this.dom.look.disabled = this.dom.dayNight.checked = dayNight;
    const name = lookAt(choice, dayNight, new Date().getHours());
    if (name === this.look) return;
    const from = this.shownLook;
    this.look = name;
    this.fade = from && !this.reduced ? { from, at: performance.now() } : null;
    if (!this.fade) this.paint(LOOKS[name]);
  }

  watchHeight() {
    const fit = () => this.fitHeight(), { signal } = this.stop;
    window.addEventListener('resize', fit, { signal });
    window.visualViewport?.addEventListener('resize', fit, { signal });
    fit();
  }

  paint(look) {
    this.shownLook = look;
    this.scene?.setLook(look);
  }

  fadeLook(now) {
    if (!this.fade) return;
    const t = this.reduced ? 1 : Math.min(1, (now - this.fade.at) / FADE_MS);
    this.paint(t < 1 ? mixLook(this.fade.from, LOOKS[this.look], t) : LOOKS[this.look]);
    if (t === 1) this.fade = null;
  }

  /** Follow a choice made elsewhere, and the clock. Only a change to what is stored reads it
   * again, so a choice holds in a browser that stores nothing. */
  watchLook() {
    const reread = () => this.applyLook(), recheck = () => this.applyLook(this.looked);
    document.addEventListener(LOOK_KEY, reread, { signal: this.stop.signal });
    window.addEventListener('storage', e => { if (e.key === LOOK_KEY || e.key === DAY_NIGHT_KEY) reread(); }, { signal: this.stop.signal });
    document.addEventListener('visibilitychange', () => { if (!document.hidden) recheck(); }, { signal: this.stop.signal });
    const clock = setInterval(recheck, 60_000);
    this.stop.signal.addEventListener('abort', () => clearInterval(clock));
  }

  // ── Building the scene from the model ────────────────────────────────────

  /** Recompute plots, sprites and icons when rooms, membership or presence changed. */
  rebuild(force = false) {
    const w = this.world, unseen = !this.fitted;
    this.seenShape = w.shape;
    this.shapeDirty = false;
    const rooms = [...w.rooms.values()];
    // A building's plot and size go by the agents in its room; the Operator is not counted.
    const agentsIn = new Map(rooms.map(r => [r.key, r.members.filter(m => !w.agents.get(lower(m))?.operator).length]));
    const key = rooms.map(r => `${r.key}:${r.lot}:${r.system}:${agentsIn.get(r.key)}:${+r.private}${+r.secure}${+r.paused}`).join('|');
    if (key !== this.layoutKey || force) {
      this.layoutKey = key;
      const { plots, radius, ...plan } = this.planFor(rooms);
      this.radius = Math.max(MIN_ISLAND, radius);
      this.plan = plan;
      this.plots = [];
      this.plotIndex = new Map();
      // Each room's building is made again only when what it shows changes. A new one rises
      // from the ground, one that changes size from its old height.
      const before = this.made, made = new Map();
      for (const r of rooms.sort((a, b) => (a.key < b.key ? -1 : 1))) {
        const p = plots.get(r.key);
        if (!p) continue;
        this.plotIndex.set(r.key, this.plots.length);
        const agents = agentsIn.get(r.key);
        const plot = { ...p, system: r.system, members: agents, key: r.key, name: r.name, title: r.title, private: r.private, secure: r.secure, paused: r.paused };
        const was = before?.get(r.key);
        const shows = [r.name, r.system, sizeFor(agents), r.private, r.secure, r.paused].join('/');
        const building = was?.shows === shows ? was.building : buildingFor({ ...plot, agents });
        let { born, from } = was ?? { born: before ? this.time : -1e6, from: 0.02 };
        if (was && was.building.size !== building.size) [born, from] = [this.time, was.building.height / building.height];
        made.set(r.key, { shows, building, born, from });
        plot.building = building;
        plot.height = building.height;
        this.plots.push(plot);
      }
      this.made = made;
      this.orbit.setBounds(this.radius + 6, 8, this.farthest());
      // The first time, show the whole island. Rooms that arrive while a hall is open count as
      // seen, so the camera does not move later.
      if (!this.fitted) {
        this.fitted = rooms.length > 0;
        if (this.mode === 'island') this.fitIsland();
      }
      if (this.mode === 'island') this.pushIsland();
      // A hall shows its room's state and has a place for each agent in it.
      else if (w.rooms.has(this.hall)) this.buildHall(w.rooms.get(this.hall));
      this.fillRoomList();
    }
    // The hall's room is gone: back to the island. A list that is only late, or empty after a
    // reconnect, says nothing about the room.
    if (this.mode === 'hall' && !w.stale && w.rooms.size && !w.rooms.has(this.hall)) {
      const title = this.dom.place.textContent;
      this.leaveRoom();
      this.toast(`The room ${title} is gone.`, false);
    }
    this.placeAgents();
    if (this.pendingRoom && w.rooms.size) {
      const wanted = this.pendingRoom;
      const fromHistory = Boolean(this._pendingFromHistory);
      this.pendingRoom = null;
      this._pendingFromHistory = false;
      this.enterRoom(lower(wanted), { fromHistory });
      // Opened straight into a hall: there is no island view to keep.
      if (unseen) this.islandView = null;
    }
  }

  /** Go into the hall of `room` (its name, any case): now when the island is built, otherwise as
   * soon as it is (`#world/ROOM` while the World is open). */
  visit(room) {
    const key = lower(room);
    const fromHistory = Boolean(this._fromHistory);
    if (this.world.rooms.has(key) && this.plots.length) this.enterRoom(key, { fromHistory });
    else { this.pendingRoom = room; this._pendingFromHistory = fromHistory; }
  }

  /** The island's plan, worked out again only when the rooms or their lots change. */
  planFor(rooms) {
    const names = rooms.map(r => `${r.name}:${r.lot}:${r.system}`).sort().join('\n');
    if (names !== this.plotNames) {
      this.plotNames = names;
      this.laid = planIsland(rooms);
    }
    return this.laid;
  }

  pushIsland() {
    const s = this.scene;
    if (!s) return;
    s.setMode('island');
    s.setIsland({ ...this.plan, plots: this.plots, radius: this.radius });
    s.setBuildings(this.plots.map(p => ({
      key: p.key, x: p.x, z: p.z, building: p.building, born: this.made.get(p.key).born, from: this.made.get(p.key).from,
      flags: (p.private ? 1 : 0) | (p.paused ? 2 : 0) | (p.secure ? 4 : 0),
    })));
    this.glowAt = 0;
  }

  /** `heading`: the way the agent faces, an angle from the z axis. */
  spriteFor(agent, x, z, heading, extra = 0, y = 0) {
    const operator = agent.operator;
    const a = avatarFor(agent.name, operator);
    const flags = (agent.listening || agent.awake || operator ? 1 : 0) | (operator ? 2 : 0) | (agent.shared ? 4 : 0) | extra;
    const { kind } = robotFor(a.hash, operator);
    const color = [a.rgb >> 16 & 255, a.rgb >> 8 & 255, a.rgb & 255].map(v => v / 255);
    return { x, y, z, look: kind + 16 * a.pattern, flags, phase: (a.hash % 1000) / 1000, heading, color, key: agent.key };
  }

  /** Where every agent stands now: inside its home building, out on the island, or in the hall. */
  placeAgents() {
    const s = this.scene;
    if (!s) return;
    this.placedNow = true;
    const w = this.world;
    const list = [];
    this.inside = new Map();
    // A Chief of Staff wears the headset and clipboard; a Leader wears the hat and raises the
    // megaphone while speaking in a hall; a room admin wears the police badge. Either
    // role combines with the badge, never with each other.
    const shown = this.mode === 'island' ? null : this.hall;
    const chiefs = chiefKeys(w, shown), leads = leadKeys(w, shown), admins = adminKeys(w, shown);
    const lead = a => (chiefs.has(a.key) ? CHIEF : leads.has(a.key) ? LEADER : 0) | (admins.has(a.key) ? BADGE : 0);
    if (this.mode === 'island') {
      const loose = [];
      for (const a of w.agents.values()) {
        if (a.operator) continue;
        // In a room it is inside that building: not drawn, and what starts from it starts at
        // the door.
        const plot = this.plots[this.plotIndex.get(homeRoom(a))];
        if (plot) this.inside.set(a.key, this.doorOf(plot));
        else loose.push(a);
      }
      const around = { ...this.plan, plots: this.plots, radius: this.radius };
      loose.sort((x, y) => (x.key < y.key ? -1 : 1));
      [this.solid, this.cars] = [s.solid, s.roadCars];
      const walkers = this.strollers.place(loose.map(a => a.key), around, this.solid, this.cars, this.clock);
      loose.forEach((a, i) => {
        const walker = walkers[i];
        // Of a big crowd come at once, some are only put in the next frames.
        if (!walker) return;
        walker.awake = a.listening || a.awake;
        walker.walking &&= (a.listening || a.awake) && !this.reduced;
        walker.sprite = list.length;
        list.push(this.spriteFor(a, walker.x, walker.z, walker.heading, (walker.walking ? 32 : 0) | lead(a)));
      });
    } else {
      const room = w.rooms.get(this.hall);
      const plan = room ? this.seating(room) : null;
      // Someone came or went, or was promoted: the chairs and laptops are laid again.
      if (plan && plan !== this.hallPlan) this.buildHall(room);
      for (const name of plan?.names ?? []) {
        const a = w.agents.get(lower(name));
        if (!a) continue;
        // Seated at its table, facing its middle.
        const seat = seatAt(plan.size, plan.seats.get(lower(name)));
        list.push(this.spriteFor(a, seat.x, seat.z, seat.heading, 8 | (a.listening || a.awake ? 0 : 16) | lead(a), plan.size.height));
      }
    }
    const operator = w.operator ? w.agents.get(lower(w.operator)) : null;
    if (operator) list.push(this.spriteFor(operator, this.op.x, this.op.z, this.opHeading, this.armFlag()));
    this.spriteAt = list;
    this.spriteOf = new Map(list.map((sp, i) => [sp.key, i]));
    for (const sp of list) this.spots.set(sp.key, [sp.x, sp.y ?? 0, sp.z]);
    for (const [key, home] of this.inside) this.spots.set(key, home.at);
    this.opSprite = operator ? list.length - 1 : -1;
    this.leaderSprites = list.flatMap((sp, i) => (sp.flags & LEADER ? [i] : []));
    this.raiseMegaphones(performance.now(), list);
    this.syncTyping?.(Date.now(), list);
    s.setSprites(list);
    this.stats.rooms = w.rooms.size;
    this.stats.agents = w.agents.size;
    this.stats.sprites = list.length;
    this.dom.counts.textContent = `${w.rooms.size} rooms · ${w.agents.size} agents`;
    this.fillFollowList();
    // Who is in which room may have changed.
    this.showCardStatus();
  }

  /** Where one inside the building of `plot` is: the room, and its door. */
  doorOf(plot) {
    return { room: plot.key, at: [plot.x, 0, plot.z + plot.building.ground.z1] };
  }

  /** `name` spoke in a room, as the message is taken in: one inside a building is now inside that
   * of the room it spoke in, if it is a member, and its Follow, sparks, planes and card go with
   * it. Nothing else moves. */
  rehome(name) {
    const key = lower(name), was = this.inside.get(key);
    if (this.mode !== 'island' || !was) return;
    const a = this.world.agents.get(key), plot = a && this.plots[this.plotIndex.get(homeRoom(a))];
    if (!plot || plot.key === was.room) return;
    const home = this.doorOf(plot);
    this.inside.set(key, home);
    this.spots.set(key, home.at);
    if (this.card?.key === key) this.showCardStatus();
  }

  /** The island's frame, `dt` seconds on, the frame begun at `since` (`performance.now()`): a
   * changed island goes on being built, and whatever of it is done is in place before anyone is
   * drawn on it; those in no room who are listening stroll about, unless motion is off. The
   * island's clock, which the cars go by too, goes on only then, and only while the island is
   * shown. */
  stroll(dt, since = performance.now()) {
    if (this.mode !== 'island') return;
    const left = () => FRAME_MS - (performance.now() - since);
    // A changed island's greenery and cars are built over a few frames: those standing in the way
    // of what arrives are placed again in the frame it is first drawn in.
    this.scene.buildGround(Math.max(0, Math.min(BUILD_MS, left() - STROLL_MS)));
    // Of a big crowd come at once, those not out yet are put a few milliseconds' worth a frame,
    // unless this frame has placed already.
    const waiting = this.strollers.waiting && !this.placedNow;
    if (this.scene.solid !== this.solid || this.scene.roadCars !== this.cars || waiting) this.placeAgents();
    this.placedNow = false;
    if (!this.reduced) this.clock += dt;
    this.strollers.work(Math.max(0, Math.min(STROLL_MS, left())), this.clock, this.op, !this.reduced);
    let moved = false;
    for (const walker of this.strollers.list) {
      if (this.reduced) walker.walking = false;
      else this.strollers.step(walker, dt, this.op, this.clock);
      const i = walker.sprite, sp = this.spriteAt[i], flags = (sp.flags & ~32) | (walker.walking ? 32 : 0);
      if (sp.flags !== flags) {
        sp.flags = flags;
        this.scene.setSpriteFlags(i, flags);
        moved = true;
      }
      if (sp.x !== walker.x || sp.z !== walker.z) {
        const spot = this.spots.get(walker.key);
        spot[0] = sp.x = walker.x;
        spot[2] = sp.z = walker.z;
        this.scene.moveSprite(i, walker.x, 0, walker.z);
        this.scene.setSpriteHeading(i, walker.heading);
        moved = true;
      }
    }
    if (moved) this.scene.commitSprites();
  }

  /** The agents who sit in a hall: its room's members but the Operator. */
  seated(room) {
    return (room?.members || []).filter(m => !this.world.agents.get(lower(m))?.operator);
  }

  /** Who sits where in the hall of `room`, as `{ names, seats, size }`: `seats` as `seatHall`
   * gives it, `size` as `hallSize`. Kept for each room while the page is open, so that nobody
   * moves when someone comes, goes or is promoted, but those it concerns; worked out again only
   * when the room's members or leaders change. */
  seating(room) {
    const names = this.seated(room), leaders = leaderKeys(this.world, room.key);
    const key = [room.system, names.map(lower).join('|'), [...leaders].join('|')].join('\n');
    const was = this.seatings?.get(room.key);
    if (was?.key === key) return was;
    const plan = { key, names, seats: seatHall(names, leaders, was?.seats), size: hallSize(names.length, room) };
    (this.seatings ??= new Map()).set(room.key, plan);
    return plan;
  }

  fillRoomList() {
    const sel = this.dom.rooms;
    const rooms = [...this.world.rooms.values()].sort((a, b) => (a.key < b.key ? -1 : 1));
    const picks = rooms.map(r => [r.key, `${r.title}${r.secure ? ' (sealed)' : r.paused ? ' (paused)' : r.private ? ' (private)' : ''}`]);
    // An unchanged list stays as it is: filling it again would take the focus from an open one.
    const key = JSON.stringify(picks);
    if (key === this.roomKey) return;
    this.roomKey = key;
    sel.replaceChildren(el('option', { value: '', text: 'Go to room…' }), ...picks.map(([value, text]) => el('option', { value, text })));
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

  enterRoom(key, opts = {}) {
    const room = this.world.rooms.get(key);
    if (!room) { this.toast(`The room ${key} is gone.`, false); return; }
    if (room.secure) {
      this.toast(`The room ${room.title} is a sealed vault: end-to-end encrypted. The World shows that it exists and how busy it is, never what is said.`, false);
      const i = this.plotIndex.get(key);
      if (i !== undefined) { this.focus = i; this.orbit.flyTo({ x: this.plots[i].x, z: this.plots[i].z, zoom: 22 }); }
      return;
    }
    const hadOverlay = (Array.isArray(this.overlayStack) && this.overlayStack.length > 0) || Boolean(typeof history !== 'undefined' && history.state?.mentisWorld?.overlay);
    this._suppressOverlayBack = true;
    try {
      this.topicPanel?.close();
      this.closeCard();
      if (this.trayOpen) this.toggleTray(false);
      if (this.dom?.help && !this.dom.help.hidden) this.toggleHelp(false);
      this.roomPanel?.close();
      if (Array.isArray(this.overlayStack)) this.overlayStack.length = 0;
    } finally {
      this._suppressOverlayBack = false;
    }
    // Kept as it is, or as a flight under way will leave it. A hall opens level.
    if (this.mode === 'island') this.islandView = { ...this.orbit.goal };
    this.orbit.level();
    this.music.setPlace(room.name);
    this.footsteps.reset();
    this.mode = 'hall';
    this.hall = key;
    this.followed = null;
    this.dom.follow.value = '';
    this.bubbles.clear();
    for (const n of this.bubbleNodes.values()) n.remove();
    this.bubbleNodes.clear();
    this.stopPlay();
    this.setScrubAt(null);
    this.dIndex = -1;
    this.hallHalf = this.seating(room).size.half;
    this.op = { x: 0, z: this.hallHalf - 1.6 };
    this.opHeading = Math.PI;
    this.buildHall(room);
    this.placeAgents();
    this.orbit.setBounds(this.hallHalf * 3, 6, this.hallHalf * 20);
    // The conversation opens with the hall, unless the stage is too narrow to share.
    this.dom.chatFoot.append(this.dom.say);
    this.dom.say.hidden = false;
    this.dom.sayInput.value = '';
    this.palette?.close();
    this.dropAsk();
    this.labelSay(room);
    this.dialogUserOpened = false;
    if (this.dom.stage.clientWidth > PHONE_WIDTH) this.openDialog(null, false, { auto: true });
    this.frameHall();
    this.scene.clearFx();
    this.feed?.focusRoom(room.name);
    this.dom.place.textContent = room.title;
    this.dom.back.hidden = false;
    this.dom.controls.hidden = false;
    this.noteTopics();
    this.dom.log.hidden = !this.dom.dialog.hidden;
    this.dom.scrub.hidden = false;
    for (const n of this.labelNodes) n.hidden = true;
    this.announce(`Entered the room ${room.title}: ${room.members.length} members. G opens room controls, Tab opens the conversation, Enter speaks, Escape goes back.`);
    this.noteTipMode();
    if (opts?.fromHistory) {
      try {
        if (history.state?.mentisWorld?.room !== room.name) {
          history.replaceState({ mentisWorld: { mode: 'hall', room: room.name, id: ++this.historySeq } }, '', `#world/${encodeURIComponent(room.name)}`);
        }
      } catch { /* sandboxed */ }
      this.onPlaceChange?.(room.name);
    } else {
      this.pushPlaceHistory('hall', room.name, hadOverlay);
    }
  }

  buildHall(room) {
    const s = this.scene, plan = this.seating(room);
    this.hallPlan = plan;
    this.hallHalf = plan.size.half;
    s.setMode('hall');
    const colors = plan.names.map(name => avatarFor(name, false).rgb);
    const hall = hallFor(typeFor(room.name, false), colors, room, plan.names.map(name => plan.seats.get(lower(name))));
    s.setHall(hall);
    // On the wall's own mesh, so it hides with the wall.
    const wall = s.walls?.[hall.clock.wall]?.mesh;
    if (wall) {
      this.wallClock ??= wallClock(THREE);
      this.wallClock.mount(wall, hall.clock.at, hall.clock.turn);
    }
  }

  /** The island's camera goes with the Operator. A hall is framed whole and stays, unless the
   * view is close enough that the Operator could walk out of it. */
  keepInView() {
    const goal = this.orbit.goal;
    const close = this.mode === 'hall' && goal.zoom < this.hallView.zoom * 0.75;
    if (this.mode === 'island' || close) Object.assign(goal, { x: this.op.x, z: this.op.z });
    else Object.assign(goal, { x: this.hallView.x, z: this.hallView.z });
    this.orbit.constrain(goal);
  }

  /** Open the list of the hall's active topics over the stage, or close it. */
  toggleTopics() {
    if (this.topicPanel.isOpen) {
      this.topicPanel.close();
      // Pressed behind the menu, the button goes out of sight with it: the World keeps the keys.
      const { menu, root } = this.dom;
      if (menu.contains(menu.ownerDocument.activeElement)) root.focus({ preventScroll: true });
      return;
    }
    if (this.mode !== 'hall') return;
    this.closeCard();
    if (this.trayOpen) this.toggleTray(false);
    // Closed through its own path, so that its Back entry goes with it.
    if (!this.dom.help.hidden) this.toggleHelp(false);
    this.dom.tip.hidden = true;
    this.board.point(false);
    this.held.clear();
    this.topicPanel.open(this.world.rooms.get(this.hall)?.topics);
  }

  /** The bar's Topics button, shown in a hall with how many topics are active; the open list
   * follows them. */
  noteTopics() {
    const room = this.mode === 'hall' ? this.world.rooms.get(this.hall) : null;
    this.dom.topics.hidden = !room;
    if (!room) return;
    const count = String(room.topics.length);
    if (this.dom.topicsCount.textContent !== count) {
      this.dom.topicsCount.textContent = count;
      this.dom.topics.setAttribute('aria-label', `Topics: ${count} active (T)`);
    }
    if (this.topicPanel?.isOpen) this.topicPanel.fill(room.topics);
  }

  /** Look into the hall from a corner above, the whole room in the part of the stage that the
   * conversation leaves free. */
  frameHall() {
    const stage = this.dom.stage, width = stage.clientWidth || 1, height = stage.clientHeight || 1;
    const panel = this.panelRoom(), half = this.hallHalf;
    this.markFree(panel);
    // Seen from the corner a hall is about 3.1 times `half` wide and 2.3 times high.
    const tallPerPx = Math.max((half * 3.3) / Math.max(1, width - panel.right), (half * 2.3) / Math.max(1, (height - panel.bottom) * 0.92));
    const zoom = (tallPerPx * height) / (2 * Math.tan((FOV * Math.PI) / 360));
    const yaw = HALL_YAW, pitch = HALL_PITCH;
    // Aim above the floor, and beside the panel.
    const ahead = 24 / TILE / Math.tan(pitch), aside = (panel.right / 2) * tallPerPx, down = (panel.bottom / 2) * tallPerPx / Math.sin(pitch);
    this.hallView = {
      x: -Math.sin(yaw) * ahead + Math.cos(yaw) * aside + Math.sin(yaw) * down,
      z: -Math.cos(yaw) * ahead - Math.sin(yaw) * aside + Math.cos(yaw) * down,
      zoom,
    };
    this.orbit.jump({ ...this.hallView, yaw, pitch });
  }

  /** Notices centre on what the conversation leaves free. */
  markFree(panel = this.panelRoom()) {
    this.dom.stage.style.setProperty('--w3d-panel', `${panel.right}px`);
  }

  /** The stage pixels the open conversation takes, at the right or at the bottom. */
  panelRoom() {
    const panel = this.dom.dialog, stage = this.dom.stage;
    if (!panel || panel.hidden) return { right: 0, bottom: 0 };
    const beside = panel.offsetWidth < stage.clientWidth * 0.6;
    return beside ? { right: panel.offsetWidth, bottom: 0 } : { right: 0, bottom: panel.offsetHeight };
  }

  leaveRoom(opts = {}) {
    if (this.mode !== 'hall') return;
    const hadOverlay = (Array.isArray(this.overlayStack) && this.overlayStack.length > 0) || Boolean(typeof history !== 'undefined' && history.state?.mentisWorld?.overlay);
    this._suppressOverlayBack = true;
    try {
      this.topicPanel?.close();
      this.closeCard();
      if (this.trayOpen) this.toggleTray(false);
      if (this.dom?.help && !this.dom.help.hidden) this.toggleHelp(false);
      this.roomPanel?.close();
      if (Array.isArray(this.overlayStack)) this.overlayStack.length = 0;
    } finally {
      this._suppressOverlayBack = false;
    }
    this.music.setPlace(null);
    this.footsteps.reset();
    const key = this.hall;
    this.mode = 'island';
    this.hall = null;
    this.stopPlay();
    this.spots.clear();
    this.dialogUserOpened = false;
    this.closeDialog();
    this.dom.stage.append(this.dom.say);
    this.dom.say.hidden = true;
    this.dom.sayInput.value = '';
    this.palette?.close();
    this.dropAsk();
    this.bubbles.clear();
    for (const n of this.bubbleNodes.values()) n.remove();
    this.bubbleNodes.clear();
    this.board.hide();
    this.wallClock?.dispose();
    this.wallClock = null;
    this.feed?.focusRoom(null);
    const i = this.plotIndex.get(key);
    const p = i !== undefined ? this.plots[i] : null;
    this.op = p ? { x: p.x, z: p.z + p.side / 2 + 1.4 } : { ...OPERATOR_START };
    this.focus = i ?? -1;
    this.opHeading = 0;
    this.scene.clearFx();
    this.pushIsland();
    this.placeAgents();
    this.orbit.setBounds(this.radius + 6, 8, this.farthest());
    if (this.islandView) this.orbit.jump(this.islandView);
    else {
      this.orbit.level();
      this.fitIsland();
    }
    this.islandView = null;
    this.dom.place.textContent = 'The island';
    this.dom.back.hidden = true;
    this.dom.controls.hidden = true;
    this.dom.topics.hidden = true;
    this.dom.scrub.hidden = true;
    this.dom.hint.hidden = true;
    this.noteTipMode();
    this.announce('Back on the island.');
    if (opts?.fromHistory) {
      this.onPlaceChange?.(null);
    } else {
      this.pushPlaceHistory('island', null, hadOverlay);
    }
  }

  /** How far out the camera may stand on the island. */
  farthest() {
    return Math.max(80, this.radius * 4.5 * this.narrow());
  }

  /** The opening view: turned as ever, pulled back and aimed so the whole shore is on the stage.
   * A tall, narrow stage is filled by the buildings of a few rooms instead, or, with many, shows
   * the middle of the island, to be dragged about. */
  fitIsland() {
    const s = this.scene;
    const view = { x: 0, z: 0, zoom: this.radius * 3 * this.narrow(), yaw: HOME_YAW, pitch: HOME_PITCH };
    const tall = s.size.height > s.size.width * 1.2;
    const few = tall && this.plots.length > 0 && this.plots.length <= FEW_ROOMS;
    // Points `[x, y, z]` that are to be seen.
    const wanted = few
      // Wider than a building, for the name over it and the agents beside it.
      ? this.plots.flatMap(p => [[p.x - 4, 0, p.z], [p.x + 4, 0, p.z], [p.x, 0, p.z + 3], [p.x, p.height + 2, p.z]])
      // The whole coast, and the top of every building with the name over it.
      : [...Array.from({ length: 48 }, (_, i) => {
        const a = (i / 48) * Math.PI * 2, r = coastAt(a, this.radius) + 1.7;
        return [Math.cos(a) * r, 0, Math.sin(a) * r];
      }), ...this.plots.map(p => [p.x, p.height + 2, p.z])];
    const across = tall && !few ? 0.6 : 1;
    for (let pass = 0; pass < 6; pass++) {
      this.orbit.jump(view);
      this.orbit.writeUp(s.camera.up);
      s.aim(this.orbit, this.radius);
      const seen = wanted.map(([x, y, z]) => s.project(x, y, z));
      if (seen.some(p => !p)) { view.zoom *= 1.3; continue; }
      const xs = seen.map(p => p.x), ys = seen.map(p => p.y);
      const left = Math.min(...xs), right = Math.max(...xs), top = Math.min(...ys), bottom = Math.max(...ys);
      const { width, height } = s.size;
      const to = s.groundAt((left + right) / 2, (top + bottom) / 2), from = s.groundAt(width / 2, height / 2);
      if (to && from) { view.x += to[0] - from[0]; view.z += to[1] - from[1]; }
      view.zoom = this.orbit.now.zoom * Math.max((across * (right - left)) / (width * 0.94), (bottom - top) / (height * 0.9));
    }
    this.orbit.jump(view);
  }

  // ── Effects ──────────────────────────────────────────────────────────────

  /** The name of the room `name` is inside, on the island, else null. */
  indoors(name) {
    const home = this.mode === 'island' ? this.inside.get(lower(name)) : null;
    const room = home ? this.world.rooms.get(home.room) : null;
    return room?.title ?? null;
  }

  /** Where `name` is drawn, `lift` tiles up; for one inside a building, its door. */
  spritePos(name, lift = 1.6) {
    const i = this.spriteOf.get(lower(name));
    if (i === undefined) {
      const home = this.inside.get(lower(name));
      return home ? [home.at[0], lift, home.at[2]] : null;
    }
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
        const color = rgb(avatarFor(e.from, lower(e.from) === lower(this.world.operator)).rgb);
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
    const color = rgb(avatarFor(name, false).rgb);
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
    this.broadcastAt = performance.now();
    const quick = this.reduced, ring = quick ? 1.2 : 3.4;
    this.scene.addFx({ from: [0, 3.2, 0], to: [0, 3.2, 0], start: now, duration: ring, kind: 3, size: 1.6 });
    for (const p of this.plots) {
      if (p.secure) continue;
      const top = p.height + 1.6;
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
    this.scene.resize(w, h);
    this.orbit.aspect = w / h;
    this.fitBar();
    if (this.mode === 'hall') this.frameHall();
  }

  /** Keep the bar on one row: where it has not the width for everything, the look, sound and
   * help go behind the menu button, and where even that is not enough the room lists too. */
  fitBar() {
    const { root, bar, picks, menu, controls, topics, place, mode, counts, back } = this.dom;
    // Measure again only when the width or what the bar says has changed.
    const shows = [root.clientWidth, place.textContent, mode.textContent, counts.textContent, back.hidden, controls.hidden, topics.textContent].join('|');
    if (shows === this.barShows) return;
    this.barShows = shows;
    // Re-inserting a control drops its focus.
    const held = root.ownerDocument?.activeElement;
    const moved = held && (picks.contains(held) || topics.contains(held));
    root.classList.remove('w3d-tight', 'w3d-small');
    bar.insertBefore(picks, controls);
    bar.insertBefore(topics, controls);
    // A room's name cut short counts too: it matters more than what can go behind the button.
    const overflows = () => bar.scrollWidth > bar.clientWidth || place.scrollWidth > place.clientWidth;
    if (overflows()) {
      root.classList.add('w3d-tight');
      if (overflows()) {
        root.classList.add('w3d-small');
        menu.prepend(topics, picks);
      }
    }
    // Behind the closed menu it cannot hold the focus: the World has it.
    if (moved) (held.getClientRects().length ? held : root).focus({ preventScroll: true });
  }

  /** On a small screen the World takes what is visible below the page's header; all of the screen
   * while the on-screen keyboard is up or when the screen is very short. */
  fitHeight() {
    const root = this.dom.root;
    if (!matchMedia(SMALL_SCREEN).matches) {
      root.style.height = '';
      return;
    }
    const visible = window.visualViewport?.height ?? window.innerHeight;
    const typing = document.activeElement === this.dom.sayInput && visible < window.innerHeight * 0.8;
    // Too little under the header, as on a phone on its side: take the screen and scroll to it.
    const whole = typing || visible < 520;
    const top = whole ? 0 : root.getBoundingClientRect().top + window.scrollY;
    root.style.height = `${Math.max(240, Math.round(visible - top - 8))}px`;
    if (whole) root.scrollIntoView({ block: 'start' });
  }

  frame(now) {
    this.request = requestAnimationFrame(t => this.frame(t));
    if (!this.scene || this.lost || document.hidden) { this.last = now; return; }
    const dt = Math.min(0.1, Math.max(0, (now - this.last) / 1000));
    this.last = now;
    this.time += dt;
    const s = this.scene, u = s.u, since = performance.now();
    this.fadeLook(now);
    if (this.shapeDirty) this.rebuild();
    this.stroll(dt, since);
    s.clock = this.clock;
    this.raiseMegaphones(now);
    this.walk(dt);
    if (this.followed && this.mode === 'island') {
      const p = this.spritePos(this.followed, 0);
      if (p) { this.orbit.goal.x = p[0]; this.orbit.goal.z = p[2]; this.orbit.constrain(this.orbit.goal); }
    }
    this.playEffects();
    this.pad.update(dt);
    this.orbit.update(dt);
    this.orbit.writeUp(s.camera.up);
    u.uTime.value = this.time;
    u.uReduced.value = this.reduced ? 1 : 0;
    u.uFocus.value = this.mode === 'island' ? this.focus : -1;
    if (now - (this.glowAt ?? 0) > 200) { this.glowAt = now; this.updateGlow(now); }
    s.aim(this.orbit, this.mode === 'island' ? this.radius ?? 30 : this.hallHalf ?? 10);
    this.wallClock?.frame(this.reduced);
    s.render();
    if (this.mode === 'island') this.placeLabels();
    else {
      this.board.frame(s, this.hallHalf, this.world.rooms.get(this.hall) ?? null, this.reduced);
      this.placeBubbles(now);
    }
    this.moveFlights(now);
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

  /** A lead in a hall (a hat wearer; an admin with only the badge has no megaphone) shows its
   * megaphone, raised, exactly while a bubble of its own shows, as the Conductor raises his arms; on the
   * island, which has no bubbles, it stays down. `list` is the
   * sprites being placed, else those drawn, whose changed flags are sent to the scene. */
  raiseMegaphones(now, list) {
    const sprites = list ?? this.spriteAt;
    let changed = false;
    for (const i of this.leaderSprites ?? []) {
      const sp = sprites[i], up = this.mode === 'hall' && this.bubbles.speaking(sp.key, now);
      const flags = up ? sp.flags | RAISED : sp.flags & ~RAISED;
      if (flags === sp.flags) continue;
      sp.flags = flags;
      if (!list) { this.scene.setSpriteFlags(i, flags); changed = true; }
    }
    if (changed) this.scene.commitSprites();
  }

  /** Mark seated working agents in the open hall with `TYPING` so the sprite shader animates
   * their hands over the keyboard; clears it when they stop working or outside a hall. Scans the
   * room's recent log tail once per tick into a reused Set; `list` is the sprites being placed,
   * else those already drawn. */
  syncTyping(now, list) {
    const sprites = list ?? this.spriteAt;
    if (!sprites?.length) return;
    const room = this.mode === 'hall' ? this.world.rooms.get(this.hall) : null;
    const active = room ? workingInRoom(room, now, this._workingSet ??= new Set()) : null;
    let changed = false;
    for (let i = 0; i < sprites.length; i++) {
      const sp = sprites[i];
      const agent = active && (sp.flags & 8) !== 0 ? this.world.agents.get(sp.key) : null;
      const working = Boolean(agent && !agent.operator && (agent.listening || agent.awake) && active.has(agent.key || sp.key));
      const flags = working ? sp.flags | TYPING : sp.flags & ~TYPING;
      if (flags === sp.flags) continue;
      sp.flags = flags;
      if (!list) { this.scene.setSpriteFlags(i, flags); changed = true; }
    }
    if (changed) this.scene.commitSprites();
  }

  armFlag() {
    return armUp(this.mode, this.bubbles, this.world.operator, performance.now(), this.broadcastAt) ? OP_ARM_UP : 0;
  }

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
    const flags = OP_FLAGS | (moving ? 32 : 0) | this.armFlag();
    if (sp.flags !== flags) { sp.flags = flags; this.scene.setSpriteFlags(this.opSprite, flags); this.spritesDirty = true; }
    const prevX = this.op.x, prevZ = this.op.z, prevMode = this.mode;
    if (moving) {
      this.followed = null;
      const len = Math.hypot(f, side), yaw = this.orbit.now.yaw;
      const step = (WALK_SPEED * dt) / len;
      const dx = (side * Math.cos(yaw) - f * Math.sin(yaw)) * step, dz = (-side * Math.sin(yaw) - f * Math.cos(yaw)) * step;
      const next = { x: this.op.x + dx, z: this.op.z + dz };
      this.opHeading = Math.atan2(dx, dz);
      this.scene.setSpriteHeading(this.opSprite, this.opHeading);
      this.spritesDirty = true;
      if (this.mode === 'island') this.walkIsland(next); else this.walkHall(next);
      // A step out through the door has put the island's view back: it stays.
      if (this.mode === prevMode) this.keepInView();
    }
    if (this.mode === prevMode) {
      const speed = dt > 0 ? Math.hypot(this.op.x - prevX, this.op.z - prevZ) / dt : 0;
      this.footsteps.update(dt, speed, () => this.conductorSurface());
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
      const p = this.plots[i], half = solidHalf(p.building.size);
      if (Math.abs(next.x - p.x) < (p.halfWidth ? p.halfWidth / TILE : half) && Math.abs(next.z - p.z) < half) {
        // Walking into the front door goes in; any other wall stops.
        if (entersDoor(p, p.building.size, this.op, next)) {
          this.held.clear();
          this.enterRoom(p.key);
        }
        return;
      }
    }
    this.op = next;
  }

  walkHall(next) {
    const H = this.hallHalf;
    const step = hallStep(next.x, next.z, H, this.hallPlan.size.stands);
    if (step === 'leave') { this.held.clear(); this.leaveRoom(); return; }
    if (step === 'blocked') return;
    // The tables of the hall as laid stand in the way; the aisles between them are walked.
    const size = this.hallPlan.size, away = tableAway(size, next.x, next.z);
    if (away < size.chair + 0.4) return;
    this.op = next;
    const near = away < size.chair + 1.6;
    this.dom.hint.hidden = !near;
    if (near) this.dom.hint.textContent = 'A: speak at the table';
  }

  conductorSurface() {
    if (this.mode === 'hall') return surfaceAt({ mode: 'hall', hall: this.hall }, this.op.x, this.op.z);
    const ponds = (this.solid ?? []).filter(s => s[2] >= 1).map(([x, z, r]) => [x, z, r * (18 / 21)]);
    return surfaceAt({ mode: 'island', ...this.plan, plots: this.plots, radius: this.radius, ponds }, this.op.x, this.op.z);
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
      const at = s.project(...labelAnchor(p));
      if (!at || at.x < -60 || at.y < -20 || at.x > width + 60 || at.y > height + 20) continue;
      let node = this.labelNodes[used];
      if (!node) { node = el('div', { class: 'w3d-label' }); layer.append(node); this.labelNodes.push(node); }
      const sign = p.building.sign ?? p.name;
      if (node.dataset.key !== p.key || node.dataset.sign !== sign) {
        node.dataset.sign = sign;
        node.dataset.key = p.key;
        // The signs: locked, then paused; the stylesheet shows those the room's classes ask for.
        node.replaceChildren(el('i', { class: 'w3d-sign-lock' }), el('i', { class: 'w3d-sign-pause' }), sign);
      }
      // A room can be paused or resumed while its tag stays on screen.
      node.classList.toggle('w3d-label-locked', !!(p.private || p.secure));
      node.classList.toggle('w3d-label-secure', !!p.secure);
      node.classList.toggle('w3d-label-paused', !!p.paused);
      node.hidden = false;
      node.style.transform = `translate(${Math.round(at.x)}px, ${Math.round(at.y)}px) translate(-50%, -100%)`;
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
      node.classList.toggle('w3d-me', Boolean(b.action));
      node.classList.toggle('w3d-typing', b.typing);
      node.classList.toggle('w3d-scrolls', text.scrollHeight > text.clientHeight + 1);
      node.style.opacity = String(b.alpha);
      if (b.held || node.matches(':hover') || node.dataset.read) this.bubbles.keep(b.serial, now);
    }
    // Newest bubble of each speaker right over the head, older ones stacked above it by their
    // real heights, all kept inside the stage and below the replay bar; a bubble that would
    // cover one already placed moves up past it (or below it when there is no room above).
    const above = new Map();
    const placed = [];
    const top = 6, panel = this.panelRoom();
    const width = s.size.width - panel.right, height = s.size.height - panel.bottom;
    for (let i = shown.length - 1; i >= 0; i--) {
      const b = shown[i];
      const node = this.bubbleNodes.get(b.serial);
      // Over the head of the robot as it is drawn.
      const mine = lower(b.from) === lower(this.world.operator) && this.opSprite >= 0;
      const feet = mine ? [this.op.x, 0, this.op.z] : this.spritePos(b.from, 0);
      const flags = mine ? 0 : this.spriteAt[this.spriteOf.get(lower(b.from))]?.flags ?? 0;
      const head = feet ? s.figureTop(...feet, mine, (flags & 8) !== 0, (flags & LEADER) !== 0) : [0, 2.6, this.hallHalf - 1];
      const at = s.project(...head);
      if (!at) { node.hidden = true; continue; }
      node.hidden = false;
      const key = lower(b.from);
      const lift = above.get(key) ?? 0;
      above.set(key, lift + node.offsetHeight + 12);
      const w = node.offsetWidth, h = node.offsetHeight;
      const x = Math.min(Math.max(at.x, w / 2 + 4), width - w / 2 - 4);
      const y = freeSpot(placed, x, w, h, Math.max(top + h, at.y - lift), top, height - 4);
      placed.push({ x, y, w, h });
      node.style.transform = `translate(${Math.round(x)}px, ${Math.round(y)}px) translate(-50%, -100%)`;
    }
    for (const [serial, node] of this.bubbleNodes) if (!alive.has(serial)) { node.remove(); this.bubbleNodes.delete(serial); }
  }

  /** A bubble's node: a button (click opens the conversation at its message) with the name and
   * a text box that scrolls a whole line per wheel notch. */
  makeBubble(b) {
    const text = el('span', { class: 'w3d-bubble-text' });
    const node = el('button', { type: 'button', class: `w3d-bubble w3d-bubble-${b.kind}`, tabindex: '-1' },
      el('span', { class: 'w3d-bubble-name', text: b.kind === 'operator' ? CONDUCTOR : worldName(b.from, this.world.operator) }), text);
    // Kept from the press: in some browsers a click does not say what made it.
    let pressed = '';
    node.addEventListener('pointerdown', e => { pressed = e.pointerType; });
    node.addEventListener('click', e => {
      const r = this.dom.canvas.getBoundingClientRect();
      const agent = pressed === 'touch' ? this.agentNear({ x: e.clientX - r.left, y: e.clientY - r.top }) : null;
      if (agent) this.openCard(agent); else this.openDialog(b.id);
    });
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
    canvas.hidden = this.mode !== 'island';
    // A hidden or unlaid canvas has no width to draw to.
    if (!canvas.clientWidth) return;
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
    const body = this.dom.tipBody || tip;
    // A robot in front of the screen wins the click, so it wins the pointer too.
    const onScreen = hit?.agent == null && !this.card && this.board.covers(p) && !this.agentNear(p);
    this.board.point(onScreen);
    if (!onScreen && (!hit || this.card)) { tip.hidden = true; this.dom.canvas.style.cursor = hit ? 'pointer' : ''; return; }
    this.dom.canvas.style.cursor = 'pointer';
    body.replaceChildren();
    if (onScreen) body.append(el('div', { text: 'Click to open the topics' }));
    else if (hit.building != null && this.mode === 'island') {
      const plot = this.plots[hit.building];
      const room = plot && this.world.rooms.get(plot.key);
      if (!room) { tip.hidden = true; return; }
      const flags = [room.secure ? 'sealed vault (end-to-end encrypted)' : null, room.private ? 'private' : 'public', room.paused ? 'paused' : null].filter(Boolean).join(' · ');
      body.append(el('strong', { text: room.title }), el('div', { text: `${room.members.length} members · ${perMinute(room, performance.now())} msg/min` }), el('div', { class: 'w3d-tip-muted', text: flags }),
        el('div', { class: 'w3d-tip-muted', text: room.secure ? 'Its words stay inside.' : 'Click to walk in' }));
    } else if (hit.agent != null) {
      const sp = this.spriteAt[hit.agent];
      const a = sp && this.world.agents.get(sp.key);
      if (!a) { tip.hidden = true; return; }
      const rooms = [...a.rooms].map(r => this.world.rooms.get(r)?.title ?? r).slice(0, 6).join(', ');
      body.append(el('strong', { text: a.operator ? `${CONDUCTOR} (you)` : worldName(a.name, this.world.operator) }),
        el('div', { text: [presenceText({ listening: a.listening, awake: a.awake, ago: a.activeAt == null ? null : (performance.timeOrigin + performance.now() - a.activeAt) / 1000 }, a.operator), a.shared ? 'name shared by two sessions' : null, a.provider].filter(Boolean).join(' · ') }),
        el('div', { class: 'w3d-tip-muted', text: rooms || 'in no room' }));
    } else { tip.hidden = true; return; }
    tip.hidden = false;
    const { width } = this.scene.size;
    tip.style.transform = `translate(${Math.round(Math.min(p.x + 14, width - 240))}px, ${Math.round(p.y + 14)}px)`;
  }

  closeTip() {
    const tip = this.dom?.tip;
    if (!tip || tip.hidden) return;
    const held = typeof document !== 'undefined' && tip.contains?.(document.activeElement);
    tip.hidden = true;
    this.board?.point?.(false);
    if (held) {
      if (this.returnFocus) this.returnFocus(null);
      else this.dom.root.focus({ preventScroll: true });
    }
  }

  // ── Input ────────────────────────────────────────────────────────────────

  bindInput() {
    const { canvas, root, map } = this.dom, { signal } = this.stop;
    const on = (target, type, fn, opts = {}) => target.addEventListener(type, fn, { signal, ...opts });
    this.pad = cameraPad(this.dom.stage, this.orbit, {
      stopFollowing: () => this.setFollow(null),
      reset: () => {
        this.orbit.level();
        if (this.mode === 'hall') this.frameHall();
        else if (this.radius) this.fitIsland();
      },
      signal,
    });
    // One pointer turns the view, two zoom, twist and move it.
    const pointers = new Map();
    let drag = null;
    const span = () => {
      const [p, q] = [...pointers.values()];
      return { angle: Math.atan2(p.y - q.y, p.x - q.x), length: Math.hypot(p.x - q.x, p.y - q.y), x: (p.x + q.x) / 2, y: (p.y + q.y) / 2 };
    };
    const lift = e => {
      if (!pointers.delete(e.pointerId)) return null;
      const ended = drag;
      if (!pointers.size) drag = null;
      return pointers.size ? null : ended;
    };
    on(canvas, 'contextmenu', e => e.preventDefault());
    on(this.dom.toast, 'click', () => this.dismissToast());
    on(canvas, 'pointerdown', e => {
      canvas.setPointerCapture(e.pointerId);
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (pointers.size === 1) drag = { moved: 0, pan: e.button === 2 || e.shiftKey };
      else drag.moved = Infinity;
      this.dom.closeMenu();
      root.focus({ preventScroll: true });
    });
    on(canvas, 'pointermove', e => {
      const r = canvas.getBoundingClientRect();
      this.pointer = e.pointerType === 'touch' ? null : { x: e.clientX - r.left, y: e.clientY - r.top };
      const last = pointers.get(e.pointerId);
      if (!last) return;
      const dx = e.clientX - last.x, dy = e.clientY - last.y;
      const before = pointers.size === 2 ? span() : null;
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (before) {
        const after = span();
        this.followed = null;
        if (before.length && after.length) this.orbit.zoomBy(before.length / after.length);
        if (Math.min(before.length, after.length) > 12) {
          const turn = after.angle - before.angle;
          this.orbit.rollBy(Math.atan2(Math.sin(turn), Math.cos(turn)));
        }
        this.orbit.pan(after.x - before.x, after.y - before.y, r.height);
        return;
      }
      if (pointers.size !== 1) return;
      drag.moved += Math.abs(dx) + Math.abs(dy);
      if (drag.moved < 4) return;
      this.followed = null;
      if (drag.pan) this.orbit.pan(dx, dy, r.height); else this.orbit.orbit(dx, dy);
    });
    on(canvas, 'pointerleave', () => { this.pointer = null; this.dom.tip.hidden = true; this.board.point(false); });
    on(canvas, 'pointercancel', lift);
    on(canvas, 'lostpointercapture', lift);
    on(canvas, 'pointerup', async e => {
      const touch = e.pointerType === 'touch', ended = lift(e);
      // A finger is less steady than a mouse.
      if (!ended || ended.moved >= (touch ? 12 : 5)) return;
      const r = canvas.getBoundingClientRect(), at = { x: e.clientX - r.left, y: e.clientY - r.top };
      // A hover pick may be under way: wait a frame and try again rather than lose the click.
      let hit;
      for (let tries = 0; tries < 6 && hit === undefined && !this.stop.signal.aborted; tries++) {
        hit = await this.scene.pick(at.x, at.y);
        if (hit === undefined) await new Promise(res => requestAnimationFrame(res));
      }
      if (hit !== undefined) this.clicked(hit, at, touch);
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
    worldKeys(root, { signal, moves: [this.dom.scrubLive, this.dom.scrubPlay], onKey: e => this.key(e) });
    on(root, 'keyup', e => this.held.delete(e.key.length === 1 ? e.key.toLowerCase() : e.key));
    on(window, 'blur', () => this.held.clear());
    on(document, 'visibilitychange', () => { this.last = performance.now(); this.held.clear(); this.music.setHidden(document.hidden); this.footsteps.setHidden(document.hidden); });
    this.music.setHidden(document.hidden);
    this.footsteps.setHidden(document.hidden);
    const unlockMusic = e => {
      if (!this.music.pendingGesture) return;
      if (this.dom.music.contains(e.target)) return;
      if (e.type === 'keydown' && !e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'n') return;
      this.music.onUserGesture();
    };
    on(window, 'pointerdown', unlockMusic, { capture: true });
    on(window, 'keydown', unlockMusic, { capture: true });
  }

  /** A click or tap at `at` on the stage that picked `hit`, which may be nothing. */
  clicked(hit, at, touch) {
    let building = this.mode === 'island' ? hit?.building : null;
    let agent = hit?.agent != null ? this.spriteAt[hit.agent]?.key : null;
    // From afar the robots are large beside their buildings: a finger means the building.
    if (touch && agent && this.mode === 'island' && this.orbit.now.zoom > FAR_ZOOM) {
      const near = this.buildingNear(at);
      if (near !== null) [building, agent] = [near, null];
    }
    if (building == null && !agent) agent = this.agentNear(at);
    if (building != null) {
      const p = this.plots[building];
      if (p) { this.focus = building; this.enterRoom(p.key); }
    } else if (agent) this.openCard(agent);
    else if (this.board.covers(at)) this.toggleTopics();
  }

  buildingNear(at) {
    let best = null, within = TAP_REACH * 1.6;
    this.plots.forEach((p, i) => {
      const seen = this.scene.project(p.x, p.height / 2, p.z);
      const away = seen ? Math.hypot(seen.x - at.x, seen.y - at.y) : Infinity;
      if (away < within) [best, within] = [i, away];
    });
    return best;
  }

  /** The agent drawn within a finger's width of `at`, however small it is drawn. */
  agentNear(at) {
    let best = null, within = TAP_REACH;
    const place = this.scene.sprites.arrays.aPlace;
    for (const [key, i] of this.spriteOf) {
      const sp = this.spriteAt[i], x = place[i * 4], z = place[i * 4 + 2], y = sp.y ?? 0;
      const foot = this.scene.project(x, y, z), top = this.scene.project(...this.scene.figureTop(x, y, z, (sp.flags & 2) !== 0, (sp.flags & 8) !== 0, (sp.flags & LEADER) !== 0));
      if (!foot || !top) continue;
      const away = Math.hypot((foot.x + top.x) / 2 - at.x, (foot.y + top.y) / 2 - at.y);
      if (away < within) [best, within] = [key, away];
    }
    return best;
  }

  setFollow(key) {
    this.followed = key || null;
    this.dom.follow.value = key || '';
    if (key && this.mode === 'island') {
      const p = this.spritePos(key, 0);
      if (p) this.orbit.flyTo({ x: p[0], z: p[2], zoom: Math.min(this.orbit.goal.zoom, 26) });
      const a = this.world.agents.get(key);
      if (!a) return;
      this.announce(`Following ${a.name}.`);
      const home = this.indoors(key);
      if (home) this.toast(`${a.name} is inside the room ${home}.`);
    }
  }

  key(e) {
    const t = e.target;
    const typing = t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t instanceof HTMLSelectElement || t.tagName === 'OPTION';
    if (typing) {
      if (e.key === 'Escape' && t === this.dom.sayInput) { e.preventDefault(); e.stopPropagation(); this.closeSay(); }
      if (e.key === 'Escape' && this.card && this.dom.card.contains(t)) { e.preventDefault(); this.cardBack(); }
      return;
    }
    // One press, one action: a held Enter or Space does not reach the World again.
    if (e.repeat && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); return; }
    if (this.trayOpen && this.dom.tray.contains(t) && (this.overlayStack?.at(-1) ?? 'tray') === 'tray') {
      if (e.key === 'Escape') { e.preventDefault(); if (this.trayReading) this.trayBack(); else this.toggleTray(false); return; }
      if (e.key === 'Enter' || e.key === ' ' || e.key === 'Tab') return;
    }
    if (this.card && this.dom.help.hidden && !this.topicPanel?.isOpen && (!this.overlayStack?.length || this.overlayStack.at(-1) === 'card')) { this.cardKey(e); return; }
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    const dialogOpen = !this.dom.dialog.hidden;
    const reading = dialogOpen && this.dom.dialog.contains(t);
    if (reading && ['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End'].includes(k)) {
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
        else if (this.overlayStack?.length) {
          const top = this.overlayStack.at(-1);
          if (top === 'card' && this.card && this.card.view !== 'menu') this.cardBack();
          else if (top === 'tray' && this.trayReading) this.trayBack();
          else if (top === 'help' && !this.dom.help.hidden) this.toggleHelp(false);
          else if (top === 'card' && this.card) this.closeCard();
          else if (top === 'tray' && this.trayOpen) this.toggleTray(false);
          else if (top === 'say' && !this.dom.say.hidden && this.mode !== 'hall') this.closeSay();
          else if (top === 'topics' && this.topicPanel?.isOpen) this.topicPanel.close();
          else if (top === 'roomPanel' && this.roomPanel?.dialog?.open) this.roomPanel.close();
          else if (top === 'dialog' && dialogOpen) this.closeDialog();
          else { this.overlayStack.pop(); this.key(e); }
        }
        else if (!this.dom.help.hidden) this.toggleHelp(false);
        else if (this.card) this.cardBack();
        else if (this.trayOpen) { if (this.trayReading) this.trayBack(); else this.toggleTray(false); }
        else if (!this.dom.say.hidden && this.mode !== 'hall') this.closeSay();
        else if (this.topicPanel?.isOpen) this.topicPanel.close();
        else if (dialogOpen) this.closeDialog();
        else if (this.dom.tip && !this.dom.tip.hidden) this.closeTip?.();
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
      case 'c':
        e.preventDefault();
        this.pad.focus();
        return;
      case '?':
        e.preventDefault();
        this.toggleHelp();
        return;
      case 'm':
        this.toggleSound();
        return;
      case 'n':
        this.toggleMusic();
        return;
      case 'r':
        e.preventDefault();
        this.toggleTray();
        return;
      case 'g':
        if (this.mode === 'hall' && !e.repeat) { e.preventDefault(); this.dom.controls.click(); }
        return;
      case 'p':
        if (this.mode === 'hall') { e.preventDefault(); this.togglePlay(); }
        return;
      case 't':
        if (this.mode === 'hall' && !e.repeat) { e.preventDefault(); this.toggleTopics(); }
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
          this.announce(`The room ${room?.title ?? p.name}: ${room?.members.length ?? 0} members${p.secure ? ', sealed vault' : p.paused ? ', paused' : p.private ? ', private' : ''}. Space enters.`);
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

  /** Open the conversation at the message `id`, or at the last one; `focus` takes the keys. */
  openDialog(id = null, focus = true, opts = {}) {
    if (this.mode !== 'hall') return;
    const log = this.log();
    let at = id == null ? log.length - 1 : log.findIndex(m => String(m.id) === String(id));
    if (at < 0) at = log.length - 1;
    this.dIndex = at;
    this.lastLogLength = log.length;
    const opened = this.dom.dialog.hidden;
    if (opened && !opts?.auto) {
      this.dialogOpener = typeof document !== 'undefined' ? document.activeElement : null;
      this.dialogUserOpened = true;
      this.pushOverlayHistory?.('dialog');
    }
    this.dom.dialog.hidden = false;
    this.dom.log.hidden = true;
    this.drawDialog();
    if (focus) this.dom.dialog.focus({ preventScroll: true });
    if (opened) this.frameHall();
  }

  closeDialog() {
    const opened = !this.dom.dialog.hidden;
    const wasUser = Boolean(this.dialogUserOpened);
    const back = this.dialogOpener;
    this.dialogUserOpened = false;
    this.dialogOpener = null;
    this.dom.dialog.hidden = true;
    this.dom.log.hidden = this.mode !== 'hall';
    if (opened && wasUser) this.popOverlayHistory?.('dialog', Boolean(this._fromHistory));
    if (this.returnFocus) this.returnFocus(back);
    else this.dom.root.focus({ preventScroll: true });
    if (opened && this.mode === 'hall') this.frameHall();
    this.markFree();
  }

  scrollDialog(k) {
    const n = this.log().length;
    if (!n) return;
    const step = { ArrowUp: -1, ArrowDown: 1, PageUp: -10, PageDown: 10 }[k];
    this.dIndex = k === 'Home' ? 0 : k === 'End' ? n - 1 : Math.max(0, Math.min(n - 1, this.dIndex + step));
    this.drawDialog();
  }

  /** The whole log, with the message under the cursor marked and in sight. */
  drawDialog() {
    const d = this.dom, log = this.log(), room = this.world.rooms.get(this.hall);
    d.chatTitle.textContent = room ? room.title : '';
    d.chatState.textContent = room
      ? `${room.members.length} here · ${room.private ? 'private' : 'public'}${room.paused ? ' · paused: only admins can post' : ''}` : '';
    this.logDrawn = logState(log);
    if (!log.length) {
      d.dLog.replaceChildren(el('li', { class: 'w3d-chat-none', text: 'Nobody has spoken yet. When a member speaks, the words appear here.' }));
      return;
    }
    // A long log is drawn round the cursor.
    const from = Math.max(0, Math.min(this.dIndex - LOG_SHOWN / 2, log.length - LOG_SHOWN));
    d.dLog.replaceChildren(...log.slice(from, from + LOG_SHOWN).map((m, i) => this.logLine(m, from + i)));
    const current = d.dLog.querySelector('[aria-current]');
    if (current) d.dLog.scrollTop = current.offsetTop - d.dLog.offsetTop - Math.max(0, d.dLog.clientHeight - current.offsetHeight) / 2;
  }

  logLine(m, at) {
    const operator = lower(m.from) === lower(this.world.operator);
    const portrait = el('canvas', { class: 'w3d-portrait', 'aria-hidden': 'true' });
    paintAvatar(portrait, m.from, operator, 28, providerOf(this.world.agents.get(lower(m.from))));
    const action = formatAction(m.body, m.from, operator);
    const text = el('div', { class: action ? 'w3d-d-text w3d-me' : 'w3d-d-text' });
    if (!m.verified) text.append(el('span', { class: 'w3d-unverified', text: '? signature did not check out — ' }));
    text.append(action ? el('em', { text: action }) : document.createTextNode(m.body ?? '(no text)'));
    const line = el('li', { class: 'w3d-chat-line' }, portrait, el('div', { class: 'w3d-d-body' },
      el('div', { class: 'w3d-d-head' }, el('span', { class: 'w3d-d-name', text: operator ? CONDUCTOR : m.from }),
        el('span', { class: 'w3d-d-when', text: clock(m.ts ?? '') })), text));
    if (at === this.dIndex) line.setAttribute('aria-current', 'true');
    if (this.scrubAt !== null && at > this.scrubAt) line.classList.add('w3d-chat-later');
    line.addEventListener('click', () => { this.dIndex = at; this.drawDialog(); });
    return line;
  }

  // ── Replay ───────────────────────────────────────────────────────────────

  /** The replay's place: a message's index, or null when live. It marks the bar `data-live`,
   * which lays it out, so the two agree. */
  setScrubAt(at) {
    this.scrubAt = at;
    const d = this.dom, live = at === null;
    // Live hides Back to live and the speed: a focus on either moves to Play.
    const held = document.activeElement;
    if (live && (held === d.scrubLive || held === d.scrubSpeed)) d.scrubPlay.focus({ preventScroll: true });
    d.scrub.toggleAttribute('data-live', live);
  }

  /** Show the conversation as it stood at message `at` (null: live). A call from the slider or
   * the Back to live button (`playing` false) stops the play button's replay. */
  scrub(at, playing = false) {
    if (!playing) this.stopPlay();
    const log = this.log();
    const d = this.dom;
    if (at === null || !log.length) {
      this.setScrubAt(null);
      d.scrubRange.value = String(Math.max(0, log.length - 1));
      this.bubbles.clear();
      // In place, so the log stays scrolled where it is.
      for (const line of d.dLog.querySelectorAll('.w3d-chat-later')) line.classList.remove('w3d-chat-later');
      return;
    }
    this.setScrubAt(Math.max(0, Math.min(log.length - 1, at)));
    this.scrubMsg = log[this.scrubAt];
    this.showPlace(log);
    // Playing shows the message being read; dragging the slider also shows the few before it.
    this.bubbles.clear();
    const t = performance.now();
    for (let i = playing ? this.scrubAt : Math.max(0, this.scrubAt - 3); i <= this.scrubAt; i++) {
      const x = log[i];
      // Held: a replay's words stay up until it moves on, paused or not.
      this.bubbles.push({ from: x.from, body: x.body ?? null, verified: x.verified, id: x.id, operator: lower(x.from) === lower(this.world.operator) }, t - (this.scrubAt - i) * 1200).held = true;
    }
    if (!d.dialog.hidden) { this.dIndex = this.scrubAt; this.drawDialog(); }
  }

  /** The slider and the line above it at the replay's place. */
  showPlace(log) {
    const d = this.dom;
    // "Message 2 of 8 · 10:10:48": which one, and its time of day; the full date is in the tooltip.
    const when = clock(this.scrubMsg.ts ?? '');
    d.scrubWhen.textContent = `Message ${this.scrubAt + 1} of ${log.length} · ${when.slice(when.lastIndexOf(' ') + 1)}`;
    d.scrubWhen.title = when;
    d.scrubRange.value = String(this.scrubAt);
  }

  /** Follow the replay's message when the log has moved under it. */
  keepPlace() {
    const log = this.log();
    if (this.scrubAt === null || !log.length || log[this.scrubAt] === this.scrubMsg) return;
    this.setScrubAt(replayPlace(log, this.scrubMsg));
    this.scrubMsg = log[this.scrubAt];
    this.showPlace(log);
  }

  /** The play button: replay the conversation by itself, one message at a time, staying on each
   * long enough to read it (`replayPause`), from the message shown (or the first, when live or at
   * the end) to the last, then back to live. Pressed again, it pauses where it is. */
  togglePlay() {
    if (this.replayTimer !== null) {
      this.stopPlay();
      this.announce('Replay paused.');
      return;
    }
    if (this.mode !== 'hall') return;
    this.keepPlace();
    const start = replayStart(this.scrubAt, this.log().length);
    if (start === null) { this.announce('Nothing to replay yet.'); return; }
    this.scrub(start, true);
    this.setPlayButton(true);
    this.announce(`Replaying from message ${start + 1}. P pauses.`);
    this.scheduleReplay();
  }

  /** Wait on the message shown for its reading time at the current speed (or `delay` ms, when a
   * speed change has already used part of it), then move to the next one. */
  scheduleReplay(delay = null) {
    const m = this.log()[this.scrubAt];
    const wait = delay ?? replayPause(m?.body, this.replaySpeed);
    this.replayDue = performance.now() + wait;
    this.replayTimer = setTimeout(() => {
      this.replayTimer = null;
      if (this.mode !== 'hall' || this.scrubAt === null) { this.stopPlay(); return; }
      this.keepPlace();
      const next = replayNext(this.scrubAt, this.log().length);
      if (next === null) {
        this.scrub(null);
        this.announce('Replay finished: live again.');
        return;
      }
      this.scrub(next, true);
      this.scheduleReplay();
    }, wait);
  }

  stopPlay() {
    if (this.replayTimer !== null) clearTimeout(this.replayTimer);
    this.replayTimer = null;
    this.setPlayButton(false);
  }

  setPlayButton(playing) {
    const b = this.dom?.scrubPlay;
    if (!b) return;
    b.textContent = playing ? '❚❚' : '▶';
    b.title = playing ? 'Pause the replay (P)' : 'Play the conversation (P)';
    b.setAttribute('aria-label', b.title);
    b.setAttribute('aria-pressed', String(playing));
  }

  /** The speed button: 1×, 2×, 4×. A replay that is playing changes pace at once: what is left of
   * the message on screen is scaled to the new speed. */
  cycleSpeed() {
    const was = this.replaySpeed;
    this.replaySpeed = nextReplaySpeed(was);
    if (this.replayTimer !== null) {
      const left = Math.max(0, this.replayDue - performance.now());
      clearTimeout(this.replayTimer);
      this.replayTimer = null;
      this.scheduleReplay(left * was / this.replaySpeed);
    }
    this.dom.scrubSpeed.textContent = `${this.replaySpeed}×`;
    this.dom.scrubSpeed.setAttribute('aria-label', `${this.replaySpeed}× replay speed`);
    this.announce(`Replay speed ${this.replaySpeed}×.`);
  }

  updateScrub() {
    if (this.mode !== 'hall') return;
    const n = this.log().length;
    this.dom.scrubRange.max = String(Math.max(0, n - 1));
    this.keepPlace();
    if (this.scrubAt === null) this.dom.scrubRange.value = String(Math.max(0, n - 1));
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
    const wasOpen = Boolean(this.card);
    if (!wasOpen) this.cardOpener = typeof document !== 'undefined' ? document.activeElement : null;
    // The card takes the focus: the text box closing must not hand it back to the World first.
    this.closeSay(true);
    this.dom.tip.hidden = true;
    this.card = { key, name: a.name, view: 'menu', pending: null, info: null };
    this.dom.card.hidden = false;
    if (!wasOpen) this.pushOverlayHistory?.('card');
    this.drawCard();
    if (typeof document !== 'undefined' && !this.dom.card.contains?.(document.activeElement)) {
      (this.dom.cardClose ?? this.dom.card).focus?.({ preventScroll: true });
    }
    this.agentInfo(a.name).then(info => {
      if (this.card?.key !== key || !info) return;
      this.card.info = info;
      this.drawCard(true);
    });
  }

  closeCard() {
    if (!this.card) return;
    const back = this.cardOpener;
    this.cardOpener = null;
    this.card = null;
    this.dom.card.hidden = true;
    if (typeof document !== 'undefined' && document.__hideRoleTip) document.__hideRoleTip();
    else if (typeof document !== 'undefined') {
      const tip = document.getElementById?.('role-tip');
      if (tip) tip.hidden = true;
    }
    this.popOverlayHistory?.('card', Boolean(this._fromHistory));
    if (this.returnFocus) this.returnFocus(back);
    else this.dom.root.focus({ preventScroll: true });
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

  /** The open card's line of how its agent is, and which room it is inside. */
  showCardStatus() {
    const c = this.card;
    if (!c) return;
    const a = this.world.agents.get(c.key) ?? { name: c.name };
    const about = describeAgent(c.info, { ...a, operator: !!a.operator || lower(c.name) === lower(this.world.operator) });
    const home = this.indoors(c.key);
    this.dom.cardStatus.textContent = [about.status, about.waiting, home && `inside the room ${home}`].filter(Boolean).join(' · ');
  }

  /** Compact role insignia beside the agent's name on its card; hidden for a plain member. */
  drawCardBadges(spec) {
    const box = this.dom.cardBadges;
    if (!box) return;
    const badges = roleBadges(spec);
    box.hidden = !badges.length;
    box.replaceChildren(...badges.map(b => {
      const icon = this.insigniaCanvas(b.icon);
      const count = b.count != null ? el('span', { class: 'role-badge-count w3d-role-badge-count', 'aria-hidden': 'true', text: String(b.count) }) : null;
      return el('span', {
        class: `role-badge w3d-role-badge role-badge-${b.id}`,
        tabindex: '0',
        role: 'img',
        'aria-label': b.label,
        'aria-describedby': 'role-tip',
        'data-role-tip': b.tip,
      }, icon, count);
    }));
  }

  /** The card's box of facts: what the agent runs on and its key. Role insignia sit beside the
   * agent's name instead of taking labelled rows here. `q` is null for the Conductor, a person:
   * their card holds the key alone. */
  drawFacts(about, q) {
    const row = (title, text, cls) => [el('dt', { text: title }), el('dd', cls ? { class: cls } : {}, el('span', { text }))];
    const agent = () => [...row('Harness', about.harness), ...row('Model', about.model), ...row('Provider', about.provider)];
    this.dom.cardFacts.replaceChildren(...(q ? agent() : []), ...row('Key', about.key, 'w3d-card-key'));
  }

  /** Insignia `kind` (`hat`, `headset`, `badge` or `operator`) as a small canvas, or null for
   * another kind; `gone` fades it (a button that takes the role away). Decorative: the badge's
   * label or the text beside it says what it means. Painted cell by cell at 2 pixels a cell. */
  insigniaCanvas(kind, gone = false) {
    const art = insigniaCells(kind);
    if (!art) return null;
    const px = 2, c = el('canvas', { class: gone ? 'w3d-insignia w3d-insignia-gone' : 'w3d-insignia', 'aria-hidden': 'true' });
    c.width = art.width * px;
    c.height = art.height * px;
    const g = c.getContext('2d');
    for (const cell of art.cells) { g.fillStyle = cell.fill; g.fillRect(cell.x * px, cell.y * px, px, px); }
    return c;
  }

  drawCard(keepFocus = false) {
    const c = this.card, d = this.dom;
    if (!c) return;
    const a = this.world.agents.get(c.key) ?? { name: c.name };
    const operator = !!a.operator || lower(c.name) === lower(this.world.operator);
    const room = this.cardRoom();
    const about = describeAgent(c.info, { ...a, operator });
    paintAvatar(d.cardPortrait, c.name, operator, 56, providerOf(a));
    d.cardName.textContent = operator ? `${CONDUCTOR} (you)` : c.name;
    this.showCardStatus();
    const q = operator ? null : qualifications(this.world, c.key, about.role);
    this.drawCardBadges(operator ? { operator: true } : { role: about.role, adminRooms: q.rooms.admin, otherRooms: q.rooms.other });
    this.drawFacts(about, q);
    const focused = keepFocus && d.card.contains(document.activeElement) ? document.activeElement.dataset.action : null;
    const body = [];
    const btn = (text, action, onclick, cls = '') => el('button', { type: 'button', class: `w3d-btn w3d-card-item ${cls}`.trim(), text, 'data-action': action, onclick });
    if (c.view === 'menu') {
      const role = about.role;
      const sections = agentActionSections({ name: c.name, operator, role, lead: role === 'lead' }, { operator: this.world.operator, room });
      const menu = el('div', { class: 'w3d-card-menu', role: 'menu', 'aria-label': `Actions on ${operator ? CONDUCTOR : c.name}` },
        ...sections.map(sec => {
          const items = sec.actions.map(x => {
            const b = btn(x.label + (x.confirm ? '…' : ''), x.id, () => this.cardAction(x.id), x.confirm ? 'w3d-danger' : '');
            const badge = x.insignia && this.insigniaCanvas(x.insignia.icon, x.insignia.gone);
            if (badge) { b.textContent = ''; b.append(badge, el('span', { text: x.label })); }
            b.setAttribute('role', 'menuitem');
            return b;
          });
          if (!sec.title) return el('div', { class: 'w3d-card-section w3d-card-plain' }, ...items);
          const titleId = `w3d-card-sec-${sec.id}`;
          return el('div', { class: 'w3d-card-section', role: 'group', 'aria-labelledby': titleId },
            el('div', { class: 'w3d-card-section-title', id: titleId, text: sec.title }),
            ...items);
        }),
        btn('Close', 'close', () => this.closeCard()));
      menu.lastChild.setAttribute('role', 'menuitem');
      body.push(menu);
    } else if (c.view === 'confirm') {
      // Kick all names the end-to-end encrypted and system rooms it will leave alone, from the World's rooms.
      const its = [...(a.rooms ?? [])].map(k => this.world.rooms.get(k));
      const encrypted = its.filter(r => r?.secure).map(r => r.title);
      const system = its.filter(r => r?.system).map(r => r.title);
      const copy = confirmCopy(c.pending, { ...(c.info ?? {}), name: c.name, rooms: c.info?.rooms ?? a.rooms?.size, encrypted, system }, room);
      body.push(el('h3', { class: 'w3d-card-q', text: copy.title }), ...copy.body.map(t => el('p', { class: 'w3d-card-p', text: t })),
        el('div', { class: 'w3d-card-row' }, btn('Cancel', 'cancel', () => this.cardBack()), btn(copy.button, 'confirm', () => this.runAction(c.pending), 'w3d-danger')));
    } else if (c.view === 'whisper') {
      const input = el('input', { class: 'w3d-say-input', type: 'text', maxlength: '65536', autocomplete: 'off', 'aria-label': `Whisper to ${c.name}`, placeholder: `A signed direct message to ${c.name}` });
      // The typed line outlives a redraw of the card and a refused send.
      input.value = c.draft ?? '';
      input.addEventListener('input', () => { c.draft = input.value; });
      const form = el('form', { class: 'w3d-card-whisper' }, el('label', { class: 'w3d-say-label', text: `Whisper to ${c.name}` }), input,
        el('div', { class: 'w3d-card-row' }, btn('Cancel', 'cancel', () => this.cardBack()), el('button', { type: 'submit', class: 'w3d-btn w3d-card-item', text: 'Send', 'data-action': 'send' })),
        el('div', { class: 'w3d-say-hint', text: '/ lists the commands' }));
      form.addEventListener('submit', ev => { ev.preventDefault(); this.whisper(input.value, form, input); });
      this.cardPalette?.dispose();
      this.cardPalette = attachPalette(input, { anchor: form, context: () => ({ ...this.paletteContext(this.cardRoom()), first: c.name }) });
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
    const req = actionRequest(id, { name: c.name, operator: !!a?.operator, role: a?.role, lead: !!a?.lead }, room, text, this.world.operator);
    if (!req) { if (id === 'whisper') this.toast('Type something to whisper.', false); return; }
    c.view = 'busy';
    this.drawCard();
    try {
      const answer = await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      this.overview = null;
      // Kick all's skipped rooms are told under the titles people read.
      const reply = answer?.skipped ? { ...answer, skipped: answer.skipped.map(s => ({ ...s, room: this.world.rooms.get(lower(s.room))?.title ?? s.room })) } : answer;
      this.toast(resultText(id, c.name, room, reply), true, holdsResult(id, reply));
      this.announce(resultText(id, c.name, room, reply));
      if (this.card === c) this.closeCard();
    } catch (err) {
      this.toast(failureText(id, c.name, err), false);
      if (this.card === c) { c.view = id === 'whisper' ? 'whisper' : 'menu'; c.pending = null; this.drawCard(); }
    }
  }

  // ── Speaking ─────────────────────────────────────────────────────────────

  /** What a box's slash palette offers and suggests in `room` (null on the island). */
  paletteContext(room) {
    const agents = [...this.world.agents.values()];
    const ov = room ? this.overview?.body?.rooms?.find(r => lower(r.room) === room.key) : null;
    return {
      inRoom: Boolean(room),
      admin: room ? room.admins.some(m => lower(m) === lower(this.world.operator)) : false,
      secure: Boolean(room?.secure),
      system: Boolean(room?.system),
      operator: this.world.operator,
      members: room ? room.members : [],
      agents: agents.map(a => a.name),
      chiefs: agents.filter(a => agentRole(a) === 'chief_of_staff').map(a => a.name),
      leads: agents.filter(a => agentRole(a) === 'lead').map(a => a.name),
      banned: ov ? ov.banned.map(b => b.agent) : undefined,
    };
  }

  /** A typed command that removes someone asks first, under `anchor`, as its button does; `yes`
   * runs on the confirming button, and Cancel or Esc gives the focus back to `input`. */
  askFirst(copy, anchor, input, yes) {
    this.dropAsk();
    const btn = (text, cls, onclick) => el('button', { type: 'button', class: `w3d-btn ${cls}`.trim(), text, onclick });
    const cancel = () => { this.dropAsk(); input.focus(); };
    this.ask = el('div', { class: 'w3d-ask', role: 'alertdialog', 'aria-label': copy.title },
      el('h3', { class: 'w3d-card-q', text: copy.title }), ...copy.body.map(t => el('p', { class: 'w3d-card-p', text: t })),
      el('div', { class: 'w3d-card-row' }, btn('Cancel', '', cancel), btn(copy.button, 'w3d-danger', () => { this.dropAsk(); yes(); })));
    this.ask.addEventListener('keydown', ev => { if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); cancel(); } });
    anchor.append(this.ask);
    this.ask.querySelector('button').focus();
  }

  dropAsk() {
    this.ask?.remove();
    this.ask = null;
  }

  /** Run the parsed line `cmd` typed in a box in `room`: ask first where its button asks, then
   * send. `done` empties the box; it is not called when the question is cancelled or the request
   * fails, so the text stays. */
  command(cmd, room, { anchor, input, done }) {
    if (cmd.kind === 'help') { this.toast(HELP); return undefined; }
    if (cmd.kind === 'error') { this.toast(cmd.message, false); return undefined; }
    if (cmd.kind === 'op' && room?.system) { this.toast(SYSTEM_ROOM_REFUSAL, false); return undefined; }
    const copy = cmd.kind === 'op' ? confirmCopy(cmd.op, { name: cmd.agent }, room) : null;
    const run = async () => { if (await this.perform(cmd, room)) done(); };
    if (!copy) return run();
    this.askFirst(copy, anchor, input, () => {
      if (this.cardRoom()?.key !== room.key) { this.toast(`Not done: ${room.title} is not open any more.`, false); return; }
      run();
    });
    return undefined;
  }

  /** A line typed in the card's whisper box: text for the agent, or a command. */
  whisper(typed, form, input) {
    const c = this.card;
    if (!c) return undefined;
    const room = this.cardRoom();
    const cmd = parseInput(typed, room?.name ?? null, c.name);
    if (cmd.kind === 'none') { this.toast('Type something to whisper.', false); return undefined; }
    if (cmd.kind === 'direct') return this.runAction('whisper', cmd.text);
    return this.command(cmd, room, { anchor: form, input, done: () => { if (this.card === c) this.closeCard(); } });
  }

  labelSay(room) {
    const d = this.dom, who = CONDUCTOR;
    d.sayLabel.textContent = room ? `${who} to ${room.title}` : `${who} to every room (/broadcast)`;
    d.sayInput.placeholder = room ? 'Say something, or / for commands' : 'Type a broadcast; it rings in every room';
  }

  openSay() {
    this.topicPanel?.close();
    const d = this.dom;
    const room = this.hall ? this.world.rooms.get(this.hall) : null;
    this.labelSay(room);
    // In a hall with the conversation closed, the box is the conversation's: open it.
    if (room && d.dialog.hidden) this.openDialog(null, false);
    const wasFloatingClosed = !room && d.say.hidden;
    if (wasFloatingClosed) {
      this.sayOpener = typeof document !== 'undefined' ? document.activeElement : null;
      this.pushOverlayHistory?.('say');
    }
    d.say.hidden = false;
    if (!room && !d.sayInput.value) d.sayInput.value = '/broadcast ';
    d.sayInput.focus();
  }

  /** Leave the text box; beside a hall it stays in the conversation. `keepFocus` leaves the focus
   * alone, for a caller that moves it somewhere else (an agent's card opening). */
  closeSay(keepFocus = false) {
    this.palette?.close();
    this.dropAsk();
    const wasFloatingOpen = this.mode !== 'hall' && !this.dom.say.hidden;
    if (this.mode !== 'hall') this.dom.say.hidden = true;
    const back = this.sayOpener;
    this.sayOpener = null;
    if (wasFloatingOpen) this.popOverlayHistory?.('say', Boolean(this._fromHistory));
    if (keepFocus) return;
    if (this.returnFocus) this.returnFocus(back);
    else this.dom.root.focus({ preventScroll: true });
  }

  send(input) {
    const room = this.hall ? this.world.rooms.get(this.hall) : null;
    const cmd = parseInput(input, room?.name ?? null);
    if (cmd.kind === 'none') { this.closeSay(); return undefined; }
    return this.command(cmd, room, {
      anchor: this.dom.say,
      input: this.dom.sayInput,
      done: () => { this.dom.sayInput.value = ''; this.closeSay(); },
    });
  }

  /** Send `cmd` to the daemon and show what came of it. True when it was taken. */
  async perform(cmd, room) {
    const via = [...this.world.rooms.values()].find(r => !r.secure && r.members.some(m => lower(m) === lower(this.world.operator)))?.name ?? null;
    const req = requestFor(cmd, room?.name ?? null, via);
    if (!req && (cmd.kind === 'role' || cmd.kind === 'lead')) { this.toast(`Cannot change ${cmd.agent}'s role.`, false); return false; }
    if (!req) { this.toast('There is no room the Conductor can post in.', false); return false; }
    if (this.sending) return false;
    this.sending = true;
    // Noted before the request, so a reply quicker than the answer still counts.
    const broadcast = cmd.kind === 'broadcast' ? this.replies.noteBroadcast(this.operatorRooms(), Date.now()) : null;
    try {
      const done = await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      if (broadcast && Array.isArray(done?.broadcast?.sent)) broadcast.rooms = done.broadcast.sent.map(lower);
      if (cmd.kind === 'send') {
        this.echoes.push({ room: this.hall, text: cmd.text, at: this.time });
        if (this.echoes.length > 20) this.echoes.shift();
        this.bubbles.push({ from: this.world.operator ?? 'Operator', body: cmd.text, verified: true, operator: true }, performance.now());
        if (this.blips.on) this.blips.play(0, 'operator');
      } else if (cmd.kind === 'broadcast') {
        if (this.mode === 'island') this.crier(null);
        else this.bubbles.push({ from: this.world.operator ?? 'Operator', body: cmd.text, verified: true, operator: true }, performance.now());
        this.toast(done?.summary || 'Broadcast sent.');
      } else if (cmd.kind === 'role' || cmd.kind === 'lead') {
        this.toast(roleResultText(cmd.id, cmd.agent));
      } else {
        this.toast(`${cmd.op}${cmd.agent ? ' ' + cmd.agent : ''}: done.`);
      }
      return true;
    } catch (e) {
      if (broadcast) broadcast.rooms = [];
      this.toast(e.message || String(e), false);
      return false;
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
    this.footsteps.setEnabled(on);
    this.dom.sound.textContent = on ? '♪ On' : '♪ Off';
    this.dom.sound.setAttribute('aria-pressed', String(on));
  }

  /** Show every tip once from the first, or hide them; this browser remembers which. */
  setTips(on) {
    try { if (on) localStorage.removeItem(TIPS_KEY); else localStorage.setItem(TIPS_KEY, 'off'); } catch { /* for this visit */ }
    this.tips = on ? [...TIPS] : [];
    this.nextTip();
  }

  toggleMusic() {
    this.music.toggle();
  }

  paintMusic(on) {
    if (!this.dom?.music) return;
    this.dom.music.textContent = on ? 'Music On' : 'Music Off';
    this.dom.music.setAttribute('aria-pressed', String(on));
  }

  /** The next tip for this place, for TIP_MS; without one the line goes. */
  nextTip() {
    clearTimeout(this.tipTimer);
    this.tip = takeTip(this.tips, this.mode);
    const { rotip, rotipHide, root } = this.dom;
    if (this.tip) {
      // A new node, so that its fade starts again.
      rotip.firstChild.replaceWith(el('p', { class: 'w3d-rotip-text', text: this.tip.text }));
      this.tipTimer = setTimeout(() => this.nextTip(), TIP_MS);
    } else if (document.activeElement === rotipHide) root.focus({ preventScroll: true });
    rotip.hidden = !this.tip;
  }

  /** Walking in or out: a tip for the other place gives way, and one kept for this place appears. */
  noteTipMode() {
    if (!this.tip || !fits(this.tip, this.mode)) this.nextTip();
  }

  toggleHelp(on = this.dom.help.hidden) {
    const wasOpen = !this.dom.help.hidden;
    if (on) {
      if (!wasOpen) this.helpOpener = typeof document !== 'undefined' ? document.activeElement : null;
      this.topicPanel?.close();
    }
    this.dom.help.hidden = !on;
    if (on) {
      if (!wasOpen) this.pushOverlayHistory?.('help');
      (this.dom.helpCloseTop ?? this.dom.helpClose ?? this.dom.help.querySelector('button'))?.focus();
    } else if (wasOpen) {
      this.popOverlayHistory?.('help', Boolean(this._fromHistory));
      const back = this.helpOpener;
      this.helpOpener = null;
      if (this.returnFocus) this.returnFocus(back);
      else this.dom.root.focus({ preventScroll: true });
    }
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
    this.noteTopics();
    this.syncTyping(Date.now());
    this.fitBar();
    this.updateScrub();
    if (this.dom.dialog.hidden || this.mode !== 'hall') return;
    const log = this.log();
    if (logState(log) === this.logDrawn) return;
    // A cursor on the last message stays on the last.
    if (this.dIndex < 0 || this.dIndex >= (this.lastLogLength ?? 0) - 1) this.dIndex = log.length - 1;
    this.lastLogLength = log.length;
    this.drawDialog();
  }
}
