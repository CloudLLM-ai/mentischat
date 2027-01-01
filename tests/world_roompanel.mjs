import assert from 'node:assert/strict';
import { test } from 'node:test';
import { affectsRoom, roomControls, RoomPanel } from '../src/dashboard_static/world/roompanel.js';

function overview() {
  return {
    dashboard: { operator: { name: 'Conductor' } },
    agents: [
      { name: 'ONE', fingerprint: true, role: 'chief_of_staff' },
      { name: 'Two', fingerprint: true, role: 'lead' },
      { name: 'Three', fingerprint: true, role: 'member' },
      { name: 'Four', fingerprint: true },
      { name: 'Five', fingerprint: true },
      { name: 'Six', fingerprint: false },
      { name: 'Seven', fingerprint: true, role: 'member' },
    ],
    rooms: [{ room: 'Main hall', description: '<news>', public: false, signed: true, paused: true,
      members: [
        { agent: 'conductor', role: 'operator' },
        { agent: 'One', role: 'admin' },
        { agent: 'Two', role: 'participant' },
        { agent: 'Seven', role: 'participant' },
      ],
      invited: ['THREE'], banned: [{ agent: 'four' }] }],
  };
}

test('only registered, available names can be invited, and each member gets the right chain and room actions', () => {
  const m = roomControls(overview(), 'MAIN HALL');
  assert.deepEqual(m.invitees, ['Five']);
  assert.deepEqual(m.banned, ['four']);
  assert.deepEqual(m.state, ['Paused', 'Private']);
  assert.equal(m.description, '<news>');
  assert.deepEqual(m.members.map(x => [x.agent, x.chainRole, x.chainActions, x.actions]), [
    ['conductor', null, [], []],
    ['One', 'chief_of_staff', ['lead', 'member'], ['demote', 'kick', 'ban']],
    ['Two', 'lead', ['chief', 'member'], ['promote', 'kick', 'ban']],
    ['Seven', 'member', ['chief', 'lead'], ['promote', 'kick', 'ban']],
  ]);
  assert.equal(roomControls(overview(), 'gone'), null);
});

test('legacy lead boolean fallback works when role is absent on overview agents', () => {
  const o = overview();
  o.agents = o.agents.map(a => a.name === 'Seven' ? { name: 'Seven', fingerprint: true, lead: true } : a);
  const seven = roomControls(o, 'main hall').members.find(x => x.agent === 'Seven');
  assert.equal(seven.chainRole, 'lead');
  assert.deepEqual(seven.chainActions, ['chief', 'member']);
});

test('an encrypted, unsigned or unseated room has no room controls; without an operator no chain actions either', () => {
  const o = overview(), r = o.rooms[0];
  r.encrypted = true;
  assert.equal(roomControls(o, r.room).manage, false);
  assert.ok(roomControls(o, r.room).members.every(m => !m.actions.length));
  // Chain of command is operator-level, still offered on non-operator agents.
  assert.deepEqual(roomControls(o, r.room).members.find(m => m.agent === 'Seven').chainActions, ['chief', 'lead']);
  r.encrypted = false;
  r.signed = false;
  assert.equal(roomControls(o, r.room).manage, false);
  r.signed = true;
  o.dashboard.operator = null;
  assert.ok(roomControls(o, r.room).members.every(m => !m.actions.length && !m.chainActions.length));
});

test('refresh for membership, room changes and registrations, ignoring traffic', () => {
  for (const type of ['room', 'join', 'leave']) {
    const e = { type, data: { room: 'MAIN', change: 'members' } };
    assert.ok(affectsRoom(e, 'main'));
    assert.ok(!affectsRoom(e, 'side'));
  }
  for (const type of ['snapshot', 'agent']) assert.ok(affectsRoom({ type }, 'main'));
  assert.ok(!affectsRoom({ type: 'message', data: { room: 'main' } }, 'main'));
});

test('a late overview cannot replace a newer panel', async () => {
  const panel = Object.create(RoomPanel.prototype);
  panel.session = { hall: 'main hall' };
  panel.api = async () => overview();
  panel.render = () => assert.fail('stale render');
  const pending = panel.refresh();
  panel.session = { hall: 'other' };
  await pending;
  assert.equal(panel.session.model, undefined);
});

// A small DOM: enough for hud.el, the dialog and the panel's rows, buttons and inputs.
class FakeElement {
  children = [];
  value = '';
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  getAttribute(name) { return this[name]; }
  addEventListener(name, fn) { this[name] = fn; }
  contains() { return false; }
  focus() {}
  showModal() { this.open = true; }
  close() { this.open = false; }
  get elements() { return []; }
  /** Every node below this one, depth first. */
  all() { return this.children.flatMap(c => (c instanceof FakeElement ? [c, ...c.all()] : [])); }
  text() { return [this.textContent ?? '', ...this.children.map(c => (c instanceof FakeElement ? c.text() : String(c)))].join(' '); }
  button(text) { return this.all().find(c => c.textContent === text); }
  press(text) { this.children.find(child => child.textContent === text).click(); }
}

