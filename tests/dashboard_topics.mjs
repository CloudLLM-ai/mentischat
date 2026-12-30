// Run with node --test tests/dashboard_topics.mjs. The room page's Topics card: what it lists
// (world/topics.js `topicsHtml`, shared with the World), how the page fetches and redraws it, and
// the operator's Close button. No browser, no daemon.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import * as TOPICS from '../src/dashboard_static/world/topics.js';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const esc = v => String(v ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const topic = (id, extra = {}) => ({ id, title: `Topic ${id}`, progress: null, note: null, owner: 'Vega', createdMs: 1, updatedMs: 2, ...extra });

test('the card lists each topic with its owner, progress and note, and a Close button for each', () => {
  const out = TOPICS.topicsHtml([topic(2, { title: 'Docs', note: 'README first' }), topic(1, { title: 'Ship', progress: 40, owner: 'Rigel' })], esc, true);
  assert.ok(out.indexOf('Ship') < out.indexOf('Docs'), 'in the order they were opened');
  assert.match(out, /<strong>Ship<\/strong> <small class="muted">by Rigel<\/small>/);
  assert.match(out, /aria-valuenow="40"/);
  assert.match(out, /width:40%/);
  assert.match(out, /<small>40%<\/small>/);
  assert.match(out, /No estimate/);
  assert.match(out, /README first/);
  assert.equal(out.match(/data-act="closetopic"/g).length, 2);
  assert.match(out, /data-topic="1"/);
  assert.doesNotMatch(TOPICS.topicsHtml([topic(1)], esc, false), /closetopic/);
  assert.equal(TOPICS.topicsHtml([], esc, true), '<p class="muted">No active topics.</p>');
});

test('what agents wrote is escaped everywhere it is shown', () => {
  const out = TOPICS.topicsHtml([topic(1, { title: '<img src=x onerror=alert(1)>', owner: 'Ev"il', note: '<b>n</b>', progress: 5 })], esc, true);
  assert.doesNotMatch(out, /<img|<b>/);
  assert.match(out, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(out, /Ev&quot;il/);
});

test('the room page loads the shared module, has a Topics card and the operator\'s close action', () => {
  assert.match(html, /import\('\/dashboard\/assets\/world\/topics\.js'\)/);
  assert.match(html, /aria-label="Topics"/);
  assert.match(html, /api\(`\/rooms\/\$\{enc\(room\)\}\/topics`\)/);
  assert.match(html, /post\(`\/rooms\/\$\{enc\(room\)\}\/topics\/\$\{enc\(el\.dataset\.topic\)\}\/close`\)/);
  assert.match(html, /async closetopic\(el\)/);
});

// The page's topic functions, run against stubs.
function page(replies) {
  const start = html.indexOf('const topicCache = new Map();');
  const end = html.indexOf('\n}\n', html.indexOf('async function loadTopics')) + 3;
  const slot = { innerHTML: '' }, count = { textContent: '' };
  const ctx = {
    TOPICS, esc, enc: encodeURIComponent, lower: s => String(s ?? '').toLowerCase(), JSON, Date: { now: () => ctx.now },
    now: 10_000, state: { room: 'Lobby' }, calls: [],
    $: id => ({ 'topics-slot': slot, 'topics-count': count })[id] ?? null,
    api: async path => { ctx.calls.push(path); const r = replies.shift(); if (r instanceof Error) throw r; return r; },
  };
  vm.createContext(ctx);
  vm.runInContext(html.slice(start, end) + '\nthis.loadTopics = loadTopics; this.topicsSlot = topicsSlot; this.topicCache = topicCache;', ctx);
  return { ctx, slot, count };
}

test('the page fetches a room\'s topics at most every two seconds, and redraws the card only when they change', async () => {
  const { ctx, slot, count } = page([{ topics: [topic(1, { progress: 30 })] }, { topics: [topic(1, { progress: 30 })] }, { topics: [] }]);
  assert.match(ctx.topicsSlot('Lobby'), /Loading topics/);
  await ctx.loadTopics('Lobby');
  assert.deepEqual(ctx.calls, ['/rooms/Lobby/topics']);
  assert.match(slot.innerHTML, /Topic 1.*30%/s);
  assert.equal(count.textContent, '1');
  await ctx.loadTopics('Lobby');
  assert.equal(ctx.calls.length, 1, 'not again within two seconds');
  slot.innerHTML = 'kept';
  ctx.now += 2500;
  await ctx.loadTopics('lobby');
  assert.equal(ctx.calls.length, 2);
  assert.equal(slot.innerHTML, 'kept', 'the same list is not drawn again');
  await ctx.loadTopics('Lobby', true);
  assert.match(slot.innerHTML, /No active topics/);
  assert.equal(count.textContent, '0');
});

test('a refused fetch shows an empty list rather than loading for ever, and another room\'s list is not drawn', async () => {
  const { ctx, slot } = page([new Error('not_found'), { topics: [topic(1)] }]);
  await ctx.loadTopics('Lobby');
  assert.match(slot.innerHTML, /No active topics/);
  slot.innerHTML = 'kept';
  await ctx.loadTopics('Elsewhere');
  assert.equal(slot.innerHTML, 'kept');
  assert.match(ctx.topicsSlot('Elsewhere'), /Topic 1/);
});
