import assert from 'node:assert/strict';
import { test } from 'node:test';
import { OrbitCamera } from '../src/dashboard_static/world/camera.js';
import { readFileSync } from 'node:fs';
import { cameraPad } from '../src/dashboard_static/world/controls.js';

test('roll eases, clamps, survives focus and resets to level', () => {
  const c = new OrbitCamera();
  c.rollBy(8);
  assert.equal(c.goal.roll, Math.PI / 2);
  c.update(0.02);
  assert.ok(c.now.roll > 0 && c.now.roll < c.goal.roll);
  c.flyTo({ x: 7 });
  c.update(3);
  assert.equal(c.now.roll, Math.PI / 2);
  c.rollBy(-9);
  c.instant = true;
  c.update(0.01);
  assert.equal(c.now.roll, -Math.PI / 2);
  c.level();
  assert.equal(c.now.roll, 0);
  assert.equal(c.goal.roll, 0);
});

test('clockwise quarter turn points camera up to the left and dragging right moves the map right', () => {
  const c = new OrbitCamera();
  c.jump({ yaw: 0, roll: Math.PI / 2 });
  const [x, y, z] = c.up();
  assert.ok(Math.abs(x + 1) < 1e-10 && Math.hypot(y, z) < 1e-10);
  c.pan(10, 0, 400);
  assert.ok(Math.abs(c.goal.x) < 1e-10 && c.goal.z > 0);
});

class Element extends EventTarget {
  children = [];
  classList = { add() {} };
  append(...nodes) { this.children.push(...nodes); }
  get firstChild() { return this.children[0]; }
  setAttribute(key, value) { this[key] = value; }
  setPointerCapture(id) { this.captured = id; }
  focus() { this.focused = true; }
  fire(type, props = {}) {
    const e = Object.assign(new Event(type, { cancelable: true }), props);
    this.dispatchEvent(e);
    this['on' + type]?.(e);
    return e;
  }
}

function mount(t) {
  globalThis.document = { createElement: () => new Element() };
  globalThis.window = new EventTarget();
  t.after(() => { delete globalThis.window; delete globalThis.document; });
  const stage = Object.assign(new Element(), { clientWidth: 390, clientHeight: 620, parentElement: new Element() });
  const orbit = new OrbitCamera();
  const controller = new AbortController();
  const pad = cameraPad(stage, orbit, {
    stopFollowing() {}, reset: () => orbit.level(), signal: controller.signal,
  });
  const [toggle, grid] = stage.firstChild.children;
  assert.ok(grid.hidden);
  toggle.fire('click');
  assert.ok(!grid.hidden && grid.firstChild.focused);
  const get = name => grid.children.find(b => b['aria-label'] === name);
  return { pad, orbit, get, controller, grid, toggle, stage };
}

test('opposing buttons move the camera both ways, drag tracks the captured pointer and reset levels it', t => {
  const { orbit, get, toggle, grid } = mount(t);
  orbit.jump({ yaw: 0 });
  for (const [key, plus, minus] of [
    ['yaw', 'Rotate left', 'Rotate right'], ['pitch', 'Tilt up', 'Tilt down'],
    ['roll', 'Roll right', 'Roll left'], ['zoom', 'Zoom out', 'Zoom in'],
    ['x', 'Move map left', 'Move map right'], ['z', 'Move map up', 'Move map down'],
  ]) {
    const before = orbit.goal[key];
    get(plus).fire('click');
    assert.ok(orbit.goal[key] > before, plus);
    get(minus).fire('click');
    assert.ok(Math.abs(orbit.goal[key] - before) < 1e-8, minus);
  }
  const drag = get('Drag map or use arrow keys');
  drag.fire('pointerdown', { isPrimary: true, button: 0, pointerId: 3, clientX: 10, clientY: 10 });
  assert.equal(drag.captured, 3);
  drag.fire('pointermove', { pointerId: 3, clientX: 20, clientY: 20 });
  assert.ok(orbit.goal.x < 0 && orbit.goal.z < 0);
  drag.fire('keydown', { key: 'ArrowLeft' });
  assert.ok(orbit.goal.x > 0);
  get('Roll right').fire('click');
  get('Reset view').fire('click');
  assert.equal(orbit.goal.roll, 0);
  get('Hide camera controls').fire('click');
  assert.ok(grid.hidden && toggle.focused);
});

