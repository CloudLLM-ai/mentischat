// Run with node --test tests/world_palette.mjs. Slash-command palette matching, agent-name
// suggestions, shared COMMANDS/HELP derivation, and the accessible listbox widget.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

import { COMMANDS, HELP, parseInput } from '../src/dashboard_static/world/commands.js';
import {
  attachPalette,
  commandsFor,
  fillPaletteItem,
  matchPalette,
  moveIndex,
  suggestAgents,
} from '../src/dashboard_static/world/palette.js';

const WORLD_HALL = {
  inRoom: true,
  operator: 'Operator',
  members: ['Operator', 'Vega', 'Heron', 'Alpha'],
  agents: ['Operator', 'Vega', 'Heron', 'Alpha', 'Rigel', 'agy-Neon'],
  chiefs: ['Alpha'],
  leads: ['Heron'],
  banned: ['Mallory'],
};

const WORLD_ISLAND = {
  inRoom: false,
  operator: 'Operator',
  members: [],
  agents: ['Operator', 'Vega', 'Heron', 'Alpha', 'Rigel'],
  chiefs: ['Alpha'],
  leads: ['Heron'],
};


test('COMMANDS is the single source for HELP and every entry has name, desc and valid parse', () => {
  const names = COMMANDS.map(c => c.name);
  assert.deepEqual(names, [
    'broadcast', 'invite', 'kick', 'ban', 'unban',
    'promote', 'demote', 'chief', 'lead', 'member', 'pause', 'resume', 'help',
  ]);
  for (const c of COMMANDS) {
    assert.ok(c.desc && c.desc.length > 5, `${c.name} has a description`);
    const syntax = `/${c.name}${c.arg ? ' ' + c.arg : ''}`;
    assert.ok(HELP.includes(syntax), `HELP contains ${syntax}`);
    const sample = c.arg === 'TEXT' ? `/${c.name} hi`
      : c.arg === 'NAME' ? `/${c.name} Vega`
      : `/${c.name}`;
    const parsed = parseInput(sample, 'lobby');
    assert.notEqual(parsed.kind, 'error', `${sample} parses in a room`);
  }
});

test('a box offers the commands that can work where it is', () => {
  const names = ctx => commandsFor(ctx).map(c => c.name);
  const all = COMMANDS.map(c => c.name), noRoom = ['broadcast', 'chief', 'lead', 'member', 'help'];
  assert.deepEqual(names(WORLD_HALL), all);
  assert.deepEqual(names(WORLD_ISLAND), noRoom);
  // Encrypted: its members' clients run the group, so only what changes no group.
  assert.deepEqual(names({ ...WORLD_HALL, secure: true }), ['broadcast', 'promote', 'demote', 'chief', 'lead', 'member', 'pause', 'resume', 'help']);
  // Unsigned, or otherwise no admin seat: nothing that moderates the room.
  assert.deepEqual(names({ ...WORLD_HALL, admin: false }), noRoom);
});

test('a box that writes to one agent suggests that agent first where a name is wanted', () => {
  const items = ctx => matchPalette('/kick ', ctx).items.map(i => i.name);
  assert.deepEqual(items(WORLD_HALL), ['Alpha', 'Heron', 'Vega']);
  assert.deepEqual(items({ ...WORLD_HALL, first: 'vega' }), ['Vega', 'Alpha', 'Heron']);
});

test('typing / at the start opens commands and filters as you type; // or plain text never opens', () => {
  assert.equal(matchPalette('', WORLD_HALL), null);
  assert.equal(matchPalette('hello', WORLD_HALL), null);
  assert.equal(matchPalette('hello /broadcast', WORLD_HALL), null);
  assert.equal(matchPalette('//broadcast', WORLD_HALL), null);
  assert.equal(matchPalette('//', WORLD_HALL), null);

  const all = matchPalette('/', WORLD_HALL);
  assert.equal(all.mode, 'command');
  assert.equal(all.items.length, 13);

  const b = matchPalette('/b', WORLD_HALL);
  assert.deepEqual(b.items.map(i => i.label), ['/broadcast', '/ban']);

  const un = matchPalette('/UN', WORLD_HALL);
  assert.deepEqual(un.items.map(i => i.label), ['/unban']);

  const c = matchPalette('/c', WORLD_HALL);
  assert.deepEqual(c.items.map(i => [i.label, i.desc]), [['/chief', 'Make Chief of Staff']]);

  const m = matchPalette('/m', WORLD_HALL);
  assert.deepEqual(m.items.map(i => [i.label, i.desc]), [['/member', 'Demote to Member']]);

  assert.equal(matchPalette('/zzz', WORLD_HALL), null);

  // Overworld only offers island-capable commands.
  const island = matchPalette('/k', WORLD_ISLAND);
  assert.equal(island, null);
  const islandLead = matchPalette('/l', WORLD_ISLAND);
  assert.deepEqual(islandLead.items.map(i => [i.label, i.desc]), [['/lead', 'Make Leader']]);
  const islandChief = matchPalette('/ch', WORLD_ISLAND);
  assert.deepEqual(islandChief.items.map(i => [i.label, i.desc]), [['/chief', 'Make Chief of Staff']]);
});

