// Slash-command palette shared by the World's say box (view.js) and the dashboard Rooms page
// chat form (#chat-form in index.html). Pure matching/filtering logic on top of the single
// COMMANDS table in commands.js, plus a small accessible listbox widget built with DOM text nodes
// only (never HTML strings). In a room the same palette completes `@` mentions of the room's
// members anywhere in the line; a mention is ordinary room text that every member reads.

import { COMMANDS, commandWorks } from './commands.js';

const lower = s => String(s ?? '').toLowerCase();
const compareNames = (a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' });

let nextPaletteId = 0;

/**
 * The commands a message box offers in `ctx`: in a room (`ctx.inRoom`) those that can work there
 * (`ctx.admin`, `ctx.secure`; see `commandWorks`), elsewhere those that need no room.
 */
export function commandsFor(ctx = {}) {
  const direct = Boolean(ctx.direct || ctx.first);
  return COMMANDS.filter(c => (c.post && direct) || (ctx.inRoom ? commandWorks(c, ctx) : c.scope === 'any'));
}

/** Deduplicate `names` (case-insensitive), drop blanks and any in `exclude`, and sort by name. */
function cleanNames(names, exclude) {
  const seen = new Set();
  const out = [];
  for (const raw of names || []) {
    const name = String(raw ?? '').trim();
    if (!name) continue;
    const key = lower(name);
    if (seen.has(key) || exclude.has(key)) continue;
    seen.add(key);
    out.push(name);
  }
  return out.sort(compareNames);
}

/** Collect lowercase sets of Chiefs of Staff and Leaders from `ctx.chiefs`, `ctx.leads` and `ctx.roles`. */
function roleSets(ctx) {
  const chiefs = new Set((ctx.chiefs || []).map(lower));
  const leads = new Set((ctx.leads || []).map(lower));
  const rawNames = { chiefs: [...(ctx.chiefs || [])], leads: [...(ctx.leads || [])] };
  if (ctx.roles) {
    const entries = ctx.roles instanceof Map ? ctx.roles.entries() : Object.entries(ctx.roles);
    for (const [name, role] of entries) {
      if (role === 'chief_of_staff') { chiefs.add(lower(name)); rawNames.chiefs.push(name); }
      else if (role === 'lead') { leads.add(lower(name)); rawNames.leads.push(name); }
    }
  }
  return {
    chiefs,
    leads,
    rawNames,
    hasChiefs: ctx.chiefs != null || ctx.roles != null,
    hasLeads: ctx.leads != null || ctx.roles != null,
  };
}

/**
 * Candidate agent names for a command's `suggest` kind (`members`, `invitees`, `banned`,
 * `chief`, `lead`, `member`, `unlead`), excluding the operator and sorted alphabetically.
 */
export function suggestAgents(suggest, ctx = {}) {
  const op = ctx.operator ? lower(ctx.operator) : null;
  const skipOp = new Set(op ? [op] : []);
  const memberKeys = new Set((ctx.members || []).map(lower));
  switch (suggest) {
    case 'members':
      return cleanNames(ctx.members, skipOp);
    case 'invitees': {
      const excluded = new Set([...skipOp, ...memberKeys, ...(ctx.invited || []).map(lower)]);
      return cleanNames(ctx.agents, excluded);
    }
    case 'banned': {
      if (Array.isArray(ctx.banned)) return cleanNames(ctx.banned, skipOp);
      const excluded = new Set([...skipOp, ...memberKeys]);
      return cleanNames(ctx.agents, excluded);
    }
    case 'chief': {
      const { chiefs, hasChiefs } = roleSets(ctx);
      const excluded = hasChiefs ? new Set([...skipOp, ...chiefs]) : skipOp;
      return cleanNames(ctx.agents, excluded);
    }
    case 'lead': {
      const { leads, hasLeads } = roleSets(ctx);
      const excluded = hasLeads ? new Set([...skipOp, ...leads]) : skipOp;
      return cleanNames(ctx.agents, excluded);
    }
    case 'member':
    case 'unlead': {
      const { chiefs, leads, rawNames, hasChiefs, hasLeads } = roleSets(ctx);
      if (hasChiefs || hasLeads) {
        const elevated = new Set([...chiefs, ...leads]);
        const pool = ctx.agents
          ? ctx.agents.filter(a => elevated.has(lower(a)))
          : [...rawNames.chiefs, ...rawNames.leads];
        return cleanNames(pool, skipOp);
      }
      return cleanNames(ctx.agents, skipOp);
    }
    default:
      return [];
  }
}

// An `@` mention being typed: an `@` at the start of the line or after a space or an opening
// bracket, then the name so far (the characters an agent name may have), up to the caret.
const MENTION_AT_CARET = /(^|[\s([{])@([A-Za-z0-9._-]*)$/;

/** The chain-of-command role an agent `name` has in `ctx`, as the dashboard labels it. */
function roleLabel(name, ctx) {
  const { chiefs, leads } = roleSets(ctx);
  const key = lower(name);
  if (chiefs.has(key)) return 'Chief of Staff';
  if (leads.has(key)) return 'Leader';
  return 'Member';
}

/**
 * Where replacing an `@` mention starting at `start` with `name` ends when the caret is at `pos`:
 * (a) extend from `pos` while `value[start + 1 .. end]` (case-insensitive) stays a prefix of `name`;
 * (b) then, if the next character is a word character `[A-Za-z0-9_-]` (not `.`), extend over the
 * following run of `[A-Za-z0-9_-]`.
 */
function mentionEnd(value, start, pos, name) {
  const k = lower(name);
  let end = pos;
  while (end < value.length && k.startsWith(lower(value.slice(start + 1, end + 1)))) {
    end++;
  }
  while (end < value.length && /[A-Za-z0-9_-]/.test(value[end])) {
    end++;
  }
  return end;
}

/**
 * Match an `@` mention being typed in `value` just before `caret` (the end of `value` when
 * omitted) against the members of the room the box is in (`ctx.inRoom`, `ctx.members`), the
 * operator excluded: names that start with what follows the `@` come first, then names that
 * contain it. Returns `null` when no mention is being typed or no member matches, or
 * `{ mode: 'mention', query, start, end, items }`, where `start` is the index of the `@`, `end`
 * is the caret, and each item carries its own `end` from `mentionEnd`.
 */
export function matchMention(value, ctx = {}, caret) {
  if (typeof value !== 'string' || !ctx.inRoom || ctx.direct || ctx.first) return null;
  const pos = Number.isInteger(caret) && caret >= 0 && caret <= value.length ? caret : value.length;
  const m = MENTION_AT_CARET.exec(value.slice(0, pos));
  if (!m) return null;
  const start = pos - m[2].length - 1;
  const query = m[2].toLowerCase();
  const candidates = suggestAgents('members', ctx);
  const prefix = [], contains = [];
  for (const name of candidates) {
    const k = lower(name);
    if (k.startsWith(query)) prefix.push(name);
    else if (query && k.includes(query)) contains.push(name);
  }
  const matched = [...prefix, ...contains];
  if (!matched.length) return null;
  return {
    mode: 'mention',
    query,
    start,
    end: pos,
    items: matched.map(name => ({
      kind: 'mention',
      name,
      label: `@${name}`,
      desc: roleLabel(name, ctx),
      source: value,
      start,
      end: mentionEnd(value, start, pos, name),
    })),
  };
}

/**
 * Match `value` typed in a chat box against the commands and agent names allowed in `ctx`, and,
 * when no command is being typed, an `@` mention before `caret` (see `matchMention`).
 * Returns `null` when the palette should be hidden, or
 * `{ mode: 'command' | 'agent' | 'mention', query, items, command? }`.
 */
export function matchPalette(value, ctx = {}, caret) {
  return matchCommand(value, ctx) || matchMention(value, ctx, caret);
}

/** The slash-command half of `matchPalette`: a command, or a `NAME` after one. */
function matchCommand(value, ctx) {
  if (typeof value !== 'string' || !value.startsWith('/') || value.startsWith('//')) return null;
  const allowed = commandsFor(ctx);
  if (!allowed.length) return null;

  const cmdMatch = /^\/([^\s]*)$/.exec(value);
  if (cmdMatch) {
    const query = cmdMatch[1].toLowerCase();
    const items = allowed
      .filter(c => c.name.startsWith(query))
      .map(command => ({
        kind: 'command',
        command,
        label: `/${command.name}`,
        arg: command.arg,
        desc: command.desc,
      }));
    return items.length ? { mode: 'command', query, items } : null;
  }

  const argMatch = /^\/([A-Za-z]+)[ \t]+([^\s]*)$/.exec(value);
  if (!argMatch) return null;
  const verb = argMatch[1].toLowerCase();
  const command = allowed.find(c => c.name === verb || (c.aliases && c.aliases.includes(verb)));
  if (!command || !command.suggest) return null;

  const query = argMatch[2].toLowerCase();
  const candidates = suggestAgents(command.suggest, ctx);
  let matched;
  if (!query) {
    matched = candidates;
  } else {
    const prefix = [], contains = [];
    for (const name of candidates) {
      const k = lower(name);
      if (k.startsWith(query)) prefix.push(name);
      else if (k.includes(query)) contains.push(name);
    }
    matched = [...prefix, ...contains];
  }
  // A box that writes to one agent (`ctx.first`) suggests that agent first.
  if (ctx.first) matched = [...matched].sort((a, b) => (lower(b) === lower(ctx.first)) - (lower(a) === lower(ctx.first)));
  if (!matched.length) return null;
  return {
    mode: 'agent',
    command,
    verb,
    query,
    items: matched.map(name => ({
      kind: 'agent',
      command,
      verb,
      name,
      label: name,
      desc: `/${verb} ${name}`,
    })),
  };
}

/**
 * The text to fill into the chat box when `item` is chosen with Tab, Enter or click, where to put
 * the caret (`caret`, the end of the text unless a mention was filled mid-line), and whether the
 * palette should stay open to suggest an agent name next (`reopen`). Never sends. A mention
 * replaces the `@` and the letters typed after it with `@Name` and one space, keeping the rest of
 * the line.
 */
export function fillPaletteItem(item) {
  if (!item) return { value: '', reopen: false };
  if (item.kind === 'mention') {
    const source = String(item.source ?? '');
    const after = source.slice(item.end);
    const hasSpace = /^[ \t]/.test(after);
    const hasPunct = /^[.,;:!?)\]}]/.test(after);
    const mention = `@${item.name}${hasSpace || hasPunct ? '' : ' '}`;
    const value = source.slice(0, item.start) + mention + after;
    const caret = item.start + mention.length + (hasSpace ? 1 : 0);
    return { value, caret, reopen: false };
  }
  if (item.kind === 'command') {
    const hasArg = Boolean(item.command.arg);
    return {
      value: `/${item.command.name}${hasArg ? ' ' : ''}`,
      reopen: Boolean(item.command.suggest),
    };
  }
  return {
    value: `/${item.verb || item.command.name} ${item.name}`,
    reopen: false,
  };
}

/** Move the active index by `delta` within `[0, count)`, wrapping at both ends; `-1` if empty. */
export function moveIndex(index, delta, count) {
  if (count <= 0) return -1;
  if (index < 0 || index >= count) return delta >= 0 ? 0 : count - 1;
  return (index + delta + count) % count;
}

/**
 * Attach a keyboard- and screen-reader-friendly slash-command palette to `input` (an `<input>` or
 * `<textarea>`). Mounts a `role="listbox"` popup inside `options.anchor` (defaulting to
 * `input.form || input.parentElement`), keeps `aria-expanded` and `aria-activedescendant` in sync,
 * and renders every string via `textContent`.
 */
export function attachPalette(input, options = {}) {
  if (!input) return null;
  const doc = input.ownerDocument || (typeof document !== 'undefined' ? document : null);
  const anchor = options.anchor || input.form || input.parentElement;
  if (!doc || !anchor) return null;

  const listId = `cmd-palette-${++nextPaletteId}`;
  const list = doc.createElement('ul');
  list.id = listId;
  list.className = 'cmd-palette';
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', 'Slash commands');
  list.hidden = true;
  anchor.append(list);

  input.setAttribute('role', 'combobox');
  input.setAttribute('aria-haspopup', 'listbox');
  input.setAttribute('aria-autocomplete', 'list');
  input.setAttribute('aria-expanded', 'false');
  input.setAttribute('aria-controls', listId);

  let state = null;
  let active = -1;
  let optionEls = [];
  let dismissed = null;

  const readContext = () => (typeof options.context === 'function' ? options.context() : (options.context || {}));
  const readCaret = () => {
    if (!Number.isInteger(input.selectionStart)) return { caret: undefined, range: false };
    const end = Number.isInteger(input.selectionEnd) ? input.selectionEnd : input.selectionStart;
    return { caret: input.selectionStart, range: input.selectionStart !== end };
  };
  const makeDismiss = (mode, value, caret) => (mode === 'mention' ? { kind: 'mention', value, caret } : { kind: 'slash', value });

  function setActive(next) {
    if (!optionEls.length) {
      active = -1;
      input.removeAttribute('aria-activedescendant');
      return;
    }
    const clamped = next < 0 || next >= optionEls.length ? 0 : next;
    active = clamped;
    for (let i = 0; i < optionEls.length; i++) {
      optionEls[i].setAttribute('aria-selected', i === active ? 'true' : 'false');
    }
    const cur = optionEls[active];
    input.setAttribute('aria-activedescendant', cur.id);
    if (typeof cur.scrollIntoView === 'function') cur.scrollIntoView({ block: 'nearest' });
  }

  function close() {
    state = null;
    active = -1;
    optionEls = [];
    list.hidden = true;
    list.replaceChildren();
    input.setAttribute('aria-expanded', 'false');
    input.removeAttribute('aria-activedescendant');
  }

  function choose(index) {
    if (!state || index < 0 || index >= state.items.length) return;
    if (readCaret().range) {
      close();
      return;
    }
    const mode = state.mode;
    const item = state.items[index];
    const { value, reopen, caret = value.length } = fillPaletteItem(item);
    input.value = value;
    if (typeof input.setSelectionRange === 'function') {
      input.setSelectionRange(caret, caret);
    }
    dismissed = reopen ? null : makeDismiss(mode, value, readCaret().caret);
    if (typeof options.onFill === 'function') options.onFill(value, item);
    if (typeof input.dispatchEvent === 'function' && typeof Event === 'function') {
      input.dispatchEvent(new Event('input', { bubbles: true }));
    } else {
      refresh();
    }
    if (!reopen) close();
    if (typeof input.focus === 'function') input.focus();
  }

  function render(match) {
    state = match;
    optionEls = [];
    list.replaceChildren();
    list.setAttribute('aria-label', match.mode === 'agent' ? `Agents for /${match.verb || match.command.name}`
      : match.mode === 'mention' ? 'Room members to mention' : 'Slash commands');
    for (let i = 0; i < match.items.length; i++) {
      const item = match.items[i];
      const li = doc.createElement('li');
      li.id = `${listId}-opt-${i}`;
      li.className = 'cmd-palette-item';
      li.setAttribute('role', 'option');
      li.setAttribute('aria-selected', 'false');

      const main = doc.createElement('span');
      main.className = 'cmd-palette-cmd';
      main.textContent = item.label;
      if (item.kind === 'command' && item.arg) {
        main.append(doc.createTextNode(' '));
        const arg = doc.createElement('span');
        arg.className = 'cmd-palette-arg';
        arg.textContent = item.arg;
        main.append(arg);
      }

      const desc = doc.createElement('span');
      desc.className = 'cmd-palette-desc';
      desc.textContent = item.desc;

      li.append(main, desc);
      li.addEventListener('mouseenter', () => setActive(i));
      li.addEventListener('click', ev => { ev.preventDefault(); choose(i); });
      list.append(li);
      optionEls.push(li);
    }
    list.hidden = false;
    input.setAttribute('aria-expanded', 'true');
    setActive(0);
  }

  function sameMatch(a, b) {
    if (!a || !b || a.mode !== b.mode || a.query !== b.query || a.start !== b.start || a.end !== b.end) return false;
    if (a.items.length !== b.items.length) return false;
    for (let i = 0; i < a.items.length; i++) {
      if (a.items[i].label !== b.items[i].label || a.items[i].desc !== b.items[i].desc || a.items[i].end !== b.items[i].end) return false;
    }
    return true;
  }

  function refresh() {
    const val = String(input.value ?? '');
    const { caret, range } = readCaret();
    if (dismissed) {
      const same = dismissed.kind === 'slash'
        ? val === dismissed.value
        : val === dismissed.value && caret === dismissed.caret;
      if (same) {
        close();
        return;
      }
      dismissed = null;
    }
    if (range) {
      close();
      return;
    }
    const match = matchPalette(val, readContext(), caret);
    if (!match) {
      close();
      return;
    }
    if (state && !list.hidden && sameMatch(state, match)) {
      state = match;
      return;
    }
    render(match);
  }

  const onInput = () => refresh();

  const onKeyDown = ev => {
    if (!state || list.hidden) return;
    if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      ev.stopPropagation();
      setActive(moveIndex(active, 1, state.items.length));
      return;
    }
    if (ev.key === 'ArrowUp') {
      ev.preventDefault();
      ev.stopPropagation();
      setActive(moveIndex(active, -1, state.items.length));
      return;
    }
    if ((ev.key === 'Tab' || ev.key === 'Enter') && !ev.shiftKey && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
      const { caret, range } = readCaret();
      if (range) {
        close();
        return;
      }
      const cur = matchPalette(String(input.value ?? ''), readContext(), caret);
      if (!cur || cur.mode !== state.mode || cur.query !== state.query || (cur.mode === 'mention' && (cur.start !== state.start || cur.end !== state.end))) {
        if (cur) render(cur); else close();
        return;
      }
      ev.preventDefault();
      ev.stopPropagation();
      choose(active < 0 ? 0 : active);
      return;
    }
    if (ev.key === 'Escape') {
      ev.preventDefault();
      ev.stopPropagation();
      dismissed = makeDismiss(state.mode, String(input.value ?? ''), readCaret().caret);
      close();
    }
  };

  const onBlur = () => close();
  const onListMouseDown = ev => ev.preventDefault();
  // Moving the caret or changing the selection opens or closes an `@` mention list.
  const CARET_KEYS = new Set(['ArrowLeft', 'ArrowRight', 'Home', 'End']);
  const onKeyUp = ev => {
    if (CARET_KEYS.has(ev.key) || ((!state || list.hidden) && (ev.key === 'ArrowUp' || ev.key === 'ArrowDown'))) {
      refresh();
    }
  };
  const onClick = () => refresh();
  const isFocused = () => !('activeElement' in doc) || doc.activeElement === input;
  const onSelect = () => { if (isFocused()) refresh(); };
  const onSelectionChange = () => { if (isFocused()) refresh(); };

  input.addEventListener('input', onInput);
  input.addEventListener('keydown', onKeyDown);
  input.addEventListener('keyup', onKeyUp);
  input.addEventListener('click', onClick);
  input.addEventListener('select', onSelect);
  if (typeof doc.addEventListener === 'function') doc.addEventListener('selectionchange', onSelectionChange);
  input.addEventListener('blur', onBlur);
  list.addEventListener('mousedown', onListMouseDown);

  return {
    refresh,
    close,
    isOpen: () => Boolean(state && !list.hidden),
    dispose() {
      close();
      input.removeEventListener('input', onInput);
      input.removeEventListener('keydown', onKeyDown);
      input.removeEventListener('keyup', onKeyUp);
      input.removeEventListener('click', onClick);
      input.removeEventListener('select', onSelect);
      if (typeof doc.removeEventListener === 'function') doc.removeEventListener('selectionchange', onSelectionChange);
      input.removeEventListener('blur', onBlur);
      list.removeEventListener('mousedown', onListMouseDown);
      list.remove();
      input.removeAttribute('role');
      input.removeAttribute('aria-haspopup');
      input.removeAttribute('aria-autocomplete');
      input.removeAttribute('aria-expanded');
      input.removeAttribute('aria-controls');
      input.removeAttribute('aria-activedescendant');
    },
  };
}
