// Run with node --test tests/world_access.mjs. The pages and the World by keyboard and screen
// reader: what is named, what takes the focus, and how small the text may be.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = p => readFileSync(new URL(`../src/dashboard_static/${p}`, import.meta.url), 'utf8');
const [page, hud, view, topics, world, theme] = ['index.html', 'world/hud.js', 'world/view.js', 'world/topics.js', 'world/world.css', 'ui/theme.css'].map(read);
const has = (source, ...parts) => parts.forEach(part => assert.ok(source.includes(part), part));

test('every log and every Stats table is a named region the keyboard reaches', () => {
  for (const id of ['chat-log', 'mail-log']) assert.match(page, new RegExp(`id="${id}"[^>]*tabindex="0" role="region" aria-label="Messages"`));
  for (const name of ['Top rooms', 'Top agents', 'Latency', 'Events']) has(page, `<div class="table-wrap" tabindex="0" role="region" aria-label="${name}">`);
  has(hud, "class: 'w3d-chat-log', tabindex: '0', 'aria-label': 'Messages'");
  has(theme, '.chat .log:focus-visible { outline-offset: -3px; }');
  has(world, '.w3d-chat-log:focus-visible { outline: 2px solid var(--w-brand);');
});

test('the wall\'s bars are named after their topics, and the card\'s menu holds only its items', () => {
  has(topics, "bar.setAttribute('aria-label', r.title);");
  has(view, "menu.lastChild.setAttribute('role', 'menuitem');");
});

test('a button\'s name starts with what it shows', () => {
  has(hud, "'aria-label': 'Manage: room controls (G)'", "'aria-label': '1× replay speed'", "'aria-label': 'Open chat: the conversation (Tab)'",
    "d.topics.append(' ', d.topicsCount);");
  has(view, 'this.dom.scrubSpeed.setAttribute(\'aria-label\', `${this.replaySpeed}× replay speed`);', '`Topics: ${count} active (T)`');
});

test('the pages without a menu keep their display options in a landmark', () => {
  for (const name of ['login.html', 'setup.html']) has(read(name), '<div class="retro-dock" role="region" aria-label="Display options">');
});

test('text that is read is at least 10px in the World, and 11px on a phone', () => {
  has(world, '.w3d-card-facts dt { font-size: 10px;');
  const phone = world.slice(world.lastIndexOf('@media (max-width: 640px)'));
  for (const name of ['chat-state', 'bubble-name', 'tray-when', 'tray-where', 'card-facts dt', 'card-key', 'card-section-title', 'card-item']) has(phone, `-${name}`);
  assert.match(phone, /\{ font-size: 11px; \}/);
  const small = [...world.matchAll(/([^{}\n]+)\{[^}]*font-size: ([0-9.]+)px/g)].filter(([, sel, px]) => Number(px) < 10 && !sel.includes('.w3d-board'));
  assert.deepEqual(small.map(([, sel, px]) => `${sel.trim()} ${px}`), []);
});
