// Run with node --test tests/world_replies.mjs. What comes back to the Operator in the World:
// which messages answer it, the Replies tray, and the envelope's path.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { REPLY_WINDOW_MS, MAX_FLIGHTS, TRAY_CAP, namesOperator, replyReason, firstLine, Replies, flightPoint } from '../src/dashboard_static/world/replies.js';

const T0 = 1_000_000;
const room = (from, roomName, at, body) => ({ kind: 'room', room: roomName, from, body, at });

test('a room message after a broadcast to its room answers it, for ten minutes', () => {
  const b = [{ at: T0, rooms: ['lobby', 'ops'] }];
  assert.equal(replyReason(room('Vega', 'lobby', T0 + 1, 'ok'), 'Operator', b), 'broadcast');
  assert.equal(replyReason(room('Vega', 'LOBBY', T0 + REPLY_WINDOW_MS, 'ok'), 'Operator', b), 'broadcast', 'room names in any case');
  assert.equal(replyReason(room('Vega', 'lobby', T0 + REPLY_WINDOW_MS + 1, 'late'), 'Operator', b), null, 'past the window');
  assert.equal(replyReason(room('Vega', 'lobby', T0 - 1, 'before'), 'Operator', b), null, 'before the broadcast');
  assert.equal(replyReason(room('Vega', 'garden', T0 + 5, 'elsewhere'), 'Operator', b), null, 'a room the broadcast missed');
  assert.equal(replyReason(room('operator', 'lobby', T0 + 5, 'mine'), 'Operator', b), null, 'the Operator itself');
  assert.equal(replyReason(room('Vega', 'lobby', T0 + 5), null, b), null, 'no operator known');
});

test('a direct message to the Operator always answers it; one between others does not', () => {
  assert.equal(replyReason({ kind: 'direct', from: 'Vega', to: 'OPERATOR', at: T0 }, 'Operator'), 'direct');
  assert.equal(replyReason({ kind: 'direct', from: 'Vega', to: 'Rigel', at: T0, body: 'hi' }, 'Operator'), null);
  assert.equal(replyReason({ kind: 'direct', from: 'Operator', to: 'Vega', at: T0 }, 'Operator'), null);
});

test('a message that names the Operator answers it anywhere, at any time', () => {
  assert.equal(replyReason(room('Vega', 'garden', T0, 'thanks @Operator!'), 'Operator'), 'named');
  assert.equal(replyReason({ kind: 'direct', from: 'Vega', to: 'Rigel', at: T0, body: 'ask the operator.' }, 'Operator'), 'named');
  for (const yes of ['Operator', '@operator', 'hi Operator, done', 'ask Operator.', '(Operator)', 'Operator: ok']) {
    assert.ok(namesOperator(yes, 'Operator'), yes);
  }
  for (const no of ['Operators', 'cooperator', 'Operator.bot', 'Operator_2', 'Operator-x', '', null]) {
    assert.ok(!namesOperator(no, 'Operator'), String(no));
  }
  assert.ok(namesOperator('ping op.lead now', 'op.lead'), 'a name with a dot is matched literally');
  assert.ok(!namesOperator('ping opxlead', 'op.lead'));
});

