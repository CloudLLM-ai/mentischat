// Run with node --test tests/world_agentmenu.mjs. The World view's agent action card: its two
// titled sections ("Chain of command" and "Chatroom Management") plus plain agent-wide actions,
// which actions it offers for a member, leader, Chief of Staff and the Operator, what a
// destructive action says before it runs, the request each action sends and what the toast says.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  ACTIONS,
  agentActionSections,
  agentActions,
  confirmCopy,
  actionRequest,
  resultText,
  failureText,
  describeAgent,
  holdsResult,
} from '../src/dashboard_static/world/agentmenu.js';

const lobby = { name: 'Lobby', key: 'lobby', members: ['Vega', 'Rigel', 'Alpha', 'Operator'], admins: ['Vega', 'Operator'], secure: false };
const vault = { name: 'vault', key: 'vault', members: ['Vega', 'Rigel'], admins: ['Vega'], secure: true };
const ids = list => list.map(a => a.id);

test('Kick from all rooms is labelled for what it does: the eligible rooms', () => {
  const k = agentActions({ name: 'Rigel' }, { operator: 'Operator', room: null }).find(a => a.id === 'kick-all');
  assert.equal(k.label, 'Kick from all eligible rooms');
});

test('in a room: two titled sections (Chain of command, Chatroom Management) and a third plain group', () => {
  const sections = agentActionSections({ name: 'Rigel', role: 'member' }, { operator: 'Operator', room: lobby });
  assert.deepEqual(sections.map(s => [s.id, s.title]), [
    ['chain', 'Chain of command'],
    ['room', 'Chatroom Management'],
    ['other', null],
  ]);
  assert.deepEqual(sections[0].actions.map(a => [a.id, a.label]), [
    ['chief', 'Make Chief of Staff'],
    ['lead', 'Make Leader'],
  ]);
  assert.deepEqual(sections[1].actions.map(a => [a.id, a.label]), [
    ['promote', 'Make Admin'],
    ['kick', 'Kick from this room'],
    ['ban', 'Ban from this room'],
    ['kick-all', 'Kick from all eligible rooms'],
  ]);
  assert.deepEqual(ids(sections[2].actions), ['whisper', 'last', 'follow', 'disconnect', 'deregister', 'delete']);

  // A room admin who is a Leader gets Make Chief of Staff + Demote Leader to Member, and Demote Admin to Participant.
  const vega = agentActionSections({ name: 'VEGA', role: 'lead' }, { operator: 'operator', room: lobby });
  assert.deepEqual(vega[0].actions.map(a => [a.id, a.label]), [
    ['chief', 'Make Chief of Staff'],
    ['member', 'Demote Leader to Member'],
  ]);
  assert.deepEqual(vega[1].actions.map(a => [a.id, a.label]), [
    ['demote', 'Demote Admin to Participant'],
    ['kick', 'Kick from this room'],
    ['ban', 'Ban from this room'],
    ['kick-all', 'Kick from all eligible rooms'],
  ]);

  // A Chief of Staff gets Make Leader and Demote Chief of Staff to Member.
  const alpha = agentActionSections({ name: 'Alpha', role: 'chief_of_staff' }, { operator: 'Operator', room: lobby });
  assert.deepEqual(alpha[0].actions.map(a => [a.id, a.label]), [
    ['lead', 'Make Leader'],
    ['member', 'Demote Chief of Staff to Member'],
  ]);

  // Legacy lead boolean fallback when role is absent.
  const legacy = agentActionSections({ name: 'Rigel', lead: true }, { operator: 'Operator', room: lobby });
  assert.deepEqual(ids(legacy[0].actions), ['chief', 'member']);
});

test('on the island: Chain of command, Chatroom Management (Kick all), and plain agent-wide actions', () => {
  const sections = agentActionSections({ name: 'Rigel' }, { operator: 'Operator', room: null });
  assert.deepEqual(sections.map(s => [s.id, s.title]), [
    ['chain', 'Chain of command'],
    ['room', 'Chatroom Management'],
    ['other', null],
  ]);
  assert.deepEqual(ids(sections[0].actions), ['chief', 'lead']);
  assert.deepEqual(ids(sections[1].actions), ['kick-all']);
  assert.deepEqual(ids(sections[2].actions), ['whisper', 'follow', 'disconnect', 'deregister', 'delete']);
});

