// The room panel's message box: it keeps the floating box's look but none of its offsets, so Send
// stays inside the panel and its label stays under the replay slider.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');

test('the message box in the panel drops the offsets of the floating one', () => {
  const inPanel = [...css.matchAll(/^\.w3d-chat-foot \.w3d-say \{([^}]*)\}/gm)];
  assert.equal(inPanel.length, 1);
  assert.match(inPanel[0][1], /position: relative; inset: auto;/);
  // No later rule may offset it again with a selector as strong.
  assert.doesNotMatch(css.slice(inPanel[0].index + inPanel[0][0].length), /\.w3d-chat-foot [^{]*\.w3d-say [^{]*\{[^}]*(left|right|bottom|inset):/);
});
