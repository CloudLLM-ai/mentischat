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

test('the clock hangs on the left wall, clear of all on it, and on the scoreboard in the stadium', async () => {
  const { hallFor, hallSize, BIG_SCREEN, INTERIORS } = await import('../src/dashboard_static/world/halls.js');
  const { TILE } = await import('../src/dashboard_static/world/geo.js');
  const CASING = [0x20 / 255, 0x23 / 255, 0x38 / 255];
  const cased = ({ geo }) => {
    for (let i = 0; i < geo.color.length; i += 3) if (CASING.every((v, k) => Math.abs(geo.color[i + k] - v) < 1e-6)) return true;
    return false;
  };
  const rooms = [...Object.keys(INTERIORS).map(type => [type, {}, 1]), ['stadium', { system: 'leaders-league', private: true }, 0]];
  for (const [type, room, on] of rooms) {
    for (const count of [0, 12, 40]) {
      const hall = hallFor(type, Array(count).fill(0x204060), room), half = hallSize(count, room).half * TILE;
      const { wall, at: [x, y, z], turn } = hall.clock;
      assert.equal(wall, on, type);
      assert.equal(turn, (on * Math.PI) / 2);
      const [out, along] = on ? [x + half, z] : [z + half, x];
      assert.ok(out > 0 && out < 5 && Math.abs(along) < 1e-6, `${type}: in the middle, just off the wall`);
      assert.ok(y - CLOCK_HEIGHT / 2 > BIG_SCREEN.top);
      assert.deepEqual(hall.walls.map(cased), [0, 1, 2, 3].map(w => w === on), `${type}: one casing, behind the face`);
      if (!on) continue;
      const { position, color } = hall.walls[on].geo;
      for (let i = 0; i < position.length; i += 3) {
        const [px, py, pz] = position.slice(i, i + 3);
        if (Math.abs(pz) > CLOCK_WIDTH / 2 + 1 || px + half < 0.5 || Math.abs(color[i] - CASING[0]) < 1e-6) continue;
        assert.ok(py < BIG_SCREEN.top, `${type}: something at height ${py} where the clock hangs`);
      }
    }
  }
});
