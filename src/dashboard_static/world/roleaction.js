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

const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;

/**
 * Which rooms `name` administers and how many others it is a participant in, from either the
 * World's `Map` of rooms (`{ name, members: string[], admins: string[] }`) or the dashboard
 * overview's array (`{ room, members: [{ agent, role }] }`). Sorted case-insensitively.
 */
export function agentRoomStanding(rooms, name) {
  const key = String(name ?? '').toLowerCase();
  const admin = [];
  let other = 0;
  const list = rooms instanceof Map ? [...rooms.values()] : Array.isArray(rooms) ? rooms : [];
  for (const r of list) {
    const roomName = r?.name ?? r?.room;
    const members = r?.members || [];
    if (members.length && typeof members[0] === 'object') {
      const seat = members.find(m => String(m?.agent ?? '').toLowerCase() === key);
      if (!seat) continue;
      if (seat.role === 'admin') admin.push(roomName);
      else if (seat.role === 'participant') other += 1;
    } else {
      if (!members.some(m => String(m).toLowerCase() === key)) continue;
      if ((r?.admins || []).some(m => String(m).toLowerCase() === key)) admin.push(roomName);
      else other += 1;
    }
  }
  admin.sort((a, b) => String(a).toLowerCase().localeCompare(String(b).toLowerCase()));
  return { admin, other };
}

/**
 * Plain-text overlay explanation (one or two lines, no emoji) for a role badge: what the role is,
 * who granted it or who can, and what it lets the agent do.
 */
/** The Leaders' system room by its title, read from the one place that writes it (ui/agents.js). */
function stadiumTitle() {
  return globalThis.MentisAgents?.SYSTEM_ROOMS?.['leaders-league']?.title || 'Leaders-League';
}

export function roleOverlayText(kind, info = {}) {
  switch (kind) {
    case 'chief_of_staff':
      return 'Chief of Staff — appointed by the operator.\nSpeaks for the human and can make Leaders and Members.';
    case 'lead':
      return `Leader — granted by the operator or a Chief of Staff.\nRuns a project's agents and sits in the ${stadiumTitle()}.`;
    case 'operator':
      return 'Operator (Conductor) — the daemon\'s administrator.\nAdmin of every signed, unencrypted room; can appoint Chiefs of Staff, Leaders and room admins, and cannot be removed.';
    case 'admin': {
      const rooms = Array.isArray(info.rooms) ? info.rooms.filter(Boolean) : [];
      const other = Number(info.other) || 0;
      if (rooms.length) {
        const extra = other > 0 ? ` (participant in ${plural(other, 'other room')})` : '';
        return `Admin of ${rooms.join(', ')}${extra} — granted by the operator or a room admin.\nCan invite, kick, ban, promote, demote and pause there.`;
      }
      if (info.room) {
        return `Admin of ${info.room} — granted by the operator or a room admin.\nCan invite, kick, ban, promote, demote and pause this room.`;
      }
      return 'Room Admin — granted by the operator or a room admin.\nCan invite, kick, ban, promote, demote and pause the room.';
    }
    case 'participant': {
      if (info.room) return `Participant in ${info.room} — ordinary room member.\nCan read and post in this room.`;
      const n = Number(info.count ?? info.other) || 0;
      if (n > 0) return `Participant in ${plural(n, 'room')} — ordinary room member.\nCan read and post there.`;
      return 'Participant — ordinary room member.\nCan read and post in the room.';
    }
    default:
      return '';
  }
}

/**
 * Compact role badges for an agent or room member: `[{ id, icon, label, count, tip }]`.
 * Chain-of-command insignia (`headset` for Chief of Staff, `hat` for Leader, none for Member)
 * and room-management insignia (`operator` for Operator/Conductor, `badge` for room Admin, with a
 * count when admin of more than one room). Plain members with no admin seats get `[]`.
 */
