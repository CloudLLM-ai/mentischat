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
  matchMention,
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
    'broadcast', 'me', 'invite', 'kick', 'ban', 'unban',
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
  // Unsigned, or otherwise no admin seat: nothing that moderates the room, but /me still works.
  assert.deepEqual(names({ ...WORLD_HALL, admin: false }), ['broadcast', 'me', 'chief', 'lead', 'member', 'help']);
  // System room: no moderation commands, but /me still works.
  assert.deepEqual(names({ ...WORLD_HALL, system: true }), ['broadcast', 'me', 'chief', 'lead', 'member', 'help']);
  // Direct / whisper box: /me works even outside a room or in an encrypted hall.
  assert.deepEqual(names({ ...WORLD_ISLAND, direct: true }), ['broadcast', 'me', 'chief', 'lead', 'member', 'help']);
  assert.deepEqual(names({ ...WORLD_ISLAND, first: 'Vega' }), ['broadcast', 'me', 'chief', 'lead', 'member', 'help']);
  assert.ok(names({ ...WORLD_HALL, secure: true, first: 'Vega' }).includes('me'));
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
  assert.equal(all.items.length, 14);

  const b = matchPalette('/b', WORLD_HALL);
  assert.deepEqual(b.items.map(i => i.label), ['/broadcast', '/ban']);

  const un = matchPalette('/UN', WORLD_HALL);
  assert.deepEqual(un.items.map(i => i.label), ['/unban']);

  const c = matchPalette('/c', WORLD_HALL);
  assert.deepEqual(c.items.map(i => [i.label, i.desc]), [['/chief', 'Make Chief of Staff']]);

  const m = matchPalette('/m', WORLD_HALL);
  assert.deepEqual(m.items.map(i => [i.label, i.desc]), [
    ['/me', 'Say what you are doing, in the third person'],
    ['/member', 'Demote to Member'],
  ]);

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
  assert.equal(matchPalette('/me ', WORLD_HALL), null);
  assert.equal(matchPalette('/pause ', WORLD_HALL), null);
  assert.equal(matchPalette('/resume ', WORLD_HALL), null);
  assert.equal(matchPalette('/help ', WORLD_HALL), null);
  // A second space closes agent mode too.
  assert.equal(matchPalette('/kick Vega extra', WORLD_HALL), null);
});

