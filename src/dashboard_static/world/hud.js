// The World's page parts around the 3D canvas: the top bar, the minimap, the name labels,
// the speech bubbles, the RPG dialogue window and text box, the help card, the tip line, and the
// optional chiptune blips. Everything that comes from the chat (names, texts) reaches the page through
// textContent only.
import { LOOK_CHOICES } from './looks.js';
import { avatarFor, avatarCell, avatarTile } from './avatar.js';
import { paintMark } from './providers.js';
import { coastAt, PLAZA } from './layout.js';

export function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value == null || value === false) continue;
    if (key === 'text') node.textContent = value;
    else if (key === 'class') node.className = value;
    else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...children.filter(c => c != null));
  return node;
}

const hex = n => '#' + (n >>> 0).toString(16).padStart(6, '0');

/** Paint `name`'s avatar into a canvas of `size` CSS pixels, as on the dashboard page, with the
 * mark of its model's maker (`mark`, a key of providers.js `PROVIDER_MARKS`, or null) in the
 * bottom right corner. The Operator has none. */
export function paintAvatar(canvas, name, operator, size = 48, mark = null) {
  const ratio = Math.min(2, window.devicePixelRatio || 1);
  canvas.width = canvas.height = Math.round(size * ratio);
  canvas.style.width = canvas.style.height = size + 'px';
  const g = canvas.getContext('2d');
  const a = avatarFor(name, operator);
  const unit = canvas.width / 6;
  g.imageSmoothingEnabled = false;
  g.fillStyle = hex(avatarTile(a));
  g.fillRect(0, 0, canvas.width, canvas.height);
  g.fillStyle = hex(a.rgb);
  for (let r = 0; r < 5; r++) for (let c = 0; c < 5; c++) {
    if (avatarCell(a, r, c)) g.fillRect(Math.round((c + 0.5) * unit), Math.round((r + 0.5) * unit), Math.ceil(unit), Math.ceil(unit));
  }
  if (mark && !operator) paintMark(g, mark, canvas.width);
}