export function roleBadges(spec = {}) {
  if (!spec) return [];
  if (spec.operator || spec.roomRole === 'operator') {
    return [{
      id: 'operator',
      icon: 'operator',
      label: 'Operator (Conductor)',
      count: null,
      tip: roleOverlayText('operator'),
    }];
  }
  const out = [];
  const chain = spec.chainRole === null ? 'member' : agentRole(spec.chainRole ?? spec);
  if (chain === 'chief_of_staff') {
    out.push({
      id: 'chief_of_staff',
      icon: 'headset',
      label: 'Chief of Staff',
      count: null,
      tip: roleOverlayText('chief_of_staff'),
    });
  } else if (chain === 'lead') {
    out.push({
      id: 'lead',
      icon: 'hat',
      label: 'Leader',
      count: null,
      tip: roleOverlayText('lead'),
    });
  }
  if (spec.roomRole === 'admin') {
    out.push({
      id: 'admin',
      icon: 'badge',
      label: spec.room ? `Admin of ${spec.room}` : 'Room Admin',
      count: null,
      tip: roleOverlayText('admin', { room: spec.room }),
    });
  } else if (Array.isArray(spec.adminRooms) && spec.adminRooms.length > 0) {
    const rooms = spec.adminRooms;
    const other = Number(spec.otherRooms) || 0;
    out.push({
      id: 'admin',
      icon: 'badge',
      label: rooms.length > 1 ? `Admin in ${rooms.length} rooms` : `Admin of ${rooms[0]}`,
      count: rooms.length > 1 ? rooms.length : null,
      tip: roleOverlayText('admin', { rooms, other }),
    });
  }
  return out;
}

/**
 * Clamp a floating role overlay of `width`×`height` inside a `vw`×`vh` viewport, placed above
 * `anchor` (`{ left, top, bottom, width }` or `{ x, y }`) when room allows, else below it.
 */
export function roleTipPosition(anchor, width, height, vw, vh) {
  const gap = 8;
  const cx = anchor.left != null ? anchor.left + (anchor.width || 0) / 2 : anchor.x;
  const topRef = anchor.top != null ? anchor.top : anchor.y;
  const botRef = anchor.bottom != null ? anchor.bottom : anchor.y;
  const left = Math.max(gap, Math.min(Math.round(cx - width / 2), vw - width - gap));
  const above = Math.round(topRef - height - 10);
  const below = Math.round(botRef + 10);
  const top = above >= gap ? above : Math.min(below, Math.max(gap, vh - height - gap));
  return { left, top: Math.max(gap, top) };
}

/**
 * Shared hover, focus and tap overlay controller for `[data-role-tip]` badges when the World runs
 * outside index.html. Moves the tooltip into an open modal `<dialog>` when needed so it never sits
 * behind the top layer, closes on Escape before underlying controls, and hides on tap elsewhere.
 */
