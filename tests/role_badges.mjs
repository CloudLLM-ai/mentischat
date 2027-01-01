// Run with node --test tests/role_badges.mjs. Compact role badges, their pixel-theme hover/focus/tap
// overlays (with Escape dismissal, viewport clamping and dialog top-layer hosting), plain-member
// omission, and the dashboard's Rooms and Mail unread nav badges.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import { INSIGNIA, insigniaCells, insigniaSvg } from '../src/dashboard_static/world/leaders.js';
import * as roleaction from '../src/dashboard_static/world/roleaction.js';
import * as leaders from '../src/dashboard_static/world/leaders.js';

const { agentRoomStanding, bindRoleTips, roleBadges, roleOverlayText, roleTipPosition } = roleaction;
const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
// The pages load ui/agents.js before the World; the overlays read the Stadium's title from it.
globalThis.MentisAgents = MentisAgents;
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

const EMOJI = /\p{Extended_Pictographic}/u;

test('each badge kind has plain-text one-or-two-line overlay copy with no emoji', () => {
  const chief = roleOverlayText('chief_of_staff');
  assert.match(chief, /Chief of Staff/);
  assert.match(chief, /appointed by the operator/);
  assert.match(chief, /Leaders and Members/);

  const lead = roleOverlayText('lead');
  assert.match(lead, /Leader/);
  assert.match(lead, /granted by the operator or a Chief of Staff/);
  assert.match(lead, /Leaders-League Stadium/);

  const op = roleOverlayText('operator');
  assert.match(op, /Operator \(Conductor\)/);
  assert.match(op, /signed, unencrypted room/);
  assert.match(op, /cannot be removed/);

  const adminMany = roleOverlayText('admin', { rooms: ['ops', 'studio', 'qa'], other: 2 });
  assert.match(adminMany, /Admin of ops, studio, qa \(participant in 2 other rooms\)/);
  assert.match(adminMany, /granted by the operator or a room admin/);
  assert.match(adminMany, /invite, kick, ban, promote, demote and pause/);

  const adminOne = roleOverlayText('admin', { room: 'ops' });
  assert.match(adminOne, /Admin of ops/);
  assert.match(adminOne, /pause this room/);

  const partMany = roleOverlayText('participant', { count: 3 });
  assert.match(partMany, /Participant in 3 rooms/);
  assert.match(partMany, /read and post/);

  const partOne = roleOverlayText('participant', { room: 'lobby' });
  assert.match(partOne, /Participant in lobby/);

  for (const text of [chief, lead, op, adminMany, adminOne, partMany, partOne]) {
    assert.ok(!EMOJI.test(text), `no emoji in: ${text}`);
    assert.ok(text.split('\n').length <= 2, `at most two lines: ${text}`);
  }
});

test('roleBadges produces compact insignia with count when admin of 2+ rooms, and nothing for a plain member', () => {
  assert.deepEqual(roleBadges({ role: 'member', adminRooms: [], otherRooms: 3 }), [], 'plain member gets no badges');
  assert.deepEqual(roleBadges({ role: 'member', roomRole: 'participant', room: 'lobby' }), [], 'plain room participant gets no badges');

  const chief = roleBadges({ role: 'chief_of_staff', adminRooms: [], otherRooms: 1 });
  assert.deepEqual(chief.map(b => [b.id, b.icon, b.count]), [['chief_of_staff', 'headset', null]]);

  const leadOneAdmin = roleBadges({ role: 'lead', adminRooms: ['ops'], otherRooms: 0 });
  assert.deepEqual(leadOneAdmin.map(b => [b.id, b.icon, b.count]), [
    ['lead', 'hat', null],
    ['admin', 'badge', null],
  ]);

  const leadThreeAdmin = roleBadges({ role: 'lead', adminRooms: ['alpha', 'ops', 'studio'], otherRooms: 1 });
  assert.deepEqual(leadThreeAdmin.map(b => [b.id, b.icon, b.count]), [
    ['lead', 'hat', null],
    ['admin', 'badge', 3],
  ]);
  assert.equal(leadThreeAdmin[1].label, 'Admin in 3 rooms');
  assert.match(leadThreeAdmin[1].tip, /Admin of alpha, ops, studio \(participant in 1 other room\)/);

  const op = roleBadges({ operator: true, role: 'lead', adminRooms: ['ops'] });
  assert.deepEqual(op.map(b => [b.id, b.icon, b.count]), [['operator', 'operator', null]]);
});