function fakePanel(t, api) {
  globalThis.document = { createElement: () => new FakeElement() };
  t.after(() => { delete globalThis.document; });
  return new RoomPanel(new FakeElement(), api);
}

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

test('panel renders two titled sections (Chain of command, Chatroom Management) with compact role badges and exact labels per role', t => {
  const panel = fakePanel(t, null);
  panel.render(roomControls(overview(), 'main hall'));
  const sections = panel.body.children.filter(c => c['aria-label'] === 'Chain of command' || c['aria-label'] === 'Chatroom Management');
  assert.deepEqual(sections.map(s => s['aria-label']), ['Chain of command', 'Chatroom Management']);
  const [chainSec, roomSec] = sections;
  assert.equal(chainSec.children[0].textContent, 'Chain of command');
  assert.equal(roomSec.children[0].textContent, 'Chatroom Management');

  const rowSummary = r => [
    r.children[0].children[0]?.textContent,
    r.children[0].all().filter(n => n['data-role-tip']).map(n => n['aria-label']),
    ...r.children.slice(1).map(b => b.textContent),
  ];

  // Chain of command rows: One (Chief of Staff badge), Two (Leader badge), Seven (Member: no badge); no Conductor.
  const chainRows = chainSec.children.slice(1);
  assert.deepEqual(chainRows.map(rowSummary), [
    ['One', ['Chief of Staff'], 'Make Leader', 'Demote Chief of Staff to Member'],
    ['Two', ['Leader'], 'Make Chief of Staff', 'Demote Leader to Member'],
    ['Seven', [], 'Make Chief of Staff', 'Make Leader'],
  ]);

  // Chatroom Management member rows show compact badges (Operator, Admin, none for Participant).
  const byName = name => roomSec.all().find(x => x.className === 'w3d-room-row' && x.children[0]?.children?.[0]?.textContent === name);
  const oneRow = byName('One');
  const twoRow = byName('Two');
  const opRow = byName('conductor');
  assert.deepEqual(rowSummary(oneRow), ['One', ['Admin of Main hall'], 'Demote Admin to Participant', 'Kick', 'Ban']);
  assert.deepEqual(rowSummary(twoRow), ['Two', [], 'Make Admin', 'Kick', 'Ban']);
  assert.deepEqual(rowSummary(opRow), ['conductor', ['Operator (Conductor)']]);
});

test('kick and ban require an explicit second click, and cancel restores the row', t => {
  const panel = fakePanel(t, null);
  const calls = [];
  panel.run = (...args) => calls.push(args);
  for (const op of ['Kick', 'Ban']) {
    panel.render(roomControls(overview(), 'main hall'));
    const roomSec = panel.body.children.find(c => c['aria-label'] === 'Chatroom Management');
    const row = roomSec.all().find(x => x.className === 'w3d-room-row' && x.children[0]?.children?.[0]?.textContent === 'Two');
    row.press(op);
    row.press('Cancel');
    row.press(op);
    const asks = row.children[0].textContent;
    if (op === 'Kick') assert.match(asks, /can join again unless the room is private/);
    assert.deepEqual(calls, []);
    row.press('Confirm ' + op);
    assert.deepEqual(calls.pop(), [op.toLowerCase(), { agent: 'Two' }]);
  }
});

test('each button sends the request of the text box\'s command or roleaction endpoint', async () => {
  const sent = [];
  const panel = Object.assign(Object.create(RoomPanel.prototype), { status: {}, body: {}, reason: {}, refresh() {},
    session: { model: { room: 'a b' } }, api: async (path, { body }) => { sent.push([path, JSON.parse(body)]); } });
  await panel.run('chief', { agent: 'Two' });
  assert.equal(panel.status.textContent, 'Two is now Chief of Staff.');
  await panel.run('lead', { agent: 'Seven' });
  assert.equal(panel.status.textContent, 'Seven is now a Leader.');
  await panel.run('member', { agent: 'One' });
  assert.equal(panel.status.textContent, 'One is now a Member.');
  await panel.run('promote', { agent: 'Two' });
  assert.equal(panel.status.textContent, 'Make Admin succeeded.');
  await panel.run('demote', { agent: 'One' });
  assert.equal(panel.status.textContent, 'Demote Admin to Participant succeeded.');
  await panel.run('kick', { agent: 'Two' });
  await panel.run('pause', { reason: 'Break' });
  await panel.run('pause', { reason: '' });
  await panel.run('resume');
  assert.deepEqual(sent, [
    ['/agents/Two/role', { role: 'chief_of_staff' }],
    ['/agents/Seven/role', { role: 'lead' }],
    ['/agents/One/role', { role: 'member' }],
    ['/rooms/a%20b/promote', { agent: 'Two' }],
    ['/rooms/a%20b/demote', { agent: 'One' }],
    ['/rooms/a%20b/kick', { agent: 'Two' }],
    ['/rooms/a%20b/pause', { reason: 'Break' }],
    ['/rooms/a%20b/pause', {}],
    ['/rooms/a%20b/resume', {}],
  ]);
});

