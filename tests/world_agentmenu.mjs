// Run with node --test tests/world_agentmenu.mjs. The World view's agent action card: which
// actions it offers for which agent and where, the Operator's own sprite, what a destructive
// action says before it runs, the request each action sends and what the toast says after.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  agentActions, confirmCopy, actionRequest, resultText, failureText, describeAgent, holdsResult,
} from '../src/dashboard_static/world/agentmenu.js';

const lobby = { name: 'Lobby', key: 'lobby', members: ['Vega', 'Rigel', 'Operator'], admins: ['Vega', 'Operator'], secure: false };
const vault = { name: 'vault', key: 'vault', members: ['Vega', 'Rigel'], admins: ['Vega'], secure: true };
const ids = list => list.map(a => a.id);

test('Kick from all rooms is labelled for what it does: the eligible rooms', () => {
  const k = agentActions({ name: 'Rigel' }, { operator: 'Operator', room: null }).find(a => a.id === 'kick-all');
  assert.equal(k.label, 'Kick from all eligible rooms');
});

test('in a room: whisper, kick, ban, promote or demote, follow, then the agent-wide actions', () => {
  assert.deepEqual(ids(agentActions({ name: 'Rigel' }, { operator: 'Operator', room: lobby })),
    ['whisper', 'kick', 'ban', 'promote', 'last', 'lead', 'follow', 'disconnect', 'kick-all', 'deregister', 'delete']);
  // An admin is demoted, never promoted; case does not matter.
  const vega = ids(agentActions({ name: 'VEGA' }, { operator: 'operator', room: lobby }));
  assert.ok(vega.includes('demote') && !vega.includes('promote'));
});

test('on the island: no room actions, only whisper, follow and the agent-wide ones', () => {
  assert.deepEqual(ids(agentActions({ name: 'Rigel' }, { operator: 'Operator', room: null })),
    ['whisper', 'lead', 'follow', 'disconnect', 'kick-all', 'deregister', 'delete']);
});

test('a sealed vault (end-to-end encrypted) has no moderation by the operator', () => {
  const list = ids(agentActions({ name: 'Rigel' }, { operator: 'Operator', room: vault }));
  for (const id of ['kick', 'ban', 'promote', 'demote', 'last']) assert.ok(!list.includes(id), id);
  assert.ok(list.includes('whisper') && list.includes('deregister'));
});

test('a room member that is not in this room gets no room actions', () => {
  const list = ids(agentActions({ name: 'Mira' }, { operator: 'Operator', room: lobby }));
  assert.ok(!list.includes('kick') && !list.includes('ban'));
});

test('the Operator\'s own sprite only offers Follow (the card itself is the info)', () => {
  assert.deepEqual(ids(agentActions({ name: 'Operator', operator: true }, { operator: 'Operator', room: lobby })), ['follow']);
  assert.deepEqual(ids(agentActions({ name: 'operator' }, { operator: 'Operator', room: null })), ['follow'], 'by name, any case');
});

