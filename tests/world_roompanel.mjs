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
