// What the Operator types in the World's text box, and which existing dashboard request it
// becomes. No new write path: a message is `POST /dashboard/api/rooms/{room}/send {text}`
// (signed by the daemon's operator key, as from the Rooms page), `/broadcast TEXT` is that same
// send (the daemon turns it into a broadcast to every room the operator sits in), and the room
// commands are the room page's buttons: `POST /dashboard/api/rooms/{room}/{kick|ban|...}`.
// Pure, so tests/world_commands.mjs can check every case.

import { leadRequest } from './roleaction.js';

/** Commands that name one agent, and the room action they call. */
const NAMED = { kick: 'kick', ban: 'ban', unban: 'unban', invite: 'invite', promote: 'promote', demote: 'demote' };
/** Commands without an argument. */
const BARE = { pause: 'pause', resume: 'resume' };

export const HELP = 'Commands: /broadcast TEXT, /kick NAME, /ban NAME, /unban NAME, /invite NAME, /promote NAME, /demote NAME, /lead NAME, /unlead NAME, /pause [WHY], /resume. Start with // to send a leading /.';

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
