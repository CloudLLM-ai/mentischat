// What the Operator types in the World's text box, and which existing dashboard request it
// becomes. No new write path: a message is `POST /dashboard/api/rooms/{room}/send {text}`
// (signed by the daemon's operator key, as from the Rooms page), `/broadcast TEXT` is that same
// send (the daemon turns it into a broadcast to every room the operator sits in), and the room
// commands are the room page's buttons: `POST /dashboard/api/rooms/{room}/{kick|ban|...}`.
// Chain-of-command commands (`/chief`, `/lead`, `/member`, and synonym `/unlead`) call
// `POST /dashboard/api/agents/{name}/role` via roleaction.js.
// Pure, so tests/world_commands.mjs can check every case.

import { ROLE_ACTIONS, ROOM_ROLE_LABELS, roleRequest } from './roleaction.js';

/**
 * Every slash command the dashboard's boxes know: one table shared by `parseInput`, `HELP`
 * and the slash-command palette (`palette.js`) so they cannot drift.
 *
 * `scope` is `'any'` (works in a room or on the island) or `'room'` (inside a room only).
 * `post` marks a room command that anyone who can post (in a room or to one agent) can run, not
 * only room admins.
 * `sealed` marks a room command that also works in an end-to-end encrypted room.
 * `suggest` names which agent list to offer after `/verb `, or null when none applies.
 * `aliases` lists accepted synonym verbs for the same command (e.g. `/unlead` for `/member`).
 */
export const COMMANDS = Object.freeze([
  { name: 'broadcast', arg: 'TEXT',  desc: 'Post to every non-encrypted room',     scope: 'any',   suggest: null },
  { name: 'me',        arg: 'TEXT',  desc: 'Say what you are doing, in the third person', scope: 'room', suggest: null, post: true },
  { name: 'invite',    arg: 'NAME',  desc: 'Invite a registered agent to this room', scope: 'room', suggest: 'invitees' },
  { name: 'kick',      arg: 'NAME',  desc: 'Remove a member from this room',        scope: 'room', suggest: 'members' },
  { name: 'ban',       arg: 'NAME',  desc: 'Remove and block an agent in this room', scope: 'room', suggest: 'members' },
  { name: 'unban',     arg: 'NAME',  desc: 'Lift a ban in this room',               scope: 'room', suggest: 'banned' },
  { name: 'promote',   arg: 'NAME',  desc: ROOM_ROLE_LABELS.promote,                scope: 'room', suggest: 'members', sealed: true },
  { name: 'demote',    arg: 'NAME',  desc: ROOM_ROLE_LABELS.demote,                 scope: 'room', suggest: 'members', sealed: true },
  { name: 'chief',     arg: 'NAME',  desc: ROLE_ACTIONS.chief.label,                scope: 'any',  suggest: 'chief' },
  { name: 'lead',      arg: 'NAME',  desc: ROLE_ACTIONS.lead.label,                 scope: 'any',  suggest: 'lead' },
  { name: 'member',    arg: 'NAME',  desc: ROLE_ACTIONS.member.label,               scope: 'any',  suggest: 'member', aliases: Object.freeze(['unlead']) },
  { name: 'pause',     arg: '[WHY]', desc: 'Pause the room (only admins can post)', scope: 'room', suggest: null, sealed: true },
  { name: 'resume',    arg: '',      desc: 'Resume a paused room',                  scope: 'room', suggest: null, sealed: true },
  { name: 'help',      arg: '',      desc: 'List the available slash commands',     scope: 'any',  suggest: null },
].map(Object.freeze));

/** Commands that name one agent, and the room action they call. */
const NAMED = Object.fromEntries(COMMANDS.filter(c => c.scope === 'room' && c.arg === 'NAME').map(c => [c.name, c.name]));
/** Room commands without a required agent name. */
const BARE = Object.fromEntries(COMMANDS.filter(c => c.scope === 'room' && c.arg !== 'NAME' && !c.post).map(c => [c.name, c.name]));
/** Chain-of-command verbs (including synonyms such as `unlead`) mapped to their canonical action id. */
const ROLE_VERBS = Object.fromEntries(
  COMMANDS.filter(c => c.scope === 'any' && c.arg === 'NAME')
    .flatMap(c => [[c.name, c.name], ...(c.aliases || []).map(alias => [alias, c.name])]),
);

/** What is said instead of the daemon's `system_room` refusal, or of sending what it would refuse. */
export const SYSTEM_ROOM_REFUSAL = 'This is a system room: its members follow the chain of command, so nobody can invite, kick, ban, promote, pause or delete there by hand.';

/**
 * Whether `command` can do anything in the room a box is in: `room` is `{ admin, secure, system }`.
 * A room command needs the operator's admin seat, in an end-to-end encrypted room the members'
 * clients run the group, and nobody manages a system room.
 */
export function commandWorks(command, room) {
  if (command.scope === 'any') return true;
  if (command.post) return !room.secure;
  return !room.system && room.admin !== false && (!room.secure || !!command.sealed);
}

