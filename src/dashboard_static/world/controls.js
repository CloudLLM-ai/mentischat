// The camera pad shares the World's frame clock, including its pause when the view closes.
import { el } from './hud.js';

/** `localStorage` key remembering whether the camera pad is open (`'open'` or `'closed'`). */
export const PAD_KEY = 'mentis-world-camera-pad';

export function cameraPad(stage, orbit, { stopFollowing, reset, signal }) {
  const pad = el('div', { class: 'w3d-pad', role: 'group', 'aria-label': 'Camera controls' });
  const grid = el('div', { class: 'w3d-pad-grid' });
  const button = (text, title) => el('button', {
    type: 'button', class: text.length > 1 ? 'w3d-btn w3d-pad-word' : 'w3d-btn', text, title, 'aria-label': title,
  });
  const toggle = button('Camera', 'Camera controls (C)');
  const move = (x, y) => {
    stopFollowing();
    orbit.pan(x, y, Math.max(1, stage.clientHeight));
  };
  let held = null;
  const stop = () => { held = null; };
  signal.addEventListener('abort', stop);
  window.addEventListener('blur', stop, { signal });

  // Take one step immediately. A native keyboard or assistive click has no pointer
  // and still works; ignore the trailing click of a pointer press already handled.
  function repeat(text, title, action) {
    const b = button(text, title);
    const start = source => {
      held = { action, source, delay: 0.28 };
      action(1);
    };
    b.addEventListener('pointerdown', e => {
      if (e.button !== 0 || !e.isPrimary) return;
      b.setPointerCapture(e.pointerId);
      start(e.pointerId);
    });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
      b.addEventListener(type, e => { if (held?.source === e.pointerId) stop(); });
    }
    b.addEventListener('keydown', e => {
      if (e.key !== 'Enter' && e.key !== ' ') return;
      e.preventDefault();
      if (!e.repeat) start(e.key);
    });
    b.addEventListener('keyup', e => { if (held?.source === e.key) stop(); });
    b.addEventListener('blur', stop);
    b.addEventListener('click', e => { if (!e.detail) action(1); });
    return b;
  }

  const handle = button('Drag', 'Drag map or use arrow keys');
  handle.classList.add('w3d-drag');
  let drag = null;
  handle.addEventListener('pointerdown', e => {
    if (!e.isPrimary || e.button !== 0) return;
    handle.setPointerCapture(e.pointerId);
    drag = e;
  });
  handle.addEventListener('pointermove', e => {
    if (drag?.pointerId !== e.pointerId) return;
    move(e.clientX - drag.clientX, e.clientY - drag.clientY);
    drag = e;
  });
  handle.addEventListener('lostpointercapture', () => { drag = null; });
  const arrows = { ArrowUp: [0, -1], ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowDown: [0, 1] };
  handle.addEventListener('keydown', e => {
    if (!Object.hasOwn(arrows, e.key)) return;
    e.preventDefault();
    e.stopPropagation();
    const [x, y] = arrows[e.key];
    move(x * 24, y * 24);
  });
  const pan = (text, direction, x, y) => repeat(text, 'Move map ' + direction, n => move(x * n * 24, y * n * 24));
  const home = button('Reset', 'Reset view');
  home.onclick = () => { stopFollowing(); reset(); };
  const label = text => el('span', { text });
  const fold = button('Hide', 'Hide camera controls');
  grid.append(
    repeat('−', 'Zoom out', n => orbit.zoomBy(1.1 ** n)), pan('↑', 'up', 0, -1),
    repeat('+', 'Zoom in', n => orbit.zoomBy(1.1 ** -n)),
    repeat('←', 'Rotate left', n => orbit.orbit(-16 * n, 0)), label('Rotate'),
    repeat('→', 'Rotate right', n => orbit.orbit(16 * n, 0)),
    pan('←', 'left', -1, 0), handle, pan('→', 'right', 1, 0),
    repeat('↓', 'Tilt down', n => orbit.orbit(0, -16 * n)), label('Tilt'),
    repeat('↑', 'Tilt up', n => orbit.orbit(0, 16 * n)),
    fold, pan('↓', 'down', 0, 1), home,
    repeat('↺', 'Roll left', n => orbit.rollBy(-0.09 * n)), label('Roll'),
    repeat('↻', 'Roll right', n => orbit.rollBy(0.09 * n)),
  );
  const expand = open => {
    grid.hidden = !open;
    toggle.hidden = open;
    toggle.setAttribute('aria-expanded', String(open));
  };
  const focus = () => (grid.hidden ? toggle : grid.firstChild).focus({ preventScroll: true });
  // Opening or hiding it is remembered in this browser.
  const choose = open => {
    expand(open);
    try { localStorage.setItem(PAD_KEY, open ? 'open' : 'closed'); } catch { /* for this visit */ }
    focus();
  };
  toggle.onclick = () => choose(true);
  fold.onclick = () => choose(false);
  // The keys that work the pad's own buttons stay here; every other key is the World's.
  const toWorld = () => stage.parentElement.focus({ preventScroll: true });
  pad.addEventListener('keydown', e => {
    if (!['Enter', ' ', 'Tab', 'Escape'].includes(e.key)) return;
    e.stopPropagation();
    if (e.key === 'Escape') toWorld();
  });
  // A mouse or touch click hands the keys straight back; a keyboard press, which has no click
  // count, keeps the focus where it is.
  pad.addEventListener('click', e => { if (e.detail) toWorld(); });
  let kept = null;
  try { kept = localStorage.getItem(PAD_KEY); } catch { /* storage is off: start closed */ }
  expand(kept === 'open');
  pad.append(toggle, grid);
  stage.append(pad);
  return {
    focus,
    update(dt) {
      if (!held) return;
      held.delay -= dt;
      if (held.delay < 0) held.action(10 * Math.min(dt, -held.delay));
    },
  };
}
