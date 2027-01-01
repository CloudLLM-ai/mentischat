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
    description: 'reviews', directory: { display: 'GPT-Vega', project: 'Example', role: 'editor' } },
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
  assert.deepEqual(names(A.filterAgents(agents, 'example editor')), ['Vega']);
  assert.deepEqual(names(A.filterAgents(agents, 'OPUS')), ['Orion']);
  assert.deepEqual(names(A.filterAgents(agents, 'away')), ['Orion', 'Rigel']);
  assert.deepEqual(names(A.filterAgents(agents, 'nokey')), ['Rigel']);
  assert.deepEqual(A.filterAgents(agents, 'example opus'), []);
});

test('the role is chief_of_staff, lead or member (with lead boolean fallback): it filters and sorts, and the directory role stays searchable', () => {
  const crew = [
    ...agents,
    { name: 'Heron', role: 'lead', directory: { display: 'Heron', role: 'maintainer' } },
    { name: 'Alpha', role: 'chief_of_staff', directory: { display: 'Alpha', role: 'director' } },
    { name: 'LegacyLead', lead: true },
  ];
  assert.deepEqual(crew.map(A.role), ['member', 'member', 'member', 'lead', 'chief_of_staff', 'lead'], 'no role sent is a member; legacy lead falls back to lead');
  assert.deepEqual(names(A.filterAgents(crew, 'chief')), ['Alpha']);
  assert.deepEqual(names(A.filterAgents(crew, 'chief of staff')), ['Alpha']);
  assert.deepEqual(names(A.filterAgents(crew, 'chief_of_staff')), ['Alpha']);
  assert.deepEqual(names(A.filterAgents(crew, 'lead')), ['Heron', 'LegacyLead']);
  assert.deepEqual(names(A.filterAgents(crew, 'leader')), ['Heron', 'LegacyLead']);
  assert.deepEqual(names(A.filterAgents(crew, 'MEMBER')), names(agents));
  assert.deepEqual(names(A.filterAgents(crew, 'maintainer')), ['Heron']);
  const asc = names(A.sortAgents(crew, 'role', 'asc'));
  assert.equal(asc[0], 'Alpha', 'Chief of Staff sorts first');
  assert.deepEqual(asc.slice(1, 3), ['Heron', 'LegacyLead'], 'Leaders sort before Members');
  assert.equal(names(A.sortAgents(crew, 'role', 'desc')).at(-1), 'Alpha', 'Chief of Staff sorts last descending');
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
  // Unlike Kick all, removing an agent takes it out of encrypted rooms too: it cannot keep a membership.
  for (const c of [dereg, del]) {
    assert.match(c.paragraphs.join(' '), /It also leaves every room it is in, end-to-end encrypted rooms included \(Kick all skips those\)/);
  }
  assert.equal(A.confirmCopy('disconnect', orion), null);
});

// The overview's rooms: Orion sits in four, two of them end-to-end encrypted.
const rooms = [
  { room: 'lobby', encrypted: false, members: [{ agent: 'Orion' }, { agent: 'Vega' }] },
  { room: 'ops', encrypted: false, members: [{ agent: 'orion' }] },
  { room: 'vault', encrypted: true, members: [{ agent: 'Orion' }] },
  { room: 'safe', encrypted: true, members: [{ agent: 'ORION' }] },
  { room: 'garden', encrypted: true, members: [{ agent: 'Vega' }] },
];

test('Kick all promises only the rooms the operator can act in and names the encrypted ones it skips', () => {
  const orion = agents[1];
  const k = A.confirmCopy('kick-all', orion, rooms);
  assert.equal(k.title, 'Kick Orion from every room the operator can act in?');
  const said = k.paragraphs.join(' ');
  assert.match(said, /removed from 2 of its 4 rooms/);
  assert.match(said, /The rooms vault and safe are end-to-end encrypted/);
  assert.doesNotMatch(said, /garden/);
  assert.doesNotMatch(said, /every room it is in|each room is told/);
  assert.equal(k.button, 'Kick from eligible rooms');
  // Without the room list (or with no encrypted room) it still does not promise every room.
  const bare = A.confirmCopy('kick-all', orion);
  assert.match(bare.paragraphs.join(' '), /encrypted rooms are skipped/);
  assert.doesNotMatch(bare.paragraphs.join(' '), /each room is told/);
});

test('after Kick all the toast names the rooms it skipped and why', () => {
  assert.equal(A.kickAllResult({ agent: 'Orion', kicked: ['lobby', 'ops'], skipped: [] }), 'Orion kicked from 2 rooms: lobby, ops');
  assert.equal(A.kickAllResult({ agent: 'Orion', kicked: ['lobby'], skipped: [{ room: 'vault', reason: 'secure_room' }, { room: 'old', reason: 'not_an_admin' }] }),
    'Orion kicked from 1 room: lobby. Skipped vault (end-to-end encrypted), old (the operator is not an admin there)');
  assert.equal(A.kickAllResult({ agent: 'Orion', kicked: [], skipped: [{ room: 'x', reason: 'weird_code' }] }), 'Orion kicked from 0 rooms. Skipped x (weird_code)');
  // The page uses it.
  assert.match(html, /MentisAgents\.kickAllResult\(r\)/);
  assert.match(html, /every room the operator can act in/);
});

