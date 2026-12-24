// Run with node --test tests/dashboard_agents.mjs. The Agents page's sort,
// filter and confirmation texts, and the side menu's links to it.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const A = require('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');

const live = { listening: true, takeovers: 0 }, away = { listening: false, takeovers: 0 };
const agents = [
  { name: 'Vega', provider: 'openai', harnessName: 'codex', modelName: 'gpt', queued: 2, rooms: 1, seenSecsAgo: 30, fingerprint: 'aa bb', presence: live,
    description: 'reviews', directory: { display: 'GPT-Vega', project: 'Dbtc', role: 'editor' } },
  { name: 'Orion', provider: 'anthropic', harnessName: 'claude', modelName: 'opus', queued: 9, rooms: 4, seenSecsAgo: 5, fingerprint: 'cc dd', presence: away },
  { name: 'Rigel', queued: 0, rooms: 0, seenSecsAgo: 900, presence: away },
];
const names = list => list.map(a => a.name);

test('sorts by name, case-insensitively and by the directory display name', () => {
  assert.deepEqual(names(A.sortAgents(agents, 'name', 'asc')), ['Orion', 'Rigel', 'Vega'].sort((a, b) => {
    const d = n => (n === 'Vega' ? 'gpt-vega' : n.toLowerCase());
    return d(a) < d(b) ? -1 : 1;
  }));
  assert.deepEqual(names(A.sortAgents(agents, 'name', 'desc')).reverse(), names(A.sortAgents(agents, 'name', 'asc')));
});

test('numeric columns sort as numbers and missing values sort last either way', () => {
  assert.deepEqual(names(A.sortAgents(agents, 'unread', 'desc')), ['Orion', 'Vega', 'Rigel']);
  assert.deepEqual(names(A.sortAgents(agents, 'seen', 'asc')), ['Orion', 'Vega', 'Rigel']);
  assert.equal(A.sortAgents(agents, 'provider', 'asc').at(-1).name, 'Rigel');
  assert.equal(A.sortAgents(agents, 'provider', 'desc').at(-1).name, 'Rigel');
  assert.deepEqual(names(A.sortAgents(agents, 'listening', 'asc'))[0], 'Vega');
});

test('sorting copies its input and an unknown column falls back to the name', () => {
  const before = names(agents);
  A.sortAgents(agents, 'rooms', 'desc');
  assert.deepEqual(names(agents), before);
  assert.deepEqual(names(A.sortAgents(agents, 'nope', 'asc')), names(A.sortAgents(agents, 'name', 'asc')));
});

test('a header click flips its own column and starts a new one in a sensible direction', () => {
  assert.deepEqual(A.nextSort({ key: 'name', dir: 'asc' }, 'name'), { key: 'name', dir: 'desc' });
  assert.deepEqual(A.nextSort({ key: 'name', dir: 'desc' }, 'name'), { key: 'name', dir: 'asc' });
  assert.deepEqual(A.nextSort({ key: 'name', dir: 'asc' }, 'provider'), { key: 'provider', dir: 'asc' });
  assert.deepEqual(A.nextSort({ key: 'name', dir: 'asc' }, 'unread'), { key: 'unread', dir: 'desc' });
});

test('the filter needs every word and looks at names, directory, models and presence', () => {
  assert.deepEqual(names(A.filterAgents(agents, '')), names(agents));
  assert.deepEqual(names(A.filterAgents(agents, 'dbtc editor')), ['Vega']);
  assert.deepEqual(names(A.filterAgents(agents, 'OPUS')), ['Orion']);
  assert.deepEqual(names(A.filterAgents(agents, 'away')), ['Orion', 'Rigel']);
  assert.deepEqual(names(A.filterAgents(agents, 'nokey')), ['Rigel']);
  assert.deepEqual(A.filterAgents(agents, 'dbtc opus'), []);
});

test('each destructive confirmation names the agent and what cannot be undone', () => {
  const orion = agents[1];
  const dereg = A.confirmCopy('deregister', orion);
  assert.match(dereg.title, /Orion/);
  assert.match(dereg.paragraphs.join(' '), /9 waiting messages are discarded/);
  assert.match(dereg.paragraphs.join(' '), /cannot be undone/);
  assert.match(dereg.paragraphs.join(' '), /reclaim/);
  const del = A.confirmCopy('delete', { name: 'Solo', queued: 1 });
  assert.match(del.paragraphs.join(' '), /its 1 waiting message is discarded/);
  assert.match(del.paragraphs.join(' '), /anyone may take the name Solo/);
  assert.match(A.confirmCopy('kick-all', orion).paragraphs[0], /4 rooms/);
  assert.equal(A.confirmCopy('disconnect', orion), null);
});

test('the side totals link to their pages and keep their live ids', () => {
  const links = [...html.matchAll(/<a class="hud-link" href="([^"]+)"[^>]*>([^<]+)<\/a><\/dt><dd id="([^"]+)"/g)]
    .map(m => [m[2], m[1], m[3]]);
  assert.deepEqual(links, [
    ['Agents', '#agents', 'hud-agents'],
    ['Rooms', '#rooms', 'hud-rooms'],
    ['Unread', '#agents/unread', 'hud-unread'],
  ]);
  assert.match(html, /<dt>Time<\/dt><dd id="hud-time">/, 'the time stays plain text');
  assert.match(html, /<a class="link" href="#agents" data-view="agents"/);
  assert.match(html, /const VIEWS = \['overview', 'agents',/);
  assert.match(html, /<a class="stat stat-link" href="#agents"/);
});

test('the side menu lists Overview, World, then the rest', () => {
  const order = [...html.matchAll(/<a class="link" href="#[a-z]+" data-view="([a-z]+)"/g)].map(m => m[1]);
  assert.deepEqual(order, ['overview', 'world', 'agents', 'rooms', 'mail', 'activity', 'logs', 'stats', 'settings']);
});

test('the confirm window keeps Tab inside its two buttons and the table has a card layout', () => {
  assert.match(html, /ev\.key === 'Tab' && !\$\('agent-modal'\)\.hidden/);
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /@media \(max-width: 600px\) \{\s*\.agents-sort/);
  assert.match(css, /\.agents-table thead \{ display: none; \}/);
  assert.match(html, /<td class="actions"><div class="row-actions">/);
});
