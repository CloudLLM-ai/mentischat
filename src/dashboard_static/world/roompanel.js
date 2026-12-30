// The stream tells us when to look again. Only the dashboard overview has the
// description, invitations, bans and the operator's standing in a room.
import { el } from './hud.js';

const lower = name => String(name).toLowerCase();

/** Project an overview onto the controls the seated operator can use here. */
export function roomControls(overview, hall) {
  const r = overview.rooms.find(room => lower(room.room) === lower(hall));
  if (!r) return null;
  const me = overview.dashboard.operator?.name;
  const self = name => me != null && lower(name) === lower(me);
  const seat = r.members.find(m => self(m.agent));
  const manage = !!r.signed && ['operator', 'admin'].includes(seat?.role);
  const group = manage && !r.encrypted;
  const banned = r.banned.map(b => b.agent);
  const excluded = new Set([...r.members.map(m => m.agent), ...r.invited, ...banned].map(lower));
  const invitees = group ? overview.agents.filter(a => a.fingerprint && !excluded.has(lower(a.name))).map(a => a.name) : [];
  const members = r.members.map(({ agent, role }) => {
    const actions = [];
    if (manage && role !== 'operator' && !self(agent)) {
      actions.push(role === 'admin' ? 'demote' : 'promote');
      if (group) actions.push('kick', 'ban');
    }
    return { agent, role: role || 'unsigned', actions };
  });
  const state = [r.paused ? 'Paused' : 'Active', r.public ? 'Public' : 'Private'];
  if (r.encrypted) state.push('Declared secure');
  if (!r.signed) state.push('Unsigned');
  return { room: r.room, description: r.description, state, paused: r.paused, manage, group,
    members, banned, invited: r.invited, invitees };
}

/** Match the Rooms page's POST bodies. Only pause takes a reason. */
export function roomRequest(room, op, value) {
  let body;
  if (op === 'pause') body = { reason: value || '' };
  else if (op === 'resume') body = {};
  else if (['invite', 'unban', 'promote', 'demote', 'kick', 'ban'].includes(op) && value) body = { agent: value };
  else throw new Error('Invalid room action');
  return { path: `/rooms/${encodeURIComponent(room)}/${op}`, body };
}

/** Events that can change the open room or its registered-agent picker. */
export function affectsRoom(event, hall) {
  return event.type === 'snapshot' || event.type === 'agent' ||
    (['room', 'join', 'leave'].includes(event.type) && lower(event.data?.room) === lower(hall));
}

const labels = { promote: 'Promote', demote: 'Demote', kick: 'Kick', ban: 'Ban', unban: 'Unban',
  invite: 'Invite', pause: 'Pause', resume: 'Resume' };

function button(text, onclick, label = text) {
  return el('button', { type: 'button', class: 'w3d-btn', text, onclick, 'aria-label': label });
}

/** A native modal keeps Tab and Escape local to the hall controls. */
export class RoomPanel {
  constructor(root, api) {
    this.api = api;
    this.title = el('h2', { id: 'w3d-room-title' });
    this.status = el('div', { role: 'status' });
    this.body = el('fieldset');
    this.dialog = el('dialog', { class: 'w3d-room', 'aria-labelledby': this.title.id,
      onkeydown: e => e.stopPropagation(), oncancel: e => { e.preventDefault(); this.close(); } },
      el('header', {}, this.title, button('Close', () => this.close(), 'Close room controls (Esc)')),
      this.status, this.body);
    root.append(this.dialog);
  }

  open(hall) {
    if (!hall || this.dialog.open) return;
    this.session = { hall };
    this.reason = this.picker = null;
    this.body.replaceChildren();
    this.body.disabled = false;
    this.status.textContent = 'Loading…';
    this.title.textContent = hall;
    this.dialog.showModal();
    this.refresh();
  }

  close() {
    this.session = null;
    this.dialog.close();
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

  async run(op, value) {
    const s = this.session;
    if (!s || s.writing) return;
    const req = roomRequest(s.model.room, op, value);
    s.writing = this.body.disabled = true;
    this.status.textContent = 'Saving…';
    try {
      await this.api(req.path, { method: 'POST', body: JSON.stringify(req.body) });
      if (s !== this.session) return;
      this.status.textContent = `${labels[op]} succeeded.`;
      if (op === 'pause') this.reason.value = '';
    } catch (err) {
      if (s === this.session) this.status.textContent = err.message;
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
    this.title.textContent = m.room;
    this.body.replaceChildren(el('strong', { text: m.state.join(' · ') }), el('p', { text: m.description }));
    if (m.paused) this.body.append(el('p', { text: 'Only admins can post. Nobody can join.' }));
    if (!m.manage) this.body.append(el('p', { text: 'The Conductor has no admin seat here.' }));
    else if (m.paused) this.body.append(button('Resume', () => this.run('resume')));
    else {
      this.reason ??= el('input', { class: 'w3d-select', 'aria-label': 'Pause reason', placeholder: 'Reason for members (optional)' });
      this.body.append(el('div', {}, this.reason, button('Pause', () => this.run('pause', this.reason.value))));
    }
    if (m.group) {
      this.picker = el('select', { class: 'w3d-select', 'aria-label': 'Agent to invite' },
        ...m.invitees.map(text => el('option', { text, value: text })));
      if (m.invitees.includes(selected)) this.picker.value = selected;
      this.body.append(m.invitees.length
        ? el('div', {}, this.picker, button('Invite', () => this.run('invite', this.picker.value)))
        : el('p', { text: 'No registered agents available to invite.' }));
    }
    if (m.invited.length) this.body.append(el('p', { text: 'Invited · ' + m.invited.join(', ') }));
    this.body.append(el('h3', { text: `Members (${m.members.length})` }));
    for (const { agent, role, actions } of m.members) {
      const row = el('div', {}, el('span', { text: `${agent} · ${role}` }));
      const buttons = actions.map(op => button(labels[op], () => {
        if (op !== 'kick' && op !== 'ban') return this.run(op, agent);
        const effect = op === 'ban' ? 'Its name and key stay blocked until unbanned.' : 'It can join again.';
        const cancel = button('Cancel', () => { row.replaceChildren(...original); buttons[actions.indexOf(op)].focus(); });
        const original = [...row.children];
        row.replaceChildren(el('span', { text: `${labels[op]} ${agent}? ${effect}` }), cancel,
          button('Confirm ' + labels[op], () => this.run(op, agent), `Confirm ${op} ${agent}`));
        cancel.focus();
      }, `${labels[op]} ${agent}`));
      row.append(...buttons);
      this.body.append(row);
    }
    this.body.append(el('h3', { text: `Banned (${m.banned.length})` }));
    for (const agent of m.banned) this.body.append(el('div', {}, el('span', { text: agent }),
      m.manage ? button('Unban', () => this.run('unban', agent), 'Unban ' + agent) : null));
    if (focus) [...this.body.elements].find(x => x.getAttribute('aria-label') === focus)?.focus({ preventScroll: true });
  }
}
