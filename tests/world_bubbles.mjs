// Run with node --test tests/world_bubbles.mjs. The World view's speech bubbles: typed out,
// held, faded, stacked per speaker, capped per room, never text for a secure room.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  BubbleQueue, clip, wrapLines, bubbleLayout, maxBubbleLines, typeRate,
  BUBBLE_CAP, BUBBLE_CHARS, HOLD_MS, FADE_MS, MAX_LINES, LINE_PX, TYPE_MAX_MS, PER_SPEAKER, armUp,
} from '../src/dashboard_static/world/bubbles.js';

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

test('clip still flattens and cuts a one-line preview, and an unverified signature shows a red question mark', () => {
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

// The kind of message the maintainer could not read on the server: cut to two lines and an ellipsis.
const LONG = 'No reply needed. Claude-Mentischat-Lead here on server.example.com, with the 0.6.1 release candidate: ' +
  'the World view, the PIN limits, the settings file and the remote prompt are all in. ' +
  'Please check your part on https://example.invalid/dashboard#world and say if anything looks off.';

test('a bubble keeps the whole message: nothing is cut or ellipsized', () => {
  const q = new BubbleQueue();
  const b = q.push({ from: 'Claude-Mentischat-Lead', body: LONG }, 0);
  assert.equal(b.text, LONG);
  assert.ok(!b.text.endsWith('…'));
  const [f] = q.frame(TYPE_MAX_MS + 1);
  assert.equal(f.shown, LONG, 'typed out in full');
  // Line breaks the sender wrote are kept, runs of blanks are not.
  assert.equal(q.push({ from: 'Vega', body: 'one\n\n\ntwo   three' }, 0).text, 'one\n\ntwo three');
});

test('wrapLines breaks on words, never exceeds the width, and splits a word longer than a line', () => {
  const lines = wrapLines(LONG, 30);
  assert.ok(lines.length > 3);
  for (const l of lines) assert.ok(Array.from(l).length <= 30, l);
  assert.equal(lines.join('').replace(/\s+/g, ''), LONG.replace(/\s+/g, ''), 'no character lost (a long URL is split)');
  assert.deepEqual(wrapLines('abcdefghij', 4), ['abcd', 'efgh', 'ij']);
  assert.deepEqual(wrapLines('one\ntwo', 40), ['one', 'two'], 'a line break starts a line');
  assert.deepEqual(wrapLines('', 10), ['']);
});

test('the visible part is a whole number of lines, at most 8 or 40% of the view, and scrolls beyond', () => {
  assert.equal(MAX_LINES, 8);
  assert.equal(maxBubbleLines(2000), MAX_LINES, 'a tall view: 8 lines');
  assert.equal(maxBubbleLines(300), Math.floor((300 * 0.4) / LINE_PX), 'a short view: 40% of it');
  assert.ok(maxBubbleLines(40) >= 2, 'never fewer than two lines');
  const short = bubbleLayout('hello there', { perLine: 30, viewHeight: 800 });
  assert.equal(short.rows, 1);
  assert.equal(short.scrolls, false);
  const long = bubbleLayout(LONG, { perLine: 30, viewHeight: 800 });
  assert.equal(long.lines.length, wrapLines(LONG, 30).length);
  assert.equal(long.rows, Math.min(long.lines.length, MAX_LINES));
  for (const [text, viewHeight, perLine] of [[LONG, 800, 30], [LONG, 330, 22], [LONG.repeat(3), 1200, 34], ['x', 500, 10]]) {
    const l = bubbleLayout(text, { perLine, viewHeight });
    assert.equal(l.textHeight % LINE_PX, 0, 'no half-cut line');
    assert.equal(l.textHeight, l.rows * LINE_PX);
    assert.equal(l.scrolls, l.lines.length > l.rows);
    assert.ok(l.rows <= maxBubbleLines(viewHeight));
  }
  // 390 px wide phone: the same rules.
  const phone = bubbleLayout(LONG, { perLine: 22, viewHeight: 640 });
  assert.ok(phone.scrolls && phone.rows === maxBubbleLines(640));
});

test('typing shows the whole text and never takes more than about two seconds', () => {
  assert.ok(TYPE_MAX_MS <= 2000);
  const q = new BubbleQueue();
  const long = 'x'.repeat(2000);
  const b = q.push({ from: 'Vega', body: long }, 0);
  assert.ok(typeRate(2000) >= 2000 / (TYPE_MAX_MS / 1000));
  let [f] = q.frame(TYPE_MAX_MS + 1);
  assert.equal(f.shown, long);
  assert.equal(f.typing, false);
  [f] = q.frame(TYPE_MAX_MS / 2);
  assert.ok(f.shown.length > 0 && f.shown.length < long.length);
  // A short message keeps the old, readable pace.
  q.clear();
  q.push({ from: 'Vega', body: 'hello there' }, 0);
  [f] = q.frame(100);
  assert.ok(f.typing);
  // A long message stays up long enough to read; a bubble under the pointer does not fade.
  assert.ok(q.life(b) > q.life({ text: 'hi' }));
  q.clear();
  const kept = q.push({ from: 'Vega', body: LONG }, 0);
  const end = q.life(kept);
  q.keep(kept.serial, end - 10);
  assert.equal(q.frame(end + 10).length, 1, 'kept while hovered');
  assert.equal(q.frame(end + 10)[0].alpha, 1);
});

test('at most PER_SPEAKER bubbles per speaker and BUBBLE_CAP in all are open, the newest win', () => {
  const q = new BubbleQueue();
  for (let i = 0; i < PER_SPEAKER + 3; i++) q.push({ from: 'Vega', body: `m${i}` }, i);
  const f = q.frame(10);
  assert.equal(f.length, PER_SPEAKER);
  assert.equal(f.at(-1).text, `m${PER_SPEAKER + 2}`);
  assert.ok(BUBBLE_CAP <= 6, 'long bubbles: few at once rather than short ones');
});

test('a bubble opened with the stream preview gets the whole text when the room page brings it', () => {
  const q = new BubbleQueue();
  const b = q.push({ from: 'Vega', id: 7, body: 'first line' }, 0);
  assert.equal(q.complete({ from: 'vega', id: 7, body: 'first line\nand the rest', verified: true }), true);
  assert.equal(b.text, 'first line\nand the rest');
  assert.equal(q.complete({ from: 'Vega', id: 8, body: 'other' }), false, 'no such bubble');
  q.complete({ from: 'Vega', id: 7, body: 'first line\nand the rest', verified: false });
  assert.equal(b.kind, 'unverified');
  assert.equal(b.text, '?');
});

test('the Operator raises both arms in a hall exactly while their bubble is up', () => {
  const queue = new BubbleQueue();
  assert.equal(armUp('hall', queue, 'Operator', 1000, -1e9), false);
  queue.push({ from: 'Blue', body: 'hello' }, 1000);
  assert.equal(armUp('hall', queue, 'Operator', 1000, -1e9), false, 'another speaker');
  const bubble = queue.push({ from: 'Operator', body: 'hello', operator: true }, 1000);
  assert.equal(armUp('hall', queue, 'operator', 1000, -1e9), true);
  assert.equal(armUp('hall', queue, 'Operator', 999 + queue.life(bubble), -1e9), true);
  assert.equal(armUp('hall', queue, 'Operator', 1000 + queue.life(bubble), -1e9), false);
  assert.equal(armUp('hall', new BubbleQueue(), 'Operator', 1000, 1000), false, 'a broadcast alone');
});

test('the Operator raises both arms on the island for HOLD_MS after a broadcast', () => {
  const queue = new BubbleQueue();
  assert.equal(armUp('island', queue, 'Operator', 1000, -1e9), false);
  assert.equal(armUp('island', queue, 'Operator', 5000, 5000), true);
  assert.equal(armUp('island', queue, 'Operator', 4999 + HOLD_MS, 5000), true);
  assert.equal(armUp('island', queue, 'Operator', 5000 + HOLD_MS, 5000), false);
});
