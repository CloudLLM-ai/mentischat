// Run with node --test tests/world_replay.mjs. The World's replay play button: where it starts,
// how long it stays on each message (long enough to read it), where it goes next, and its speeds.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  replayPause, replayStart, replayNext, replayPlace, nextReplaySpeed,
  REPLAY_MIN_MS, REPLAY_MAX_MS, REPLAY_SPEEDS, READ_MS_PER_CHAR,
} from '../src/dashboard_static/world/bubbles.js';

test('a short message stays the minimum, a longer one long enough to read, a huge one the maximum', () => {
  assert.equal(replayPause('ok'), REPLAY_MIN_MS);
  const body = 'x'.repeat(120);
  const pause = replayPause(body);
  assert.ok(pause > REPLAY_MIN_MS && pause < REPLAY_MAX_MS, `120 characters: ${pause} ms`);
  assert.ok(pause >= 120 * READ_MS_PER_CHAR, 'at least the reading time of every character');
  assert.equal(replayPause('y'.repeat(5000)), REPLAY_MAX_MS);
});

test('a message with no text (a sealed room) gets the minimum', () => {
  assert.equal(replayPause(null), REPLAY_MIN_MS);
  assert.equal(replayPause(undefined), REPLAY_MIN_MS);
  assert.equal(replayPause(''), REPLAY_MIN_MS);
});

test('characters are counted, not UTF-16 units', () => {
  assert.equal(replayPause('🙂'.repeat(60)), replayPause('a'.repeat(60)));
});

test('a faster speed divides the pause; a bad speed is treated as 1×', () => {
  const body = 'z'.repeat(80);
  assert.equal(replayPause(body, 2), replayPause(body) / 2);
  assert.equal(replayPause(body, 4), replayPause(body) / 4);
  assert.equal(replayPause(body, 0), replayPause(body));
  assert.equal(replayPause(body, -3), replayPause(body));
});

test('Play starts from the message shown, or from the first when live or at the end', () => {
  assert.equal(replayStart(null, 10), 0, 'live: from the first');
  assert.equal(replayStart(4, 10), 4, 'mid-way: from where the slider is');
  assert.equal(replayStart(9, 10), 0, 'at the last: from the first again');
  assert.equal(replayStart(0, 1), 0);
  assert.equal(replayStart(null, 0), null, 'nothing to play');
});

test('the replay steps one message at a time and ends after the last', () => {
  assert.equal(replayNext(0, 3), 1);
  assert.equal(replayNext(1, 3), 2);
  assert.equal(replayNext(2, 3), null);
});

test('the speed button cycles 1×, 2×, 4× and wraps', () => {
  assert.deepEqual(REPLAY_SPEEDS, [1, 2, 4]);
  assert.equal(nextReplaySpeed(1), 2);
  assert.equal(nextReplaySpeed(2), 4);
  assert.equal(nextReplaySpeed(4), 1);
  assert.equal(nextReplaySpeed(3), 1, 'an unknown speed goes back to the first');
});

test('the conversation has a play button and a speed button beside the slider, and P in the help', () => {
  const hud = readFileSync(new URL('../src/dashboard_static/world/hud.js', import.meta.url), 'utf8');
  assert.match(hud, /scrubPlay = button\('▶'/);
  assert.match(hud, /handlers\.play\(\)/);
  assert.match(hud, /scrubSpeed = button\('1×'/);
  assert.match(hud, /\['P', 'play or pause the replay/);
  const view = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.match(view, /play: \(\) => this\.togglePlay\(\)/);
  assert.match(view, /case 'p':/);
});

test('the replay follows its message when a full log drops its oldest', () => {
  const [a, b, c, d] = [{}, {}, {}, {}];
  assert.equal(replayPlace([a, b, c], b), 1);
  assert.equal(replayPlace([b, c, d], b), 0);
  assert.equal(replayPlace([c, d], b), 0, 'dropped: the oldest still held');
});