test('a sealed vault (end-to-end encrypted) has no room-local moderation by the operator', () => {
  const list = ids(agentActions({ name: 'Rigel' }, { operator: 'Operator', room: vault }));
  for (const id of ['kick', 'ban', 'promote', 'demote', 'last']) assert.ok(!list.includes(id), id);
  assert.ok(list.includes('chief') && list.includes('lead') && list.includes('kick-all') && list.includes('whisper') && list.includes('deregister'));
});

test('a room member that is not in this room gets no room-local actions', () => {
  const list = ids(agentActions({ name: 'Mira' }, { operator: 'Operator', room: lobby }));
  assert.ok(!list.includes('kick') && !list.includes('ban') && !list.includes('promote') && !list.includes('demote'));
});

test('the Operator\'s own sprite only offers Follow in a plain group (no role or room sections)', () => {
  const secs = agentActionSections({ name: 'Operator', operator: true }, { operator: 'Operator', room: lobby });
  assert.deepEqual(secs.map(s => [s.id, s.title, ids(s.actions)]), [['other', null, ['follow']]]);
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
  assert.deepEqual(actionRequest('chief', { name: 'Rigel' }, null), { path: '/agents/Rigel/role', body: { role: 'chief_of_staff' } });
  assert.deepEqual(actionRequest('lead', { name: 'Rigel' }, null), { path: '/agents/Rigel/role', body: { role: 'lead' } });
  assert.deepEqual(actionRequest('member', { name: 'Rigel' }, null), { path: '/agents/Rigel/role', body: { role: 'member' } });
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
  assert.equal(actionRequest('chief', { name: 'Operator', operator: true }, null, '', 'Operator'), null, 'never the Operator');
  assert.equal(actionRequest('follow', { name: 'Rigel' }, lobby), null, 'local');
});

test('the toast says what happened, and why not when it failed', () => {
  assert.equal(resultText('chief', 'Rigel', null, {}), 'Rigel is now Chief of Staff.');
  assert.equal(resultText('lead', 'Rigel', null, {}), 'Rigel is now a Leader.');
  assert.equal(resultText('member', 'Rigel', null, {}), 'Rigel is now a Member.');
  assert.equal(resultText('kick', 'Rigel', lobby, {}), 'Rigel was kicked from the room Lobby.');
  assert.equal(resultText('kick-all', 'Rigel', null, { kicked: ['a', 'b'], skipped: [{ room: 'c', reason: 'secure_room' }] }),
    'Rigel was kicked from 2 rooms; skipped c (end-to-end encrypted).');
  assert.equal(resultText('kick-all', 'Rigel', null, { kicked: ['a'], skipped: [] }), 'Rigel was kicked from 1 room.');
  assert.equal(resultText('disconnect', 'Rigel', null, { streams: 2 }), 'Rigel was disconnected: 2 streams closed.');
  assert.equal(resultText('deregister', 'Rigel', null, {}), 'Rigel was deregistered.');
  assert.equal(resultText('delete', 'Rigel', null, {}), 'Rigel was deleted; the name is free.');
  assert.equal(resultText('whisper', 'Rigel', null, {}), 'Whispered to Rigel.');
  assert.equal(resultText('promote', 'Rigel', lobby, {}), 'Rigel is now an admin of the room Lobby.');
  assert.equal(failureText('chief', 'Rigel', { message: 'forbidden' }), 'Could not make Rigel Chief of Staff: forbidden');
  assert.equal(failureText('ban', 'Rigel', { message: 'not an admin' }), 'Could not ban Rigel: not an admin');
  assert.equal(failureText('kick-all', 'Rigel', { code: 'unknown_agent' }), 'Could not kick Rigel from its rooms: unknown_agent');
});

