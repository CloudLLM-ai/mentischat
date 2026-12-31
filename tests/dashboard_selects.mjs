// The app's lists (`<select>`): where the browser can style the open part, it is one of the app's
// windows, and it then holds the focus on an OPTION, which keys and redraws must count as the list.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = p => readFileSync(new URL(`../src/dashboard_static/${p}`, import.meta.url), 'utf8');
const theme = read('ui/theme.css'), index = read('index.html'), view = read('world/view.js');
const styled = theme.match(/@supports \(appearance: base-select\) \{([\s\S]*?)\n\}\n/)?.[1] ?? '';

class Input {}
class TextArea {}
class Select {}
const option = { tagName: 'OPTION' };

test('an open list is one of the app\'s windows, and the closed control stays on one line', () => {
  assert.match(styled, /select, select::picker\(select\) \{ appearance: base-select; \}/);
  assert.match(styled, /select \{[^}]*white-space: nowrap/);
  assert.match(styled, /select::picker\(select\) \{[^}]*overflow: auto;[^}]*background: var\(--window\)/);
  assert.match(styled, /option::checkmark \{[^}]*background: var\(--amber\)/);
  assert.match(styled, /option:hover, select option:focus-visible \{[^}]*outline: 1px solid var\(--amber\)/);
  assert.match(styled, /\(pointer: coarse\), \(max-width: 720px\) \{ select option \{ min-height: 44px; \} \}/);
});

test('a closed list is as wide as its longest option, not as wide as its choice', () => {
  assert.match(styled, /select \{ flex-direction: column;[^}]*align-items: stretch; gap: 0;/);
  assert.match(styled, /select:not\(:open\)::picker\(select\) \{\s*display: block; position: static; visibility: hidden; height: 0;/);
  assert.match(styled, /select:not\(:open\) option \{ min-height: 0; padding: 0; white-space: nowrap; \}/);
});

test('the page holds its redraw while a list is open', () => {
  const src = index.match(/\nfunction typing\(\) \{[\s\S]*?\n\}\n/)[0];
  const focused = tagName => {
    const active = { tagName, type: undefined, id: '' };
    return !!new Function('document', 'app', `${src} return typing();`)({ querySelector: () => null, activeElement: active }, { contains: () => true });
  };
  assert.deepEqual(['SELECT', 'OPTION', 'BUTTON'].map(focused), [true, true, false]);
});

test('the keys of an open list are its own: the World and the page leave them be', () => {
  const src = view.match(/\n  key\(e\) \{[\s\S]*?\n  \}\n/)[0];
  const View = new Function('HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', `return class { ${src} };`)(Input, TextArea, Select);
  const world = Object.assign(new View(), { dom: {}, card: null });
  for (const key of ['Escape', 'ArrowDown', 'w', 't']) {
    let taken = false;
    world.key({ key, target: option, preventDefault: () => { taken = true; }, stopPropagation: () => { taken = true; } });
    assert.equal(taken, false, key);
  }
  assert.match(index, /if \(ev\.target\.tagName === 'OPTION'\) return;\n  if \(ev\.key === 'Escape' && state\.openMsg/);
});

test('the list of rooms is filled again only when it changes', () => {
  const src = view.match(/\n  fillRoomList\(\) \{[\s\S]*?\n  \}\n/)[0];
  const View = new Function('el', `return class { ${src} };`)((tag, props) => props);
  let fills = 0;
  const rooms = new Map([['studio', { key: 'studio', name: 'studio' }]]);
  const world = Object.assign(new View(), { world: { rooms }, dom: { rooms: { replaceChildren: () => { fills++; } } } });
  world.fillRoomList();
  world.fillRoomList();
  assert.equal(fills, 1);
  rooms.get('studio').paused = true;
  world.fillRoomList();
  assert.equal(fills, 2);
});
