// The camera pad, which shares the World's frame clock, including its pause when the view closes,
// and the rule for Enter, Space and the pointer on every control of the World.
import { el } from './hud.js';

/** `localStorage` key remembering whether the camera pad is open (`'open'` or `'closed'`). */
export const PAD_KEY = 'mentis-world-camera-pad';

// What Enter and Space press.
const CONTROL = 'button, a[href], summary';

/** The focused control that the Enter or Space of `e` presses, or null. */
function pressed(e) {
  return (e.key === 'Enter' || e.key === ' ') && e.target.closest?.(CONTROL) || null;
}

/** After a mouse or touch click the keys go back: to the text box of the form the control is in,
 * else to the conversation it is in, else to `root`. A focus that the click's own handler moved
 * stays where it went. A keyboard press, which has no click count, keeps its place, unless the
 * press took the control away. */
function handBack(e, root, moves) {
  const b = e.target.closest?.(CONTROL);
  // The room controls are modal and keep their own focus.
  if (!b || b.closest('dialog')) return;
  const { activeElement: on, body } = root.ownerDocument;
  const kept = on === b || (b === moves[0] && on === moves[1]);
  // A redraw that replaced the control, or a question it closed, leaves the focus on the page.
  if (on !== body && !(e.detail && kept)) return;
  const form = b.closest('form');
  const home = (form?.isConnected && form.querySelector('input')) || (b.closest('.w3d-dialog') ?? root);
  home.focus({ preventScroll: true });
}

/** The keys of `root`, the World. `onKey` has every keydown but an Enter or Space that presses a
 * focused control, a held Enter presses once, and a pointer click hands the keys back. `moves` is
 * a control that passes its focus to another as it goes out of sight, and that other one. */
export function worldKeys(root, { signal, moves, onKey }) {
  root.addEventListener('keydown', e => { if (!pressed(e)) onKey(e); }, { signal });
  root.addEventListener('click', e => handBack(e, root, moves), { signal });
  // Before any panel stops the key.
  root.addEventListener('keydown', e => { if (e.repeat && e.key === 'Enter') e.preventDefault(); }, { signal, capture: true });
}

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
  let drag = null;
  const stop = () => { held = null; drag = null; };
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
  for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
    handle.addEventListener(type, e => {
      if (drag && (e.pointerId == null || drag.pointerId === e.pointerId)) drag = null;
    });
  }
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
  // Opening or hiding it is remembered in this browser. The keyboard is taken to what replaced the
  // button it pressed; a pointer is left to the World's rule.
  const choose = (open, e) => {
    expand(open);
    try { localStorage.setItem(PAD_KEY, open ? 'open' : 'closed'); } catch { /* for this visit */ }
    if (!e.detail) focus();
  };
  toggle.onclick = e => choose(true, e);
  fold.onclick = e => choose(false, e);
  // The keys that work the pad's own buttons stay here; every other key is the World's.
  const toWorld = () => stage.parentElement.focus({ preventScroll: true });
  pad.addEventListener('keydown', e => {
    if (!['Enter', ' ', 'Tab', 'Escape'].includes(e.key)) return;
    e.stopPropagation();
    if (e.key === 'Escape') toWorld();
  });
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
