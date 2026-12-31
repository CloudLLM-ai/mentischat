// The agent action card of the World view, as a model: which actions the Operator may take on an
// agent where it stands (a room's hall or the island), grouped into "Chain of command",
// "Chatroom Management" and a plain group for agent-wide/local actions, what a destructive one
// says before it runs, the request each one sends through the dashboard's existing routes, and
// what the toast says afterwards. Pure, so tests/world_agentmenu.mjs can check every case;
// view.js draws it.
//
// Room actions are the room page's: `POST /dashboard/api/rooms/{room}/{kick|ban|promote|demote}`
// with `{ agent }`. Agent-wide actions are the Agents page's:
// `POST /dashboard/api/agents/{name}/{disconnect|kick-all|deregister|delete}`; Make Chief of
// Staff, Make Leader and the Member button (Demote Leader to Member, Demote Chief of Staff to
// Member) are `POST /dashboard/api/agents/{name}/role`
// (roleaction.js). A whisper is a signed direct message, `POST /dashboard/api/direct` with
// `{ to, text }`. None of them is ever offered for, or sent about, the Operator itself.

import {
  CHAIN_SECTION_TITLE,
  ROOM_SECTION_TITLE,
  ROOM_ROLE_LABELS,
  ROLE_ACTIONS,
  agentRole,
  isRoleAction,
  roleActionIds,
  roleActionLabel,
  roleActionInsignia,
  ROOM_ROLE_INSIGNIA,
  roleRequest,
  roleResultText,
  roleFailureText,
} from './roleaction.js';

