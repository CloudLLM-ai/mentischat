// The Operator's "lead" action on an agent: one definition for every place the dashboard offers it
// (the World's agent card, its text box commands /lead and /unlead, the Agents page, the Rooms
// page's member lists), so none can drift. Pure: no DOM, so tests/world_lead.mjs runs it under node.
//
// A lead is an agent that coordinates other agents in a room; the World draws it with a top hat
// and a megaphone. The role is the agent's own (it leads wherever it is shown) and gives no
// powers; room admins are made with Promote. Only the agent itself (the `set_role` tool, or
// `mentischat client role`) and the dashboard's Operator change it; a room admin cannot. The
// request is `POST /dashboard/api/agents/{name}/role` with `{ role: 'lead' | 'member' }`.

const enc = s => encodeURIComponent(String(s));

/** The action ids and their words. `lead` makes an agent a lead; `unlead` takes it away. */
export const LEAD_ACTIONS = {
  lead: { role: 'lead', label: 'Promote to Leader', hint: 'It wears the leader\'s top hat and megaphone in the World' },
  unlead: { role: 'member', label: 'No longer lead', hint: 'It is an ordinary agent again' },
};

/** The action to offer for an agent: `unlead` when it is a lead already, else `lead`. */
export function leadActionId(isLead) {
  return isLead ? 'unlead' : 'lead';
}

/** Whether `id` is one of the two lead actions. */
export function isLeadAction(id) {
  return Object.hasOwn(LEAD_ACTIONS, id);
}

/** The dashboard request for lead action `id` on agent `name`: `{ path, body }` under
 * `/dashboard/api`, or null for another id. */
export function leadRequest(id, name) {
  return isLeadAction(id) ? { path: `/agents/${enc(name)}/role`, body: { role: LEAD_ACTIONS[id].role } } : null;
}

/** The toast after lead action `id` on `name` succeeded. */
export function leadResultText(id, name) {
  return id === 'unlead' ? `${name} is no longer a lead.` : `${name} is now a lead.`;
}

/** The toast after lead action `id` on `name` failed with `error` (`{ message?, code? }`). */
export function leadFailureText(id, name, error) {
  return `Could not ${id === 'unlead' ? 'take the lead role from' : 'make a lead of'} ${name}: ${error?.message || error?.code || 'unknown error'}`;
}
