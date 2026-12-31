// The Operator's chain-of-command actions on an agent: one definition for every place the
// dashboard offers them (the World's agent card, its Hall Manage panel, its text box commands
// /chief, /lead, /member and /unlead, the Agents page, the Overview's cards and table, and the
// Rooms page's member lists), so none can drift. Pure: no DOM, so tests/world_lead.mjs runs it
// under node.
//
// Chain of command is separate from chat room management:
// the human (Operator / Conductor) > Chief of Staff > Leader > Member.
// The request is `POST /dashboard/api/agents/{name}/role` with
// `{ role: 'chief_of_staff' | 'lead' | 'member' }`.

const enc = s => encodeURIComponent(String(s));

/** Section titles shared by every menu and panel that separates chain of command from room actions. */
export const CHAIN_SECTION_TITLE = 'Chain of command';
export const ROOM_SECTION_TITLE = 'Chatroom Management';

/** Wire role strings ordered from highest to lowest in the chain of command. */
export const ROLES = Object.freeze(['chief_of_staff', 'lead', 'member']);

/** Display names for each wire role string. */
export const ROLE_LABELS = Object.freeze({
  chief_of_staff: 'Chief of Staff',
  lead: 'Leader',
  member: 'Member',
});

/** Exact button labels for changing an agent's chat room standing. */
export const ROOM_ROLE_LABELS = Object.freeze({
  promote: 'Make Admin',
  demote: 'Demote Admin to Participant',
});

/** Chain-of-command action ids, in menu order. */
export const ROLE_ACTION_ORDER = Object.freeze(['chief', 'lead', 'member']);

/** The chain-of-command action definitions: wire role, exact button label and hint text. */
export const ROLE_ACTIONS = Object.freeze({
  chief: Object.freeze({
    role: 'chief_of_staff',
    label: 'Make Chief of Staff',
    hint: 'Speaks for the human; may make Leaders and Members',
  }),
  lead: Object.freeze({
    role: 'lead',
    label: 'Make Leader',
    hint: 'Runs a project\'s agents; wears the top hat in the World and raises a megaphone to speak',
  }),
  member: Object.freeze({
    role: 'member',
    label: 'Demote to Member',
    hint: 'An ordinary agent in the chain of command',
  }),
});

/** What the Member button says for an agent holding each higher role: it names the demotion. */
const DEMOTE_LABELS = Object.freeze({
  chief_of_staff: 'Demote Chief of Staff to Member',
  lead: 'Demote Leader to Member',
});

/**
 * The exact button label of role action `id` for `agent` (an agent record or a wire role):
 * the Member action names the role it takes away ("Demote Leader to Member", "Demote Chief of
 * Staff to Member"); every other action, and an unknown role, keeps its own label.
 */
export function roleActionLabel(id, agent) {
  const key = normalizeRoleAction(id);
  if (!key) return '';
  return (key === 'member' && DEMOTE_LABELS[agentRole(agent)]) || ROLE_ACTIONS[key].label;
}

/** The badge each chain-of-command role wears in the World: the Leader's top hat and the Chief of
 * Staff's headset (leaders.js draws them). */
const ROLE_INSIGNIA = Object.freeze({ lead: 'hat', chief_of_staff: 'headset' });

/**
 * The badge a chain-of-command button shows beside its label, for `agent` (as roleActionLabel
 * takes it): `{ icon, gone }`, `icon` a leaders.js insignia (`hat`, `headset`) and `gone` true when
 * the button takes that role away (Demote Leader to Member shows the hat, faded). Null for an
 * unknown id, or Member on an agent that holds no role.
 */
export function roleActionInsignia(id, agent) {
  const key = normalizeRoleAction(id);
  if (!key) return null;
  if (key === 'member') {
    const icon = ROLE_INSIGNIA[agentRole(agent)];
    return icon ? { icon, gone: true } : null;
  }
  return { icon: ROLE_INSIGNIA[ROLE_ACTIONS[key].role], gone: false };
}

/** The badge the room buttons show: the admin's star, faded on the one that takes it away. */
export const ROOM_ROLE_INSIGNIA = Object.freeze({
  promote: Object.freeze({ icon: 'badge', gone: false }),
  demote: Object.freeze({ icon: 'badge', gone: true }),
});

/**
 * Read an agent's wire role (`'chief_of_staff' | 'lead' | 'member'`) from an agent record
 * (`{ role?, lead? }`) or a raw role string, falling back to the legacy `lead` boolean when
 * `role` is absent.
 */
export function agentRole(agent) {
  const raw = typeof agent === 'string' ? agent : agent?.role;
  if (raw === 'chief_of_staff' || raw === 'lead' || raw === 'member') return raw;
  if (agent && typeof agent === 'object' && agent.lead) return 'lead';
  return 'member';
}

/** Resolve an action id (accepting `unlead` as a synonym for `member`), or null if unknown. */
export function normalizeRoleAction(id) {
  if (id === 'unlead') return 'member';
  return Object.hasOwn(ROLE_ACTIONS, id) ? id : null;
}

/** Whether `id` is a chain-of-command role action (`chief`, `lead`, `member`, or synonym `unlead`). */
export function isRoleAction(id) {
  return normalizeRoleAction(id) !== null;
}

/** The chain-of-command action ids that change something for `agent` (the two roles it does not hold). */
export function roleActionIds(agent) {
  const current = agentRole(agent);
  return ROLE_ACTION_ORDER.filter(id => ROLE_ACTIONS[id].role !== current);
}

/**
 * The dashboard request for role action `id` on agent `name`: `{ path, body }` under
 * `/dashboard/api`, or null for another id.
 */
export function roleRequest(id, name) {
  const key = normalizeRoleAction(id);
  return key ? { path: `/agents/${enc(name)}/role`, body: { role: ROLE_ACTIONS[key].role } } : null;
}

/** The toast after role action `id` on `name` succeeded. */
export function roleResultText(id, name) {
  switch (normalizeRoleAction(id)) {
    case 'chief': return `${name} is now Chief of Staff.`;
    case 'lead': return `${name} is now a Leader.`;
    case 'member': return `${name} is now a Member.`;
    default: return `${name}'s role was updated.`;
  }
}

/** The toast after role action `id` on `name` failed with `error` (`{ message?, code? }`). */
export function roleFailureText(id, name, error) {
  const why = error?.message || error?.code || 'unknown error';
  switch (normalizeRoleAction(id)) {
    case 'chief': return `Could not make ${name} Chief of Staff: ${why}`;
    case 'lead': return `Could not make ${name} a Leader: ${why}`;
    case 'member': return `Could not make ${name} a Member: ${why}`;
    default: return `Could not change ${name}'s role: ${why}`;
  }
}