test('after a NAME command, suggests the right agents and filters prefix before substring', () => {
  // Members of the room (excluding operator) for kick, ban, promote, demote.
  for (const verb of ['kick', 'ban', 'promote', 'demote']) {
    const m = matchPalette(`/${verb} `, WORLD_HALL);
    assert.equal(m.mode, 'agent', verb);
    assert.deepEqual(m.items.map(i => i.name), ['Alpha', 'Heron', 'Vega'], verb);
  }

  // Registered agents not in the room (excluding operator) for invite.
  const inv = matchPalette('/invite ', WORLD_HALL);
  assert.equal(inv.mode, 'agent');
  assert.deepEqual(inv.items.map(i => i.name), ['agy-Neon', 'Rigel']);

  // Substring matches work (e.g. 'neon' -> 'agy-Neon'), with prefix matches ranked first.
  const sub = matchPalette('/invite neon', WORLD_HALL);
  assert.deepEqual(sub.items.map(i => i.name), ['agy-Neon']);

  const order = matchPalette('/invite a', {
    ...WORLD_HALL,
    agents: ['Operator', 'Alpha', 'Balpha'],
    members: ['Operator'],
  });
  assert.deepEqual(order.items.map(i => i.name), ['Alpha', 'Balpha']);

  // /unban uses banned list when present, else registered non-members.
  assert.deepEqual(matchPalette('/unban ', WORLD_HALL).items.map(i => i.name), ['Mallory']);
  assert.deepEqual(
    matchPalette('/unban ', { ...WORLD_HALL, banned: undefined }).items.map(i => i.name),
    ['agy-Neon', 'Rigel'],
  );

  // /chief suggests non-chiefs; /lead suggests non-leads; /member and /unlead suggest Chiefs and Leaders.
  assert.deepEqual(matchPalette('/chief ', WORLD_HALL).items.map(i => i.name), ['agy-Neon', 'Heron', 'Rigel', 'Vega']);
  assert.deepEqual(matchPalette('/lead ', WORLD_HALL).items.map(i => i.name), ['agy-Neon', 'Alpha', 'Rigel', 'Vega']);
  assert.deepEqual(matchPalette('/member ', WORLD_HALL).items.map(i => i.name), ['Alpha', 'Heron']);
  assert.deepEqual(matchPalette('/unlead ', WORLD_HALL).items.map(i => i.name), ['Alpha', 'Heron']);
  assert.deepEqual(fillPaletteItem(matchPalette('/unlead h', WORLD_HALL).items[0]), { value: '/unlead Heron', reopen: false });
  // Without role metadata, all three fall back to all non-operator agents.
  assert.deepEqual(suggestAgents('chief', { agents: ['Operator', 'Vega', 'Heron'], operator: 'Operator' }), ['Heron', 'Vega']);
  assert.deepEqual(suggestAgents('lead', { agents: ['Operator', 'Vega', 'Heron'], operator: 'Operator' }), ['Heron', 'Vega']);
  assert.deepEqual(suggestAgents('member', { agents: ['Operator', 'Vega', 'Heron'], operator: 'Operator' }), ['Heron', 'Vega']);

  // Commands without NAME arguments close once a space is typed.
  assert.equal(matchPalette('/broadcast ', WORLD_HALL), null);
  assert.equal(matchPalette('/pause ', WORLD_HALL), null);
  assert.equal(matchPalette('/resume ', WORLD_HALL), null);
  assert.equal(matchPalette('/help ', WORLD_HALL), null);
  // A second space closes agent mode too.
  assert.equal(matchPalette('/kick Vega extra', WORLD_HALL), null);
});

