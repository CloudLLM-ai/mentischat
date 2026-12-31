/** Layout rules that keep the dashboard's tables, forms and windows readable. */
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = p => readFileSync(new URL(`../src/dashboard_static/${p}`, import.meta.url), 'utf8');
const theme = read('ui/theme.css');
const world = read('world/world.css');
const has = (css, ...rules) => rules.forEach(rule => assert.ok(css.includes(rule), rule));

test('a long harness or model wraps in the Agents table, and open Details get room', () => {
  assert.doesNotMatch(theme, /\.agents-table td\.runs \{[^}]*nowrap/, 'on a wide page');
  has(theme, '.agents-table td.runs { min-width: 200px; overflow-wrap: anywhere; }',
    '.overview-table tr:has(details.more[open]) td.details { width: 136px; min-width: 136px; }',
    '.overview-table:has(details.more[open]) td.agent-name { min-width: 150px; }');
});

test('forms and lists: labels stay whole, a topic and a room name line up, settings read in a narrow column', () => {
  has(theme,
    '.fields label { display: grid; grid-template-columns: auto 1fr;',
    '.fields label > :is(input, select) { grid-column: 1 / -1; }',
    '#create-room label { flex: 1 1 100%; }',
    '@container (max-width: 400px) { .kv {',
    'input[type="checkbox"]:not(:checked) { appearance: none; background: var(--well);',
    '.people li.topic { align-items: flex-start; }',
    '.topic br { display: none; }',
    '.page-actions:has(> #copy-join-prompt) { display: grid; grid-template-columns: 1fr 1fr;',
    '.rooms-table tr.clickable > td:first-child { padding-left: 0; }');
});

test('the Manage window keeps its header inside the frame, and a name makes way for its two buttons', () => {
  assert.match(world, /\.w3d-room \{[^}]*width: min\(600px, 94vw\)[^}]*border: 2px solid/);
  has(world, '.w3d-room .w3d-room-row:has(> button + button) > span { flex-basis: 100%; }',
    '.w3d-bar > .w3d-place, .w3d-bar > .w3d-counts { margin-left: 4px; }');
});