/**
 * Format a `/me TEXT` action body for display: `"The Conductor TEXT"` for the operator,
 * `"NAME TEXT"` for any other agent, or `null` when `body` is not a `/me ` action with text.
 */
export function formatAction(body, from, isOperator) {
  if (typeof body !== 'string' || !body.startsWith('/me ')) return null;
  const text = body.slice(4).trim();
  return text ? `${isOperator ? 'The Conductor' : from} ${text}` : null;
}

const formatCommand = c => `/${c.name}${c.arg ? ' ' + c.arg : ''}`;

/** One-line summary of the World's slash commands, derived from `COMMANDS`. */
export const HELP = `Commands: ${COMMANDS.map(formatCommand).join(', ')}. Start with // to send a leading /.`;

const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/;

/**
 * Parse `input` typed in `room` (null in the overworld). `to` is the agent a direct message box
 * writes to: its plain text goes to that agent, whatever the room. Returns one of
 * `{ kind: 'send', text }`, `{ kind: 'direct', to, text }`, `{ kind: 'broadcast', text }`, `{ kind: 'op', op, agent? }`,
 * `{ kind: 'role', id: 'chief' | 'lead' | 'member', agent }`,
 * `{ kind: 'help' }`, `{ kind: 'none' }` (nothing to do) or `{ kind: 'error', message }`.
 */
export function parseInput(input, room, to = null) {
  const raw = String(input ?? '');
  if (!raw.trim()) return { kind: 'none' };
  const trimmed = raw.trimStart();
  if (trimmed.startsWith('//')) {
    const text = trimmed.slice(1);
    if (to) return { kind: 'direct', to, text };
    // The daemon reads any send that starts with /broadcast as a broadcast.
    if (/^\/broadcast(\s|$)/i.test(text)) return { kind: 'error', message: 'A message cannot start with /broadcast; reword it.' };
    return room ? { kind: 'send', text } : { kind: 'error', message: 'Walk into a room to talk, or use /broadcast TEXT.' };
  }
  if (!trimmed.startsWith('/')) {
    if (to) return { kind: 'direct', to, text: raw };
    return room ? { kind: 'send', text: raw } : { kind: 'error', message: 'Walk into a room to talk, or use /broadcast TEXT.' };
  }
  const [verbRaw, ...rest] = trimmed.slice(1).split(/\s+/);
  const verb = verbRaw.toLowerCase();
  const arg = trimmed.slice(1 + verbRaw.length).trim();
  if (verb === 'help' || verb === '?') return { kind: 'help' };
  if (verb === 'broadcast') {
    return arg ? { kind: 'broadcast', text: arg } : { kind: 'error', message: 'Usage: /broadcast TEXT' };
  }
  if (verb === 'me') {
    if (!arg) return { kind: 'error', message: 'Usage: /me TEXT' };
    const text = `/me ${arg}`;
    if (to) return { kind: 'direct', to, text };
    return room ? { kind: 'send', text } : { kind: 'error', message: 'Walk into a room to talk, or use /broadcast TEXT.' };
  }
  if (NAMED[verb]) {
    if (!room) return { kind: 'error', message: `/${verb} works inside a room.` };
    const agent = rest[0] ?? '';
    if (!NAME.test(agent) || rest.length > 1) return { kind: 'error', message: `Usage: /${verb} NAME` };
    return { kind: 'op', op: NAMED[verb], agent };
  }
  // Chain-of-command roles belong to the agent, not a room: the commands work on the island too.
  if (ROLE_VERBS[verb]) {
    const agent = rest[0] ?? '';
    if (!NAME.test(agent) || rest.length > 1) return { kind: 'error', message: `Usage: /${verb} NAME` };
    return { kind: 'role', id: ROLE_VERBS[verb], agent };
  }
  if (BARE[verb]) {
    if (!room) return { kind: 'error', message: `/${verb} works inside a room.` };
    // `/pause WHY` tells every member why.
    return verb === 'pause' && arg ? { kind: 'op', op: 'pause', reason: arg } : { kind: 'op', op: BARE[verb] };
  }
  return { kind: 'error', message: `Unknown command /${verbRaw}. ${HELP}` };
}

/**
 * The dashboard request for a parsed command: `{ path, body }` under `/dashboard/api`, or null.
 * `room` is the room the box is in; a broadcast from the overworld goes through `anyRoom`, any
 * room the operator can post in (the daemon sends a broadcast to all of them whichever it is).
 */
export function requestFor(cmd, room, anyRoom) {
  const enc = encodeURIComponent;
  switch (cmd.kind) {
    case 'send':
      return room ? { path: `/rooms/${enc(room)}/send`, body: { text: cmd.text } } : null;
    case 'broadcast': {
      const via = room || anyRoom;
      return via ? { path: `/rooms/${enc(via)}/send`, body: { text: `/broadcast ${cmd.text}` } } : null;
    }
    case 'op':
      return room ? { path: `/rooms/${enc(room)}/${cmd.op}`, body: cmd.agent ? { agent: cmd.agent } : cmd.reason ? { reason: cmd.reason } : {} } : null;
    case 'role':
    case 'lead':
      return roleRequest(cmd.id, cmd.agent);
    default:
      return null;
  }
}
