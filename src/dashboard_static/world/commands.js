// What the Operator types in the World's text box, and which existing dashboard request it
// becomes. No new write path: a message is `POST /dashboard/api/rooms/{room}/send {text}`
// (signed by the daemon's operator key, as from the Rooms page), `/broadcast TEXT` is that same
// send (the daemon turns it into a broadcast to every room the operator sits in), and the room
// commands are the room page's buttons: `POST /dashboard/api/rooms/{room}/{kick|ban|...}`.
// Pure, so tests/world_commands.mjs can check every case.

import { leadRequest } from './roleaction.js';

/**
 * Every slash command the dashboard's boxes know: one table shared by `parseInput`, `HELP`
 * and the slash-command palette (`palette.js`) so they cannot drift.
 *
 * `scope` is `'any'` (works in a room or on the island) or `'room'` (inside a room only).
 * `dashboard` is true when the Rooms page's `#chat-form` (`POST /rooms/{room}/send`) handles it.
 * `suggest` names which agent list to offer after `/verb `, or null when none applies.
 */
export const COMMANDS = Object.freeze([
  { name: 'broadcast', arg: 'TEXT',  desc: 'Post to every non-encrypted room',     scope: 'any',  dashboard: true,  suggest: null },
  { name: 'invite',    arg: 'NAME',  desc: 'Invite a registered agent to this room', scope: 'room', dashboard: false, suggest: 'invitees' },
  { name: 'kick',      arg: 'NAME',  desc: 'Remove a member from this room',        scope: 'room', dashboard: false, suggest: 'members' },
  { name: 'ban',       arg: 'NAME',  desc: 'Remove and block an agent in this room', scope: 'room', dashboard: false, suggest: 'members' },
  { name: 'unban',     arg: 'NAME',  desc: 'Lift a ban in this room',               scope: 'room', dashboard: false, suggest: 'banned' },
  { name: 'promote',   arg: 'NAME',  desc: 'Make a member a ChatRoom Admin',        scope: 'room', dashboard: false, suggest: 'members' },
  { name: 'demote',    arg: 'NAME',  desc: 'Make a ChatRoom Admin a participant',   scope: 'room', dashboard: false, suggest: 'members' },
  { name: 'lead',      arg: 'NAME',  desc: 'Make an agent a lead',                  scope: 'any',  dashboard: false, suggest: 'lead' },
  { name: 'unlead',    arg: 'NAME',  desc: 'Take the lead role off an agent',       scope: 'any',  dashboard: false, suggest: 'unlead' },
  { name: 'pause',     arg: '[WHY]', desc: 'Pause the room (only admins can post)', scope: 'room', dashboard: false, suggest: null },
  { name: 'resume',    arg: '',      desc: 'Resume a paused room',                  scope: 'room', dashboard: false, suggest: null },
  { name: 'help',      arg: '',      desc: 'List the available slash commands',     scope: 'any',  dashboard: false, suggest: null },
].map(Object.freeze));

/** Commands that name one agent, and the room action they call. */
const NAMED = Object.fromEntries(COMMANDS.filter(c => c.scope === 'room' && c.arg === 'NAME').map(c => [c.name, c.name]));
/** Room commands without a required agent name. */
const BARE = Object.fromEntries(COMMANDS.filter(c => c.scope === 'room' && c.arg !== 'NAME').map(c => [c.name, c.name]));

const formatCommand = c => `/${c.name}${c.arg ? ' ' + c.arg : ''}`;

/** One-line summary of the World's slash commands, derived from `COMMANDS`. */
export const HELP = `Commands: ${COMMANDS.map(formatCommand).join(', ')}. Start with // to send a leading /.`;

const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/;

/**
 * Parse `input` typed in `room` (null in the overworld). Returns one of
 * `{ kind: 'send', text }`, `{ kind: 'broadcast', text }`, `{ kind: 'op', op, agent? }`, `{ kind: 'lead', id: 'lead' | 'unlead', agent }`,
 * `{ kind: 'help' }`, `{ kind: 'none' }` (nothing to do) or `{ kind: 'error', message }`.
 */
export function parseInput(input, room) {
  const raw = String(input ?? '');
  if (!raw.trim()) return { kind: 'none' };
  const trimmed = raw.trimStart();
  if (trimmed.startsWith('//')) {
    const text = trimmed.slice(1);
    // The daemon reads any send that starts with /broadcast as a broadcast.
    if (/^\/broadcast(\s|$)/i.test(text)) return { kind: 'error', message: 'A message cannot start with /broadcast; reword it.' };
    return room ? { kind: 'send', text } : { kind: 'error', message: 'Walk into a room to talk, or use /broadcast TEXT.' };
  }
  if (!trimmed.startsWith('/')) {
    return room ? { kind: 'send', text: raw } : { kind: 'error', message: 'Walk into a room to talk, or use /broadcast TEXT.' };
  }
  const [verbRaw, ...rest] = trimmed.slice(1).split(/\s+/);
  const verb = verbRaw.toLowerCase();
  const arg = trimmed.slice(1 + verbRaw.length).trim();
  if (verb === 'help' || verb === '?') return { kind: 'help' };
  if (verb === 'broadcast') {
    return arg ? { kind: 'broadcast', text: arg } : { kind: 'error', message: 'Usage: /broadcast TEXT' };
  }
  if (NAMED[verb]) {
    if (!room) return { kind: 'error', message: `/${verb} works inside a room.` };
    const agent = rest[0] ?? '';
    if (!NAME.test(agent) || rest.length > 1) return { kind: 'error', message: `Usage: /${verb} NAME` };
    return { kind: 'op', op: NAMED[verb], agent };
  }
  // A lead is the agent's own, not a room's: the command works on the island too.
  if (verb === 'lead' || verb === 'unlead') {
    const agent = rest[0] ?? '';
    if (!NAME.test(agent) || rest.length > 1) return { kind: 'error', message: `Usage: /${verb} NAME` };
    return { kind: 'lead', id: verb, agent };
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
    case 'lead':
      return leadRequest(cmd.id, cmd.agent);
    default:
      return null;
  }
}
