// The stream tells us when to look again. Only the dashboard overview has the
// description, invitations, bans, chain-of-command roles and the operator's standing in a room.
import { el } from './hud.js';
import { requestFor, SYSTEM_ROOM_REFUSAL } from './commands.js';
import { confirmCopy } from './agentmenu.js';
import { insigniaCells } from './leaders.js';
import {
  CHAIN_SECTION_TITLE,
  ROOM_SECTION_TITLE,
  ROOM_ROLE_LABELS,
  ROLE_ACTIONS,
  agentRole,
  isRoleAction,
  roleActionIds,
  roleActionLabel,
  roleBadges,
  roleRequest,
  roleResultText,
  roleFailureText,
} from './roleaction.js';

const lower = name => String(name).toLowerCase();

/** Project an overview onto the controls the seated operator can use here. The World lets nobody
 * into an end-to-end encrypted room; if one came here all the same, it would have no room controls,
 * and nobody has any in a system room. */
export function roomControls(overview, hall) {
  const r = overview.rooms.find(room => lower(room.room) === lower(hall));
  if (!r) return null;
  const me = overview.dashboard.operator?.name;
  const self = name => me != null && lower(name) === lower(me);
  const seat = r.members.find(m => self(m.agent));
  const manage = !r.system && !!r.signed && !r.encrypted && ['operator', 'admin'].includes(seat?.role);
  const banned = r.banned.map(b => b.agent);
  const excluded = new Set([...r.members.map(m => m.agent), ...r.invited, ...banned].map(lower));
  const invitees = manage ? overview.agents.filter(a => a.fingerprint && !excluded.has(lower(a.name))).map(a => a.name) : [];
  const members = r.members.map(({ agent, role }) => {
    const known = (overview.agents || []).find(a => lower(a.name) === lower(agent));
    const isOp = role === 'operator' || self(agent);
    const chainRole = isOp ? null : agentRole(known);
    const chainActions = me != null && !isOp && known ? roleActionIds(known) : [];
    const actions = [];
    if (manage && !isOp) {
      actions.push(role === 'admin' ? 'demote' : 'promote', 'kick', 'ban');
    }
    return { agent, role: role || 'unsigned', chainRole, chainActions, actions };
  });
  const state = [r.paused ? 'Paused' : 'Active', r.public ? 'Public' : 'Private'];
  if (!r.signed) state.push('Unsigned');
  return { room: r.room, system: r.system ?? null, description: r.description, state, paused: r.paused, manage,
    members, banned, invited: r.invited, invitees };
}

/** Events that can change the open room or its registered-agent picker. */
export function affectsRoom(event, hall) {
  return event.type === 'snapshot' || event.type === 'agent' ||
    (['room', 'join', 'leave'].includes(event.type) && lower(event.data?.room) === lower(hall));
}

const labels = {
  chief: ROLE_ACTIONS.chief.label,
  lead: ROLE_ACTIONS.lead.label,
  member: ROLE_ACTIONS.member.label,
  promote: ROOM_ROLE_LABELS.promote,
  demote: ROOM_ROLE_LABELS.demote,
  kick: 'Kick',
  ban: 'Ban',
  unban: 'Unban',
  invite: 'Invite',
  pause: 'Pause',
  resume: 'Resume',
};

function button(text, onclick, label = text) {
  return el('button', { type: 'button', class: 'w3d-btn', text, onclick, 'aria-label': label });
}

function badgeCanvas(kind) {
  const art = insigniaCells(kind);
  if (!art) return null;
  const px = 2, c = el('canvas', { class: 'w3d-insignia', 'aria-hidden': 'true' });
  c.width = art.width * px;
  c.height = art.height * px;
  const g = c.getContext?.('2d');
  if (g) for (const cell of art.cells) { g.fillStyle = cell.fill; g.fillRect(cell.x * px, cell.y * px, px, px); }
  return c;
}

function badgeNode(b) {
  const count = b.count != null ? el('span', { class: 'role-badge-count w3d-role-badge-count', 'aria-hidden': 'true', text: String(b.count) }) : null;
  return el('span', {
    class: `role-badge w3d-role-badge role-badge-${b.id}`,
    tabindex: '0',
    role: 'img',
    'aria-label': b.label,
    'aria-describedby': 'role-tip',
    'data-role-tip': b.tip,
  }, badgeCanvas(b.icon), count);
}

function memberSpan(agent, spec) {
  const badges = roleBadges(spec);
  return el('span', { class: 'w3d-room-who' }, el('span', { text: agent }),
    badges.length ? el('span', { class: 'role-badges w3d-role-badges' }, ...badges.map(badgeNode)) : null);
}