test('destructive actions ask first, in the card, naming the agent and what cannot be undone', () => {
  const list = agentActions({ name: 'Rigel' }, { operator: 'Operator', room: lobby });
  const confirmed = list.filter(a => a.confirm).map(a => a.id);
  assert.deepEqual(confirmed, ['kick', 'ban', 'kick-all', 'deregister', 'delete']);
  const dereg = confirmCopy('deregister', { name: 'Rigel', queued: 12 }, lobby);
  assert.equal(dereg.title, 'Deregister Rigel?');
  assert.ok(dereg.body.join(' ').includes('Its 12 waiting messages are discarded.'));
  assert.ok(dereg.body.join(' ').includes('cannot be undone'));
  assert.equal(dereg.button, 'Deregister');
  assert.ok(confirmCopy('deregister', { name: 'Rigel', queued: 1 }).body.join(' ').includes('Its 1 waiting message is discarded.'));
  assert.ok(confirmCopy('deregister', { name: 'Rigel' }).body.join(' ').includes('Its waiting messages are discarded.'), 'count not known yet');
  const del = confirmCopy('delete', { name: 'Rigel', queued: 0 });
  assert.equal(del.title, 'Delete Rigel and free its name?');
  assert.ok(del.body.join(' ').includes('anyone may take the name Rigel'));
  // Unlike Kick all, removing an agent takes it out of encrypted rooms too: it cannot keep a membership.
  for (const c of [dereg, del]) {
    assert.ok(c.body.join(' ').includes('It also leaves every room it is in, end-to-end encrypted rooms included (Kick all skips those)'), c.title);
  }
  assert.equal(confirmCopy('kick', { name: 'Rigel' }, lobby).title, 'Kick Rigel from the room Lobby?');
  assert.equal(confirmCopy('ban', { name: 'Rigel' }, lobby).title, 'Ban Rigel from the room Lobby?');
  const kick = confirmCopy('kick-all', { name: 'Rigel', rooms: 3, encrypted: ['vault'] });
  assert.equal(kick.title, 'Kick Rigel from every room the operator can act in?');
  assert.ok(kick.body.join(' ').includes('removed from 2 of its 3 rooms'));
  assert.ok(kick.body.join(' ').includes('The room vault is end-to-end encrypted'));
  assert.ok(!kick.body.join(' ').includes('each room is told'));
  assert.ok(confirmCopy('kick-all', { name: 'Rigel' }).body.join(' ').includes('encrypted rooms are skipped'));
  assert.equal(confirmCopy('whisper', { name: 'Rigel' }), null, 'not destructive');
});

test('each action builds the request of the existing dashboard routes', () => {
  assert.deepEqual(actionRequest('whisper', { name: 'Rigel' }, null, '  hello  '), { path: '/direct', body: { to: 'Rigel', text: 'hello' } });
  assert.equal(actionRequest('whisper', { name: 'Rigel' }, null, '   '), null, 'nothing to say');
  assert.deepEqual(actionRequest('kick', { name: 'Rigel' }, lobby), { path: '/rooms/Lobby/kick', body: { agent: 'Rigel' } });
  assert.deepEqual(actionRequest('ban', { name: 'Rigel' }, lobby), { path: '/rooms/Lobby/ban', body: { agent: 'Rigel' } });
  assert.deepEqual(actionRequest('promote', { name: 'Rigel' }, lobby), { path: '/rooms/Lobby/promote', body: { agent: 'Rigel' } });
  assert.deepEqual(actionRequest('demote', { name: 'Vega' }, lobby), { path: '/rooms/Lobby/demote', body: { agent: 'Vega' } });
  assert.equal(actionRequest('kick', { name: 'Rigel' }, null), null, 'a room action needs a room');
  for (const a of ['disconnect', 'kick-all', 'deregister', 'delete']) {
    assert.deepEqual(actionRequest(a, { name: 'grok-Iota' }, lobby), { path: `/agents/grok-Iota/${a}`, body: {} });
  }
  assert.deepEqual(actionRequest('kick', { name: 'a b' }, { name: 'x/y' }), { path: '/rooms/x%2Fy/kick', body: { agent: 'a b' } }, 'escaped');
  assert.equal(actionRequest('deregister', { name: 'Operator', operator: true }, null, '', 'Operator'), null, 'never the Operator');
  assert.equal(actionRequest('follow', { name: 'Rigel' }, lobby), null, 'local');
});

test('the toast says what happened, and why not when it failed', () => {
  assert.equal(resultText('kick', 'Rigel', lobby, {}), 'Rigel was kicked from the room Lobby.');
  assert.equal(resultText('kick-all', 'Rigel', null, { kicked: ['a', 'b'], skipped: [{ room: 'c', reason: 'secure_room' }] }),
    'Rigel was kicked from 2 rooms; skipped c (end-to-end encrypted).');
  assert.equal(resultText('kick-all', 'Rigel', null, { kicked: ['a'], skipped: [] }), 'Rigel was kicked from 1 room.');
  assert.equal(resultText('disconnect', 'Rigel', null, { streams: 2 }), 'Rigel was disconnected: 2 streams closed.');
  assert.equal(resultText('deregister', 'Rigel', null, {}), 'Rigel was deregistered.');
  assert.equal(resultText('delete', 'Rigel', null, {}), 'Rigel was deleted; the name is free.');
  assert.equal(resultText('whisper', 'Rigel', null, {}), 'Whispered to Rigel.');
  assert.equal(resultText('promote', 'Rigel', lobby, {}), 'Rigel is now an admin of the room Lobby.');
  assert.equal(failureText('ban', 'Rigel', { message: 'not an admin' }), 'Could not ban Rigel: not an admin');
  assert.equal(failureText('kick-all', 'Rigel', { code: 'unknown_agent' }), 'Could not kick Rigel from its rooms: unknown_agent');
});

