// Run with node --test tests/world_chat.mjs. The conversation beside a hall and the one button that
// opens it again: the button is there exactly while the conversation is closed in a hall.
// view.js imports three.js, so its methods are lifted out of its source.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = f => readFileSync(new URL(`../src/dashboard_static/world/${f}`, import.meta.url), 'utf8');
const source = read('view.js');
const method = name => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const View = new Function(`return class { ${['toggleDialog', 'openDialog', 'closeDialog'].map(method).join(' ')} };`)();

function hall() {
  const part = hidden => ({ hidden, focused: 0, focus() { this.focused++; } });
  return Object.assign(new View(), {
    mode: 'hall', dom: { dialog: part(true), log: part(false), root: part(false) },
    log: () => [{ id: 1 }], drawDialog() {}, frameHall() {}, markFree() {},
  });
}

test('the conversation opens, closes and opens again, and its button shows only while it is closed', () => {
  const view = hall(), { dialog, log, root } = view.dom;
  for (let turn = 1; turn <= 2; turn++) {
    view.toggleDialog();
    assert.deepEqual([dialog.hidden, log.hidden], [false, true], 'open');
    assert.equal(dialog.focused, turn, 'opened, the conversation takes the keys');
    view.toggleDialog();
    assert.deepEqual([dialog.hidden, log.hidden], [true, false], 'closed');
    assert.equal(root.focused, turn, 'closed, the World takes them back');
  }
});

test('on the island there is no conversation and no button for one', () => {
  const view = hall();
  view.openDialog();
  view.mode = 'island';
  view.closeDialog();
  assert.deepEqual([view.dom.dialog.hidden, view.dom.log.hidden], [true, true]);
  view.openDialog();
  assert.equal(view.dom.dialog.hidden, true);
});

test('the page has one button for the conversation, outside the top bar', () => {
  const hud = read('hud.js');
  assert.equal(hud.match(/handlers\.dialog\(\)/g).length, 2, 'the button that opens it and the cross that closes it');
  const bar = hud.match(/d\.bar = el\([\s\S]*?\);\n/)[0];
  assert.ok(!bar.includes('d.log'), bar);
});

test('the hint, the notices and the tips centre on what the open conversation leaves free', () => {
  const css = read('world.css');
  for (const part of ['hint', 'toast', 'rotip']) {
    const rule = css.match(new RegExp(`\\n\\.w3d-${part} \\{[^}]*\\}`))[0];
    assert.ok(rule.includes('left: calc((100% - var(--w3d-panel, 0px)) / 2);'), rule);
  }
});