test('agentRoomStanding handles both World Map rooms and dashboard overview arrays', () => {
  const mapRooms = new Map([
    ['studio', { name: 'Studio', members: ['Vega', 'Rigel'], admins: ['VEGA'] }],
    ['alpha', { name: 'alpha', members: ['vega'], admins: ['vega'] }],
    ['lobby', { name: 'lobby', members: ['vega', 'Rigel'], admins: ['Operator'] }],
  ]);
  assert.deepEqual(agentRoomStanding(mapRooms, 'Vega'), { admin: ['alpha', 'Studio'], other: 1 });
  assert.deepEqual(agentRoomStanding(mapRooms, 'Rigel'), { admin: [], other: 2 });

  const arrRooms = [
    { room: 'Studio', members: [{ agent: 'Vega', role: 'admin' }, { agent: 'Rigel', role: 'participant' }] },
    { room: 'alpha', members: [{ agent: 'vega', role: 'admin' }] },
    { room: 'lobby', members: [{ agent: 'vega', role: 'participant' }, { agent: 'Operator', role: 'operator' }] },
  ];
  assert.deepEqual(agentRoomStanding(arrRooms, 'Vega'), { admin: ['alpha', 'Studio'], other: 1 });
  assert.deepEqual(agentRoomStanding(arrRooms, 'Operator'), { admin: [], other: 0 });
});

test('all four insignia icons (headset, hat, badge, operator) render crisp 9x7 SVGs with no emoji', () => {
  assert.deepEqual(Object.keys(INSIGNIA).sort(), ['badge', 'hat', 'headset', 'operator']);
  for (const kind of Object.keys(INSIGNIA)) {
    const cells = insigniaCells(kind);
    assert.deepEqual([cells.width, cells.height], [9, 7]);
    const svg = insigniaSvg(kind);
    assert.match(svg, /^<svg class="role-insignia" width="18" height="14" viewBox="0 0 9 7" shape-rendering="crispEdges" aria-hidden="true">/);
    assert.match(svg, /fill="#[0-9a-f]{6}"/);
    assert.ok(!EMOJI.test(svg));
  }
  assert.equal(insigniaSvg('unknown'), '');
});

test('roleTipPosition clamps inside phone viewports and flips below when near the top', () => {
  const topLeft = roleTipPosition({ left: 2, top: 4, bottom: 22, width: 24 }, 220, 60, 320, 568);
  assert.equal(topLeft.left, 8);
  assert.ok(topLeft.top >= 32, 'flips below when too close to top');

  const bottomRight = roleTipPosition({ left: 290, top: 530, bottom: 550, width: 24 }, 220, 60, 320, 568);
  assert.equal(bottomRight.left, 92);
  assert.ok(bottomRight.left + 220 <= 312);
  assert.ok(bottomRight.top + 60 <= 530);
});

test('standalone bindRoleTips opens on focus/hover/tap, dismisses on Escape and outside tap, and moves into open dialogs', () => {
  const handlers = {};
  const body = { children: [], appendChild(n) { n.parentNode = this; this.children.push(n); } };
  const dialog = { children: [], appendChild(n) { n.parentNode = this; this.children.push(n); } };
  const tip = { hidden: true, style: {}, offsetWidth: 180, offsetHeight: 48, parentNode: body };
  const root = {
    body,
    documentElement: { clientWidth: 320, clientHeight: 568 },
    addEventListener(name, fn) { handlers[name] = fn; },
  };
  const badge = {
    hidden: false,
    dataset: { roleTip: roleOverlayText('lead') },
    closest: sel => (sel === '[data-role-tip]' ? badge : sel === 'dialog[open]' ? dialog : null),
    getBoundingClientRect: () => ({ left: 260, top: 120, bottom: 140, width: 24 }),
  };

  bindRoleTips(root, tip);

  // Keyboard focus opens the overlay and moves it into the open modal dialog.
  handlers.focusin({ target: badge });
  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, roleOverlayText('lead'));
  assert.equal(tip.parentNode, dialog);
  assert.equal(tip.style.left, '132px', 'clamped to phone width');

  // Escape closes the overlay and stops propagation so underlying cards/dialogs stay open.
  let prevented = false, stopped = false;
  handlers.keydown({ key: 'Escape', preventDefault() { prevented = true; }, stopPropagation() { stopped = true; } });
  assert.equal(tip.hidden, true);
  assert.equal(prevented, true);
  assert.equal(stopped, true);

  // Second Escape when already closed does not intercept anything.
  prevented = false; stopped = false;
  handlers.keydown({ key: 'Escape', preventDefault() { prevented = true; }, stopPropagation() { stopped = true; } });
  assert.equal(prevented, false);
  assert.equal(stopped, false);

  // Touch tap shows, tapping elsewhere hides.
  handlers.pointerdown({ target: badge, pointerType: 'touch' });
  assert.equal(tip.hidden, false);
  handlers.pointerdown({ target: { closest: () => null, matches: () => false }, pointerType: 'touch' });
  assert.equal(tip.hidden, true);
});