test('the side totals link to their pages and keep their live ids', () => {
  const links = [...html.matchAll(/<a class="hud-link" href="([^"]+)"[^>]*>([^<]+)<\/a><\/dt><dd id="([^"]+)"/g)]
    .map(m => [m[2], m[1], m[3]]);
  assert.deepEqual(links, [
    ['Agents', '#agents', 'hud-agents'],
    ['Rooms', '#rooms', 'hud-rooms'],
    ['Unread direct', '#agents/unread', 'hud-unread'],
  ]);
  assert.match(html, /<dt>Time<\/dt><dd id="hud-time">/, 'the time stays plain text');
  assert.match(html, /<a class="link" href="#agents" data-view="agents"/);
  assert.match(html, /const VIEWS = \['overview', 'agents',/);
  assert.match(html, /tile\('Agents', o\.agentsTotal, .*, '#agents'\)/);
});

test('the side menu lists Overview, World, then the rest', () => {
  const order = [...html.matchAll(/<a class="link" href="#[a-z]+" data-view="([a-z]+)"/g)].map(m => m[1]);
  assert.deepEqual(order, ['overview', 'world', 'agents', 'rooms', 'mail', 'activity', 'logs', 'stats', 'backups', 'settings']);
});

test('the confirm window keeps Tab inside its two buttons and the table has a card layout', () => {
  assert.match(html, /ev\.key === 'Tab' && !\$\('agent-modal'\)\.hidden/);
  const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
  assert.match(css, /@media \(max-width: 600px\) \{\s*\.agents-sort/);
  assert.match(css, /\.agents-table thead \{ display: none; \}/);
  assert.match(html, /<td class="actions"><div class="row-actions">/);
});

// The page's toast(), run against a stand-in element and clock: short toasts fade as before,
// a held one stays until it is clicked or Escape is pressed (or the next toast replaces it).
function pageToast() {
  const src = html.match(/\nfunction toast\([\s\S]*?\n}\n/)[0] + html.match(/\nfunction dismissToast\([\s\S]*?\n}\n/)[0];
  const el = { className: '', textContent: '', title: '', style: {} };
  const timers = new Map(); let next = 1;
  const env = {
    $: () => el,
    setTimeout: (f, ms) => { timers.set(next, { f, ms }); return next++; },
    clearTimeout: id => timers.delete(id),
  };
  const make = new Function('$', 'setTimeout', 'clearTimeout', `let toastTimer = null;${src}; return { toast, dismissToast };`);
  return { el, timers, ...make(env.$, env.setTimeout, env.clearTimeout) };
}

test('a short toast fades after 2.5 s (6 s for an error), as before', () => {
  const t = pageToast();
  t.toast('invite copied');
  assert.equal(t.el.className, 'ok');
  assert.deepEqual([...t.timers.values()].map(x => x.ms), [2500]);
  [...t.timers.values()][0].f();
  assert.equal(t.el.className, '');
  t.toast('nope', false);
  assert.deepEqual([...t.timers.values()].map(x => x.ms), [6000]);
});

test('a held toast stays until dismissed, and the next toast replaces it', () => {
  const t = pageToast();
  t.toast('Orion kicked from 1 room: #lobby. Skipped #vault (end-to-end encrypted)', true, true);
  assert.match(t.el.className, /\bok\b/);
  assert.equal(t.timers.size, 0, 'no timer: it stays up');
  assert.match(t.el.title, /Click or press Escape/);
  t.dismissToast();
  assert.equal(t.el.className, '');
  t.toast('held', true, true);
  t.toast('short');
  assert.equal(t.el.className, 'ok');
  assert.equal(t.el.title, '');
  assert.equal(t.timers.size, 1);
});

test('the page dismisses a held toast on click or Escape, and holds Kick all results that skipped rooms', () => {
  assert.match(html, /\$\('toast'\)\.addEventListener\('click', dismissToast\)/);
  assert.match(html, /ev\.key === 'Escape'[^\n]*dismissToast\(\)/);
  assert.match(html, /toast\(agentDone\(r\), true, MentisAgents\.holdsResult\(r\)\)/);
  assert.equal(A.holdsResult({ action: 'kick-all', kicked: ['a'], skipped: [{ room: 'v', reason: 'secure_room' }] }), true);
  assert.equal(A.holdsResult({ action: 'kick-all', kicked: ['a'], skipped: [] }), false);
  assert.equal(A.holdsResult({ action: 'deregister', discarded: 0 }), false);
});

test('a name counts as shared only while its takeover count is seen to rise', () => {
  const at = (takeovers, name = 'Vega') => [{ name, presence: { listening: true, takeovers } }];
  const minute = 60_000;
  let seen = A.noteTakeovers(new Map(), at(3), 0);
  assert.equal(seen.get('Vega').until, 0, 'the first count is where it starts');
  seen = A.noteTakeovers(seen, at(4), minute);
  assert.equal(seen.get('Vega').until, 11 * minute, 'a rise holds for ten minutes');
  seen = A.noteTakeovers(seen, at(4), 5 * minute);
  assert.equal(seen.get('Vega').until, 11 * minute, 'and is not renewed by the same count');
  seen = A.noteTakeovers(seen, at(1), 6 * minute);
  assert.equal(seen.get('Vega').until, 0, 'a fallen count starts over');
  assert.equal(A.noteTakeovers(seen, at(0, 'Orion'), 7 * minute).has('Vega'), false, 'an agent that left is forgotten');
});
