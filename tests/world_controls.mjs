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

test('L3: cameraPad drag handle stops panning on pointerup, pointercancel, window blur and abort', t => {
  const { orbit, get, controller } = mount(t);
  const drag = get('Drag map or use arrow keys');

  for (const stopEvent of ['pointerup', 'pointercancel', 'lostpointercapture', 'blur', 'abort']) {
    const sub = stopEvent === 'abort' ? mount(t) : { orbit, drag, controller };
    const handle = stopEvent === 'abort' ? sub.get('Drag map or use arrow keys') : drag;
    const cam = sub.orbit;
    cam.jump({ x: 0, z: 0, yaw: 0 });

    handle.fire('pointerdown', { isPrimary: true, button: 0, pointerId: 7, clientX: 10, clientY: 10 });
    // An unrelated pointerup from another pointerId must not stop the active drag.
    if (stopEvent === 'pointerup') {
      handle.fire('pointerup', { pointerId: 99 });
      handle.fire('pointermove', { pointerId: 7, clientX: 15, clientY: 15 });
      assert.ok(cam.goal.x !== 0 || cam.goal.z !== 0, 'unrelated pointerId does not cancel drag');
    }

    if (stopEvent === 'blur') globalThis.window.dispatchEvent(new Event('blur'));
    else if (stopEvent === 'abort') sub.controller.abort();
    else handle.fire(stopEvent, { pointerId: 7 });

    const stoppedAt = { x: cam.goal.x, z: cam.goal.z };
    handle.fire('pointermove', { pointerId: 7, clientX: 80, clientY: 80 });
    assert.deepEqual({ x: cam.goal.x, z: cam.goal.z }, stoppedAt, `drag stopped on ${stopEvent}`);
  }
});

test('L4: OrbitCamera.writeUp writes in place with zero trig when level or stationary, and view.js uses it', () => {
  const c = new OrbitCamera();
  const vec = { x: 9, y: 9, z: 9, set(x, y, z) { this.x = x; this.y = y; this.z = z; return this; } };
  assert.equal(typeof c.writeUp, 'function', 'OrbitCamera exposes writeUp');

  const origSin = Math.sin, origCos = Math.cos;
  let trigCalls = 0;
  Math.sin = x => { trigCalls++; return origSin(x); };
  Math.cos = x => { trigCalls++; return origCos(x); };
  try {
    // Level camera (roll === 0): fast-path (0, 1, 0) with zero trig calls.
    c.jump({ yaw: 0.7, pitch: 0.9, roll: 0 });
    trigCalls = 0;
    assert.equal(c.writeUp(vec), vec);
    assert.deepEqual([vec.x, vec.y, vec.z], [0, 1, 0]);
    assert.equal(trigCalls, 0, 'roll === 0 performs zero trig calls');

    // Rolled camera: matches up() and caches while yaw/pitch/roll are unchanged.
    c.jump({ yaw: 0.4, pitch: 0.8, roll: 0.5 });
    const expected = c.up();
    trigCalls = 0;
    c.writeUp(vec);
    assert.ok(trigCalls > 0, 'computes trig on first call after roll change');
    for (const [actual, want] of [[vec.x, expected[0]], [vec.y, expected[1]], [vec.z, expected[2]]]) {
      assert.ok(Math.abs(actual - want) < 1e-12);
    }

    trigCalls = 0;
    c.writeUp(vec);
    assert.equal(trigCalls, 0, 'stationary rolled camera reuses cached up without trig');
  } finally {
    Math.sin = origSin;
    Math.cos = origCos;
  }

  const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.doesNotMatch(viewSource, /s\.camera\.up\.set\(\.\.\.this\.orbit\.up\(\)\)/, 'view.js no longer spreads orbit.up()');
  assert.match(viewSource, /this\.orbit\.writeUp\(s\.camera\.up\)/, 'view.js writes camera.up in place');
});