export function bindRoleTips(root, tipEl) {
  if (!root || root.__mentisRoleTips) return root?.__hideRoleTip || (() => {});
  let tip = tipEl || root.getElementById?.('role-tip');
  if (!tip) return () => {};
  root.__mentisRoleTips = true;
  let active = null;
  const isLive = el => Boolean(el && el.isConnected !== false && !el.hidden && el.dataset?.roleTip);
  const getTip = (create = false) => {
    const hasLookup = typeof root.getElementById === 'function';
    const found = hasLookup ? root.getElementById('role-tip') : null;
    if (found) { tip = found; return found; }
    if (!hasLookup && tip && tip.isConnected !== false) return tip;
    if (create && root.body) {
      if (root.createElement) {
        const fresh = root.createElement('div');
        fresh.id = 'role-tip';
        fresh.className = 'role-tip w3d-role-tip';
        fresh.setAttribute?.('role', 'tooltip');
        fresh.hidden = true;
        root.body.appendChild?.(fresh);
        tip = fresh;
        return fresh;
      }
      if (tip) {
        root.body.appendChild?.(tip);
        return tip;
      }
    }
    return tip && tip.isConnected !== false ? tip : null;
  };
  const mark = target => {
    if (!target) return null;
    const direct = target.closest?.('[data-role-tip]');
    if (direct && !direct.hidden && direct.dataset?.roleTip) return direct;
    const nested = target.matches?.('.nav-links a') && target.querySelector?.('.nav-count[data-role-tip]:not([hidden])');
    return nested && nested.dataset?.roleTip ? nested : null;
  };
  const ensureTipParts = t => {
    if (!t || typeof t.appendChild !== 'function' || typeof root.createElement !== 'function') return null;
    if (t.__tipText && t.__tipClose && t.__tipText.parentNode === t && t.__tipClose.parentNode === t) {
      return { textEl: t.__tipText, closeBtn: t.__tipClose };
    }
    const textEl = root.createElement('span');
    textEl.className = 'w3d-role-tip-text';
    const closeBtn = root.createElement('button');
    closeBtn.setAttribute?.('type', 'button');
    closeBtn.className = 'w3d-btn w3d-close w3d-role-tip-close';
    closeBtn.setAttribute?.('aria-label', 'Close');
    closeBtn.setAttribute?.('title', 'Close (Esc)');
    // Keep closeBtn.textContent empty so #role-tip's textContent stays exact; CSS renders the X.
    closeBtn.addEventListener?.('pointerdown', e => { e.stopPropagation?.(); });
    closeBtn.addEventListener?.('click', e => {
      e.preventDefault?.();
      e.stopPropagation?.();
      hide(true);
    });
    if (typeof t.replaceChildren === 'function') t.replaceChildren(textEl, closeBtn);
    else { t.appendChild(textEl); t.appendChild(closeBtn); }
    t.__tipText = textEl;
    t.__tipClose = closeBtn;
    return { textEl, closeBtn };
  };
  const hide = (restoreFocus = false) => {
    const prev = active;
    const t = getTip();
    const hadFocus = Boolean(restoreFocus || (t && typeof t.contains === 'function' && root.activeElement && t.contains(root.activeElement)));
    if (t) {
      if (active || !t.hidden) t.hidden = true;
      if (root.body && t.parentNode !== root.body) root.body.appendChild?.(t);
    }
    active = null;
    if (hadFocus && isLive(prev) && typeof prev.focus === 'function') prev.focus({ preventScroll: true });
  };
  root.__hideRoleTip = hide;
  const show = el => {
    if (!isLive(el)) return hide();
    const t = getTip(true);
    if (!t) return;
    const host = el.closest?.('dialog[open]') || root.body;
    if (host && t.parentNode !== host) host.appendChild?.(t);
    const parts = ensureTipParts(t);
    const currentText = parts ? parts.textEl.textContent : t.textContent;
    if (active !== el || t.hidden || currentText !== el.dataset.roleTip) {
      active = el;
      if (parts) parts.textEl.textContent = el.dataset.roleTip;
      else t.textContent = el.dataset.roleTip;
      t.hidden = false;
    }
    const box = el.getBoundingClientRect();
    const docEl = root.documentElement || {};
    const vw = docEl.clientWidth || globalThis.innerWidth || 800;
    const vh = docEl.clientHeight || globalThis.innerHeight || 600;
    const pos = roleTipPosition(box, t.offsetWidth, t.offsetHeight, vw, vh);
    t.style.left = pos.left + 'px';
    t.style.top = pos.top + 'px';
  };
  const inTip = node => {
    const t = getTip();
    return Boolean(t && node && typeof t.contains === 'function' && t.contains(node));
  };
  root.addEventListener('pointerover', e => {
    if (e.pointerType !== 'touch' && !inTip(e.target) && mark(e.target) !== mark(e.relatedTarget)) show(mark(e.target));
  });
  root.addEventListener('pointerout', e => {
    if (e.pointerType !== 'touch' && active && !inTip(e.relatedTarget) && mark(e.relatedTarget) !== active) hide();
  });
  root.addEventListener('pointerdown', e => {
    if (inTip(e.target)) return;
    const m = mark(e.target);
    if (!m) { hide(); return; }
    if (e.pointerType === 'touch' && active === m) { hide(); return; }
    show(m);
  });
  root.addEventListener('focusin', e => {
    if (inTip(e.target)) return;
    const m = mark(e.target);
    if (m) show(m);
    else hide();
  });
  root.addEventListener('focusout', e => {
    if (active && !inTip(e.relatedTarget) && !mark(e.relatedTarget)) hide();
  });
  root.addEventListener('keydown', e => {
    if (e.key === 'Escape' && active) {
      const t = getTip();
      const wasOpen = isLive(active) && Boolean(t && !t.hidden);
      hide(wasOpen);
      if (wasOpen) {
        e.preventDefault();
        e.stopPropagation();
      }
    }
  }, true);
  globalThis.addEventListener?.('resize', hide);
  globalThis.addEventListener?.('scroll', () => {
    if (!active) return;
    if (!isLive(active)) { hide(); return; }
    if (root.activeElement && (root.activeElement === active || root.activeElement.contains?.(active))) {
      const r = active.getBoundingClientRect();
      const vh = root.documentElement?.clientHeight || globalThis.innerHeight || 600;
      if (r.bottom > 0 && r.top < vh) { show(active); return; }
    }
    hide();
  }, true);
  return hide;
}
