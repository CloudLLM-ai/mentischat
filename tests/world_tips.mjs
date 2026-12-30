// Run with node --test tests/world_tips.mjs. The World's rotating tips: each one is short and
// true of one place or both, and nextTip walks every tip of a place, then starts again.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { ACTIONS } from '../src/dashboard_static/world/agentmenu.js';
import { TIPS, nextTip } from '../src/dashboard_static/world/tips.js';

const PLACES = ['island', 'hall'];

test('every tip is one short sentence for the island, a hall, or both, and none repeats', () => {
  assert.ok(TIPS.length >= 15 && TIPS.length <= 25, `expected 15 to 25 tips, got ${TIPS.length}`);
  const seen = new Set();
  for (const tip of TIPS) {
    assert.equal(typeof tip.text, 'string');
    assert.ok(tip.text.length > 0 && tip.text.length < 120, JSON.stringify(tip.text));
    assert.equal(tip.text, tip.text.trim());
    assert.ok(!seen.has(tip.text), tip.text);
    seen.add(tip.text);
    assert.ok(Array.isArray(tip.modes) && tip.modes.length > 0 && tip.modes.length <= PLACES.length);
    assert.ok(tip.modes.every(mode => PLACES.includes(mode)), tip.text);
    assert.equal(new Set(tip.modes).size, tip.modes.length);
  }
});

test('nextTip cycles through every tip of a place, in order, and then the first again', () => {
  for (const mode of PLACES) {
    const want = TIPS.map((tip, index) => ({ tip, index })).filter(item => item.tip.modes.includes(mode));
    assert.ok(want.length >= 1, mode);
    const seen = [];
    let index = -1;
    for (let n = 0; n < want.length + 1; n++) {
      const next = nextTip(index, mode);
      assert.ok(next, mode);
      assert.equal(next.tip, TIPS[next.index]);
      assert.ok(next.tip.modes.includes(mode));
      assert.ok(!next.tip.modes.some(place => !PLACES.includes(place)));
      seen.push(next.index);
      index = next.index;
    }
    const cycle = seen.slice(0, want.length);
    assert.deepEqual(cycle, want.map(item => item.index));
    assert.equal(new Set(cycle).size, want.length, 'a place has no duplicate tip');
    assert.equal(seen[want.length], cycle[0], 'the tip after the last is the first');
  }
});

test('nextTip refuses a place it does not know', () => {
  assert.equal(nextTip(-1, 'room'), null);
  assert.equal(nextTip(0, ''), null);
  assert.equal(nextTip(0, null), null);
});

test('the tips name the controls a newcomer has to find', () => {
  const all = TIPS.map(tip => tip.text).join('\n');
  for (const phrase of [
    'posts only to the room you are in',
    '/broadcast TEXT',
    'Writing #room',
    '♪',
    'M key',
    'Replies',
    `its card: ${ACTIONS.promote.label}, ${ACTIONS.lead.label}, ${ACTIONS.follow.label} and more`,
    'Follow an agent',
    'Day & Night',
    'Press ?',
    'town crier',
  ]) assert.ok(all.includes(phrase), phrase);
});