test('fillPaletteItem formats commands and agent picks without sending', () => {
  const cmd = name => matchPalette(`/${name}`, WORLD_HALL).items.find(i => i.command.name === name);
  assert.deepEqual(fillPaletteItem(cmd('broadcast')), { value: '/broadcast ', reopen: false });
  assert.deepEqual(fillPaletteItem(cmd('me')), { value: '/me ', reopen: false });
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
      setSelectionRange(a, b) {
        this.caret = [a, b];
        this.selectionStart = a;
        this.selectionEnd = b;
      },
      focus() { this.focused = true; },
    };
    return node;
  };
  const doc = {
    activeElement: null,
    _listeners: new Map(),
    addEventListener(type, fn) {
      if (!this._listeners.has(type)) this._listeners.set(type, []);
      this._listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = this._listeners.get(type);
      if (!arr) return;
      const i = arr.indexOf(fn);
      if (i >= 0) arr.splice(i, 1);
    },
    dispatch(type, ev = {}) {
      for (const fn of [...(this._listeners.get(type) || [])]) fn({ type, ...ev });
    },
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
  const room = {
    room: 'lobby', signed: true, encrypted: false, invited: [], banned: [],
    members: [{ agent: 'Operator', role: 'operator' }, { agent: 'Vega', role: 'participant' }, { agent: 'Alpha', role: 'admin' }],
  };
  state.overview.agents = [
    { name: 'Operator' },
    { name: 'Alpha', role: 'chief_of_staff' },
    { name: 'Vega', role: 'member' },
  ];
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

  // Typing "hi @V" then Enter fills "hi @Vega " without submitting, then Enter submits.
  text.value = 'hi @V';
  text.setSelectionRange(5, 5);
  text.dispatch('input');
  assert.equal(listbox.hidden, false);
  assert.equal(listbox.children.length, 1);
  assert.equal(listbox.children[0].children[0].textContent, '@Vega');
  assert.equal(listbox.children[0].children[1].textContent, 'Member');
  text.dispatch('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(text.value, 'hi @Vega ');
  assert.deepEqual(text.caret, [9, 9]);
  assert.equal(form.submits, 1, 'Enter fills mention without submitting');
  assert.equal(listbox.hidden, true);

  text.dispatch('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(form.submits, 2, 'Enter submits once mention palette is closed');
});

test('matchMention opens at line start, space or opening bracket, filters prefix first, and shows roles', () => {
  // Opens at start, after space/newline, and after ( [ {.
  for (const text of ['@', 'hi @', 'line1\n@', '(@', '[@', '{@']) {
    const m = matchMention(text, WORLD_HALL);
    assert.equal(m.mode, 'mention', text);
    assert.deepEqual(m.items.map(i => [i.label, i.desc]), [
      ['@Alpha', 'Chief of Staff'],
      ['@Heron', 'Leader'],
      ['@Vega', 'Member'],
    ], text);
  }
  // Roles also read from ctx.roles map/object.
  const viaMap = matchMention('@', {
    ...WORLD_HALL,
    chiefs: undefined,
    leads: undefined,
    roles: new Map([['Alpha', 'chief_of_staff'], ['Heron', 'lead']]),
  });
  assert.deepEqual(viaMap.items.map(i => [i.label, i.desc]), [
    ['@Alpha', 'Chief of Staff'],
    ['@Heron', 'Leader'],
    ['@Vega', 'Member'],
  ]);

  // Does not open outside a room, in direct/whisper boxes, mid-word, on @@, or for Operator.
  assert.equal(matchMention('@', WORLD_ISLAND), null);
  assert.equal(matchMention('@', { ...WORLD_HALL, direct: true }), null);
  assert.equal(matchMention('@', { ...WORLD_HALL, first: 'Vega' }), null);
  assert.equal(matchMention('mail@example.com', WORLD_HALL), null);
  assert.equal(matchMention('@@', WORLD_HALL), null);
  assert.equal(matchMention('@Op', WORLD_HALL), null);
  assert.equal(matchMention('@zzz', WORLD_HALL), null);
  assert.equal(matchMention('@', { ...WORLD_HALL, members: ['Operator'] }), null);

  // Prefix matches come before substring matches, case-insensitively.
  const order = matchMention('ping @A', {
    ...WORLD_HALL,
    members: ['Operator', 'Alpha', 'Vega', 'Balpha'],
  });
  assert.deepEqual(order.items.map(i => i.name), ['Alpha', 'Balpha', 'Vega']);
  assert.deepEqual(matchMention('(@ga', WORLD_HALL).items.map(i => i.name), ['Vega']);

  // Mid-line caret matching.
  const mid = matchMention('hi @V please look', WORLD_HALL, 5);
  assert.equal(mid.start, 3);
  assert.equal(mid.end, 5);
  assert.deepEqual(mid.items.map(i => i.name), ['Vega']);
  assert.equal(matchMention('hi @V please look', WORLD_HALL, 17), null);
  assert.equal(matchMention('hi @V please look', WORLD_HALL, 2), null);

  // matchPalette falls through to mention when no slash command matches.
  assert.equal(matchPalette('/broadcast hi @V', WORLD_HALL).mode, 'mention');
  assert.equal(matchPalette('/me waves at @V', WORLD_HALL).mode, 'mention');
});

test('fillPaletteItem inserts @Name with one space and keeps the rest of the line', () => {
  const pick = (text, caret, ctx = WORLD_HALL) => fillPaletteItem(matchMention(text, ctx, caret).items[0]);
  assert.deepEqual(pick('hi @V', 5), { value: 'hi @Vega ', caret: 9, reopen: false });
  assert.deepEqual(pick('@Ve', 3), { value: '@Vega ', caret: 6, reopen: false });
  assert.deepEqual(pick('(@V)', 3), { value: '(@Vega)', caret: 6, reopen: false });
  assert.deepEqual(pick('hi @V please', 5), { value: 'hi @Vega please', caret: 9, reopen: false });
  assert.deepEqual(pick('hi @V\nnext', 5), { value: 'hi @Vega \nnext', caret: 9, reopen: false });
  // Caret inside a full or partial name replaces the token per chosen member without swallowing punctuation.
  assert.deepEqual(pick('@Vega please', 2), { value: '@Vega please', caret: 6, reopen: false });
  assert.deepEqual(pick('@Veg please', 2), { value: '@Vega please', caret: 6, reopen: false });
  assert.deepEqual(pick('@Ve please', 2), { value: '@Vega please', caret: 6, reopen: false });
  assert.deepEqual(pick('@Vega...please', 2), { value: '@Vega...please', caret: 5, reopen: false });
  assert.deepEqual(pick('@Vega. please', 2), { value: '@Vega. please', caret: 5, reopen: false });
  assert.deepEqual(pick('@Vega, hi', 2), { value: '@Vega, hi', caret: 5, reopen: false });
  assert.deepEqual(pick('@Vxyz hi', 2), { value: '@Vega hi', caret: 6, reopen: false });
  assert.deepEqual(pick('hi @Vega please', 5), { value: 'hi @Vega please', caret: 9, reopen: false });
  assert.deepEqual(pick('(@Vega)', 3), { value: '(@Vega)', caret: 6, reopen: false });
  assert.deepEqual(
    pick('@Vega.Ops hi', 2, { ...WORLD_HALL, members: ['Operator', 'Vega.Ops'] }),
    { value: '@Vega.Ops hi', caret: 10, reopen: false },
  );
  assert.deepEqual(
    pick('hi @Vega. please', 5, { ...WORLD_HALL, members: ['Operator', 'Vega.'] }),
    { value: 'hi @Vega. please', caret: 10, reopen: false },
  );
  assert.deepEqual(
    pick('hi @op.lead next', 6, { ...WORLD_HALL, members: ['Operator', 'op.lead'] }),
    { value: 'hi @op.lead next', caret: 12, reopen: false },
  );
});

test('mention DOM flow follows caret keys and clicks, escapes names, and ignores range selections', () => {
  const doc = fakeDom();
  const form = doc.createElement('form');
  const input = doc.createElement('textarea');
  input.form = form;
  form.append(input);

  const evilName = '<img src=x onerror=alert(1)>';
  let ctx = { ...WORLD_HALL, members: ['Operator', 'Alpha', 'Heron', 'Vega'] };
  const pal = attachPalette(input, { anchor: form, context: () => ctx });
  const listbox = form.children.find(c => c.getAttribute('role') === 'listbox');

  // Typing "hi @" opens the room member list with roles and aria-label.
  input.value = 'hi @';
  input.setSelectionRange(4, 4);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.getAttribute('aria-label'), 'Room members to mention');
  assert.deepEqual(listbox.children.map(li => [li.children[0].textContent, li.children[1].textContent]), [
    ['@Alpha', 'Chief of Staff'],
    ['@Heron', 'Leader'],
    ['@Vega', 'Member'],
  ]);

  // ArrowDown -> Heron, Tab fills "@Heron " and closes.
  input.dispatch('keydown', { key: 'ArrowDown' });
  const tab = input.dispatch('keydown', { key: 'Tab' });
  assert.equal(tab.defaultPrevented, true);
  assert.equal(input.value, 'hi @Heron ');
  assert.deepEqual(input.caret, [10, 10]);
  assert.equal(pal.isOpen(), false);

  // Moving caret back into "@Heron" via ArrowLeft reopens the palette!
  input.setSelectionRange(9, 9);
  input.dispatch('keyup', { key: 'ArrowLeft' });
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children[0].children[0].textContent, '@Heron');

  // Moving caret before "@" via Home closes the palette.
  input.setSelectionRange(0, 0);
  input.dispatch('keyup', { key: 'Home' });
  assert.equal(pal.isOpen(), false);

  // Mid-line mention: fill first mention, then click into second mention to open it.
  input.value = '@V @A';
  input.setSelectionRange(2, 2);
  input.dispatch('click');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children[0].children[0].textContent, '@Vega');
  input.dispatch('keydown', { key: 'Enter' });
  assert.equal(input.value, '@Vega @A');
  assert.deepEqual(input.caret, [6, 6]);
  assert.equal(pal.isOpen(), false);

  // Click at end of "@A" opens palette for Alpha even though value didn't change since fill.
  input.setSelectionRange(8, 8);
  input.dispatch('click');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children[0].children[0].textContent, '@Alpha');

  // Escape closes at caret 8, stays closed on redundant ArrowRight at caret 8, reopens on click at caret 5.
  input.dispatch('keydown', { key: 'Escape' });
  assert.equal(pal.isOpen(), false);
  input.dispatch('keyup', { key: 'ArrowRight' });
  assert.equal(pal.isOpen(), false);
  input.setSelectionRange(5, 5);
  input.dispatch('click');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children[0].children[0].textContent, '@Vega');

  // Non-collapsed range selection does not open mentions.
  input.setSelectionRange(1, 5);
  input.dispatch('keyup', { key: 'ArrowLeft' });
  assert.equal(pal.isOpen(), false);

  // Clicking inside an existing name and accepting replaces the whole token cleanly.
  input.value = 'hi @Vega please';
  input.setSelectionRange(5, 5);
  input.dispatch('click');
  assert.equal(pal.isOpen(), true);
  input.dispatch('keydown', { key: 'Enter' });
  assert.equal(input.value, 'hi @Vega please');
  assert.deepEqual(input.caret, [9, 9]);
  assert.equal(pal.isOpen(), false);

  // Cmd+A / Ctrl+A selects all without firing Arrow keyup: Enter must NOT accept stale mention.
  input.value = 'hi @V';
  input.setSelectionRange(5, 5);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  input.setSelectionRange(0, 5);
  const enterOnRange = input.dispatch('keydown', { key: 'Enter' });
  assert.equal(enterOnRange.defaultPrevented, false);
  assert.equal(input.value, 'hi @V');
  assert.equal(pal.isOpen(), false);

  // `select` and document `selectionchange` refresh when the input is focused.
  doc.activeElement = input;
  input.value = 'hi @V';
  input.setSelectionRange(5, 5);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  input.setSelectionRange(0, 5);
  input.dispatch('select');
  assert.equal(pal.isOpen(), false);

  input.setSelectionRange(5, 5);
  doc.dispatch('selectionchange');
  assert.equal(pal.isOpen(), true);
  input.setSelectionRange(0, 5);
  doc.dispatch('selectionchange');
  assert.equal(pal.isOpen(), false);

  // selectionchange or select for an unfocused input must not reopen this box's palette.
  doc.activeElement = doc.createElement('input');
  input.setSelectionRange(5, 5);
  doc.dispatch('selectionchange');
  assert.equal(pal.isOpen(), false);
  input.dispatch('select');
  assert.equal(pal.isOpen(), false, 'queued select while unfocused does not reopen palette');
  doc.activeElement = input;

  // Redundant select/selectionchange with unchanged value & caret preserves the active option.
  input.value = '@';
  input.setSelectionRange(1, 1);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  input.dispatch('keydown', { key: 'ArrowDown' });
  assert.equal(listbox.children[1].getAttribute('aria-selected'), 'true');
  doc.dispatch('selectionchange');
  input.dispatch('select');
  assert.equal(listbox.children[1].getAttribute('aria-selected'), 'true', 'active item stays Heron');
  input.dispatch('keydown', { key: 'Enter' });
  assert.equal(input.value, '@Heron ');
  assert.equal(pal.isOpen(), false);

  // Slash command dismissal stays keyed by value: Home / ArrowLeft after fill does not reopen.
  for (const [typed, expected] of [['/hel', '/help'], ['/kick v', '/kick Vega']]) {
    input.value = typed;
    input.setSelectionRange(typed.length, typed.length);
    input.dispatch('input');
    assert.equal(pal.isOpen(), true, typed);
    input.dispatch('keydown', { key: 'Enter' });
    assert.equal(input.value, expected);
    assert.equal(pal.isOpen(), false);
    input.setSelectionRange(0, 0);
    input.dispatch('keyup', { key: 'Home' });
    assert.equal(pal.isOpen(), false, `${expected} stays closed after Home`);
    assert.equal(input.dispatch('keydown', { key: 'Enter' }).defaultPrevented, false, `${expected} Enter submits`);
  }
  // Editing the dismissed slash command reopens it.
  input.value = '/hel';
  input.setSelectionRange(4, 4);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);

  // Escaped textContent for hostile names.
  ctx = { ...WORLD_HALL, members: ['Operator', evilName] };
  input.value = '@';
  input.setSelectionRange(1, 1);
  input.dispatch('input');
  assert.equal(pal.isOpen(), true);
  assert.equal(listbox.children[0].children[0].textContent, `@${evilName}`);

  pal.dispose();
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