test('opening a hall shows Loading, then its state, description, sections and members; closing ends the session', async t => {
  const panel = fakePanel(t, async path => { assert.equal(path, '/overview'); return overview(); });
  panel.open('main hall');
  assert.equal(panel.dialog.open, true);
  assert.equal(panel.status.textContent, 'Loading…');
  await settle();
  const text = panel.body.text();
  assert.match(text, /Paused · Private/);
  assert.match(text, /<news>/);
  assert.match(text, /Chain of command/);
  assert.match(text, /Chatroom Management/);
  assert.match(text, /Members \(4\)/);
  assert.match(text, /Banned \(1\)/);
  assert.match(text, /Invited · THREE/);
  assert.equal(panel.status.textContent, '');
  panel.close();
  assert.equal(panel.dialog.open, false);
  assert.equal(panel.session, null);
});

test('a paused room offers Resume; an active one a reason box and Pause, and the reason is sent and then cleared', async t => {
  const o = overview();
  const posts = [];
  const panel = fakePanel(t, async (path, init) => {
    if (init) { posts.push([path, JSON.parse(init.body)]); return {}; }
    return o;
  });
  panel.open('main hall');
  await settle();
  assert.ok(panel.body.button('Resume'));
  assert.equal(panel.body.button('Pause'), undefined);

  o.rooms[0].paused = false;
  panel.refresh();
  await settle();
  assert.equal(panel.body.button('Resume'), undefined);
  panel.reason.value = 'Lunch break';
  panel.body.button('Pause').click();
  assert.equal(panel.status.textContent, 'Saving…');
  assert.equal(panel.body.disabled, true);
  await settle();
  assert.deepEqual(posts, [['/rooms/Main%20hall/pause', { reason: 'Lunch break' }]]);
  assert.equal(panel.status.textContent, 'Pause succeeded.');
  assert.equal(panel.reason.value, '');
  assert.equal(panel.body.disabled, false);
});

test('the invite picker lists the invitable agents and invites the chosen one; with none it says so', async t => {
  const o = overview();
  const posts = [];
  const panel = fakePanel(t, async (path, init) => {
    if (init) { posts.push([path, JSON.parse(init.body)]); return {}; }
    return o;
  });
  panel.open('main hall');
  await settle();
  assert.deepEqual(panel.picker.children.map(c => c.textContent), ['Five']);
  panel.picker.value = 'Five';
  panel.body.button('Invite').click();
  await settle();
  assert.deepEqual(posts, [['/rooms/Main%20hall/invite', { agent: 'Five' }]]);

  o.agents = o.agents.filter(a => a.name !== 'Five');
  panel.refresh();
  await settle();
  assert.equal(panel.body.button('Invite'), undefined);
  assert.match(panel.body.text(), /No registered agents available to invite/);
});

test('a failed action shows the error and gives the controls back; a failed load offers Retry', async t => {
  let fail = 'load';
  const panel = fakePanel(t, async (path, init) => {
    if (fail === 'load') throw new Error('The daemon did not answer.');
    if (init) throw new Error('Not an admin here.');
    return overview();
  });
  panel.open('main hall');
  await settle();
  assert.match(panel.status.text(), /The daemon did not answer\./);
  const retry = panel.status.button('Retry');
  assert.ok(retry);
  fail = 'action';
  retry.click();
  await settle();
  assert.equal(panel.status.textContent, '');
  assert.ok(panel.body.button('Resume'));
  panel.body.button('Resume').click();
  await settle();
  assert.equal(panel.status.textContent, 'Not an admin here.');
  assert.equal(panel.body.disabled, false);
});

test('without an admin seat the panel says so and offers no Chatroom Management buttons; a deleted room closes it', async t => {
  const o = overview();
  o.dashboard.operator = { name: 'Someone else' };
  const panel = fakePanel(t, async () => o);
  panel.open('main hall');
  await settle();
  assert.match(panel.body.text(), /The Conductor has no admin seat here\./);
  for (const label of ['Pause', 'Resume', 'Invite', 'Kick', 'Ban', 'Make Admin', 'Demote Admin to Participant', 'Unban']) {
    assert.equal(panel.body.button(label), undefined, label);
  }
  o.rooms = [];
  panel.refresh();
  await settle();
  assert.equal(panel.dialog.open, false);
  assert.equal(panel.session, null);
});

test('closing the room panel hides #role-tip and moves it back from the dialog to document.body', t => {
  const panel = fakePanel(t, null);
  const body = { children: [], appendChild(n) { n.parentNode = this; this.children.push(n); } };
  const tip = { id: 'role-tip', hidden: false, parentNode: panel.dialog };
  let hideCalls = 0;
  globalThis.document.body = body;
  globalThis.document.getElementById = id => (id === 'role-tip' ? tip : null);
  globalThis.document.__hideRoleTip = () => { hideCalls++; tip.hidden = true; };

  panel.close();
  assert.equal(hideCalls, 1, 'calls shared __hideRoleTip');
  assert.equal(tip.hidden, true);
  assert.equal(tip.parentNode, body, '#role-tip moved back to document.body');
});
