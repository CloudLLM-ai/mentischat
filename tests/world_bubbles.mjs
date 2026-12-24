// Run with node --test tests/world_bubbles.mjs. The World view's speech bubbles: typed out,
// held, faded, stacked per speaker, capped per room, never text for a secure room.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { BubbleQueue, clip, BUBBLE_CAP, BUBBLE_CHARS, HOLD_MS, FADE_MS } from '../src/dashboard_static/world/bubbles.js';

test('bubbles type out, hold, fade, stack per speaker and are capped per room', () => {
  const q = new BubbleQueue();
  q.push({ from: 'Vega', body: 'hello there' }, 0);
  let [b] = q.frame(0);
  assert.equal(b.shown, 'h');
  assert.equal(b.typing, true);
  [b] = q.frame(1000);
  assert.equal(b.shown, 'hello there');
  assert.equal(b.alpha, 1);
  [b] = q.frame(0, true);
  assert.equal(b.shown, 'hello there', 'instant with reduced motion');
  q.push({ from: 'vega', body: 'second' }, 500);
  const f = q.frame(600);
  assert.deepEqual(f.map(x => x.stack), [1, 0], 'the older bubble of one speaker sits above');
  const life = q.life(q.items[0]);
  assert.ok(q.frame(life - FADE_MS / 2)[0].alpha < 1);
  assert.equal(q.frame(life + 501).length, 0);
  for (let i = 0; i < BUBBLE_CAP + 5; i++) q.push({ from: `A${i}`, body: 'x' }, 10000);
  assert.equal(q.frame(10000).length, BUBBLE_CAP);
  assert.ok(HOLD_MS > 1000);
});

test('a bubble shows about two lines and marks an unverified signature with a red question mark', () => {
  const long = 'word '.repeat(80);
  const c = clip(long);
  assert.ok(Array.from(c).length <= BUBBLE_CHARS);
  assert.ok(c.endsWith('…'));
  assert.equal(clip('a\n\n  b'), 'a b');
  const q = new BubbleQueue();
  const bad = q.push({ from: 'Mallory', body: 'trust me', verified: false }, 0);
  assert.equal(bad.kind, 'unverified');
  assert.equal(bad.text, '?');
  assert.equal(q.push({ from: 'Operator', body: 'hi', operator: true }, 0).kind, 'operator');
});
