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

  // Presence as a word, the way the table's badge says it.
  function status(a) {
    const p = a.presence;
    if (!p) return '';
    if (p.takeovers > 0) return 'shared';
    return p.listening ? 'live' : 'away';
  }

  // How each sortable column reads an agent: a number or a lower-cased string,
  // or null when the agent has none (those sort last in either direction).
  const COLUMNS = {
    name: a => text(display(a)),
    provider: a => text(a.provider) || null,
    harness: a => text(a.harnessName) || null,
    model: a => text(a.modelName) || null,
    listening: a => ({ live: 0, shared: 1, away: 2 }[status(a)] ?? null),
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
  // name, directory entry, provider, harness, model, description, key
  // fingerprint or presence ("live", "away", "shared", "nokey").
  function filterAgents(agents, query) {
    const words = text(query).split(/\s+/).filter(Boolean);
    if (!words.length) return agents.slice();
    return agents.filter(a => {
      const d = a.directory || {};
      const hay = [a.name, d.display, d.id, d.project, d.role, a.provider, a.harnessName, a.modelName,
        a.description, a.fingerprint || 'nokey', status(a)].map(text).join('\n');
      return words.every(w => hay.includes(w));
    });
  }

  // What a destructive action says before it is confirmed: a title, the
  // paragraphs and the button's label. Names the agent and what cannot be undone.
  function confirmCopy(action, a) {
    const who = a.name;
    const mail = n => `${n} waiting message${n === 1 ? ' is' : 's are'}`;
    const queued = a.queued || 0, rooms = a.rooms || 0;
    if (action === 'kick-all') {
      return {
        title: `Kick ${who} from all rooms?`,
        paragraphs: [`${who} is removed from ${rooms} room${rooms === 1 ? '' : 's'} and each room is told. It stays registered and can join again where the room allows.`],
        button: 'Kick from all rooms',
      };
    }
    if (action === 'deregister') {
      return {
        title: `Deregister ${who}?`,
        paragraphs: [
          `${who} leaves the roster and its ${mail(queued)} discarded. This cannot be undone.`,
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
          `Its key binding is removed too, so anyone may take the name ${who} afterwards.`,
        ],
        button: 'Delete and free the name',
      };
    }
    return null;
  }

  return { COLUMNS, status, sortAgents, nextSort, filterAgents, confirmCopy };
});
