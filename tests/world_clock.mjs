import assert from 'node:assert/strict';
import { test } from 'node:test';
import { clockText, segments, clockPainter, wallClock, CLOCK_HEIGHT, CLOCK_WIDTH } from '../src/dashboard_static/world/clock.js';

const local = (hour, minute, second = 0) => new Date(2026, 0, 1, hour, minute, second);

test('the hall shows local time in four 24-hour digits', () => {
  for (const [hour, minute, text] of [[0, 0, '00:00'], [9, 5, '09:05'], [12, 0, '12:00'], [23, 59, '23:59']]) {
    assert.equal(clockText(local(hour, minute)), text);
  }
});

test('the colon changes each second and stays lit with reduced motion', () => {
  for (let second = 0; second < 4; second++) {
    const now = local(9, 5, second);
    assert.equal(clockText(now), second % 2 ? '09 05' : '09:05');
    assert.equal(clockText(now, true), '09:05');
  }
});

test('each digit lights the right bars, a through g from the low bit', () => {
  assert.deepEqual(Array.from('0123456789', digit =>
    [...segments(digit)].reduce((mask, bar) => mask | (1 << 'abcdefg'.indexOf(bar)), 0)),
  [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f]);
});

test('only a changed display repaints and uploads the canvas', () => {
  let clears = 0, uploads = 0, red = 0;
  const ctx = { fillRect() { if (this.fillStyle === '#000') clears++; else red++; } };
  const paint = clockPainter(ctx, { set needsUpdate(value) { if (value) uploads++; } });
  paint(local(9, 5));
  assert.equal(red, 6 + 6 + 2 + 6 + 5);
  paint(local(9, 5));
  paint(local(9, 5, 2));
  assert.equal(uploads, 1);
  paint(local(9, 5, 3));
  assert.equal(uploads, 2);
  paint(local(9, 5, 3), true);
  paint(local(9, 5, 5), true);
  assert.equal(uploads, 3);
  paint(local(9, 6), true);
  assert.equal(uploads, 4);
  assert.equal(clears, uploads);
});

test('rebuilt halls share one face and release its GPU resources on teardown', t => {
  const disposed = [];
  class Resource {
    dispose() { disposed.push(this); }
  }
  class Mesh {
    constructor(geometry, material) {
      this.geometry = geometry;
      this.material = material;
      this.position = { set: (...xyz) => { this.xyz = xyz; } };
      this.rotation = { y: 0 };
    }
    removeFromParent() { this.detached = true; }
  }
  const THREE = { CanvasTexture: Resource, ShaderMaterial: Resource, PlaneGeometry: Resource, Mesh };
  const previous = globalThis.document;
  t.after(() => {
    if (previous === undefined) delete globalThis.document;
    else globalThis.document = previous;
  });
  globalThis.document = { createElement: () => ({ getContext: () => ({ fillRect() {} }) }) };
  const clock = wallClock(THREE), mounts = [];
  clock.mount({ add: mesh => mounts.push(mesh) }, [-100, 72, 0], Math.PI / 2);
  clock.frame(false);
  clock.mount({ add: mesh => mounts.push(mesh) }, [0, 72, -200], 0);
  const [face, next] = mounts;
  assert.equal(next, face);
  assert.deepEqual(next.xyz, [0, 72, -200]);
  assert.equal(next.rotation.y, 0, 'turned back for a wall that needs no turn');
  clock.dispose();
  assert.equal(next.detached, true);
  assert.equal(new Set(disposed).size, 3);
  assert.ok(disposed.includes(face.geometry) && disposed.includes(face.material));
});

const CASING = [0x20 / 255, 0x23 / 255, 0x38 / 255];
const isCasing = (geo, v) => CASING.every((c, k) => Math.abs(geo.color[3 * v + k] - c) < 1e-6);
const cased = ({ geo }) => Array.from({ length: geo.vertices }, (_, v) => v).some(v => isCasing(geo, v));
/** The triangles of a wall as `{ casing, along, up, out }`, each a `[least, most]` in art units. */
const triangles = (geo, on, half) => Array.from({ length: geo.index.length / 3 }, (_, n) => {
  const corners = geo.index.slice(3 * n, 3 * n + 3);
  const span = pick => {
    const at = corners.map(v => pick(geo.position.slice(3 * v, 3 * v + 3)));
    return [Math.min(...at), Math.max(...at)];
  };
  return {
    casing: isCasing(geo, corners[0]),
    along: span(([x, , z]) => (on ? -z : x)),
    up: span(([, y]) => y),
    out: span(([x, , z]) => (on ? x : z) + half),
  };
});

test('the clock hangs inside the left wall, level with its windows and clear of all on it', async () => {
  const { hallFor, hallSize, INTERIORS } = await import('../src/dashboard_static/world/halls.js');
  const { TILE } = await import('../src/dashboard_static/world/geo.js');
  for (const type of Object.keys(INTERIORS)) {
    for (const room of [{}, { paused: true }]) {
      for (const count of [0, 12, 40]) {
        const hall = hallFor(type, Array(count).fill(0x204060), room), half = hallSize(count, room).half * TILE;
        const { wall, at: [x, y, z], turn } = hall.clock;
        assert.equal(wall, 1, type);
        assert.equal(turn, Math.PI / 2);
        assert.ok(x + half > 0 && x + half < 5 && Math.abs(z) < 1e-6, `${type}: in the middle, just off the wall`);
        const foot = y - CLOCK_HEIGHT / 2 - 1, head = y + CLOCK_HEIGHT / 2 + 1, side = CLOCK_WIDTH / 2 + 1;
        assert.ok(foot >= 26 && head <= 54, `${type}: level with the windows, below the wall's top`);
        assert.deepEqual(hall.walls.map(cased), [false, true, false, false], `${type}: one casing, behind the face`);
        const inTheWay = triangles(hall.walls[1].geo, 1, half).filter(t => !t.casing && t.out[1] > 0.5 &&
          t.along[0] <= side && t.along[1] >= -side && t.up[0] <= head && t.up[1] >= foot);
        assert.deepEqual(inTheWay, [], `${type}, ${count} agents`);
        // The middle piece of the left wall also stands on the back wall, so no kind of furniture goes.
        const far = half - 104;
        assert.ok(triangles(hall.walls[0].geo, 0, half).some(t => t.out[1] > 1 && t.up[1] > 4 && t.up[1] < 65 &&
          Math.abs((t.along[0] + t.along[1]) / 2 - (-72 - far)) <= 20), `${type}: its piece stands on the back wall`);
      }
    }
  }
});

test('the stadium keeps its clock on the scoreboard, above the screen', async () => {
  const { hallFor, BIG_SCREEN } = await import('../src/dashboard_static/world/halls.js');
  const hall = hallFor('stadium', [], { system: 'leaders-league', private: true });
  assert.equal(hall.clock.wall, 0);
  assert.equal(hall.clock.turn, 0);
  assert.ok(hall.clock.at[1] - CLOCK_HEIGHT / 2 > BIG_SCREEN.top);
  assert.deepEqual(hall.walls.map(cased), [true, false, false, false]);
});
