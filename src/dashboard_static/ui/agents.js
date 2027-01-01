// The Agents page's table logic: sort, filter and the confirmation texts.
//
// Pure functions with no DOM, so `node --test tests/dashboard_agents.mjs` can
// run them. The page loads this file with a plain <script> (it sets
// `MentisAgents`); Node loads it with require(). Served without the PIN: it
// holds no data.
'use strict';
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.MentisAgents = api;
})(typeof self !== 'undefined' ? self : this, function () {
  const text = v => String(v == null ? '' : v).toLowerCase();
  const display = a => (a.directory && a.directory.display) || a.name;

  // What the dashboard says of each system room (the overview's `system` field): the title people
  // read in place of its name, and why it has no management controls. The World reads it too.
  const SYSTEM_ROOMS = {
    'chiefs-mansion': { title: 'Chiefs-Mansion', note: 'Only you and the Chiefs of Staff meet here. Appointing a Chief seats them at once. Demoting or removing them takes them out. Nobody joins, leaves, invites, kicks, bans or deletes by hand.' },
    'leaders-league': { title: 'Leaders-League Stadium', note: 'The Conductor and the Chiefs of Staff address every Leader here. Its members are the Leaders, the Chiefs of Staff and you: promoting an agent to Leader seats it at once, demoting it or removing it takes it out. Nobody joins, leaves, invites, kicks, bans or deletes by hand.' },
  };
  // A room's name as people read it, for a system room's `system` field or its name.
  const titleOf = (system, room) => (SYSTEM_ROOMS[system] && SYSTEM_ROOMS[system].title) || room;

  const ROLE_ORDER = { chief_of_staff: 0, lead: 1, member: 2 };
  const ROLE_SEARCH = { chief_of_staff: 'chief_of_staff chief of staff', lead: 'lead leader', member: 'member' };
  // The agent's chain-of-command role: `chief_of_staff`, `lead`, or `member` for every other
  // agent (falls back to the legacy `lead` boolean when `role` is absent). A directory entry's
  // role is a separate, local label.
  const role = a => (a && (a.role === 'chief_of_staff' || a.role === 'lead' || a.role === 'member')
    ? a.role
    : (a && a.lead ? 'lead' : 'member'));

  // Presence as a word, the way the table's badge says it.
  function status(a) {
    const p = a.presence;
    if (!p) return '';
    if (p.takeovers > 0) return 'shared';
    if (p.listening) return 'live';
    // Nothing open, but a request within the daemon's window (10 minutes): busy, not away.
    return p.recentlyActive ? 'active' : 'away';
  }

  // How long a name counts as in use by two sessions after its takeover count last rose.
  const SHARED_FOR_MS = 10 * 60 * 1000;
  // The daemon only counts takeovers up, so only a rise seen here says two sessions are at it
  // now. `before` is what the last call returned: each name's count and the time until which it
  // counts. The first count seen for a name, and a fallen one (a new daemon), start over.
  function noteTakeovers(before, agents, now) {
    return new Map(agents.map(a => {
      const count = (a.presence && a.presence.takeovers) || 0, last = before.get(a.name);
      const until = !last || count < last.count ? 0 : count > last.count ? now + SHARED_FOR_MS : last.until;
      return [a.name, { count, until }];
    }));
  }

  // How each sortable column reads an agent: a number or a lower-cased string,
  // or null when the agent has none (those sort last in either direction).
  const COLUMNS = {
    name: a => text(display(a)),
    role: a => ROLE_ORDER[role(a)], // `chief_of_staff` < `lead` < `member`
    provider: a => text(a.provider) || null,
    harness: a => text(a.harnessName) || null,
    model: a => text(a.modelName) || null,
    listening: a => ({ live: 0, active: 1, shared: 2, away: 3 }[status(a)] ?? null),
    unread: a => (typeof a.queued === 'number' ? a.queued : null),
    rooms: a => (typeof a.rooms === 'number' ? a.rooms : null),
    seen: a => (typeof a.seenSecsAgo === 'number' ? a.seenSecsAgo : null),
    key: a => text(a.fingerprint) || null,
  };

  // Sorted copy of `agents` by column `key` ('asc' or 'desc'); ties by name so
  // the order is stable between refreshes.
  function sortAgents(agents, key, dir) {
    const read = COLUMNS[key] || COLUMNS.name;
    const sign = dir === 'desc' ? -1 : 1;
    return agents.slice().sort((a, b) => {
      const x = read(a), y = read(b);
      if (x === null && y !== null) return 1;
      if (y === null && x !== null) return -1;
      if (x !== null && y !== null && x !== y) return (x < y ? -1 : 1) * sign;
      return COLUMNS.name(a) < COLUMNS.name(b) ? -1 : COLUMNS.name(a) > COLUMNS.name(b) ? 1 : 0;
    });
  }

  // The sort after a click on column `key`: the same column flips, a new one
  // starts ascending (numbers that mean "most" start descending).
  function nextSort(current, key) {
    if (current && current.key === key) return { key, dir: current.dir === 'asc' ? 'desc' : 'asc' };
    return { key, dir: ['unread', 'rooms'].includes(key) ? 'desc' : 'asc' };
  }

  // Agents matching every space-separated word of `query`, in any of their
  // name, role ("chief of staff", "lead", "member"), directory entry, provider, harness, model,
  // description, key fingerprint or presence ("live", "away", "shared", "nokey").
  function filterAgents(agents, query) {
    const words = text(query).split(/\s+/).filter(Boolean);
    if (!words.length) return agents.slice();
    return agents.filter(a => {
      const d = a.directory || {};
      const hay = [a.name, ROLE_SEARCH[role(a)], d.display, d.id, d.project, d.role, a.provider, a.harnessName, a.modelName,
        a.description, a.fingerprint || 'nokey', status(a)].map(text).join('\n');
      return words.every(w => hay.includes(w));
    });
  }

  const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
  const lower = v => String(v == null ? '' : v).toLowerCase();
  // "The room x", or "The rooms x, y and z".
  const listRooms = names => names.length < 2 ? `The room ${names.join('')}` : `The rooms ${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;

  // Why Kick all left a room alone, from the daemon's reason code.
  const SKIP_REASONS = {
    secure_room: 'end-to-end encrypted',
    system_room: 'a system room, which follows the chain of command',
    not_an_admin: 'the operator is not an admin there',
    not_a_member: 'no longer a member',
    room_not_found: 'the room is gone',
    operator_protected: 'protected',
  };
  // Deregister and Delete take the agent out of every room, encrypted ones too (the daemon's
  // removal drops each membership; a removed agent cannot keep one), unlike Kick all.
  const LEAVES_ROOMS = 'It also leaves every room it is in, end-to-end encrypted rooms included (Kick all skips those): a removed agent cannot keep a membership.';
  const skipReason = code => SKIP_REASONS[code] || String(code || 'unknown');

  // What a destructive action says before it is confirmed: a title, the
  // paragraphs and the button's label. Names the agent and what cannot be undone.
  // `rooms` is the overview's room list, when known: Kick all names the
  // end-to-end encrypted and system rooms it will leave alone.
  function confirmCopy(action, a, rooms) {
    const who = a.name;
    const mail = n => `${n} waiting message${n === 1 ? ' is' : 's are'}`;
    const queued = a.queued || 0;
    if (action === 'kick-all') {
      // The daemon skips end-to-end encrypted rooms (their members' clients run the group, the
      // operator is no admin there), system rooms (nobody kicks there) and any room the kick
      // fails in, and says which afterwards.
      const its = (Array.isArray(rooms) ? rooms : [])
        .filter(r => (r.members || []).some(m => lower(m.agent ?? m) === lower(who)));
      const sealed = its.filter(r => r.encrypted).map(r => r.room);
      const system = its.filter(r => r.system).map(r => titleOf(r.system, r.room));
      const n = typeof a.rooms === 'number' ? a.rooms : null;
      const where = n === null
        ? 'every room it is in where the operator can act'
        : sealed.length + system.length ? `${Math.max(0, n - sealed.length - system.length)} of its ${plural(n, 'room')}` : plural(n, 'room');
      const paragraphs = [`${who} is removed from ${where}, and those rooms are told.`];
      const stays = [];
      if (sealed.length) stays.push(`${listRooms(sealed)} ${sealed.length === 1 ? 'is' : 'are'} end-to-end encrypted: the operator is not an admin there, so ${who} stays.`);
      if (system.length) stays.push(`${listRooms(system)} ${system.length === 1 ? 'is a system room, which follows' : 'are system rooms, which follow'} the chain of command, so ${who} stays.`);
      paragraphs.push(stays.length
        ? [...stays, 'Any other room the kick fails in is listed afterwards.'].join(' ')
        : 'End-to-end encrypted rooms are skipped, since the operator is not an admin there; any room the kick fails in is listed afterwards.');
      paragraphs.push('It stays registered and can join again where a room allows.');
      return { title: `Kick ${who} from every room the operator can act in?`, paragraphs, button: 'Kick from eligible rooms' };
    }
    if (action === 'deregister') {
      return {
        title: `Deregister ${who}?`,
        paragraphs: [
          `${who} leaves the roster and its ${mail(queued)} discarded. This cannot be undone.`,
          LEAVES_ROOMS,
          'Its key stays bound, so the name stays reserved for that key: the real agent can reclaim it, and nobody else can take it.',
        ],
        button: 'Deregister',
      };
    }
    if (action === 'delete') {
      return {
        title: `Delete ${who} and free its name?`,
        paragraphs: [
          `${who} leaves the roster and its ${mail(queued)} discarded. This cannot be undone.`,
          LEAVES_ROOMS,
          `Its key binding is removed too, so anyone may take the name ${who} afterwards.`,
        ],
        button: 'Delete and free the name',
      };
    }
    return null;
  }

  // The toast after Kick all: the rooms it left, then each room it skipped and why.
  function kickAllResult(r) {
    const kicked = Array.isArray(r.kicked) ? r.kicked : [];
    const skipped = Array.isArray(r.skipped) ? r.skipped : [];
    let text = `${r.agent} kicked from ${plural(kicked.length, 'room')}`;
    if (kicked.length) text += ': ' + kicked.join(', ');
    if (skipped.length) text += '. Skipped ' + skipped.map(s => `${s.reason === 'system_room' ? titleOf(s.room, s.room) : s.room} (${skipReason(s.reason)})`).join(', ');
    return text;
  }

  // Whether the result of an action stays up until dismissed: a Kick all that skipped rooms
  // lists them, which takes longer to read than a toast's 2.5 s.
  function holdsResult(r) {
    return r.action === 'kick-all' && Array.isArray(r.skipped) && r.skipped.length > 0;
  }

  // The confirmation before one message goes to all `n` agents.
  function sendAllCopy(n) {
    return {
      safe: true,
      title: `Send to ${plural(n, 'agent')}?`,
      paragraphs: ['Every registered agent gets it as a direct message from you, in a room or not. It can wake each one that is listening.'],
      button: `Send to ${plural(n, 'agent')}`,
    };
  }

  // Why a message did not reach an agent, in words; other codes are shown as they are.
  const UNSENT = { queue_full: 'its inbox is full', unregistered: 'it left', storage_full: 'the daemon is full', storage_unavailable: 'it could not be saved to disk, but the agent may have seen it' };
  const unsentReason = code => UNSENT[code] || code;

  // What came of a message to all: how many agents took it, and each one that did not and why.
  function sendAllResult(r) {
    const sent = r.sent.length, failed = r.failed;
    if (!failed.length) return { ok: true, text: `Sent to ${plural(sent, 'agent')}.` };
    return { ok: false, text: `Sent to ${sent} of ${plural(sent + failed.length, 'agent')}. Not sent to ${failed.map(f => `${f.agent} (${unsentReason(f.code)})`).join(', ')}.` };
  }

  // What to say when a send fails as a whole. The daemon answers an error, which has a code, before
  // it sends anything to all. Without an answer nobody knows how far it got.
  function sendFailure(e, all) {
    if (e.code) return `Not sent: ${UNSENT[e.code] || e.message}`;
    return `The daemon did not answer. ${all ? 'Some agents' : 'The agent'} may have the message: check Mail before you send it again.`;
  }

  return { SYSTEM_ROOMS, COLUMNS, role, status, sortAgents, nextSort, filterAgents, confirmCopy, kickAllResult, holdsResult, sendAllCopy, sendAllResult, sendFailure, noteTakeovers };
});
