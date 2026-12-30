import assert from 'node:assert/strict';
import { test } from 'node:test';
import { affectsRoom, roomControls, RoomPanel } from '../src/dashboard_static/world/roompanel.js';

function overview() {
  return {
    dashboard: { operator: { name: 'Conductor' } },
    agents: ['ONE', 'Two', 'Three', 'Four', 'Five', 'Six'].map(name => ({ name, fingerprint: name !== 'Six' })),
    rooms: [{ room: 'Main hall', description: '<news>', public: false, signed: true, paused: true,
      members: [{ agent: 'conductor', role: 'operator' }, { agent: 'One', role: 'admin' }, { agent: 'Two', role: 'participant' }],
      invited: ['THREE'], banned: [{ agent: 'four' }] }],
  };
}

test('only registered, available names can be invited, with case folded', () => {
  const m = roomControls(overview(), 'MAIN HALL');
  assert.deepEqual(m.invitees, ['Five']);
  assert.deepEqual(m.banned, ['four']);
  assert.deepEqual(m.state, ['Paused', 'Private']);
  assert.equal(m.description, '<news>');
  assert.deepEqual(m.members.map(x => x.actions), [[], ['demote', 'kick', 'ban'], ['promote', 'kick', 'ban']]);
  assert.equal(roomControls(overview(), 'gone'), null);
});

test('an encrypted, unsigned or unseated room has no controls', () => {
  const o = overview(), r = o.rooms[0];
  r.encrypted = true;
  assert.equal(roomControls(o, r.room).manage, false);
  r.encrypted = false;
  r.signed = false;
  assert.equal(roomControls(o, r.room).manage, false);
  r.signed = true;
  o.dashboard.operator = null;
  assert.ok(roomControls(o, r.room).members.every(m => !m.actions.length));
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

test('kick and ban require an explicit second click, and cancel restores the row', t => {
  // Only the DOM surface used by hud.el and the member rows.
  class Element {
    children = [];
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    setAttribute(name, value) { this[name] = value; }
    addEventListener(name, fn) { this[name] = fn; }
    contains() { return false; }
    focus() {}
    press(text) { this.children.find(child => child.textContent === text).click(); }
  }
  globalThis.document = { createElement: () => new Element() };
  t.after(() => { delete globalThis.document; });
  const panel = new RoomPanel(new Element(), null);
  const calls = [];
  panel.run = (...args) => calls.push(args);
  for (const op of ['Kick', 'Ban']) {
    panel.render(roomControls(overview(), 'main hall'));
    const row = panel.body.children.find(x => x.children[0]?.textContent === 'Two · participant');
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

test('each button sends the request of the text box\'s command', async () => {
  const sent = [];
  const panel = Object.assign(Object.create(RoomPanel.prototype), { status: {}, body: {}, reason: {}, refresh() {},
    session: { model: { room: 'a b' } }, api: async (path, { body }) => { sent.push([path, JSON.parse(body)]); } });
  await panel.run('kick', { agent: 'Two' });
  await panel.run('pause', { reason: 'Break' });
  await panel.run('pause', { reason: '' });
  await panel.run('resume');
  assert.deepEqual(sent, [['/rooms/a%20b/kick', { agent: 'Two' }], ['/rooms/a%20b/pause', { reason: 'Break' }], ['/rooms/a%20b/pause', {}], ['/rooms/a%20b/resume', {}]]);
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
}

function fakePanel(t, api) {
  globalThis.document = { createElement: () => new FakeElement() };
  t.after(() => { delete globalThis.document; });
  return new RoomPanel(new FakeElement(), api);
}

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

test('opening a hall shows Loading, then its state, description and members; closing ends the session', async t => {
  const panel = fakePanel(t, async path => { assert.equal(path, '/overview'); return overview(); });
  panel.open('main hall');
  assert.equal(panel.dialog.open, true);
  assert.equal(panel.status.textContent, 'Loading…');
  await settle();
  const text = panel.body.text();
  assert.match(text, /Paused · Private/);
  assert.match(text, /<news>/);
  assert.match(text, /Members \(3\)/);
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

test('without an admin seat the panel says so and offers no controls; a deleted room closes it', async t => {
  const o = overview();
  o.dashboard.operator = { name: 'Someone else' };
  const panel = fakePanel(t, async () => o);
  panel.open('main hall');
  await settle();
  assert.match(panel.body.text(), /The Conductor has no admin seat here\./);
  for (const label of ['Pause', 'Resume', 'Invite', 'Kick', 'Ban', 'Promote', 'Demote', 'Unban']) {
    assert.equal(panel.body.button(label), undefined, label);
  }
  o.rooms = [];
  panel.refresh();
  await settle();
  assert.equal(panel.dialog.open, false);
  assert.equal(panel.session, null);
});
