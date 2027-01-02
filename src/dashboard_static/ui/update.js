// The dashboard's "update available" notice: the pill beside the version, the
// Settings row, the confirmation, and the poller that follows an update from
// install through the daemon's restart to a reload onto the new version.
//
// It reads GET /dashboard/api/update ({current, latest, available, checkedAt,
// canUpdate, state, error}) every 60 s, every 2 s while a check, an install or
// a restart runs; POST /dashboard/api/update/check asks for a check now and
// POST /dashboard/api/update starts the update (the operator only). A server
// without the endpoint (404) shows nothing and is not asked again. While the
// daemon is away it watches /health, which needs no session, and reloads the
// page once that names another version.
//
// No DOM of its own: the page passes in how to fetch, draw, ask and reload, so
// `node --test tests/dashboard_update.mjs` runs it with fakes. The page loads
// this file with a plain <script> (it sets `MentisUpdate`); Node loads it with
// require(). Served without the PIN: it holds no data.
'use strict';
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.MentisUpdate = api;
})(typeof self !== 'undefined' ? self : this, function () {
  /** How often the status is read while nothing runs. */
  const POLL_IDLE_MS = 60000;
  /** How often it is read while a check, an install or a restart runs. */
  const POLL_BUSY_MS = 2000;
  /** Fast polls with the daemon away before the page says it is not back (3 minutes). */
  const BACK_MAX = 90;
  const STATES = ['idle', 'checking', 'installing', 'restarting', 'failed'];
  const BUSY = ['checking', 'installing', 'restarting'];
  const STATUS_PATH = '/dashboard/api/update';
  const CHECK_PATH = '/dashboard/api/update/check';

  const esc = v => String(v == null ? '' : v).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const text = v => (typeof v === 'string' && v ? v : null);

  // The server's status with every field checked, or null when `body` is not one.
  function normalize(body) {
    if (!body || typeof body !== 'object' || !text(body.current)) return null;
    const latest = text(body.latest);
    return {
      current: body.current,
      latest,
      available: body.available === true && latest !== null,
      checkedAt: text(body.checkedAt),
      canUpdate: body.canUpdate === true,
      unavailable: text(body.unavailable),
      state: STATES.includes(body.state) ? body.state : 'idle',
      error: text(body.error),
    };
  }

  // A time as "5 min ago", for the Settings row.
  function ago(iso, now) {
    const t = Date.parse(iso || '');
    if (Number.isNaN(t)) return null;
    const s = Math.max(0, Math.round((now - t) / 1000));
    if (s < 60) return 'just now';
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  }

  // The pill in the menu beside the version, or '' when there is nothing to say.
  // `wait` is the poller's watch over a running update, if any.
  function pillHtml(s, wait) {
    if (!s) return '';
    if (wait && wait.stalled) {
      return '<button class="pill-btn pill-update pill-failed" type="button" data-act="updatereload" title="The server has not answered since it went away to restart. It may still be starting. Reload the page to check">Server not back: reload</button>';
    }
    if (s.state === 'restarting' || (wait && wait.sawDown)) {
      return '<span class="badge badge-yellow pill-update pill-busy" title="The daemon is restarting onto the new version. This page reloads once it is back">Restarting…</span>';
    }
    if (s.state === 'installing') {
      return `<span class="badge badge-yellow pill-update pill-busy" title="The server is installing MentisChat ${esc(s.latest)} and keeps serving meanwhile">Installing ${esc(s.latest || 'the update')}…</span>`;
    }
    if (s.state === 'failed') {
      const why = `The update did not finish: ${s.error || 'no reason given'}. The server kept running ${s.current}.`;
      return s.canUpdate
        ? `<button class="pill-btn pill-update pill-failed" type="button" data-act="updateopen" title="${esc(why)}">Update failed</button>`
        : `<span class="badge badge-red pill-update" title="${esc(why)}">Update failed</span>`;
    }
    if (!s.available) return '';
    return s.canUpdate
      ? `<button class="pill-btn pill-update" type="button" data-act="updateopen" title="MentisChat ${esc(s.latest)} is available (you run ${esc(s.current)}). Update and restart the server">${esc(s.latest)} available</button>`
      : `<span class="badge badge-yellow pill-update" title="MentisChat ${esc(s.latest)} is available (the server runs ${esc(s.current)}). ${s.unavailable ? `This server cannot update itself: ${esc(s.unavailable)}` : 'Update it on the server with: mentischat update'}">${esc(s.latest)} available</span>`;
  }

  // What the confirmation says before an update starts (plain text; the page escapes it).
  function confirmCopy(s) {
    return {
      title: `Update MentisChat to ${s.latest}?`,
      paragraphs: [
        `You run ${s.current}. First the server backs up its data automatically as a safety copy.`,
        `Then it installs ${s.latest} while it keeps serving. This can take a few minutes.`,
        'Once the install succeeds the daemon restarts on the new version. Everyone connected is disconnected briefly and reconnects when it is back. This page waits and reloads automatically.',
        `If the install fails nothing stops: the server keeps running ${s.current} and this page shows the error.`,
      ],
      button: 'Update and restart',
    };
  }

  // What the dialog says after a failed update, with the chance to try again.
  function failureCopy(s) {
    return {
      title: `The update to ${s.latest || 'the new version'} failed`,
      paragraphs: [
        s.error || 'The server gave no reason.',
        `Nothing was stopped: the server kept running ${s.current}.`,
        'You can try again, or update on the server itself with: mentischat update',
      ],
      button: 'Try again',
    };
  }

  // The Settings page's Version row, after the version: where things stand and Check now.
  function settingsHtml(s, now, wait) {
    if (!s) return '';
    const parts = [];
    if (wait && wait.stalled) parts.push('<span class="badge badge-red">Server not back</span>');
    else if (s.state === 'restarting' || (wait && wait.sawDown)) parts.push('<span class="badge badge-yellow">Restarting…</span>');
    else if (s.state === 'installing') parts.push(`<span class="badge badge-yellow">Installing ${esc(s.latest || 'the update')}…</span>`);
    else if (s.state === 'failed') parts.push(`<span class="badge badge-red">Update failed</span> <span class="update-error">${esc(s.error || 'no reason given')}. The server kept running ${esc(s.current)}.</span>`);
    else if (s.available) parts.push(`<span class="badge badge-yellow">${esc(s.latest)} available</span>`);
    else parts.push('<span class="muted">Up to date</span>');
    const when = ago(s.checkedAt, now);
    parts.push(`<span class="muted">${when ? 'checked ' + when : 'not checked yet'}</span>`);
    if (s.unavailable) parts.push(`<span class="muted">Updates are not available here: ${esc(s.unavailable)}</span>`);
    const running = s.state === 'installing' || s.state === 'restarting' || (wait && !wait.stalled);
    if (!running) {
      parts.push(s.state === 'checking'
        ? '<button class="btn btn-sm" type="button" data-act="updatecheck" disabled>Checking…</button>'
        : '<button class="btn btn-sm" type="button" data-act="updatecheck">Check now</button>');
      if (s.canUpdate && (s.available || s.state === 'failed')) parts.push('<button class="btn btn-sm btn-primary" type="button" data-act="updateopen">Update and restart</button>');
    }
    return parts.join(' ');
  }

  // The error a refused request carries, in a sentence.
  function refusal(res, doing) {
    if (res.status === 403) return `Only the operator can ${doing}.`;
    const said = res.body && (text(res.body.message) || text(res.body.error));
    return `Could not ${doing}: ${(said || 'the server answered ' + res.status).replace(/\.$/, '')}.`;
  }

  /**
   * The poller. `d` holds what it needs from the page:
   * request(method, path) -> Promise<{status, body}> (rejects only when the
   * server cannot be reached), health() -> Promise<the /health body>,
   * pill(html), settings(html), ask(copy, act), toast(message, ok), reload(),
   * setTimeout, clearTimeout and now().
   */
  function create(d) {
    let status = null;   // the last status read, normalized
    let gone = false;    // the server has no such endpoint
    let timer = null;
    let wait = null;     // a running update: {from, sawDown, down, stalled}
    let starting = false;
    let checkAsked = false;

    const draw = () => {
      d.pill(gone ? '' : pillHtml(status, wait));
      d.settings(gone ? '' : settingsHtml(status, d.now(), wait));
    };
    const busy = () => (wait ? !wait.stalled : Boolean(status && BUSY.includes(status.state)));
    const schedule = () => {
      if (timer !== null) d.clearTimeout(timer);
      timer = gone ? null : d.setTimeout(() => { timer = null; refresh(); }, busy() ? POLL_BUSY_MS : POLL_IDLE_MS);
    };
    const failed = s => {
      d.toast(`The update to ${s.latest || 'the new version'} failed: ${s.error || 'no reason given'}. The server kept running ${s.current}.`, false);
    };

    // A status read from the server. Returns true when the page is reloading.
    function seen(s) {
      if (wait && s.current !== wait.from) { d.reload(); return true; }
      if (!wait && (s.state === 'installing' || s.state === 'restarting')) wait = { from: s.current, sawDown: false, down: 0, stalled: false };
      if (wait && s.state === 'failed') { wait = null; failed(s); }
      else if (wait && s.state === 'idle' && wait.sawDown) {
        // Back, on the same version: the new binary did not take.
        wait = null;
        s = { ...s, state: 'failed', error: s.error || `the server restarted but still runs ${s.current}` };
        failed(s);
      } else if (wait && wait.stalled) { wait.stalled = false; wait.down = 0; }
      if (checkAsked && s.state !== 'checking') {
        checkAsked = false;
        if (s.error && !s.available && s.state !== 'failed') d.toast(`Could not check for updates: ${s.error}`, false);
        else if (s.available) d.toast(`MentisChat ${s.latest} is available (you run ${s.current}).`);
        else d.toast(`MentisChat ${s.current} is up to date.`);
      }
      status = s;
      return false;
    }

    // The server did not give a status while an update runs: it may be restarting.
    async function away() {
      wait.sawDown = true;
      wait.down++;
      try {
        const h = await d.health();
        if (h && text(h.version) && h.version !== wait.from) { d.reload(); return true; }
      } catch (_) { /* still away */ }
      if (wait.down >= BACK_MAX) wait.stalled = true;
      return false;
    }

    async function refresh() {
      if (gone) return;
      let res = null;
      try { res = await d.request('GET', STATUS_PATH); } catch (_) { res = null; }
      if (res && res.status === 404 && !wait) { gone = true; status = null; draw(); schedule(); return; }
      const s = res && res.status === 200 ? normalize(res.body) : null;
      if (s) { if (seen(s)) return; }
      else if (wait && await away()) return;
      draw();
      schedule();
    }

    async function apply() {
      if (gone || starting || wait || !status || !status.canUpdate) return;
      starting = true;
      try {
        let res;
        try { res = await d.request('POST', STATUS_PATH); } catch (_) {
          d.toast('The server did not answer, so the update may not have started. The page keeps watching.', false);
          return;
        }
        if (res.status < 200 || res.status >= 300) { d.toast(refusal(res, 'start the update'), false); return; }
        const from = status.current;
        const s = normalize(res.body) || { ...status };
        if (s.state === 'idle' || s.state === 'failed' || s.state === 'checking') { s.state = 'installing'; s.error = null; }
        wait = { from, sawDown: false, down: 0, stalled: false };
        status = s;
        d.toast(`Updating to ${s.latest || 'the new version'}: the server backs up its data, installs it and restarts. This page reloads when it is back.`);
      } finally {
        starting = false;
        draw();
        schedule();
      }
    }

    async function check() {
      if (gone || wait || (status && BUSY.includes(status.state))) return;
      let res;
      try { res = await d.request('POST', CHECK_PATH); } catch (_) {
        d.toast('The server did not answer the update check.', false);
        return;
      }
      if (res.status === 404) { gone = true; status = null; draw(); schedule(); return; }
      if (res.status < 200 || res.status >= 300) { d.toast(refusal(res, 'check for updates'), false); return; }
      checkAsked = true;
      const s = normalize(res.body);
      if (s) seen(s);
      else if (status) status = { ...status, state: 'checking' };
      draw();
      schedule();
    }

    function open() {
      if (gone || !status || !status.canUpdate || wait) return;
      if (status.state === 'failed') d.ask(failureCopy(status), apply);
      else if (status.available && (status.state === 'idle' || status.state === 'checking')) d.ask(confirmCopy(status), apply);
    }

    return {
      start: refresh,
      refresh,
      apply,
      check,
      open,
      draw,
      /** The last status read, or null. */
      status: () => status,
      /** Whether a running update has taken the daemon away (the page then leaves it be). */
      restarting: () => Boolean(wait && wait.sawDown),
    };
  }

  return { POLL_IDLE_MS, POLL_BUSY_MS, BACK_MAX, normalize, pillHtml, confirmCopy, failureCopy, settingsHtml, create };
});
