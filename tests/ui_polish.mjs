// Run with node --test tests/ui_polish.mjs. Layout fixes found in the 0.12.14 release screenshots,
// checked against the real style sheets with a small cascade resolver: the World hall Manage dialog
// draws each role badge as the same compact chip as the agent cards, inline after the name; the
// dashboard's nav unread badge stays inside the side menu (abbreviated past two digits, with the full
// number in its overlay); and dialog titles wrap long unbroken names instead of overflowing.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { roomControls, RoomPanel } from '../src/dashboard_static/world/roompanel.js';

const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
const worldCss = read('../src/dashboard_static/world/world.css');
const themeCss = read('../src/dashboard_static/ui/theme.css');
const html = read('../src/dashboard_static/index.html');
const script = html.split('<script>')[1].split('</script>')[0];

/**
 * The top-level style rules of `css` as `[{ selectors, decls, order }]`. Rules inside at-rule blocks
 * (`@media`, `@keyframes`, ...) are left out: the checks here are about the default layout.
 */
function rules(css) {
  const src = css.replace(/\/\*[\s\S]*?\*\//g, '');
  const out = [];
  let i = 0;
  while (i < src.length) {
    const open = src.indexOf('{', i);
    if (open < 0) break;
    const head = src.slice(i, open).trim();
    // Find the matching close brace.
    let depth = 1, j = open + 1;
    while (j < src.length && depth) { if (src[j] === '{') depth++; else if (src[j] === '}') depth--; j++; }
    if (!head.startsWith('@')) {
      const decls = {};
      for (const d of src.slice(open + 1, j - 1).split(';')) {
        const k = d.indexOf(':');
        if (k > 0) decls[d.slice(0, k).trim()] = d.slice(k + 1).trim();
      }
      out.push({ selectors: head.split(',').map(s => s.trim()).filter(Boolean), decls, order: out.length });
    }
    i = j;
  }
  return out;
}

/** A compound selector (`span.a.b#id`) as `{ tag, classes, id }`, or null when it has pseudo-classes or attributes. */
function compound(text) {
  if (/[:[]/.test(text)) return null;
  const tag = text.match(/^[a-z][a-z0-9-]*|^\*/i)?.[0];
  return {
    tag: tag === '*' ? undefined : tag,
    classes: [...text.matchAll(/\.([\w-]+)/g)].map(m => m[1]),
    id: text.match(/#([\w-]+)/)?.[1],
  };
}

const fits = (c, node) => (!c.tag || c.tag === node.tag) && (!c.id || c.id === node.id) && c.classes.every(k => node.classes.includes(k));

/** Whether `selector` (descendant and child combinators only) matches the last node of `path`, or its specificity. */
function matches(selector, path) {
  const parts = selector.replace(/\s*>\s*/g, ' > ').split(/\s+/);
  const steps = [];
  for (let k = parts.length - 1; k >= 0; k--) {
    if (parts[k] === '>') continue;
    const c = compound(parts[k]);
    if (!c) return null;
    steps.push({ c, child: parts[k - 1] === '>' });
  }
  const at = (s, p) => {
    if (s === steps.length) return true;
    if (!fits(steps[s].c, path[p])) return false;
    if (s + 1 === steps.length) return true;
    if (steps[s].child) return p > 0 && at(s + 1, p - 1);
    for (let q = p - 1; q >= 0; q--) if (at(s + 1, q)) return true;
    return false;
  };
  if (!at(0, path.length - 1)) return null;
  const cs = steps.map(s => s.c);
  return [cs.filter(c => c.id).length, cs.reduce((n, c) => n + c.classes.length, 0), cs.filter(c => c.tag).length];
}

/** Whether cascade key `a` (specificity, then source order) wins over `b`. */
function later(a, b) {
  const i = a.findIndex((v, k) => v !== b[k]);
  return i >= 0 && a[i] > b[i];
}

/** The value `prop` gets on the last node of `path` from the rules of `css` (no inheritance), or undefined. */
function computed(css, path, prop) {
  let best = null;
  for (const rule of rules(css)) {
    if (!(prop in rule.decls)) continue;
    for (const sel of rule.selectors) {
      const spec = matches(sel, path);
      if (!spec) continue;
      const key = [...spec, rule.order];
      if (!best || later(key, best.key)) best = { key, value: rule.decls[prop] };
    }
  }
  return best?.value;
}

/** The value an inherited `prop` (such as overflow-wrap) gets on the last node of `path`: its own, or its nearest ancestor's. */
function inherited(css, path, prop) {
  for (let n = path.length; n > 0; n--) {
    const value = computed(css, path.slice(0, n), prop);
    if (value !== undefined) return value;
  }
  return undefined;
}

/** The rules of the dashboard's wide-screen block (`@media (min-width: 1100px)`) off the title screen. */
function desktop(css) {
  const start = css.indexOf('@media (min-width: 1100px)');
  assert.ok(start >= 0, 'the wide-screen block exists');
  const open = css.indexOf('{', start);
  let depth = 1, j = open + 1;
  while (depth) { if (css[j] === '{') depth++; else if (css[j] === '}') depth--; j++; }
  return css.slice(open + 1, j - 1).replaceAll('body:not(.title-screen) ', '');
}

/** A node for `computed`: `'span.a.b'` or `'strong#id'`. */
const node = text => {
  const c = compound(text);
  return { tag: c.tag, classes: c.classes, id: c.id };
};

/** Whether a `flex` value lets the item grow past its content (a positive grow factor or basis). */
function grows(flex) {
  if (flex === undefined || flex === 'none') return false;
  const [grow] = flex.split(/\s+/);
  return Number(grow) > 0;
}

test('the cascade resolver picks the most specific, then the last, matching rule', () => {
  const css = '.a span { flex: 1; } .b > span { flex: 2; } .a .b > span.c { flex: 3; } @media (x) { span { flex: 9; } }';
  const path = ['div.a', 'div.b', 'span'].map(node);
  assert.equal(computed(css, path, 'flex'), '2');
  assert.equal(computed(css, [...path.slice(0, 2), node('span.c')], 'flex'), '3');
  assert.equal(computed(css, ['div.a', 'p', 'span'].map(node), 'flex'), '1');
  assert.equal(computed(css, ['div', 'span'].map(node), 'flex'), undefined, 'at-rule blocks are left out');
  assert.equal(computed('x:hover span { flex: 4; }', ['x', 'span'].map(node), 'flex'), undefined);
});

// The hall Manage dialog's Chatroom Management row for an admin: dialog > fieldset > section > row.
const ROW = ['dialog.w3d-room', 'fieldset', 'section.w3d-room-section', 'div.w3d-room-row'];
const WHO = [...ROW, 'span.w3d-room-who'];

test('in the hall Manage dialog a role badge is a compact chip inline after the name, not a wide strip', () => {
  const chip = [...WHO, 'span.role-badges.w3d-role-badges', 'span.role-badge.w3d-role-badge.role-badge-admin'].map(node);
  const group = chip.slice(0, -1);
  const name = [...WHO, 'span'].map(node);
  // The name-and-badges cell takes the row's free space; what is inside it keeps its own width.
  assert.ok(grows(computed(worldCss, WHO.map(node), 'flex')), 'the name cell fills the row beside the buttons');
  for (const [what, path] of [['the badge group', group], ['the chip', chip], ['the name', name]]) {
    const flex = computed(worldCss, path, 'flex');
    assert.ok(!grows(flex), `${what} keeps its own width inside the name cell (flex: ${flex})`);
    assert.notEqual(computed(worldCss, path, 'flex-basis'), '135px', `${what} has no wide basis`);
  }
  // A text cell straight in a row (the kick/ban question, a banned name) still shares the row.
  assert.ok(grows(computed(worldCss, [...ROW, 'span'].map(node), 'flex')));
  // A long agent name wraps inside the cell instead of pushing the badge off the row.
  assert.equal(inherited(worldCss, name, 'overflow-wrap'), 'anywhere');
});

test('the Manage row markup is the agent card chip: name, then the badges, in one cell', t => {
  class FakeElement {
    children = [];
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    setAttribute(k, v) { this[k] = v; }
    getAttribute(k) { return this[k]; }
    addEventListener(k, fn) { this[k] = fn; }
    showModal() {}
    contains() { return false; }
    focus() {}
    get elements() { return []; }
    all() { return this.children.flatMap(c => (c instanceof FakeElement ? [c, ...c.all()] : [])); }
  }
  globalThis.document = { createElement: tag => Object.assign(new FakeElement(), { tagName: tag.toUpperCase() }) };
  t.after(() => { delete globalThis.document; });
  const panel = new RoomPanel(new FakeElement(), null);
  panel.render(roomControls({
    dashboard: { operator: { name: 'Conductor' } },
    agents: [{ name: 'Aria', fingerprint: true, role: 'chief_of_staff' }],
    rooms: [{ room: 'ops', signed: true, members: [{ agent: 'conductor', role: 'operator' }, { agent: 'Aria', role: 'admin' }], invited: [], banned: [] }],
  }, 'ops'));
  const rows = panel.body.all().filter(n => n.className === 'w3d-room-row' && n.children[0]?.className === 'w3d-room-who');
  const aria = rows.filter(r => r.children[0].children[0].textContent === 'Aria');
  assert.equal(aria.length, 2, 'Aria has a Chain of command row and a Members row');
  for (const row of aria) {
    const [name, group, ...rest] = row.children[0].children;
    assert.equal(name.tagName, 'SPAN');
    assert.equal(rest.length, 0, 'nothing else shares the cell');
    assert.equal(group.className, 'role-badges w3d-role-badges');
    for (const chip of group.children) {
      assert.match(chip.className, /^role-badge w3d-role-badge role-badge-\w+$/, 'the same classes as an agent card chip');
      assert.equal(chip.tagName, 'SPAN');
    }
  }
});

test('the nav unread badge abbreviates past two digits, with the full number in its overlay', () => {
  const els = new Map();
  const context = vm.createContext({
    document: { getElementById: id => els.get(id) ?? els.set(id, { addEventListener() {}, querySelectorAll() { return []; } }).get(id), addEventListener() {} },
    window: { addEventListener() {} }, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}), URLSearchParams, localStorage: { getItem: () => null, setItem() {} },
  });
  vm.runInContext(script, context);
  const text = context.navUnreadText;
  assert.equal(typeof text, 'function');
  const cases = [[1, '1 unread'], [99, '99 unread'], [100, '100'], [151, '151'], [999, '999'], [1000, '1k'], [1234, '1.2k'],
    [9999, '9.9k'], [12345, '12k'], [999999, '999k'], [1_000_000, '1M'], [1_500_000, '1.5M'], [2_500_000_000, '2.5B']];
  for (const [n, want] of cases) {
    assert.equal(text(n), want, `${n}`);
    assert.ok(want.length <= 9, `${want} is no wider than "99 unread"`);
  }

  // A room's unread count is the operator's own seat's.
  vm.runInContext('state', context).overview = { dashboard: { operator: { name: 'Boss' } } };
  const rooms = count => [{ room: 'ops', members: [{ agent: 'Boss', role: 'operator', unread: count }] }];
  context.showTotals({ agentsTotal: 1, rooms: rooms(151), unread: 0, you: { name: 'Boss', direct: 1234 } });
  const roomsBadge = els.get('rooms-count'), mail = els.get('mail-count');
  assert.match(roomsBadge.innerHTML, /^<span aria-hidden="true">151<\/span><span class="visually-hidden">, 151 unread room posts<\/span>$/);
  assert.equal(roomsBadge.dataset.roleTip, '151 unread room posts');
  assert.match(mail.innerHTML, /^<span aria-hidden="true">1\.2k<\/span><span class="visually-hidden">, 1,234 unread direct messages<\/span>$/);
  assert.equal(mail.dataset.roleTip, '1,234 unread direct messages');
  context.showTotals({ agentsTotal: 1, rooms: rooms(7), unread: 0, you: { name: 'Boss', direct: 0 } });
  assert.match(roomsBadge.innerHTML, /aria-hidden="true">7 unread</);
});

test('the nav unread badge can shrink inside the side menu instead of running past its edge', () => {
  const badge = ['div.nav-links', 'a.link', 'span.badge.badge-yellow.nav-count'].map(node);
  const flex = computed(themeCss, badge, 'flex');
  assert.notEqual(flex, 'none', 'the badge may shrink');
  assert.ok(!/^\d+\s+0(\s|$)/.test(flex ?? ''), `the badge may shrink (flex: ${flex})`);
  assert.equal(computed(themeCss, badge, 'min-width'), '0');
  assert.equal(computed(themeCss, badge, 'overflow'), 'hidden');
  assert.equal(computed(themeCss, badge, 'text-overflow'), 'ellipsis');
  assert.equal(computed(themeCss, badge.slice(0, 2), 'min-width'), '0', 'the link may be narrower than its text');
  // On a wide screen the menu is a column; a wrapping column would be as wide as its widest link,
  // so a link could never get narrower than its text. It must be a single line.
  const wide = desktop(themeCss);
  assert.equal(computed(wide, [node('div.nav-links')], 'flex-direction'), 'column');
  assert.equal(computed(wide, [node('div.nav-links')], 'flex-wrap'), 'nowrap');
});

test('dialog titles wrap long unbroken names instead of overflowing the border', () => {
  // The dashboard's confirm window (askFirst: restore, delete, kick...) names the backup or agent in its title.
  assert.match(html, /<div class="modal-head"><strong id="agent-modal-title"><\/strong><\/div>/);
  const confirm = ['div.modal-backdrop', 'div.modal.modal-confirm', 'div.modal-head', 'strong#agent-modal-title'].map(node);
  assert.equal(inherited(themeCss, confirm, 'overflow-wrap'), 'anywhere');
  assert.equal(computed(themeCss, confirm, 'min-width'), '0');
  // The World's hall Manage dialog names the room in its title.
  const hall = ['dialog.w3d-room', 'header', 'h2#w3d-room-title'].map(node);
  assert.equal(inherited(worldCss, hall, 'overflow-wrap'), 'anywhere');
  assert.equal(computed(worldCss, hall, 'min-width'), '0');
});