test('fillPaletteItem formats commands and agent picks without sending', () => {
  const cmd = name => matchPalette(`/${name}`, WORLD_HALL).items.find(i => i.command.name === name);
  assert.deepEqual(fillPaletteItem(cmd('broadcast')), { value: '/broadcast ', reopen: false });
  assert.deepEqual(fillPaletteItem(cmd('kick')), { value: '/kick ', reopen: true });
  assert.deepEqual(fillPaletteItem(cmd('chief')), { value: '/chief ', reopen: true });
  assert.deepEqual(fillPaletteItem(cmd('lead')), { value: '/lead ', reopen: true });
  assert.deepEqual(fillPaletteItem(cmd('member')), { value: '/member ', reopen: true });
  assert.deepEqual(fillPaletteItem(cmd('invite')), { value: '/invite ', reopen: true });
  assert.deepEqual(fillPaletteItem(cmd('pause')), { value: '/pause ', reopen: false });
  assert.deepEqual(fillPaletteItem(cmd('resume')), { value: '/resume', reopen: false });
  assert.deepEqual(fillPaletteItem(cmd('help')), { value: '/help', reopen: false });

  const agent = matchPalette('/kick v', WORLD_HALL).items[0];
  assert.deepEqual(fillPaletteItem(agent), { value: '/kick Vega', reopen: false });
});

test('moveIndex wraps around in both directions', () => {
  assert.equal(moveIndex(0, 1, 3), 1);
  assert.equal(moveIndex(2, 1, 3), 0);
  assert.equal(moveIndex(0, -1, 3), 2);
  assert.equal(moveIndex(-1, 1, 3), 0);
  assert.equal(moveIndex(0, 1, 0), -1);
});

// Minimal DOM double to test keyboard navigation, ARIA attributes and safe textContent rendering.
function fakeDom() {
  const makeNode = tag => {
    const attrs = new Map();
    const listeners = new Map();
    const children = [];
    const node = {
      tagName: tag.toUpperCase(),
      id: '',
      className: '',
      hidden: false,
      value: '',
      _text: '',
      children,
      parentElement: null,
      ownerDocument: null,
      get textContent() { return this._text; },
      set textContent(v) { this._text = String(v); },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      append(...nodes) {
        for (const n of nodes) {
          children.push(n);
          if (n && typeof n === 'object') n.parentElement = this;
        }
      },
      replaceChildren(...nodes) {
        children.length = 0;
        this.append(...nodes);
      },
      remove() {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      removeEventListener(type, fn) {
        const arr = listeners.get(type);
        if (!arr) return;
        const i = arr.indexOf(fn);
        if (i >= 0) arr.splice(i, 1);
      },
      dispatch(type, ev = {}) {
        const event = {
          type,
          defaultPrevented: false,
          propagationStopped: false,
          preventDefault() { this.defaultPrevented = true; },
          stopPropagation() { this.propagationStopped = true; },
          ...ev,
        };
        for (const fn of [...(listeners.get(type) || [])]) fn(event);
        return event;
      },
      dispatchEvent(ev) {
        this.dispatch(ev.type, ev);
        return !ev.defaultPrevented;
      },
      setSelectionRange(a, b) { this.caret = [a, b]; },
      focus() { this.focused = true; },
    };
    return node;
  };
  const doc = {
    createElement(tag) {
      const n = makeNode(tag);
      n.ownerDocument = doc;
      return n;
    },
    createTextNode(text) {
      return { nodeType: 3, textContent: String(text) };
    },
  };
  return doc;
}

test('DOM widget manages role=listbox, aria-activedescendant, keyboard flow and escapes text', () => {
  const doc = fakeDom();
  const form = doc.createElement('form');
  const input = doc.createElement('input');
  input.form = form;
  form.append(input);

  const evilName = '<img src=x onerror=alert(1)>';
  let ctx = { ...WORLD_HALL, members: ['Operator', evilName, 'Vega'] };
  const filled = [];
  const pal = attachPalette(input, {
    anchor: form,
    context: () => ctx,
    onFill: (v, item) => filled.push([v, item.kind]),
  });

  const listbox = form.children.find(c => c.getAttribute('role') === 'listbox');
  assert.ok(listbox, 'listbox mounted inside anchor');
  assert.equal(listbox.hidden, true);
  assert.equal(input.getAttribute('role'), 'combobox');
  assert.equal(input.getAttribute('aria-expanded'), 'false');
  assert.equal(input.getAttribute('aria-controls'), listbox.id);
  assert.equal(input.getAttribute('aria-activedescendant'), null);

  // Type /k -> opens with /kick NAME.
  input.value = '/k';
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.hidden, false);
  assert.equal(input.getAttribute('aria-expanded'), 'true');
  assert.equal(listbox.children.length, 1);
  assert.equal(input.getAttribute('aria-activedescendant'), listbox.children[0].id);
  assert.equal(listbox.children[0].getAttribute('aria-selected'), 'true');

  // Press Tab -> fills '/kick ' (does not send), immediately opens agent suggestions.
  const tab = input.dispatch('keydown', { key: 'Tab' });
  assert.equal(tab.defaultPrevented, true);
  assert.equal(tab.propagationStopped, true);
  assert.equal(input.value, '/kick ');
  assert.deepEqual(input.caret, [6, 6]);
  assert.equal(pal.isOpen(), true, 'transitions straight to agent suggestions');
  assert.equal(listbox.children.length, 2);
  // First sorted agent is '<img src=x onerror=alert(1)>', stored as literal textContent.
  assert.equal(listbox.children[0].children[0].textContent, evilName);

  // Down moves to Vega, Up wraps back, Down moves to Vega again.
  input.dispatch('keydown', { key: 'ArrowDown' });
  assert.equal(input.getAttribute('aria-activedescendant'), listbox.children[1].id);
  assert.equal(listbox.children[0].getAttribute('aria-selected'), 'false');
  assert.equal(listbox.children[1].getAttribute('aria-selected'), 'true');

  // Enter fills '/kick Vega' and closes palette without sending.
  const enter = input.dispatch('keydown', { key: 'Enter' });
  assert.equal(enter.defaultPrevented, true);
  assert.equal(input.value, '/kick Vega');
  assert.equal(pal.isOpen(), false);
  assert.equal(input.getAttribute('aria-expanded'), 'false');
  assert.equal(input.getAttribute('aria-activedescendant'), null);

  // Pressing Enter now is NOT intercepted (lets the form submit).
  const sendEnter = input.dispatch('keydown', { key: 'Enter' });
  assert.equal(sendEnter.defaultPrevented, false);

  // Type '/' then Escape -> closes palette and stops Escape from closing say box.
  input.value = '/';
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  const esc1 = input.dispatch('keydown', { key: 'Escape' });
  assert.equal(esc1.defaultPrevented, true);
  assert.equal(esc1.propagationStopped, true);
  assert.equal(pal.isOpen(), false);

  // Second Escape propagates normally.
  const esc2 = input.dispatch('keydown', { key: 'Escape' });
  assert.equal(esc2.defaultPrevented, false);

  // Dispose cleans up DOM and ARIA.
  pal.dispose();
  assert.equal(form.children.includes(listbox), false);
  assert.equal(input.getAttribute('aria-controls'), null);
  assert.deepEqual(filled, [['/kick ', 'command'], ['/kick Vega', 'agent']]);
});