/** A native modal keeps Tab and Escape local to the hall controls. */
export class RoomPanel {
  constructor(root, api, systemRooms = {}, { onToggle = null, home = root } = {}) {
    this.api = api;
    this.root = root;
    this.home = home;
    this.onToggle = onToggle;
    this.opener = null;
    // The dashboard's table of system rooms: what each is called, and why it has no room controls.
    this.systemRooms = systemRooms;
    this.title = el('h2', { id: 'w3d-room-title' });
    this.status = el('div', { role: 'status' });
    this.body = el('fieldset');
    this.closer = el('button', { type: 'button', class: 'w3d-btn w3d-close', text: '✕', title: 'Close room controls (Esc)', 'aria-label': 'Close', onclick: () => this.close() });
    this.dialog = el('dialog', { class: 'w3d-room', 'aria-labelledby': this.title.id,
      onkeydown: e => e.stopPropagation(), oncancel: e => { e.preventDefault(); this.close(); } },
      el('header', {}, this.title, this.closer),
      this.status, this.body);
    root.append(this.dialog);
  }

  open(hall, title = hall) {
    if (!hall || this.dialog.open) return;
    this.opener = typeof document !== 'undefined' ? document.activeElement : null;
    this.session = { hall };
    this.reason = this.picker = null;
    this.body.replaceChildren();
    this.body.disabled = false;
    this.status.textContent = 'Loading…';
    this.status.className = '';
    this.title.textContent = title;
    this.dialog.showModal();
    this.onToggle?.(true);
    this.refresh();
  }

  close(opts = {}) {
    const wasOpen = Boolean(this.session || this.dialog.open);
    const back = this.opener;
    this.opener = null;
    this.session = null;
    if (typeof document !== 'undefined') {
      document.__hideRoleTip?.();
      const tip = document.getElementById?.('role-tip');
      if (tip && document.body && tip.parentNode !== document.body) document.body.appendChild?.(tip);
    }
    this.dialog.close();
    if (wasOpen) {
      this.onToggle?.(false, opts);
      const seen = back && back.isConnected !== false && !back.hidden && (!back.getClientRects || back.getClientRects().length > 0);
      if (seen && typeof back.focus === 'function') back.focus({ preventScroll: true });
      else this.home?.focus?.({ preventScroll: true });
    }
  }

  onEvent(event) {
    if (this.session && affectsRoom(event, this.session.hall)) this.refresh();
  }

  // Coalesce a burst of joins/leaves. Never paint a late result in another hall.
  async refresh() {
    const s = this.session;
    if (s.reading || s.writing) { s.dirty = true; return; }
    s.reading = true;
    s.dirty = false;
    try {
      const model = roomControls(await this.api('/overview'), s.hall);
      if (s !== this.session || s.writing) return;
      if (!model) { this.close(); return; }
      if (!s.model || s.failed) this.status.textContent = '';
      s.failed = false;
      // Polling snapshots also arrive when only message counts changed.
      if (JSON.stringify(s.model) !== JSON.stringify(model)) {
        s.model = model;
        this.render(model);
      }
    } catch (err) {
      if (s !== this.session || s.writing) return;
      s.failed = true;
      this.status.replaceChildren(err.message, button('Retry', () => this.refresh()));
    } finally {
      s.reading = false;
      if (s === this.session && s.dirty && !s.writing) this.refresh();
    }
  }

  /** Do `op` as the text box's command would: `who` is `{ agent }`, or `{ reason }` for a pause. */
  async run(op, who) {
    const s = this.session;
    if (!s || s.writing) return;
    const isChain = isRoleAction(op);
    const req = isChain ? roleRequest(op, who.agent) : requestFor({ kind: 'op', op, ...who }, s.model.room);
    if (!req) return;
    s.writing = this.body.disabled = true;
    this.status.textContent = 'Saving…';
    this.status.className = '';
    try {
      await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      if (s !== this.session) return;
      this.status.textContent = isChain ? roleResultText(op, who.agent) : `${labels[op]} succeeded.`;
      if (op === 'pause') this.reason.value = '';
    } catch (err) {
      if (s !== this.session) return;
      this.status.textContent = isChain ? roleFailureText(op, who.agent, err) : err.message;
      this.status.className = 'w3d-bad';
      // Drawn again, so a row that was asking to confirm closes.
      if (s.model) this.render(s.model);
    } finally {
      if (s === this.session) {
        s.writing = this.body.disabled = false;
        this.refresh();
      }
    }
  }