test('dashboard index.html renders role badges on agent cards, hides badges for plain members, and wires nav unread badges and Escape', () => {
  const els = new Map();
  const handlers = {};
  const tip = { id: 'role-tip', hidden: true, style: {}, offsetWidth: 160, offsetHeight: 40 };
  const makeEl = id => {
    const attrs = {};
    return {
      id,
      hidden: true,
      dataset: {},
      style: {},
      parentElement: { attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, removeAttribute(k) { delete this.attrs[k]; } },
      setAttribute(k, v) { attrs[k] = v; if (k === 'data-role-tip') this.dataset.roleTip = v; },
      removeAttribute(k) { delete attrs[k]; if (k === 'data-role-tip') delete this.dataset.roleTip; },
      getAttribute(k) { return attrs[k]; },
      addEventListener() {},
      querySelectorAll() { return []; },
    };
  };
  const doc = {
    body: { classList: { contains: () => false }, appendChild() {} },
    documentElement: { clientWidth: 375, clientHeight: 667 },
    querySelector: () => null,
    getElementById: id => {
      if (id === 'role-tip') return tip;
      if (!els.has(id)) els.set(id, makeEl(id));
      return els.get(id);
    },
    addEventListener(name, fn) { (handlers[name] ??= []).push(fn); },
  };
  const context = vm.createContext({
    document: doc,
    window: { addEventListener() {} },
    location: {},
    setInterval() {},
    fetch: () => new Promise(() => {}),
    MentisAgents,
    localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  context.__role = roleaction;
  context.__leaders = leaders;
  vm.runInContext('ROLE = __role; LEADERS = __leaders;', context);

  // Dashboard HTML includes the permanent role-tip tooltip and yellow unread nav badges.
  assert.match(html, /<div id="role-tip" class="role-tip" role="tooltip" hidden><\/div>/);
  assert.match(html, /class="badge badge-yellow nav-count" id="rooms-count" hidden aria-describedby="role-tip"/);
  assert.match(html, /class="badge badge-yellow nav-count" id="mail-count" hidden aria-describedby="role-tip"/);

  // Set overview first so isMe() knows the operator name when counting unread room posts.
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: { operator: { name: 'Operator' } },
    agentsTotal: 3,
    rooms: [
      { room: 'alpha', members: [{ agent: 'Operator', role: 'operator', unread: 1 }, { agent: 'Vega', role: 'admin' }, { agent: 'Rigel', role: 'participant' }] },
      { room: 'ops', members: [{ agent: 'Vega', role: 'admin' }] },
    ],
    agents: [
      { name: 'Chief', role: 'chief_of_staff', rooms: 0, queued: 0, seenSecsAgo: 5 },
      { name: 'Vega', role: 'lead', rooms: 2, queued: 0, seenSecsAgo: 5 },
      { name: 'Rigel', role: 'member', rooms: 1, queued: 0, seenSecsAgo: 5 },
    ],
  };

  // Nav badges: singular and plural labels + overlays.
  context.showTotals({ ...state.overview, unread: 0, you: { name: 'Operator', direct: 1 } });
  assert.match(els.get('rooms-count').innerHTML, /aria-hidden="true">1</);
  assert.equal(els.get('rooms-count').dataset.roleTip, '1 unread room post');
  assert.equal(els.get('rooms-count').parentElement.attrs['aria-describedby'], 'role-tip');
  assert.match(els.get('mail-count').innerHTML, /aria-hidden="true">1</);
  assert.equal(els.get('mail-count').dataset.roleTip, '1 unread direct message');

  // Keyboard focus on the Rooms nav link opens the unread overlay; Escape closes it.
  const navLink = {
    matches: sel => sel === '.nav-links a',
    closest: () => null,
    querySelector: sel => (sel === '.nav-count[data-role-tip]:not([hidden])' ? els.get('rooms-count') : null),
  };
  els.get('rooms-count').getBoundingClientRect = () => ({ left: 100, top: 200, bottom: 220, width: 60 });
  for (const fn of handlers.focusin || []) fn({ target: navLink });
  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, '1 unread room post');
  for (const fn of handlers.keydown || []) fn({ key: 'Escape', target: navLink, preventDefault() {}, stopPropagation() {} });
  assert.equal(tip.hidden, true);

  // Agent cards: Chief gets headset, Leader+2-room-admin gets hat + star with count 2, plain member gets none.
  const chiefCard = context.partyMember(state.overview.agents[0]);
  const leadCard = context.partyMember(state.overview.agents[1]);
  const memberCard = context.partyMember(state.overview.agents[2]);
  assert.match(chiefCard, /role-badge-chief_of_staff/);
  assert.match(leadCard, /role-badge-lead/);
  assert.match(leadCard, /role-badge-admin[\s\S]*?<span class="role-badge-count" aria-hidden="true">2<\/span>/);
  assert.doesNotMatch(memberCard, /role-badge/, 'plain member card shows nothing extra');
});

