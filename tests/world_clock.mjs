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
  clock.mount({ add: mesh => mounts.push(mesh) }, [0, 72, -100]);
  clock.frame(false);
  clock.mount({ add: mesh => mounts.push(mesh) }, [0, 72, -200]);
  const [face, next] = mounts;
  assert.equal(next, face);
  assert.deepEqual(next.xyz, [0, 72, -200]);
  clock.dispose();
  assert.equal(next.detached, true);
  assert.equal(new Set(disposed).size, 3);
  assert.ok(disposed.includes(face.geometry) && disposed.includes(face.material));
});

test('the clock sits above the screen on the back wall even as the hall grows', async () => {
  const { hallFor, hallSize, BIG_SCREEN } = await import('../src/dashboard_static/world/halls.js');
  const { TILE } = await import('../src/dashboard_static/world/geo.js');
  const mark = { runs: [], width: 56, height: 36 };
  for (const [type, room] of [['library', {}], ['stadium', { system: 'leaders-league', private: true }]]) {
    for (const count of [0, 40]) {
      const hall = hallFor(type, Array(count).fill(0x204060), room, mark);
      const [x, y, z] = hall.clock;
      assert.ok(y - CLOCK_HEIGHT / 2 > BIG_SCREEN.top);
      assert.ok(Math.abs(x) + CLOCK_WIDTH / 2 < BIG_SCREEN.right);
      const depth = z + hallSize(count, room).half * TILE;
      assert.ok(depth > 0 && depth < 5);
      const back = hall.walls[0].geo.position;
      assert.ok(back.some((v, i) => i % 3 === 1 && v > y + CLOCK_HEIGHT / 2));
    }
  }
});