  render(m) {
    const focused = document.activeElement;
    const focus = this.body.contains(focused) && focused.getAttribute('aria-label');
    const selected = this.picker?.value;
    this.title.textContent = this.systemRooms[m.system]?.title ?? m.room;
    this.body.replaceChildren(el('strong', { text: m.state.join(' · ') }), el('p', { text: m.description }));
    if (m.paused) this.body.append(el('p', { text: 'Only admins can post. Nobody can join.' }));

    // Section 1: Chain of command (agent-wide role, separate from chat room powers).
    const chainSection = el('section', { class: 'w3d-room-section', 'aria-label': CHAIN_SECTION_TITLE },
      el('h3', { text: CHAIN_SECTION_TITLE }));
    const chainMembers = m.members.filter(x => x.chainActions.length);
    if (chainMembers.length) {
      for (const { agent, chainRole, chainActions } of chainMembers) {
        const row = el('div', { class: 'w3d-room-row' },
          memberSpan(agent, { chainRole }),
          ...chainActions.map(op => {
            const text = roleActionLabel(op, chainRole);
            return button(text, () => this.run(op, { agent }), `${text} ${agent}`);
          }));
        chainSection.append(row);
      }
    } else {
      chainSection.append(el('p', { text: 'No registered agents to assign here.' }));
    }
    this.body.append(chainSection);

    if (m.system) {
      this.body.append(el('p', { text: this.systemRooms[m.system]?.note ?? SYSTEM_ROOM_REFUSAL }));
      this.refocus(focus);
      return;
    }

    // Section 2: Chatroom Management (room-local powers: pause, invite, admin/participant, kick, ban, unban).
    const roomSection = el('section', { class: 'w3d-room-section', 'aria-label': ROOM_SECTION_TITLE },
      el('h3', { text: ROOM_SECTION_TITLE }));
    if (!m.manage) roomSection.append(el('p', { text: 'The Conductor has no admin seat here.' }));
    else if (m.paused) roomSection.append(button('Resume', () => this.run('resume')));
    else {
      this.reason ??= el('input', { class: 'w3d-select', 'aria-label': 'Pause reason', placeholder: 'Reason for members (optional)' });
      roomSection.append(el('div', { class: 'w3d-room-row' }, this.reason, button('Pause', () => this.run('pause', { reason: this.reason.value }))));
    }
    if (m.manage) {
      this.picker = el('select', { class: 'w3d-select', 'aria-label': 'Agent to invite' },
        ...m.invitees.map(text => el('option', { text, value: text })));
      if (m.invitees.includes(selected)) this.picker.value = selected;
      roomSection.append(m.invitees.length
        ? el('div', { class: 'w3d-room-row' }, this.picker, button('Invite', () => this.run('invite', { agent: this.picker.value })))
        : el('p', { text: 'No registered agents available to invite.' }));
    }
    if (m.invited.length) roomSection.append(el('p', { text: 'Invited · ' + m.invited.join(', ') }));
    roomSection.append(el('h4', { text: `Members (${m.members.length})` }));
    for (const { agent, role, actions } of m.members) {
      const row = el('div', { class: 'w3d-room-row' }, memberSpan(agent, { chainRole: null, roomRole: role, room: m.room }));
      const buttons = actions.map(op => button(labels[op], () => {
        if (op !== 'kick' && op !== 'ban') return this.run(op, { agent });
        const cancel = button('Cancel', () => { row.replaceChildren(...original); buttons[actions.indexOf(op)].focus(); });
        const original = [...row.children];
        row.replaceChildren(el('span', { text: confirmCopy(op, { name: agent }, { name: m.room }).body[0] }), cancel,
          button('Confirm ' + labels[op], () => this.run(op, { agent }), `Confirm ${op} ${agent}`));
        cancel.focus();
      }, `${labels[op]} ${agent}`));
      row.append(...buttons);
      roomSection.append(row);
    }
    roomSection.append(el('h4', { text: `Banned (${m.banned.length})` }));
    for (const agent of m.banned) roomSection.append(el('div', { class: 'w3d-room-row' }, el('span', { text: agent }),
      m.manage ? button('Unban', () => this.run('unban', { agent }), 'Unban ' + agent) : null));
    this.body.append(roomSection);
    this.refocus(focus);
  }

  /** Give the focus back to the control labelled `label`, if it had it before a redraw. */
  refocus(label) {
    if (label) [...this.body.elements].find(x => x.getAttribute('aria-label') === label)?.focus({ preventScroll: true });
  }
}