test('H1: bindRoleTips restores #role-tip to body on hide and recreates it if a dialog removes it', () => {
  const handlers = {};
  const body = {
    children: [],
    appendChild(n) {
      if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
      n.parentNode = this;
      n.isConnected = true;
      this.children.push(n);
    },
  };
  const dialog = {
    open: true,
    children: [],
    appendChild(n) {
      if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
      n.parentNode = this;
      n.isConnected = true;
      this.children.push(n);
    },
    remove() {
      this.open = false;
      for (const c of this.children) c.isConnected = false;
    },
  };
  const makeTip = () => ({
    id: 'role-tip', hidden: true, style: {}, offsetWidth: 160, offsetHeight: 40,
    parentNode: null, isConnected: false,
    setAttribute(k, v) { this[k] = v; },
  });
  const tip = makeTip();
  body.appendChild(tip);
  const root = {
    body,
    documentElement: { clientWidth: 400, clientHeight: 600 },
    getElementById(id) {
      if (id !== 'role-tip') return null;
      return [...body.children, ...(dialog.open ? dialog.children : [])].find(n => n.id === id && n.isConnected) || null;
    },
    createElement: () => makeTip(),
    addEventListener(name, fn) { handlers[name] = fn; },
  };
  const modalBadge = {
    hidden: false, isConnected: true,
    dataset: { roleTip: roleOverlayText('lead') },
    closest: sel => (sel === '[data-role-tip]' ? modalBadge : sel === 'dialog[open]' ? dialog : null),
    getBoundingClientRect: () => ({ left: 100, top: 100, bottom: 120, width: 24 }),
  };
  const pageBadge = {
    hidden: false, isConnected: true,
    dataset: { roleTip: roleOverlayText('chief_of_staff') },
    closest: sel => (sel === '[data-role-tip]' ? pageBadge : null),
    getBoundingClientRect: () => ({ left: 80, top: 200, bottom: 220, width: 24 }),
  };

  const hide = bindRoleTips(root, tip);

  // Focusing a badge inside the open dialog moves #role-tip into the dialog; hiding moves it back to body.
  handlers.focusin({ target: modalBadge });
  assert.equal(tip.parentNode, dialog);
  hide();
  assert.equal(tip.hidden, true);
  assert.equal(tip.parentNode, body, '#role-tip returns to body on hide');

  // Even if the dialog is torn down while #role-tip is inside it, the next badge recovers #role-tip on body.
  handlers.focusin({ target: modalBadge });
  assert.equal(tip.parentNode, dialog);
  dialog.remove();
  assert.equal(root.getElementById('role-tip'), null, 'dialog removal took the old tip with it');
  handlers.focusin({ target: pageBadge });
  const recovered = root.getElementById('role-tip');
  assert.ok(recovered, 'recreated #role-tip on body');
  assert.equal(recovered.parentNode, body);
  assert.equal(recovered.hidden, false);
  assert.equal(recovered.textContent, roleOverlayText('chief_of_staff'));
});