const lower = s => String(s ?? '').toLowerCase();
const enc = s => encodeURIComponent(String(s));
const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;
/** "The room x", or "The rooms x, y and z". */
const listRooms = names => names.length < 2 ? `The room ${names.join('')}` : `The rooms ${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;

/** Why Kick all left a room alone, from the daemon's reason code (the same words as the Agents page). */
const SKIP_REASONS = {
  secure_room: 'end-to-end encrypted',
  system_room: 'a system room, which follows the chain of command',
  not_an_admin: 'the operator is not an admin there',
  not_a_member: 'no longer a member',
  room_not_found: 'the room is gone',
  operator_protected: 'protected',
};
/** Deregister and Delete take the agent out of every room, encrypted ones too (the daemon's
 * removal drops each membership; a removed agent cannot keep one), unlike Kick all. */
const LEAVES_ROOMS = 'It also leaves every room it is in, end-to-end encrypted rooms included (Kick all skips those): a removed agent cannot keep a membership.';
const skipReason = code => SKIP_REASONS[code] ?? String(code ?? 'unknown');

/** Every action: its label, whether it asks before it runs, its route scope (`local`, `direct`,
 * `room` or `agent`) and its card section (`'chain'`, `'room'` or `null`). */
export const ACTIONS = {
  chief: { label: ROLE_ACTIONS.chief.label, scope: 'agent', confirm: false, section: 'chain' },
  lead: { label: ROLE_ACTIONS.lead.label, scope: 'agent', confirm: false, section: 'chain' },
  member: { label: ROLE_ACTIONS.member.label, scope: 'agent', confirm: false, section: 'chain' },
  promote: { label: ROOM_ROLE_LABELS.promote, scope: 'room', confirm: false, section: 'room' },
  demote: { label: ROOM_ROLE_LABELS.demote, scope: 'room', confirm: false, section: 'room' },
  kick: { label: 'Kick from this room', scope: 'room', confirm: true, section: 'room' },
  ban: { label: 'Ban from this room', scope: 'room', confirm: true, section: 'room' },
  'kick-all': { label: 'Kick from all eligible rooms', scope: 'agent', confirm: true, section: 'room' },
  whisper: { label: 'Whisper', scope: 'direct', confirm: false, section: null },
  last: { label: 'Read its last message', scope: 'local', confirm: false, section: null },
  follow: { label: 'Follow', scope: 'local', confirm: false, section: null },
  disconnect: { label: 'Disconnect', scope: 'agent', confirm: false, section: null },
  deregister: { label: 'Deregister', scope: 'agent', confirm: true, section: null },
  delete: { label: 'Delete and free the name', scope: 'agent', confirm: true, section: null },
};

const action = id => ({ id, ...ACTIONS[id] });
const withInsignia = (a, insignia) => (insignia ? { ...a, insignia: { ...insignia } } : a);
const isOperator = (agent, operator) => !!agent?.operator || (operator != null && lower(agent?.name) === lower(operator));

/**
 * The sectioned actions for `agent` (`{ name, operator?, role?, lead? }`) seen from `ctx`:
 * `{ operator, room }`, where `room` is the open hall (`{ name, members, admins, secure }`) or
 * null on the island. Returns `[{ id: 'chain' | 'room' | 'other', title: string | null, actions }]`;
 * a role or admin button's action also has `insignia: { icon, gone }`, the badge it shows.
 * The Operator's own sprite only offers Follow in a single plain group. In a sealed vault
 * (end-to-end encrypted) the operator moderates nothing in that room, while chain-of-command
 * actions and Kick from all eligible rooms stay available.
 */
export function agentActionSections(agent, { operator = null, room = null } = {}) {
  if (isOperator(agent, operator)) {
    return [{ id: 'other', title: null, actions: [action('follow')] }];
  }
  const member = room && (room.members || []).some(m => lower(m) === lower(agent.name));
  const chainIds = roleActionIds(agent);
  const roomIds = [];
  if (member && !room.secure && !room.system) {
    const admin = (room.admins || []).some(m => lower(m) === lower(agent.name));
    roomIds.push(admin ? 'demote' : 'promote', 'kick', 'ban');
  }
  roomIds.push('kick-all');
  const otherIds = ['whisper'];
  if (member && !room.secure) otherIds.push('last');
  otherIds.push('follow', 'disconnect', 'deregister', 'delete');
  return [
    // The Member button names the role it takes away (Demote Leader to Member).
    // Role buttons carry the badge they give, or the one they take away (shown faded).
    { id: 'chain', title: CHAIN_SECTION_TITLE, actions: chainIds.map(id => withInsignia({ ...action(id), label: roleActionLabel(id, agent) }, roleActionInsignia(id, agent))) },
    { id: 'room', title: ROOM_SECTION_TITLE, actions: roomIds.map(id => withInsignia(action(id), ROOM_ROLE_INSIGNIA[id])) },
    { id: 'other', title: null, actions: otherIds.map(action) },
  ];
}

/**
 * Flat list of actions for `agent` seen from `ctx`, in section and menu order.
 * Returns `[{ id, label, scope, confirm, section }]`.
 */
export function agentActions(agent, ctx = {}) {
  return agentActionSections(agent, ctx).flatMap(s => s.actions);
}

/**
 * What a destructive action says before it runs: `{ title, body: [paragraphs], button }`, or
 * null when the action does not ask. `info` is what the overview knows of the agent
 * (`queued` waiting messages, `rooms` count, and `encrypted`: the names of the end-to-end
 * encrypted rooms it is in, which Kick all leaves alone); `room` the open hall.
 */
export function confirmCopy(id, info, room = null) {
  const who = info?.name ?? 'this agent';
  const queued = typeof info?.queued === 'number' ? info.queued : null;
  const mail = queued === null ? 'Its waiting messages are discarded.' : queued === 1 ? 'Its 1 waiting message is discarded.' : `Its ${queued} waiting messages are discarded.`;
  const where = room ? `the room ${room.name}` : 'the room';
  switch (id) {
    case 'kick':
      return { title: `Kick ${who} from ${where}?`, body: [`${who} leaves ${where} and the room is told. It can join again unless the room is private.`], button: 'Kick' };
    case 'ban':
      return { title: `Ban ${who} from ${where}?`, body: [`${who} leaves ${where} and cannot join it again until it is unbanned.`], button: 'Ban' };
    case 'kick-all': {
      // The daemon skips end-to-end encrypted rooms (the operator is no admin there), system
      // rooms and any room the kick fails in, and says which afterwards: promise only the rest.
      const n = typeof info?.rooms === 'number' ? info.rooms : Array.isArray(info?.rooms) ? info.rooms.length : null;
      const sealed = Array.isArray(info?.encrypted) ? info.encrypted.map(String) : [];
      const system = Array.isArray(info?.system) ? info.system.map(String) : [];
      const rooms = n === null
        ? 'every room it is in where the operator can act'
        : sealed.length + system.length ? `${Math.max(0, n - sealed.length - system.length)} of its ${plural(n, 'room')}` : plural(n, 'room');
      const body = [`${who} is removed from ${rooms}, and those rooms are told.`];
      const stays = [];
      if (sealed.length) stays.push(`${listRooms(sealed)} ${sealed.length === 1 ? 'is' : 'are'} end-to-end encrypted: the operator is not an admin there, so ${who} stays.`);
      if (system.length) stays.push(`${listRooms(system)} ${system.length === 1 ? 'is a system room, which follows' : 'are system rooms, which follow'} the chain of command, so ${who} stays.`);
      body.push(stays.length
        ? [...stays, 'Any other room the kick fails in is listed afterwards.'].join(' ')
        : 'End-to-end encrypted rooms are skipped, since the operator is not an admin there; any room the kick fails in is listed afterwards.');
      body.push('It stays registered and can join again where a room allows.');
      return { title: `Kick ${who} from every room the operator can act in?`, body, button: 'Kick from eligible rooms' };
    }
    case 'deregister':
      return {
        title: `Deregister ${who}?`,
        body: [`${who} leaves the roster. ${mail} This cannot be undone.`, LEAVES_ROOMS, 'Its key stays bound, so the name stays reserved for that key: the real agent can reclaim it, nobody else can take it.'],
        button: 'Deregister',
      };
    case 'delete':
      return {
        title: `Delete ${who} and free its name?`,
        body: [`${who} leaves the roster. ${mail} This cannot be undone.`, LEAVES_ROOMS, `Its key binding is removed too, so anyone may take the name ${who} afterwards.`],
        button: 'Delete and free the name',
      };
    default:
      return null;
  }
}

/**
 * The request for action `id` on `agent` in `room` (null on the island): `{ path, body }` under
 * `/dashboard/api`, or null for a local action, a room action without a room, an empty whisper,
 * or any action on the Operator (`operator` is its name).
 */
export function actionRequest(id, agent, room = null, text = '', operator = null) {
  if (isOperator(agent, operator)) return null;
  const name = String(agent.name);
  if (isRoleAction(id)) return roleRequest(id, name);
  const a = ACTIONS[id];
  if (!a) return null;
  switch (a.scope) {
    case 'direct': {
      const said = String(text ?? '').trim();
      return said ? { path: '/direct', body: { to: name, text: said } } : null;
    }
    case 'room':
      return room ? { path: `/rooms/${enc(room.name)}/${id}`, body: { agent: name } } : null;
    case 'agent':
      return { path: `/agents/${enc(name)}/${id}`, body: {} };
    default:
      return null;
  }
}

/** The toast after action `id` on `name` succeeded with the daemon's `reply`. */
export function resultText(id, name, room, reply) {
  if (isRoleAction(id)) return roleResultText(id, name);
  const where = room ? `the room ${room.name}` : 'the room';
  switch (id) {
    case 'whisper': return `Whispered to ${name}.`;
    case 'kick': return `${name} was kicked from ${where}.`;
    case 'ban': return `${name} is banned from ${where}.`;
    case 'promote': return `${name} is now an admin of ${where}.`;
    case 'demote': return `${name} is no longer an admin of ${where}.`;
    case 'disconnect': return `${name} was disconnected: ${plural(Number(reply?.streams) || 0, 'stream')} closed.`;
    case 'kick-all': {
      const kicked = Array.isArray(reply?.kicked) ? reply.kicked.length : 0;
      const skipped = Array.isArray(reply?.skipped) ? reply.skipped : [];
      const why = skipped.map(s => `${s?.room} (${skipReason(s?.reason)})`).join(', ');
      return `${name} was kicked from ${plural(kicked, 'room')}${skipped.length ? `; skipped ${why}` : ''}.`;
    }
    case 'deregister': return `${name} was deregistered.`;
    case 'delete': return `${name} was deleted; the name is free.`;
    default: return 'Done.';
  }
}

/** Whether the toast after action `id` stays up until dismissed: a Kick all that skipped rooms
 * lists each one and why, which takes longer to read than a toast lasts. */
export function holdsResult(id, reply) {
  return id === 'kick-all' && Array.isArray(reply?.skipped) && reply.skipped.length > 0;
}

const VERBS = { whisper: 'whisper to', kick: 'kick', ban: 'ban', promote: 'promote', demote: 'demote', disconnect: 'disconnect', 'kick-all': 'kick', deregister: 'deregister', delete: 'delete' };

/** The toast after action `id` on `name` failed with `error` (`{ message?, code? }`). */
export function failureText(id, name, error) {
  if (isRoleAction(id)) return roleFailureText(id, name, error);
  const why = error?.message || error?.code || 'unknown error';
  return `Could not ${VERBS[id] ?? id} ${name}${id === 'kick-all' ? ' from its rooms' : ''}: ${why}`;
}

/**
 * How an agent's presence reads on its card and tooltip: `listening` while something attends its
 * mail, `active N min ago` while it has made a request within the daemon's window (10 minutes)
 * with nothing open, else `away (asleep)`. The Conductor is never asleep. `p`:
 * `{ listening, awake, ago }`, `ago` being whole seconds since its last request or null.
 */
export function presenceText(p, operator = false) {
  if (p.listening || operator) return 'listening';
  if (!p.awake) return 'away (asleep)';
  const mins = Math.floor((Number(p.ago) || 0) / 60);
  return mins < 1 ? 'active just now' : `active ${mins} min ago`;
}

/**
 * The card's lines about an agent: `{ role, lead, runs, status, key, waiting }`, from the
 * overview's entry (`info`, may be null while it loads) and the World's own (`seen`: role, lead,
 * listening, shared).
 */
export function describeAgent(info, seen = {}) {
  const given = (...xs) => xs.filter(Boolean).join(' ') || 'not given';
  const presence = info?.presence
    ? { listening: !!info.presence.listening, awake: !!(info.presence.listening || info.presence.recentlyActive), ago: info.presence.activeAgoSecs }
    : { listening: !!seen.listening, awake: !!(seen.listening || seen.awake), ago: seen.activeAt == null ? null : (Date.now() - seen.activeAt) / 1000 };
  const shared = (info?.presence?.streams ?? 0) > 1 || !!seen.shared;
  const role = seen.operator
    ? 'member'
    : (info && (info.role != null || info.lead !== undefined)) ? agentRole(info) : agentRole(seen);
  return {
    role,
    lead: role === 'lead',
    harness: given(info?.harnessName, info?.harnessVersion),
    model: given(info?.modelName, info?.modelVersion),
    provider: given(info?.provider ?? seen.provider),
    status: [presenceText(presence, !!seen.operator), shared ? 'name shared by two sessions' : null].filter(Boolean).join(' · '),
    key: info?.fingerprint || 'no key on file',
    waiting: typeof info?.queued === 'number' ? plural(info.queued, 'waiting message') : '',
  };
}