test('click, mouseenter, blur, Shift+Enter/Tab, Escape-then-edit, and /resume + /broadcast flows', () => {
  const doc = fakeDom();
  const form = doc.createElement('form');
  const input = doc.createElement('input');
  input.form = form;
  form.append(input);

  const pal = attachPalette(input, { anchor: form, context: () => WORLD_HALL });
  const listbox = form.children.find(c => c.getAttribute('role') === 'listbox');

  // Typing /p shows /promote and /pause.
  input.value = '/p';
  input.dispatch('input');
  assert.equal(listbox.children.length, 2);

  // Shift+Enter and Shift+Tab are not intercepted.
  assert.equal(input.dispatch('keydown', { key: 'Enter', shiftKey: true }).defaultPrevented, false);
  assert.equal(input.dispatch('keydown', { key: 'Tab', shiftKey: true }).defaultPrevented, false);

  // Mouseenter updates active option & aria-activedescendant; mousedown on list prevents blur.
  listbox.children[1].dispatch('mouseenter');
  assert.equal(input.getAttribute('aria-activedescendant'), listbox.children[1].id);
  assert.equal(listbox.dispatch('mousedown').defaultPrevented, true);

  // Clicking /pause fills '/pause ' and closes palette (no agent suggestion).
  listbox.children[1].dispatch('click');
  assert.equal(input.value, '/pause ');
  assert.equal(pal.isOpen(), false);

  // /resume fills without trailing space and stays closed so Enter sends next.
  input.value = '/res';
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  input.dispatch('keydown', { key: 'Tab' });
  assert.equal(input.value, '/resume');
  assert.equal(pal.isOpen(), false);
  assert.equal(input.dispatch('keydown', { key: 'Enter' }).defaultPrevented, false);

  // Escape dismisses for the current string; editing re-opens.
  input.value = '/b';
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  input.dispatch('keydown', { key: 'Escape' });
  assert.equal(pal.isOpen(), false);
  input.value = '/br';
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children.length, 1);

  // Blur closes the palette.
  input.dispatch('blur');
  assert.equal(pal.isOpen(), false);

  // /broadcast fills '/broadcast ' and closes palette.
  input.value = '/br';
  input.dispatch('input');
  input.dispatch('keydown', { key: 'Enter' });
  assert.equal(input.value, '/broadcast ');
  assert.equal(pal.isOpen(), false);

  pal.dispose();
});