export function buildHud(root, handlers) {
  const d = {};
  const button = (text, title, onclick, extra = {}) => el('button', { type: 'button', class: 'w3d-btn', title, 'aria-label': title, text, onclick, ...extra });
  const closeBtn = (title, onclick, extra = {}) => el('button', { type: 'button', class: 'w3d-btn w3d-close', title, 'aria-label': 'Close', text: '✕', onclick, ...extra });
  d.stage = el('div', { class: 'w3d-stage' });
  d.canvas = el('canvas', { class: 'w3d-canvas w3d-pixels', 'aria-hidden': 'true' });
  d.labels = el('div', { class: 'w3d-labels', 'aria-hidden': 'true' });
  d.bubbles = el('div', { class: 'w3d-bubbles', 'aria-hidden': 'true' });
  d.tipBody = el('div', { class: 'w3d-tip-body' });
  d.tipClose = closeBtn('Close tip (Esc)', () => handlers.closeTip?.(), { class: 'w3d-btn w3d-close w3d-tip-close' });
  d.tip = el('div', { class: 'w3d-tip', hidden: true }, d.tipBody, d.tipClose);
  d.place = el('span', { class: 'w3d-place', text: 'The island' });
  d.mode = el('span', { class: 'w3d-mode', title: 'Where the World gets its events' });
  d.counts = el('span', { class: 'w3d-counts' });
  d.rooms = el('select', { class: 'w3d-select', 'aria-label': 'Go to a room' });
  d.rooms.addEventListener('change', () => { if (d.rooms.value) handlers.goTo(d.rooms.value); d.rooms.value = ''; });
  d.follow = el('select', { class: 'w3d-select', 'aria-label': 'Follow an agent' });
  d.follow.addEventListener('change', () => handlers.follow(d.follow.value || null));
  d.back = button('◀ Island', 'Back to the island (Esc)', () => handlers.back(), { hidden: true });
  d.speak = button('Speak', 'Speak as the Conductor (Enter)', () => handlers.speak(), { class: 'w3d-btn w3d-speak' });
  d.controls = button('Manage', 'Room controls (G)', () => handlers.controls(), { 'aria-label': 'Manage: room controls (G)', class: 'w3d-btn w3d-controls', hidden: true, 'aria-haspopup': 'dialog', 'aria-keyshortcuts': 'G' });
  d.topicsCount = el('span', { class: 'w3d-topics-count' });
  d.topics = button('Topics', 'Active topics (T)', () => handlers.topics(), { class: 'w3d-btn w3d-topics-btn', hidden: true, 'aria-haspopup': 'dialog', 'aria-expanded': 'false', 'aria-keyshortcuts': 'T' });
  d.topics.append(' ', d.topicsCount);
  d.sound = button('♪ Off', 'Chiptune blips and Conductor footsteps (M)', () => handlers.sound(), { 'aria-pressed': 'false' });
  d.music = button('Music Off', 'Background music (N)', () => handlers.music(), { 'aria-pressed': 'false', 'aria-keyshortcuts': 'N' });
  d.look = el('select', { class: 'w3d-select w3d-look', 'aria-label': 'Look of the World', title: 'Look of the World' },
    ...LOOK_CHOICES.map(([value, label]) => el('option', { value, text: label })));
  d.dayNight = el('input', { type: 'checkbox', class: 'w3d-day-night' });
  d.dayNightLabel = el('label', { class: 'w3d-btn w3d-day-night-label', title: 'Day & Night: Mentis from 07:00 to 19:00, Mentis night otherwise' }, d.dayNight, 'Day & Night');
  const looked = () => handlers.look(d.look.value, d.dayNight.checked);
  d.look.addEventListener('change', looked);
  d.dayNight.addEventListener('change', looked);
  d.helpBtn = button('?', 'Keys and help (?)', () => handlers.help());
  // What a narrow bar keeps behind one button (view.js, fitBar); a wide one shows it all.
  d.picks = el('div', { class: 'w3d-picks' }, d.rooms, d.follow);
  d.menu = el('div', { class: 'w3d-menu' }, d.look, d.dayNightLabel, d.sound, d.music, d.helpBtn);
  const openMenu = open => {
    d.menu.classList.toggle('w3d-menu-open', open);
    d.menuBtn.setAttribute('aria-expanded', String(open));
  };
  d.closeMenu = () => openMenu(false);
  d.menuBtn = button('☰', 'Rooms, looks and help', () => openMenu(!d.menu.classList.contains('w3d-menu-open')), { class: 'w3d-btn w3d-menu-btn', 'aria-expanded': 'false' });
  d.rooms.addEventListener('change', d.closeMenu);
  d.follow.addEventListener('change', d.closeMenu);
  d.helpBtn.addEventListener('click', d.closeMenu);
  d.topics.addEventListener('click', d.closeMenu);
  d.bar = el('div', { class: 'w3d-bar' }, d.back, d.place, d.mode, d.counts,
    el('span', { class: 'w3d-grow' }), d.picks, d.topics, d.controls, d.speak, d.menuBtn, d.menu);

  d.map = el('canvas', { class: 'w3d-map', title: 'Minimap: click to go there', role: 'img', 'aria-label': 'Minimap of the island' });
  d.scrub = el('div', { class: 'w3d-scrub', hidden: true },
    d.scrubWhen = el('span', { class: 'w3d-scrub-when' }),
    d.scrubSpeed = button('1×', 'Replay speed', () => handlers.speed(), { class: 'w3d-btn w3d-scrub-speed', 'aria-label': '1× replay speed' }),
    d.scrubPlay = button('▶', 'Play the conversation (P)', () => handlers.play(), { class: 'w3d-btn w3d-scrub-play', 'aria-pressed': 'false' }),
    d.scrubRange = el('input', { id: 'w3d-scrub-range', type: 'range', min: '0', max: '0', value: '0', step: '1', 'aria-label': 'Replay the conversation: drag to a message' }),
    el('span', { class: 'w3d-scrub-mark', text: 'Live' }),
    d.scrubLive = button('Back to live', 'Back to live', () => handlers.scrub(null), { class: 'w3d-btn w3d-scrub-back' }));
  d.scrubRange.addEventListener('input', () => handlers.scrub(Number(d.scrubRange.value)));

  d.hint = el('div', { class: 'w3d-hint', hidden: true });

  // The conversation, beside a hall: the whole log, the replay and the Operator's text box.
  // Closed, a button in the corner it leaves opens it again.
  d.log = button('Open chat', 'Open the conversation (Tab)', () => handlers.dialog(), { 'aria-label': 'Open chat: the conversation (Tab)', class: 'w3d-btn w3d-log', hidden: true, 'aria-expanded': 'false', 'aria-controls': 'w3d-dialog' });
  d.chatTitle = el('h2', { class: 'w3d-chat-title' });
  d.chatState = el('div', { class: 'w3d-chat-state' });
  d.dLog = el('ol', { class: 'w3d-chat-log', tabindex: '0', 'aria-label': 'Messages', 'aria-live': 'polite' });
  d.chatFoot = el('div', { class: 'w3d-chat-foot' });
  d.dialog = el('section', { id: 'w3d-dialog', class: 'w3d-dialog', hidden: true, role: 'dialog', 'aria-label': 'Conversation', tabindex: '-1' },
    el('div', { class: 'w3d-chat-head' }, d.chatTitle, closeBtn('Close the conversation (Esc)', () => handlers.dialog())),
    d.chatState, d.dLog, d.scrub, d.chatFoot,
    el('div', { class: 'w3d-d-keys', text: '↑ ↓ scroll · Home End · Enter speak · Esc close' }));

  // The text box: the Operator speaks.
  d.sayLabel = el('label', { class: 'w3d-say-label', for: 'w3d-say-input' });
  d.sayClose = closeBtn('Close (Esc)', () => handlers.closeSay?.(), { class: 'w3d-btn w3d-close w3d-say-close' });
  d.sayInput = el('input', { id: 'w3d-say-input', class: 'w3d-say-input', type: 'text', maxlength: '65536', autocomplete: 'off', spellcheck: 'true' });
  d.sayHint = el('div', { class: 'w3d-say-hint', text: 'Enter sends · Esc cancels · / or /help for commands' });
  d.say = el('form', { class: 'w3d-say', hidden: true },
    el('div', { class: 'w3d-say-head' }, d.sayLabel, d.sayClose),
    el('div', { class: 'w3d-say-row' }, d.sayInput, el('button', { type: 'submit', class: 'w3d-btn', title: 'Send (Enter)', text: 'Send' })),
    d.sayHint);
  d.say.addEventListener('submit', ev => { ev.preventDefault(); handlers.send(d.sayInput.value); });

  d.helpCloseTop = closeBtn('Close the help card (Esc)', () => handlers.help(false));
  d.help = el('section', { class: 'w3d-help', hidden: true, role: 'dialog', 'aria-label': 'World controls' },
    el('div', { class: 'w3d-help-head' }, el('h2', { text: 'World controls' }), d.helpCloseTop),
    el('dl', { class: 'w3d-help-keys' },
      ...[
        ['Drag', 'turn the view; right-drag or Shift+drag moves it'], ['Wheel, + −', 'zoom'], ['C', 'focus camera controls; Tab between buttons, Escape to return'],
        ['Arrows, WASD', 'walk the Conductor (the person in white tie and tails: you); walk into a door to enter'],
        ['Q, E', 'turn'], ['[ ]', 'choose a building'], ['Space, F', 'enter the chosen building'],
        ['Click', 'a building: enter it; an agent: its card (whisper, kick, ban, follow, deregister…); a bubble: open the conversation'],
        ['Enter', 'speak as the Conductor (in a hall, or /broadcast on the island); while following an agent: its card'],
        ['Enter, Space', 'on a focused button or link: press it'],
        ['G', 'manage the room in a hall'],
        ['T', 'open or close the list of a hall\u2019s active topics (or click its big screen, or Topics in the top bar)'],
        ['Tab', 'open or close the conversation in a hall'], ['PgUp, PgDn', 'scroll a long speech bubble (or the wheel over it)'], ['↑ ↓, Home End', 'scroll the conversation while it has the focus'], ['Esc', 'close what has the focus or is open over the view; otherwise back to the island'],
        ['Look', 'the list in the top bar or on the Settings page: Mentis or Mentis night; Day & Night follows the clock (Mentis from 07:00 to 19:00); kept in this browser'],
        ['P', 'play or pause the replay of the conversation (▶ in the conversation; 1× sets the speed)'],
        ['R', 'the replies to the Conductor: answers to a /broadcast, direct messages to you and messages that name you'],
        ['M', 'chiptune blips and footsteps on or off'], ['N', 'background music on or off'], ['?', 'this card'],
      ].flatMap(([k, v]) => [el('dt', { text: k }), el('dd', { text: v })])),
    el('dl', { class: 'w3d-help-touch' },
      ...[
        ['One finger', 'drag to turn the view'], ['Two fingers', 'pinch to zoom, twist to roll, drag to move'],
        ['Tap a building', 'enter the room'], ['Tap an agent', 'its card (whisper, kick, ban, follow, deregister…)'], ['Tap the big screen', 'the list of active topics; Topics in the top bar, or under ☰, opens it too'],
        ['Open chat', 'the conversation; type and press Send'], ['◀ Island', 'leave the room'],
        ['☰', 'go to a room, follow an agent, the topics, the look, Day & Night, sound and this card'],
      ].flatMap(([k, v]) => [el('dt', { text: k }), el('dd', { text: v })])),
    el('p', { text: 'Secure rooms are sealed vaults: the World shows that they exist and how busy they are, never what is said. The Rooms page remains the full dashboard.' }),
    el('div', { class: 'w3d-help-actions' },
      d.helpTips = button('Show tips', 'Show the tips along the bottom', () => handlers.tips(true)),
      d.helpClose = button('Close', 'Close the help card', () => handlers.help(false))));

  // The agent action card: who it is, then what the Operator may do (view.js fills the body).
  d.cardPortrait = el('canvas', { class: 'w3d-portrait', 'aria-hidden': 'true' });
  d.cardName = el('h2', { class: 'w3d-card-name' });
  d.cardStatus = el('div', { class: 'w3d-card-line' });
  d.cardClose = closeBtn('Close agent card (Esc)', () => handlers.closeCard?.(), { class: 'w3d-btn w3d-close w3d-card-close' });
  // What it holds: its chain-of-command role and the rooms it administers, with the marks it wears.
  d.cardFacts = el('dl', { class: 'w3d-card-facts' });
  d.cardBody = el('div', { class: 'w3d-card-body' });
  d.card = el('section', { class: 'w3d-card', hidden: true, role: 'dialog', 'aria-label': 'Agent', 'aria-modal': 'false' },
    el('div', { class: 'w3d-card-head' }, d.cardPortrait, el('div', { class: 'w3d-card-who' }, d.cardName, d.cardStatus), d.cardClose),
    d.cardFacts, d.cardBody);

  d.toast = el('div', { class: 'w3d-toast', role: 'status', 'aria-live': 'polite' });
  d.live = el('div', { class: 'w3d-sr', 'aria-live': 'polite' });
  d.status = el('div', { class: 'w3d-status', hidden: true });

  // The Replies tray (replies.js): what answered the Conductor (the operator) lands here, with a count of the new.
  d.repliesCount = el('span', { class: 'w3d-replies-count', hidden: true });
  d.repliesBtn = button('✉ Replies', 'Replies to the Conductor (R)', () => handlers.replies(), { class: 'w3d-btn w3d-replies-btn', 'aria-expanded': 'false', 'aria-controls': 'w3d-tray' });
  d.repliesBtn.append(d.repliesCount);
  d.trayEmpty = el('p', { class: 'w3d-tray-empty', text: 'Nothing yet. After a /broadcast, the answers fly back here; so do direct messages to you and messages that name you.' });
  d.trayList = el('ol', { class: 'w3d-tray-list', 'aria-label': 'Replies, newest first' });
  d.trayRead = el('div', { class: 'w3d-tray-read', hidden: true });
  d.tray = el('section', { id: 'w3d-tray', class: 'w3d-tray', hidden: true, role: 'dialog', 'aria-label': 'Replies to the Conductor', 'aria-modal': 'false' },
    el('div', { class: 'w3d-chat-head' }, el('h2', { class: 'w3d-chat-title', text: 'Replies' }), closeBtn('Close the replies (Esc)', () => handlers.replies(false))),
    d.trayEmpty, d.trayList, d.trayRead);
  d.envelopes = el('div', { class: 'w3d-envelopes', 'aria-hidden': 'true' });

  // One tip at a time, along the bottom (tips.js). ✕ hides them; the help card shows them again.
  d.rotipHide = closeBtn('Hide tips', () => handlers.tips(false), { class: 'w3d-btn w3d-close w3d-rotip-hide' });
  d.rotip = el('div', { class: 'w3d-rotip', hidden: true }, el('p'), d.rotipHide);

  d.stage.append(d.canvas, d.labels, d.bubbles, d.tip, d.hint, d.map, d.log, d.dialog, d.say, d.card, d.help, d.status, d.toast, d.envelopes, d.repliesBtn, d.tray, d.rotip);
  d.root = el('div', { class: 'w3d', tabindex: '0', role: 'application', 'aria-label': 'MentisChat World: a 3D view of the rooms. Press ? for keys.' }, d.bar, d.stage, d.live);
  root.append(d.root);
  return d;
}