test('H1 & M2: dashboard index.html restores/recreates #role-tip and clears it on redraw, route, unread=0, and detached target', () => {
  const els = new Map();
  const handlers = {};
  const winHandlers = {};
  const body = {
    children: [],
    classList: { contains: () => false, toggle() {} },
    appendChild(n) {
      if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
      n.parentNode = this;
      n.isConnected = true;
      this.children.push(n);
    },
  };
  const dialog = {
    open: true,
    children: [],
    appendChild(n) {
      if (n.parentNode?.children) n.parentNode.children = n.parentNode.children.filter(c => c !== n);
      n.parentNode = this;
      n.isConnected = true;
      this.children.push(n);
    },
    remove() {
      this.open = false;
      for (const c of this.children) c.isConnected = false;
    },
  };
  const makeTip = () => ({
    id: 'role-tip', hidden: true, style: {}, offsetWidth: 160, offsetHeight: 40,
    parentNode: null, isConnected: false,
    setAttribute(k, v) { this[k] = v; },
  });
  let tip = makeTip();
  body.appendChild(tip);

  const makeEl = id => {
    const attrs = {};
    return {
      id, hidden: true, isConnected: true, dataset: {}, style: {},
      parentElement: { attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, removeAttribute(k) { delete this.attrs[k]; } },
      setAttribute(k, v) { attrs[k] = v; if (k === 'data-role-tip') this.dataset.roleTip = v; },
      removeAttribute(k) { delete attrs[k]; if (k === 'data-role-tip') delete this.dataset.roleTip; },
      getAttribute(k) { return attrs[k]; },
      addEventListener() {},
      querySelectorAll() { return []; },
      contains() { return false; },
    };
  };
  const doc = {
    body,
    activeElement: body,
    documentElement: { clientWidth: 400, clientHeight: 600 },
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: () => makeTip(),
    getElementById: id => {
      if (id === 'role-tip') {
        const live = [...body.children, ...(dialog.open ? dialog.children : [])].find(n => n.id === 'role-tip' && n.isConnected);
        if (live) tip = live;
        return live || null;
      }
      if (!els.has(id)) els.set(id, makeEl(id));
      return els.get(id);
    },
    addEventListener(name, fn) { (handlers[name] ??= []).push(fn); },
  };
  const context = vm.createContext({
    document: doc,
    window: { addEventListener(name, fn) { (winHandlers[name] ??= []).push(fn); } },
    location: { hash: '#overview', pathname: '/dashboard/', search: '' },
    setInterval() {},
    fetch: () => new Promise(() => {}),
    MentisAgents,
    localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  context.__role = roleaction;
  context.__leaders = leaders;
  vm.runInContext('ROLE = __role; LEADERS = __leaders;', context);

  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: { operator: { name: 'Operator' } },
    agentsTotal: 1,
    rooms: [{ room: 'ops', members: [{ agent: 'Operator', role: 'operator', unread: 1 }] }],
    agents: [{ name: 'Vega', role: 'lead', rooms: 1, queued: 0, seenSecsAgo: 5 }],
  };

  // 1. Reparenting into a dialog returns to body on hide, and recovers if dialog is removed.
  const modalBadge = {
    hidden: false, isConnected: true,
    dataset: { roleTip: roleOverlayText('lead') },
    closest: sel => (sel === '[data-role-tip]' ? modalBadge : sel === 'dialog[open]' ? dialog : null),
    getBoundingClientRect: () => ({ left: 100, top: 100, bottom: 120, width: 24 }),
  };
  const pageBadge = {
    hidden: false, isConnected: true,
    dataset: { roleTip: roleOverlayText('chief_of_staff') },
    closest: sel => (sel === '[data-role-tip]' ? pageBadge : null),
    getBoundingClientRect: () => ({ left: 80, top: 200, bottom: 220, width: 24 }),
  };
  for (const fn of handlers.pointerover || []) fn({ target: modalBadge, relatedTarget: null, pointerType: 'mouse' });
  assert.equal(tip.parentNode, dialog);
  doc.__hideRoleTip();
  assert.equal(tip.hidden, true);
  assert.equal(tip.parentNode, body, 'hide restores #role-tip to body');

  for (const fn of handlers.pointerover || []) fn({ target: modalBadge, relatedTarget: null, pointerType: 'mouse' });
  dialog.remove();
  assert.equal(doc.getElementById('role-tip'), null);
  for (const fn of handlers.pointerover || []) fn({ target: pageBadge, relatedTarget: null, pointerType: 'mouse' });
  assert.ok(doc.getElementById('role-tip'), 'recreated #role-tip after dialog wipe');
  assert.equal(tip.parentNode, body);
  assert.equal(tip.hidden, false);

  // 2. redraw() dismisses a hovered badge's tooltip and does not swallow Escape afterwards.
  context.redraw();
  assert.equal(tip.hidden, true, 'redraw hides #role-tip');
  let prevented = false, stopped = false;
  for (const fn of handlers.keydown || []) {
    fn({ key: 'Escape', target: body, preventDefault() { prevented = true; }, stopPropagation() { stopped = true; } });
  }
  assert.equal(prevented, false, 'Escape not swallowed after redraw');
  assert.equal(stopped, false);

  // 3. route() (hashchange view switch) dismisses #role-tip.
  for (const fn of handlers.pointerover || []) fn({ target: pageBadge, relatedTarget: null, pointerType: 'mouse' });
  assert.equal(tip.hidden, false);
  context.location.hash = '#agents';
  context.route();
  assert.equal(tip.hidden, true, 'route hides #role-tip');

  // 4. showTotals() hides #role-tip when an active unread badge updates or drops to 0.
  context.showTotals({ ...state.overview, unread: 1, you: { name: 'Operator', direct: 0 } });
  const roomsBadge = els.get('rooms-count');
  roomsBadge.closest = sel => (sel === '[data-role-tip]' ? roomsBadge : null);
  roomsBadge.getBoundingClientRect = () => ({ left: 40, top: 120, bottom: 140, width: 50 });
  for (const fn of handlers.pointerover || []) fn({ target: roomsBadge, relatedTarget: null, pointerType: 'mouse' });
  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, '1 unread room post');
  context.showTotals({
    ...state.overview, unread: 2, you: { name: 'Operator', direct: 0 },
    rooms: [{ room: 'ops', members: [{ agent: 'Operator', role: 'operator', unread: 2 }] }],
  });
  assert.equal(tip.hidden, true, 'unread count changing while hovered hides stale #role-tip');
  for (const fn of handlers.pointerover || []) fn({ target: roomsBadge, relatedTarget: null, pointerType: 'mouse' });
  assert.equal(tip.hidden, false);
  assert.equal(tip.textContent, '2 unread room posts');
  context.showTotals({
    ...state.overview, unread: 0, you: { name: 'Operator', direct: 0 },
    rooms: [{ room: 'ops', members: [{ agent: 'Operator', role: 'operator', unread: 0 }] }],
  });
  assert.equal(tip.hidden, true, 'unread dropping to 0 hides active #role-tip');

  // 5. If an active target is detached or hidden directly, Escape does not swallow and scroll hides.
  const detached = {
    hidden: false, isConnected: true,
    dataset: { roleTip: 'Stale badge' },
    closest: sel => (sel === '[data-role-tip]' ? detached : null),
    getBoundingClientRect: () => ({ left: 80, top: 200, bottom: 220, width: 24 }),
  };
  for (const fn of handlers.pointerover || []) fn({ target: detached, relatedTarget: null, pointerType: 'mouse' });
  assert.equal(tip.hidden, false);
  detached.isConnected = false;
  prevented = false; stopped = false;
  for (const fn of handlers.keydown || []) {
    fn({ key: 'Escape', target: body, preventDefault() { prevented = true; }, stopPropagation() { stopped = true; } });
  }
  assert.equal(tip.hidden, true, 'detached target clears tooltip on Escape');
  assert.equal(prevented, false, 'detached target does not swallow Escape');
  assert.equal(stopped, false);

  detached.isConnected = true;
  for (const fn of handlers.focusin || []) fn({ target: detached });
  doc.activeElement = detached;
  assert.equal(tip.hidden, false);
  detached.hidden = true;
  for (const fn of winHandlers.scroll || []) fn();
  assert.equal(tip.hidden, true, 'scroll hides tooltip when active target became hidden');
});