test('the card describes the agent from what the overview knows', () => {
  const d = describeAgent({ name: 'Rigel', harnessName: 'codex', harnessVersion: '0.9', modelName: 'gpt-6', modelVersion: '1', provider: 'openai',
    presence: { listening: true }, fingerprint: 'ab:cd', queued: 3 }, { listening: false });
  assert.equal(d.runs, 'codex 0.9 · gpt-6 1 · openai');
  assert.equal(d.status, 'listening');
  assert.equal(d.key, 'ab:cd');
  assert.equal(d.waiting, '3 waiting messages');
  const bare = describeAgent(null, { name: 'Vega', listening: false, shared: true });
  assert.equal(bare.runs, 'harness and model not given');
  assert.equal(bare.status, 'away (asleep) · name shared by two sessions');
  assert.equal(bare.key, 'no key on file');
});

test('a Kick all result that skipped rooms stays up until dismissed; every other toast fades', () => {
  assert.equal(holdsResult('kick-all', { kicked: ['a'], skipped: [{ room: 'v', reason: 'secure_room' }] }), true);
  assert.equal(holdsResult('kick-all', { kicked: ['a'], skipped: [] }), false);
  assert.equal(holdsResult('deregister', { discarded: 1 }), false);
  assert.equal(holdsResult('kick-all', null), false);
});

// The view's own toast() and dismissToast(), run on a stand-in for the view: view.js imports
// three.js, so the two methods are lifted out of its source.
const viewSrc = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
function viewToast() {
  const method = name => viewSrc.match(new RegExp(`\\n  ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
  const timers = new Map(); let next = 1;
  const make = new Function('setTimeout', 'clearTimeout', `return class { ${method('toast')} ${method('dismissToast')} };`);
  const View = make((f, ms) => { timers.set(next, { f, ms }); return next++; }, id => timers.delete(id));
  const v = new View();
  v.dom = { toast: { className: 'w3d-toast', textContent: '', title: '' } };
  return { v, el: v.dom.toast, timers };
}

test('the World toast fades after 4.2 s unless held; a held one waits for a click or Escape', () => {
  const { v, el, timers } = viewToast();
  v.toast('Whispered to Rigel.');
  assert.equal(el.className, 'w3d-toast w3d-show');
  assert.deepEqual([...timers.values()].map(t => t.ms), [4200]);
  v.toast('Rigel was kicked from 1 room; skipped #vault (end-to-end encrypted).', true, true);
  assert.equal(timers.size, 0, 'no timer: it stays up');
  assert.match(el.className, /w3d-held/);
  assert.match(el.title, /Click or press Escape/);
  assert.equal(v.toastHeld, true);
  v.dismissToast();
  assert.equal(el.className, 'w3d-toast');
  assert.equal(el.title, '');
  assert.equal(v.toastHeld, false);
  v.toast('held', true, true);
  v.toast('next');
  assert.doesNotMatch(el.className, /w3d-held/, 'the next toast replaces a held one');
  assert.equal(timers.size, 1);
});

test('the World holds Kick all results with skipped rooms and dismisses on click or Escape', () => {
  assert.match(viewSrc, /this\.toast\(resultText\(id, c\.name, room, reply\), true, holdsResult\(id, reply\)\)/);
  assert.match(viewSrc, /on\(this\.dom\.toast, 'click', \(\) => this\.dismissToast\(\)\)/);
  assert.match(viewSrc, /case 'Escape':[\s\S]{0,80}if \(this\.toastHeld\) this\.dismissToast\(\);/);
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-held \{[^}]*pointer-events: auto/);
});