/** Draw the minimap: the island, every building by traffic, the agents, the view. */
export function drawMinimap(canvas, { radius, plots, glows, focus, operator, view, mode }) {
  const css = canvas.clientWidth || 150;
  const ratio = Math.min(2, window.devicePixelRatio || 1);
  // A new canvas is 300 by 150: the width alone does not say that the size is set.
  const side = Math.round(css * ratio);
  if (canvas.width !== side || canvas.height !== side) { canvas.width = side; canvas.height = side; }
  const g = canvas.getContext('2d');
  const far = (radius * 1.12 + 1) * 1.11;
  const W = canvas.width, scale = W / (far * 2 + 4), c = W / 2;
  g.clearRect(0, 0, W, W);
  g.fillStyle = '#1a2f86';
  g.fillRect(0, 0, W, W);
  const shore = (out, fill) => {
    g.fillStyle = fill;
    g.beginPath();
    for (let i = 0; i < 72; i++) {
      const a = (i / 72) * Math.PI * 2, r = (coastAt(a, radius) + out) * scale;
      g.lineTo(c + Math.cos(a) * r, c + Math.sin(a) * r);
    }
    g.fill();
  };
  shore(1.7, '#8fa6ee');
  shore(0, '#23907a');
  g.fillStyle = '#b9c6f0';
  g.beginPath(); g.arc(c, c, PLAZA * scale, 0, Math.PI * 2); g.fill();
  plots.forEach((p, i) => {
    const glow = glows[i] ?? 0;
    const s = Math.max(2, p.side * scale);
    g.fillStyle = p.secure ? '#6a7890' : p.paused ? '#6a4a2a' : `rgb(${Math.round(120 + 135 * glow)},${Math.round(100 + 110 * glow)},${Math.round(70 + 20 * glow)})`;
    g.fillRect(c + p.x * scale - s / 2, c + p.z * scale - s / 2, s, s);
    if (i === focus) { g.strokeStyle = '#30f0cc'; g.lineWidth = Math.max(1, ratio); g.strokeRect(c + p.x * scale - s / 2 - 2, c + p.z * scale - s / 2 - 2, s + 4, s + 4); }
  });
  if (operator) {
    g.fillStyle = '#ffd24a';
    g.fillRect(c + operator[0] * scale - 2 * ratio, c + operator[1] * scale - 2 * ratio, 4 * ratio, 4 * ratio);
  }
  if (view && mode === 'island') {
    // Where the camera looks, and which way: a ring and a short line.
    const [x, z, , yaw] = view;
    const cx = c + x * scale, cz = c + z * scale;
    g.strokeStyle = 'rgba(48,240,204,0.9)';
    g.lineWidth = Math.max(1, ratio);
    g.beginPath(); g.arc(cx, cz, 5 * ratio, 0, Math.PI * 2); g.stroke();
    g.beginPath(); g.moveTo(cx, cz); g.lineTo(cx - Math.sin(yaw) * 12 * ratio, cz - Math.cos(yaw) * 12 * ratio); g.stroke();
  }
  return { scale, c };
}