test('H1 & M2: WorldView.closeCard and WorldView.dispose use __hideRoleTip and restore #role-tip to body', () => {
  const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.match(viewSource, /closeCard\(\)[\s\S]*?__hideRoleTip/);
  assert.match(viewSource, /dispose\(\)[\s\S]*?__hideRoleTip/);
  assert.match(viewSource, /dispose\(\)[\s\S]*?role-tip[\s\S]*?appendChild/);
});

test('L2: rendered .role-badge elements carry per-agent data-key so focus follows the agent across redraws', () => {
  const body = { tagName: 'BODY', classList: { contains: () => false, toggle() {} }, appendChild() {} };
  let appControls = [], tableControls = [], written = '';
  const allControls = () => [...appControls, ...tableControls];
  const parseControls = markup => [...markup.matchAll(/<(button|a|span)\b([^>]*)>/g)]
    .filter(([, tag, rest]) => tag === 'button' || /\s(href|tabindex)=/.test(rest))
    .map(([, tag, rest]) => {
      const attrs = Object.fromEntries([...rest.matchAll(/([a-z][\w-]*)(?:="([^"]*)")?/g)].map(m => [m[1], m[2] ?? '']));
      return {
        tagName: tag.toUpperCase(), id: attrs.id ?? '', attrs,
        dataset: Object.fromEntries(Object.entries(attrs).filter(([k]) => k.startsWith('data-'))
          .map(([k, v]) => [k.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase()), v])),
        getAttribute: name => attrs[name] ?? null,
        closest: () => null,
        focus() { doc.activeElement = this; },
      };
    });
  const agentsTable = {
    get innerHTML() { return ''; },
    set innerHTML(v) {
      if (tableControls.includes(doc.activeElement)) doc.activeElement = body;
      tableControls = parseControls(v);
    },
  };
  const app = {
    addEventListener() {},
    get innerHTML() { return written; },
    set innerHTML(v) {
      written = v;
      if (allControls().includes(doc.activeElement)) doc.activeElement = body;
      appControls = parseControls(v);
      tableControls = [];
    },
    querySelectorAll: () => allControls(),
    contains: el => allControls().includes(el),
  };
  const els = new Map([['app', app], ['agents-table', agentsTable]]);
  const tip = { id: 'role-tip', hidden: true, style: {}, offsetWidth: 120, offsetHeight: 30 };
  const doc = {
    body, activeElement: body,
    documentElement: { clientWidth: 800, clientHeight: 600 },
    querySelector: () => null,
    querySelectorAll: () => [],
    getElementById: id => (id === 'role-tip' ? tip : els.get(id) ?? { hidden: true, dataset: {}, style: {}, addEventListener() {}, querySelectorAll: () => [] }),
    addEventListener() {},
  };
  const context = vm.createContext({
    document: doc, window: { addEventListener() {} }, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), MentisAgents, localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  context.__role = roleaction;
  context.__leaders = leaders;
  vm.runInContext('ROLE = __role; LEADERS = __leaders;', context);

  const state = vm.runInContext('state', context);
  state.view = 'agents';
  state.agents.layout = 'table';
  state.overview = {
    dashboard: { operator: { name: 'Operator' } },
    agentsTotal: 2,
    rooms: [],
    agents: [
      { name: 'Alice', role: 'lead', rooms: 0, queued: 0, seenSecsAgo: 5 },
      { name: 'Bob', role: 'lead', rooms: 0, queued: 0, seenSecsAgo: 10 },
    ],
  };
  context.renderAgents();
  const badges = allControls().filter(c => c.attrs.class?.includes('role-badge'));
  assert.equal(badges.length, 2);
  assert.notEqual(context.focusKey(badges[0]), context.focusKey(badges[1]), 'two Leader badges have distinct focusKeys');
  assert.equal(badges[1].dataset.key, 'badge:bob:lead');

  // Focus Bob's Leader badge, then drop Alice above Bob and redraw: focus stays on Bob's badge.
  badges[1].focus();
  state.overview.agents = [{ name: 'Bob', role: 'lead', rooms: 0, queued: 0, seenSecsAgo: 10 }];
  context.redraw();
  assert.equal(doc.activeElement.dataset.key, 'badge:bob:lead', 'focus stays on Bob after Alice leaves');
});
