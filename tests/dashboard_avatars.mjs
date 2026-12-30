// Run with node --test tests/dashboard_avatars.mjs. The page's avatar code must give exactly the
// vectors src/avatar.rs gives (both read tests/fixtures/avatar_vectors.json).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];
const vectors = JSON.parse(readFileSync(new URL('./fixtures/avatar_vectors.json', import.meta.url), 'utf8'));

function page() {
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {dashboard: {operator: {name: 'Operator'}}, rooms: [], agents: []};
  return { context, state };
}

test('the page derives the same avatar as the Rust implementation for every vector', () => {
  const { context } = page();
  assert.ok(vectors.length >= 8);
  for (const v of vectors) {
    const a = context.avatarFor(v.name, false);
    assert.deepEqual([a.hash, a.colour, a.pattern, a.glyph, a.rgb], [v.hash, v.colour, v.pattern, v.glyph, v.rgb], v.name);
  }
});

test('an svg is built from numbers only, mirrored, and gold for the operator', () => {
  const { context } = page();
  const svg = context.avatarSvg('Vega', false);
  assert.match(svg, /^<svg class="avatar" width="24" height="24" viewBox="0 0 6 6" shape-rendering="crispEdges"/);
  assert.match(svg, /<g fill="#[0-9a-f]{6}">/);
  const cells = new Set([...svg.matchAll(/<rect x="([\d.]+)" y="([\d.]+)"/g)].map(m => `${m[1]},${m[2]}`));
  assert.ok(cells.size > 0);
  for (const cell of cells) {
    const [x, y] = cell.split(',').map(Number);
    assert.ok(cells.has(`${4 - (x - 0.5) + 0.5},${y}`), `${cell} has no mirror`);
  }
  const op = context.avatarSvg('Whoever', true);
  assert.match(op, /fill="#ffd24a"/);
  assert.equal(op, context.avatarSvg('Other', true));
});

test('every message shows its avatar before the escaped name, and the operator is recognised', () => {
  const { context, state } = page();
  const msg = from => ({from, room: 'lobby', text: 'hi', signed: true, verified: true, encrypted: false, createdAt: 0});
  const vega = context.chatMessage(msg('Vega'));
  assert.ok(vega.indexOf('<svg') < vega.indexOf('<strong>Vega</strong>'));
  assert.equal(context.chatMessage(msg('VEGA')).match(/<svg.*?<\/svg>/)[0], vega.match(/<svg.*?<\/svg>/)[0]);
  const hostile = context.chatMessage(msg('<img onerror=x>'));
  assert.doesNotMatch(hostile, /<img/);
  assert.match(hostile, /&lt;img/);
  const op = context.chatMessage(msg('operator'));
  assert.match(op, /fill="#ffd24a"/);
  state.overview.rooms = [{room: 'lobby', members: [{agent: 'Boss', role: 'operator'}], invited: [], banned: []}];
  state.room = 'lobby';
  assert.match(context.chatMessage(msg('Boss')), /fill="#ffd24a"/);
  assert.doesNotMatch(context.chatMessage(msg('Vega')), /fill="#ffd24a"/);
});

test('an avatar carries the mark of its model\'s maker, from the agent\'s overview record', async () => {
  const { context, state } = page();
  const providers = await import('../src/dashboard_static/world/providers.js');
  // Before world/providers.js arrives, no avatar has a mark.
  state.overview.agents = [{name: 'claude-Vega', provider: 'anthropic', harnessName: 'claude_code', modelName: 'claude-opus'},
    {name: 'gpt-Orion', provider: null, harnessName: 'codex', modelName: 'gpt-5.5'}, {name: 'Plain', provider: 'acme'}];
  assert.doesNotMatch(context.avatarSvg('claude-Vega', false), /class="mark"/);
  context.__providers = providers;
  vm.runInContext('PROVIDERS = __providers', context);
  const vega = context.avatarSvg('claude-Vega', false);
  assert.ok(vega.includes(providers.markSvg('anthropic')), 'the Claude mark');
  assert.ok(vega.indexOf('class="mark"') > vega.indexOf('<g fill='), 'drawn over the pattern');
  assert.ok(vega.endsWith('</g></svg>'));
  // Any case of the name; the harness or the model when the provider says nothing.
  assert.ok(context.avatarSvg('CLAUDE-VEGA', false).includes(providers.markSvg('anthropic')));
  assert.ok(context.avatarSvg('gpt-Orion', false).includes(providers.markSvg('openai')));
  // An unknown maker, a name with no record, and the operator: no mark.
  for (const [name, op] of [['Plain', false], ['Stranger', false], ['claude-Vega', true]]) {
    assert.doesNotMatch(context.avatarSvg(name, op), /class="mark"/, name);
  }
  // Wherever the page draws the avatar: a chat message, and a party card.
  const msg = {from: 'claude-Vega', room: 'lobby', text: 'hi', signed: true, verified: true, encrypted: false, createdAt: 0};
  assert.match(context.chatMessage(msg), /class="mark"/);
  assert.match(context.portrait('gpt-Orion'), /class="mark"/);
});