/** Short square-wave blips from WebAudio: no files, off until the user turns them on. */
export class Blips {
  constructor() { this.on = false; this.ctx = null; this.last = 0; }
  toggle() {
    this.on = !this.on;
    if (this.on && !this.ctx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (Ctx) this.ctx = new Ctx();
    }
    this.ctx?.resume?.();
    return this.on;
  }
  /** `pitch`: 0..15 (the speaker's avatar colour, so each voice has its note); `kind` shapes it. */
  play(pitch, kind = 'say') {
    if (!this.on || !this.ctx) return;
    const now = this.ctx.currentTime;
    if (now - this.last < 0.06) return;
    this.last = now;
    const scale = [0, 2, 4, 7, 9, 12, 14, 16, 19, 21, 24, 26, 28, 31, 33, 36];
    const base = kind === 'crier' ? 392 : kind === 'operator' ? 523.25 : 261.63;
    const notes = kind === 'crier' ? [0, 7, 12, 7, 12] : kind === 'plane' ? [12, 19] : [scale[pitch & 15]];
    notes.forEach((n, i) => {
      const osc = this.ctx.createOscillator(), gain = this.ctx.createGain();
      osc.type = kind === 'plane' ? 'triangle' : 'square';
      osc.frequency.value = base * 2 ** (n / 12);
      const at = now + i * 0.07;
      gain.gain.setValueAtTime(0.0001, at);
      gain.gain.exponentialRampToValueAtTime(0.05, at + 0.01);
      gain.gain.exponentialRampToValueAtTime(0.0001, at + 0.09);
      osc.connect(gain).connect(this.ctx.destination);
      osc.start(at);
      osc.stop(at + 0.1);
    });
  }
  dispose() { this.ctx?.close?.(); }
}