test('the tray keeps each reply once, newest first, counts unseen ones and completes a cut text', () => {
  const r = new Replies();
  r.noteBroadcast(['Lobby'], T0);
  assert.equal(r.offer({ kind: 'room', room: 'lobby', from: 'Operator', id: 1, body: 'hello all' }, 'Operator', T0 + 1), null);
  const a = r.offer({ kind: 'room', room: 'lobby', from: 'Vega', id: 2, body: 'on it…', partial: true }, 'Operator', T0 + 2);
  assert.equal(a.reason, 'broadcast');
  assert.equal(a.room, 'lobby');
  const b = r.offer({ kind: 'direct', from: 'Rigel', to: 'Operator', id: 3 }, 'Operator', T0 + 3);
  assert.equal(b.reason, 'direct');
  assert.deepEqual(r.items.map(i => i.id), ['3', '2']);
  assert.equal(r.unseen, 2);
  // The same message again (the hall's poll) only completes its text.
  assert.equal(r.offer({ kind: 'room', room: 'lobby', from: 'Vega', id: 2, body: 'on it\nall of it' }, 'Operator', T0 + 4), null);
  assert.equal(r.items[1].body, 'on it\nall of it');
  assert.equal(r.items[1].partial, false);
  assert.equal(r.unseen, 2);
  // History fills the tray quietly.
  r.offer({ kind: 'room', room: 'lobby', from: 'Altair', id: 4, body: 'late to the party' }, 'Operator', T0 + 5, true);
  assert.equal(r.items.length, 3);
  assert.equal(r.unseen, 2);
  r.seen();
  assert.equal(r.unseen, 0);
});

test('the tray is capped and forgets what it drops', () => {
  const r = new Replies();
  for (let i = 0; i < TRAY_CAP + 5; i++) r.offer({ kind: 'direct', from: 'Vega', to: 'Operator', id: i }, 'Operator', T0 + i);
  assert.equal(r.items.length, TRAY_CAP);
  assert.equal(r.items[0].id, String(TRAY_CAP + 4));
  assert.equal(r.ids.size, TRAY_CAP);
  assert.ok(!r.ids.has('0'));
  assert.equal(MAX_FLIGHTS, 12);
});

test('the same text from the Operator in two rooms within two seconds is a broadcast made elsewhere', () => {
  const r = new Replies();
  r.noteOperatorMessage('lobby', 'status?', T0);
  assert.equal(r.broadcasts.length, 0, 'one room is a message, not a broadcast');
  r.noteOperatorMessage('ops', 'status?', T0 + 300);
  r.noteOperatorMessage('garden', 'status?', T0 + 600);
  assert.equal(r.broadcasts.length, 1);
  assert.deepEqual([...r.broadcasts[0].rooms].sort(), ['garden', 'lobby', 'ops']);
  assert.equal(r.broadcasts[0].at, T0);
  r.noteOperatorMessage('lobby', 'other', T0 + 5000);
  assert.equal(r.broadcasts.length, 1);
  // And it counts for the rule.
  assert.ok(r.offer({ kind: 'room', room: 'ops', from: 'Vega', id: 9, body: 'green' }, 'Operator', T0 + 1000));
});

test('old broadcasts are forgotten once their window has passed', () => {
  const r = new Replies();
  r.noteBroadcast(['lobby'], T0);
  r.noteBroadcast(['ops'], T0 + REPLY_WINDOW_MS + 1);
  assert.deepEqual(r.broadcasts.map(b => b.rooms[0]), ['ops']);
});

test('the first line is cut and marked', () => {
  assert.equal(firstLine('one\ntwo'), 'one…');
  assert.equal(firstLine('  short  '), 'short');
  assert.equal(firstLine('x'.repeat(100), 10), 'xxxxxxxxxx…');
  assert.equal(firstLine('cut already…'), 'cut already…');
  assert.equal(firstLine(null), '');
});

test('an envelope rises from the sender to the Operator, then drops into the tray', () => {
  const from = { x: 0, y: 100 }, op = { x: 100, y: 100 }, tray = { x: 100, y: 300 };
  assert.deepEqual(flightPoint(0, from, op, tray), from);
  const mid = flightPoint(0.375, from, op, tray);
  assert.equal(mid.x, 50);
  assert.ok(mid.y < 100, 'it arcs up');
  assert.deepEqual(flightPoint(0.75, from, op, tray), { x: 100, y: 100 });
  assert.deepEqual(flightPoint(1, from, op, tray), tray);
  assert.deepEqual(flightPoint(2, from, op, tray), tray, 'clamped');
  assert.deepEqual(flightPoint(1, from, null, tray), tray, 'no Operator on screen: straight to the tray');
});