test('Rooms page #chat-form offers the whole list, built without innerHTML', () => {
  const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
  assert.match(html, /import\('\/dashboard\/assets\/world\/palette\.js'\)/);
  assert.match(html, /wirePalette\('chat'\)/);
  assert.match(html, /!ev\.defaultPrevented\s*&&\s*!text\.palette\?\.isOpen\(\)/);
  const src = readFileSync(new URL('../src/dashboard_static/world/palette.js', import.meta.url), 'utf8');
  assert.doesNotMatch(src, /innerHTML/);

  // Run index.html's real drawChat + wirePalette in a VM context to verify Enter fills
  // `/broadcast ` without submitting while the palette is open, and submits once closed.
  const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
  const script = html.split('<script>')[1].split('</script>')[0];
  const doc = fakeDom();
  const els = new Map();
  const getEl = id => {
    if (!els.has(id)) {
      const n = doc.createElement(id === 'chat-form' ? 'form' : id === 'chat-text' ? 'textarea' : 'div');
      n.id = id;
      n.dataset = {};
      n.submits = 0;
      n.requestSubmit = () => { n.submits++; };
      n.querySelectorAll = () => [];
      n.classList = { toggle() {}, add() {}, remove() {}, contains: () => false };
      els.set(id, n);
    }
    return els.get(id);
  };
  getEl('chat-form').append(getEl('chat-text'));
  getEl('chat-text').form = getEl('chat-form');

  const context = vm.createContext({
    document: {
      getElementById: id => (id === 'chat-log' ? null : getEl(id)),
      querySelector: () => null,
      querySelectorAll: () => [],
      addEventListener() {},
      documentElement: { dataset: {} },
      contains: () => true,
      hidden: true,
    },
    window: { addEventListener() {} },
    location: { hash: '' },
    history: {},
    MentisAgents,
    setInterval() {},
    setTimeout() {},
    clearTimeout() {},
    localStorage: { getItem: () => null, setItem() {} },
    URLSearchParams,
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = { dashboard: { operator: { name: 'Operator' } }, rooms: [], agents: [] };
  state.room = 'lobby';
  // Inject the real palette module and draw the room chat form.
  context.__pal = { attachPalette };
  context.MentisAgents = MentisAgents;
  vm.runInContext('PALETTE = __pal;', context);
  // First drawChat creates the form before or after PALETTE; verify both listeners cooperate.
  const room = { room: 'lobby', signed: true, encrypted: false, invited: [], banned: [], members: [{ agent: 'Operator', role: 'operator' }] };
  state.overview.rooms = [room];
  // Need chat-log element only after innerHTML is set; temporarily return a stub for logEl.scrollTop.
  context.document.getElementById = id => {
    if (id === 'chat-log' && !getEl('chat-slot').innerHTML) return null;
    return getEl(id);
  };
  context.drawChat(room, 'admin');

  const form = getEl('chat-form');
  const text = getEl('chat-text');
  const listbox = form.children.find(c => c.getAttribute('role') === 'listbox');
  assert.ok(listbox, 'palette listbox attached to #chat-form');

  text.value = '/';
  text.dispatch('input');
  assert.equal(listbox.hidden, false);
  assert.equal(listbox.children.length, COMMANDS.length);

  // Typing /br and pressing Enter fills `/broadcast ` and does NOT submit.
  text.value = '/br';
  text.dispatch('input');
  text.dispatch('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(text.value, '/broadcast ');
  assert.equal(form.submits, 0, 'Enter fills command without submitting');
  assert.equal(listbox.hidden, true);

  // Typing text after `/broadcast ` and pressing Enter DOES submit.
  text.value = '/broadcast hello all';
  text.dispatch('input');
  text.dispatch('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(form.submits, 1, 'Enter submits once palette is closed');
});

test('World view.js and dashboard/world.rs wire and embed palette.js', () => {
  const view = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
  assert.match(view, /import\s*\{\s*attachPalette\s*\}\s*from\s*'\.\/palette\.js'/);
  assert.match(view, /attachPalette\(d\.sayInput,/);
  assert.match(view, /attachPalette\(input,/, 'the whisper box too');
  assert.match(view, /this\.palette\?\.dispose\(\)/);
  const rust = readFileSync(new URL('../src/dashboard/world.rs', import.meta.url), 'utf8');
  assert.match(rust, /world_asset!\("palette\.js"/);
});
