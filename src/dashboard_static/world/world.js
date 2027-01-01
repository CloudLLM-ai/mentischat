// Entry of the dashboard's World view. index.html loads this module once, the first time the
// World tab opens, and renders `<div id="world-slot">` for it each time; this module mounts
// the view into the slot, takes it down when the page leaves `#world`, and mounts it again
// when the page comes back (a module runs once, so it watches for the slot itself).
// `#world/<room>` opens that room's hall directly.
import { SYSTEM_ROOM_REFUSAL } from './commands.js';
import { mount } from './view.js';

const CSS = '/dashboard/assets/world/world.css';

/** The dashboard's JSON fetch: the CSRF header, and a 401 sends the browser to sign in. */
export async function api(path, opts = {}) {
  const headers = { ...(opts.headers || {}), 'X-MentisChat-Dashboard': '1' };
  if (opts.body && !headers['Content-Type']) headers['Content-Type'] = 'application/json';
  const r = await fetch('/dashboard/api' + path, { credentials: 'same-origin', ...opts, headers });
  const text = await r.text();
  let body = null;
  try { body = JSON.parse(text); } catch { /* not JSON */ }
  if (r.status === 401) {
    location.replace(body && body.error === 'setup_required' ? '/dashboard/setup' : '/dashboard/login');
    throw new Error('login required');
  }
  if (!r.ok) {
    const said = body?.error === 'system_room' ? SYSTEM_ROOM_REFUSAL : body && (body.message || body.error);
    const err = new Error(said || text || r.statusText);
    err.code = body && body.error;
    throw err;
  }
  return body;
}

function styles() {
  if (document.querySelector(`link[href="${CSS}"]`)) return;
  document.head.append(Object.assign(document.createElement('link'), { rel: 'stylesheet', href: CSS }));
}

let current = null;
// The room the address named when the view last followed it (`#world/ROOM`).
let shown = null;

function roomFromHash() {
  const m = /^#world\/(.+)$/.exec(location.hash);
  if (!m) return null;
  try { return decodeURIComponent(m[1]); } catch { return null; }
}

function rememberWorld(room) {
  try {
    localStorage.setItem('mentis-last-page', room ? `world/${encodeURIComponent(room)}` : 'world');
  } catch { /* storage unavailable */ }
}

function sync() {
  const slot = document.getElementById('world-slot');
  const wanted = location.hash === '#world' || location.hash.startsWith('#world/');
  if (current && (!wanted || !slot || !slot.contains(current.dom?.root))) {
    current.dispose();
    current = null;
  }
  if (wanted && slot && !current) {
    styles();
    slot.replaceChildren();
    shown = roomFromHash();
    current = mount(slot, {
      api,
      room: shown,
      systemRooms: window.MentisAgents?.SYSTEM_ROOMS,
      onPlaceChange: room => { shown = room; rememberWorld(room); },
    });
  } else if (current && wanted) {
    // Already open: a new `#world/ROOM` (the Rooms page's View in World) walks into that room.
    const room = roomFromHash();
    if (room && room !== shown) current.visit(room);
    else if (!room && shown && current.mode === 'hall') current.leaveRoom({ fromHistory: true });
    shown = room;
  }
}

window.addEventListener('hashchange', () => setTimeout(sync, 0));
window.addEventListener('popstate', () => setTimeout(sync, 0));
// The page redraws its main area (#app) on its own schedule: notice a new slot, or the old one going.
new MutationObserver(() => sync()).observe(document.getElementById('app') || document.body, { childList: true });
sync();