test('holding pointer, Enter or Space repeats after a delay and stops on release or disposal', t => {
  const { pad, orbit, get, controller } = mount(t);
  const b = get('Roll right');
  for (const key of ['Enter', ' ', null]) {
    const before = orbit.goal.roll;
    const e = key ? b.fire('keydown', { key }) : b.fire('pointerdown', { isPrimary: true, button: 0, pointerId: 1 });
    if (key) assert.ok(e.defaultPrevented);
    const once = orbit.goal.roll;
    assert.ok(once > before);
    pad.update(0.1);
    assert.equal(orbit.goal.roll, once);
    for (let i = 0; i < 4; i++) pad.update(0.06);
    assert.ok(orbit.goal.roll > once);
    const end = orbit.goal.roll;
    if (key) b.fire('keyup', { key });
    else { b.fire('pointerup', { pointerId: 1 }); b.fire('click', { detail: 1 }); }
    pad.update(0.1);
    assert.equal(orbit.goal.roll, end);
  }
  b.fire('keydown', { key: 'Enter' });
  controller.abort();
  const end = orbit.goal.roll;
  pad.update(1);
  assert.equal(orbit.goal.roll, end);
});

test('the camera grid fits a 390px stage with chat below and visible keyboard focus', () => {
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  const box = css.match(/\.w3d-pad \{([^}]+)\}/)[1];
  const left = Number(box.match(/left: (\d+)px/)[1]);
  const width = Number(box.match(/width: min\((\d+)px/)[1]);
  assert.ok(left + width <= 390);
  assert.match(css, /\.w3d-pad-grid \{[^}]*repeat\(4, minmax\(0, 1fr\)\) 54px minmax\(0, 1fr\)/);
  assert.match(css, /\.w3d-dialog:not\(\[hidden\]\)\) \.w3d-pad \{ max-height: calc\(40% - 78px\)/);
  assert.match(css, /\.w3d-dialog:not\(\[hidden\]\).*\.w3d-pad-grid:not\(\[hidden\]\).*\.w3d-rotip \{ visibility: hidden/);
  assert.match(css, /\.w3d-pad button:focus-visible \{ outline: 2px/);
});

// The pad keeps the keys that work its own buttons; the rest reach the World.
test('only Enter, Space, Tab, Escape and the Drag handle arrows stay in the camera pad', t => {
  const { get, stage } = mount(t);
  const pad = stage.firstChild;
  for (const key of ['t', 'w', 'a', 's', 'd', 'c', '?', '+', 'ArrowUp', 'ArrowLeft']) {
    assert.equal(pad.fire('keydown', { key }).cancelBubble, false, key);
  }
  for (const key of ['Enter', ' ', 'Tab', 'Escape']) assert.equal(pad.fire('keydown', { key }).cancelBubble, true, key);
  const drag = get('Drag map or use arrow keys');
  for (const key of ['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']) assert.equal(drag.fire('keydown', { key }).cancelBubble, true, key);
  assert.equal(drag.fire('keydown', { key: 't' }).cancelBubble, false);
});

test('a pointer opening or hiding the pad does not move the focus to another of its buttons', t => {
  const { get, grid, toggle } = mount(t);
  toggle.focused = false;
  get('Hide camera controls').fire('click', { detail: 1 });
  assert.ok(grid.hidden && !toggle.focused);
  grid.firstChild.focused = false;
  toggle.fire('click', { detail: 1 });
  assert.ok(!grid.hidden && !grid.firstChild.focused);
});

test('the camera pad is closed on a first visit and then stays as it was left', t => {
  const kept = new Map();
  globalThis.localStorage = { getItem: k => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v) };
  t.after(() => { delete globalThis.localStorage; });
  const wide = () => {
    const stage = Object.assign(new Element(), { clientWidth: 1440, clientHeight: 900, parentElement: new Element() });
    cameraPad(stage, new OrbitCamera(), { stopFollowing() {}, reset() {}, signal: new AbortController().signal });
    return stage.firstChild.children;
  };
  globalThis.document = { createElement: () => new Element() };
  globalThis.window = new EventTarget();
  t.after(() => { delete globalThis.window; delete globalThis.document; });
  let [toggle, grid] = wide();
  assert.ok(grid.hidden && !toggle.hidden, 'closed on a first visit, on a wide screen too');
  toggle.fire('click');
  [toggle, grid] = wide();
  assert.ok(!grid.hidden && toggle.hidden, 'left open');
  grid.children.find(b => b['aria-label'] === 'Hide camera controls').fire('click');
  [toggle, grid] = wide();
  assert.ok(grid.hidden && !toggle.hidden, 'left hidden');
});

test('the camera pad still opens and closes when the browser refuses storage', t => {
  globalThis.localStorage = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } };
  t.after(() => { delete globalThis.localStorage; });
  const { grid } = mount(t);
  grid.children.find(b => b['aria-label'] === 'Hide camera controls').fire('click');
  assert.ok(grid.hidden);
});