test('the card describes the agent from what the overview knows, including Chief of Staff and Leader', () => {
  const d = describeAgent({ name: 'Rigel', harnessName: 'codex', harnessVersion: '0.9', modelName: 'gpt-6', modelVersion: '1', provider: 'openai',
    presence: { listening: true }, fingerprint: 'ab:cd', queued: 3 }, { listening: false });
  assert.equal(d.role, 'member');
  assert.deepEqual([d.harness, d.model, d.provider], ['codex 0.9', 'gpt-6 1', 'openai']);
  assert.equal(d.status, 'listening');
  assert.equal(d.key, 'ab:cd');
  assert.equal(d.waiting, '3 waiting messages');

  const chief = describeAgent({ name: 'Alpha', role: 'chief_of_staff', modelName: 'opus' }, {});
  assert.equal(chief.role, 'chief_of_staff');
  assert.equal(chief.lead, false);
  assert.deepEqual([chief.harness, chief.model, chief.provider], ['not given', 'opus', 'not given'], 'the role has a row of its own');

  const bare = describeAgent(null, { name: 'Vega', listening: false, shared: true, lead: true });
  assert.equal(bare.role, 'lead');
  assert.deepEqual([bare.harness, bare.model, bare.provider], ['not given', 'not given', 'not given']);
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

test('the World holds Kick all results with skipped rooms, renders sectioned card groups, and dismisses on click or Escape', () => {
  assert.match(viewSrc, /agentActionSections\(/);
  assert.match(viewSrc, /w3d-card-section-title/);
  assert.match(viewSrc, /role:\s*'group'/);
  assert.match(viewSrc, /this\.toast\(resultText\(id, c\.name, room, reply\), true, holdsResult\(id, reply\)\)/);
  assert.match(viewSrc, /on\(this\.dom\.toast, 'click', \(\) => this\.dismissToast\(\)\)/);
  assert.match(viewSrc, /case 'Escape':[\s\S]{0,80}if \(this\.toastHeld\) this\.dismissToast\(\);/);
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-held \{[^}]*pointer-events: auto/);
  assert.match(css, /\.w3d-card-section-title \{/);
  assert.equal(ACTIONS.promote.label, 'Make Admin');
  assert.equal(ACTIONS.demote.label, 'Demote Admin to Participant');
});

// The card's box of facts and compact badges (view.js imports three.js, so the methods are lifted out of its source).
import { roleBadges } from '../src/dashboard_static/world/roleaction.js';
const [drawCardBadges, drawFacts, insigniaCanvas] = ['drawCardBadges', 'drawFacts', 'insigniaCanvas']
  .map(name => viewSrc.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0]);
const element = (tag, props = {}, ...children) => ({ tag, ...props, children: children.filter(Boolean), getContext: () => ({ fillRect() {} }) });
const Card = new Function('el', 'insigniaCells', 'roleBadges', `return class { ${drawCardBadges}${drawFacts}${insigniaCanvas} };`)(
  element, kind => (kind ? { width: 9, height: 7, cells: [] } : null), roleBadges);

/** The card's rows as `[title, value]`. */
function facts(about, q) {
  const card = Object.assign(new Card(), { dom: { cardFacts: { replaceChildren(...kids) { this.kids = kids; } } } });
  card.drawFacts(about, q);
  const { kids } = card.dom.cardFacts;
  return Array.from({ length: kids.length / 2 }, (_, i) => {
    const [dt, dd] = kids.slice(i * 2, i * 2 + 2);
    return [dt.text, dd.children.at(-1).text];
  });
}

test('the card shows compact role badges beside the name and keeps only harness, model, provider and key in facts', () => {
  const about = describeAgent({ harnessName: 'claude_code', modelName: 'claude-opus', modelVersion: '5.6', role: 'lead' }, {});
  const q = { chain: { role: 'lead', label: 'Leader', icon: 'hat' }, rooms: { admin: ['ops', 'studio'], other: 1 } };
  assert.deepEqual(facts(about, q), [
    ['Harness', 'claude_code'], ['Model', 'claude-opus 5.6'], ['Provider', 'not given'], ['Key', 'no key on file'],
  ], 'no labelled Chain of command or Chatroom Management rows');
  assert.deepEqual(facts(about, null).map(row => row[0]), ['Key'], 'the Conductor is a person');

  const card = Object.assign(new Card(), { dom: { cardBadges: { hidden: true, replaceChildren(...kids) { this.kids = kids; } } } });
  card.drawCardBadges({ role: 'lead', adminRooms: ['ops', 'studio'], otherRooms: 1 });
  assert.equal(card.dom.cardBadges.hidden, false);
  assert.deepEqual(card.dom.cardBadges.kids.map(b => [b['aria-label'], b['aria-describedby'], b.role, b.tabindex]), [
    ['Leader', 'role-tip', 'img', '0'],
    ['Admin in 2 rooms', 'role-tip', 'img', '0'],
  ]);
  assert.match(card.dom.cardBadges.kids[0]['data-role-tip'], /granted by the operator or a Chief of Staff/);
  assert.match(card.dom.cardBadges.kids[1]['data-role-tip'], /Admin of ops, studio \(participant in 1 other room\)/);
  assert.equal(card.dom.cardBadges.kids[1].children[1].text, '2');

  // A plain member has no badges and hides the badge container.
  card.drawCardBadges({ role: 'member', adminRooms: [], otherRooms: 2 });
  assert.equal(card.dom.cardBadges.hidden, true);
  assert.deepEqual(card.dom.cardBadges.kids, []);

  // The Conductor gets the Operator badge.
  card.drawCardBadges({ operator: true });
  assert.equal(card.dom.cardBadges.hidden, false);
  assert.equal(card.dom.cardBadges.kids[0]['aria-label'], 'Operator (Conductor)');
  assert.match(viewSrc, /this\.drawFacts\(about, q\)/);
});

test('long values on the card wrap inside their column', () => {
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-card-facts \{[^}]*grid-template-columns: auto minmax\(0, 1fr\)/);
  assert.match(css, /\.w3d-card-facts dd \{[^}]*min-width: 0[^}]*overflow-wrap: anywhere/);
});

