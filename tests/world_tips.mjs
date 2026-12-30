// Run with node --test tests/world_tips.mjs. The World's tips: a few short ones, each true of the
// controls it names, and each taken once per visit, on the island or in a hall.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { ACTIONS } from '../src/dashboard_static/world/agentmenu.js';
import { TIPS, takeTip } from '../src/dashboard_static/world/tips.js';

test('the tips are few, short and different, and each has a place that exists', () => {
  assert.ok(TIPS.length <= 8, `expected at most 8 tips, got ${TIPS.length}`);
  assert.equal(new Set(TIPS.map(tip => tip.text)).size, TIPS.length);
  for (const { text, place } of TIPS) {
    assert.ok(text.length > 0 && text.length < 120, text);
    assert.ok([undefined, 'island', 'hall'].includes(place), text);
  }
});

test('a visit shows each tip once, those for a hall only in one', () => {
  const left = [...TIPS], seen = [];
  for (const place of ['island', 'hall', 'island']) {
    for (let tip; (tip = takeTip(left, place));) {
      assert.ok(!tip.place || tip.place === place, tip.text);
      seen.push(tip);
    }
  }
  assert.equal(left.length, 0);
  assert.deepEqual(new Set(seen), new Set(TIPS));
  assert.equal(seen.length, TIPS.length);
});

test("the tip about an agent's card names the card's own buttons", () => {
  const { chief, lead, promote, follow } = ACTIONS;
  assert.ok(TIPS.some(tip => tip.text.includes(`its card: ${chief.label}, ${lead.label}, ${promote.label}, ${follow.label} and more`)));
});
