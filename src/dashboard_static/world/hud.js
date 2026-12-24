// The World's page parts around the 3D canvas: the top bar, the minimap, the name labels,
// the speech bubbles, the RPG dialogue window and text box, the help card, and the optional
// chiptune blips. Everything that comes from the chat (names, texts) reaches the page through
// textContent only.
import { avatarFor, avatarCell, avatarTile } from './avatar.js';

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

/** Paint `name`'s avatar into a canvas of `size` CSS pixels, as on the dashboard page. */
export function paintAvatar(canvas, name, operator, size = 48) {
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
}

/** Draw one 7x7 head into the atlas at cell (`cx`, `cy`). */
export function paintHead(g, cx, cy, name, operator) {
  const a = avatarFor(name, operator);
  const x0 = cx * 7, y0 = cy * 7;
  g.fillStyle = hex(avatarTile(a));
  g.fillRect(x0, y0, 7, 7);
  g.fillStyle = hex(a.rgb);
  for (let r = 0; r < 5; r++) for (let c = 0; c < 5; c++) if (avatarCell(a, r, c)) g.fillRect(x0 + c + 1, y0 + r + 1, 1, 1);
  return a;
}

export function buildHud(root, handlers) {
  const d = {};
  const button = (text, title, onclick, extra = {}) => el('button', { type: 'button', class: 'w3d-btn', title, 'aria-label': title, text, onclick, ...extra });
  d.stage = el('div', { class: 'w3d-stage' });
  d.canvas = el('canvas', { class: 'w3d-canvas', 'aria-hidden': 'true' });
  d.labels = el('div', { class: 'w3d-labels', 'aria-hidden': 'true' });
  d.bubbles = el('div', { class: 'w3d-bubbles', 'aria-hidden': 'true' });
  d.tip = el('div', { class: 'w3d-tip', hidden: true });
  d.place = el('span', { class: 'w3d-place', text: 'The island' });
  d.mode = el('span', { class: 'w3d-mode', title: 'Where the World gets its events' });
  d.counts = el('span', { class: 'w3d-counts' });
  d.rooms = el('select', { class: 'w3d-select', 'aria-label': 'Go to a room' });
  d.rooms.addEventListener('change', () => { if (d.rooms.value) handlers.goTo(d.rooms.value); d.rooms.value = ''; });
  d.follow = el('select', { class: 'w3d-select', 'aria-label': 'Follow an agent' });
  d.follow.addEventListener('change', () => handlers.follow(d.follow.value || null));
  d.back = button('◀ Island', 'Back to the island (Esc)', () => handlers.back(), { hidden: true });
  d.speak = button('Speak', 'Speak as the Operator (Enter)', () => handlers.speak());
  d.log = button('Log', 'Open the conversation (Tab)', () => handlers.dialog(), { hidden: true });
  d.sound = button('♪ Off', 'Chiptune blips on new messages', () => handlers.sound(), { 'aria-pressed': 'false' });
  d.helpBtn = button('?', 'Keys and help (?)', () => handlers.help());
  d.bar = el('div', { class: 'w3d-bar' }, d.back, d.place, d.mode, d.counts,
    el('span', { class: 'w3d-grow' }), d.rooms, d.follow, d.log, d.speak, d.sound, d.helpBtn);

  d.map = el('canvas', { class: 'w3d-map', title: 'Minimap: click to go there', role: 'img', 'aria-label': 'Minimap of the island' });
  d.scrub = el('div', { class: 'w3d-scrub', hidden: true },
    el('label', { class: 'w3d-scrub-label', for: 'w3d-scrub-range', text: 'Replay' }),
    d.scrubRange = el('input', { id: 'w3d-scrub-range', type: 'range', min: '0', max: '0', value: '0', step: '1', 'aria-label': 'Replay the conversation: drag to a message' }),
    d.scrubWhen = el('span', { class: 'w3d-scrub-when' }),
    d.scrubLive = button('Live', 'Back to live', () => handlers.scrub(null)));
  d.scrubRange.addEventListener('input', () => handlers.scrub(Number(d.scrubRange.value)));

  d.hint = el('div', { class: 'w3d-hint', hidden: true });

  // The RPG dialogue window: portrait, name, time, full text; arrows scroll through the log.
  d.portrait = el('canvas', { class: 'w3d-portrait', 'aria-hidden': 'true' });
  d.dName = el('div', { class: 'w3d-d-name' });
  d.dWhen = el('div', { class: 'w3d-d-when' });
  d.dText = el('div', { class: 'w3d-d-text' });
  d.dPos = el('div', { class: 'w3d-d-pos' });
  d.dialog = el('section', { class: 'w3d-dialog', hidden: true, role: 'dialog', 'aria-label': 'Conversation', tabindex: '-1', 'aria-live': 'polite' },
    d.portrait,
    el('div', { class: 'w3d-d-body' }, el('div', { class: 'w3d-d-head' }, d.dName, d.dWhen), d.dText,
      el('div', { class: 'w3d-d-foot' }, d.dPos, el('span', { class: 'w3d-d-keys', text: '↑ ↓ scroll · Home End · Enter speak · Esc close' }))));

  // The text box: the Operator speaks.
  d.sayLabel = el('label', { class: 'w3d-say-label', for: 'w3d-say-input' });
  d.sayInput = el('input', { id: 'w3d-say-input', class: 'w3d-say-input', type: 'text', maxlength: '65536', autocomplete: 'off', spellcheck: 'true' });
  d.sayHint = el('div', { class: 'w3d-say-hint', text: 'Enter sends · Esc cancels · /help for commands' });
  d.say = el('form', { class: 'w3d-say', hidden: true }, d.sayLabel, d.sayInput, d.sayHint);
  d.say.addEventListener('submit', ev => { ev.preventDefault(); handlers.send(d.sayInput.value); });

  d.help = el('section', { class: 'w3d-help', hidden: true, role: 'dialog', 'aria-label': 'World keys' },
    el('h2', { text: 'World keys' }),
    el('dl', {},
      ...[
        ['Drag', 'turn the view; right-drag or Shift+drag moves it'], ['Wheel, + −', 'zoom'],
        ['Arrows, WASD', 'walk the Operator (the crowned figure); walk into a door to enter'],
        ['Q, E', 'turn'], ['[ ]', 'choose a building'], ['Space, F', 'enter the chosen building'],
        ['Click', 'a building: enter it; an agent: its card (whisper, kick, ban, follow, deregister…); a bubble: open the conversation'],
        ['Enter', 'speak as the Operator (in a hall, or /broadcast on the island); while following an agent: its card'],
        ['Tab', 'open the conversation window in a hall'], ['PgUp, PgDn', 'scroll a long speech bubble (or the wheel over it)'], ['Esc', 'close, then back to the island'],
        ['M', 'chiptune blips on or off'], ['?', 'this card'],
      ].flatMap(([k, v]) => [el('dt', { text: k }), el('dd', { text: v })])),
    el('p', { text: 'Secure rooms are sealed vaults: the World shows that they exist and how busy they are, never what is said. The Rooms page remains the full dashboard.' }),
    button('Close', 'Close the help card', () => handlers.help(false)));

  // The agent action card: who it is, then what the Operator may do (view.js fills the body).
  d.cardPortrait = el('canvas', { class: 'w3d-portrait', 'aria-hidden': 'true' });
  d.cardName = el('h2', { class: 'w3d-card-name' });
  d.cardRuns = el('div', { class: 'w3d-card-line' });
  d.cardStatus = el('div', { class: 'w3d-card-line' });
  d.cardKey = el('div', { class: 'w3d-card-line w3d-card-key' });
  d.cardBody = el('div', { class: 'w3d-card-body' });
  d.card = el('section', { class: 'w3d-card', hidden: true, role: 'dialog', 'aria-label': 'Agent', 'aria-modal': 'false' },
    el('div', { class: 'w3d-card-head' }, d.cardPortrait, el('div', { class: 'w3d-card-who' }, d.cardName, d.cardRuns, d.cardStatus, d.cardKey)),
    d.cardBody);

  d.toast = el('div', { class: 'w3d-toast', role: 'status', 'aria-live': 'polite' });
  d.live = el('div', { class: 'w3d-sr', 'aria-live': 'polite' });
  d.status = el('div', { class: 'w3d-status', hidden: true });

  d.stage.append(d.canvas, d.labels, d.bubbles, d.tip, d.hint, d.map, d.scrub, d.dialog, d.say, d.card, d.help, d.status, d.toast);
  d.root = el('div', { class: 'w3d', tabindex: '0', role: 'application', 'aria-label': 'MentisChat World: a 3D view of the rooms. Press ? for keys.' }, d.bar, d.stage, d.live);
  root.append(d.root);
  return d;
}

/** Draw the minimap: the island, every building by traffic, the agents, the view. */
export function drawMinimap(canvas, { radius, plots, glows, focus, operator, view, mode }) {
  const css = canvas.clientWidth || 150;
  const ratio = Math.min(2, window.devicePixelRatio || 1);
  if (canvas.width !== Math.round(css * ratio)) { canvas.width = Math.round(css * ratio); canvas.height = Math.round(css * ratio); }
  const g = canvas.getContext('2d');
  const W = canvas.width, scale = W / (radius * 2 + 8), c = W / 2;
  g.clearRect(0, 0, W, W);
  g.fillStyle = '#041438';
  g.fillRect(0, 0, W, W);
  g.fillStyle = '#165a26';
  g.beginPath(); g.arc(c, c, radius * scale, 0, Math.PI * 2); g.fill();
  g.fillStyle = '#5c5240';
  g.beginPath(); g.arc(c, c, 5 * scale, 0, Math.PI * 2); g.fill();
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