test('each role button carries the badge it gives, and a demote button the badge it takes away, faded', () => {
  const badges = list => Object.fromEntries(list.flatMap(s => s.actions).filter(a => a.insignia).map(a => [a.id, a.insignia]));
  const ctx = { operator: 'Operator', room: lobby };
  // Rigel is a Member and a participant: every button gives.
  assert.deepEqual(badges(agentActionSections({ name: 'Rigel', role: 'member' }, ctx)), {
    chief: { icon: 'headset', gone: false },
    lead: { icon: 'hat', gone: false },
    promote: { icon: 'badge', gone: false },
  });
  // Vega is a Leader and the room's admin: the demote buttons show what they take away.
  assert.deepEqual(badges(agentActionSections({ name: 'Vega', role: 'lead' }, ctx)), {
    chief: { icon: 'headset', gone: false },
    member: { icon: 'hat', gone: true },
    demote: { icon: 'badge', gone: true },
  });
  const chief = agentActionSections({ name: 'Alpha', role: 'chief_of_staff' }, ctx).flatMap(s => s.actions);
  assert.deepEqual(chief.find(a => a.id === 'member').insignia, { icon: 'headset', gone: true });
  assert.equal(chief.find(a => a.id === 'member').label, 'Demote Chief of Staff to Member');
  // Kick, Ban and the plain actions have no badge.
  for (const a of chief) if (!['chief', 'lead', 'member', 'promote', 'demote'].includes(a.id)) assert.equal(a.insignia, undefined, a.id);
});

test('the card draws a role button\'s badge before its label, faded when it is taken away', () => {
  assert.match(viewSrc, /x\.insignia && this\.insigniaCanvas\(x\.insignia\.icon, x\.insignia\.gone\)/);
  const css = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');
  assert.match(css, /\.w3d-insignia-gone \{[^}]*opacity: 0\.35/);
  assert.match(css, /\.w3d-card-item \.w3d-insignia \{/);
});
