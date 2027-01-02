// Run with node --test tests/dashboard_me.mjs. A `/me TEXT` message body is drawn as one italic
// line ("The Conductor TEXT" for the operator, "NAME TEXT" for any other agent), keeping the
// normal message head and escaping every part.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const css = readFileSync(new URL('../src/dashboard_static/ui/theme.css', import.meta.url), 'utf8');
const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const script = html.split('<script>')[1].split('</script>')[0];

function page() {
  const app = { style: {}, hidden: false, innerHTML: '', textContent: '', dataset: {}, scrollTop: 0, scrollHeight: 0, addEventListener() {}, querySelectorAll() { return []; }, querySelector() { return null; }, focus() {}, classList: { toggle() {}, add() {}, remove() {} } };
  const context = vm.createContext({
    document: { getElementById: () => app, addEventListener() {}, querySelectorAll: () => [], querySelector: () => null, activeElement: null },
    window: { addEventListener() {} }, location: { hash: '' }, setInterval() {}, setTimeout() {}, clearTimeout() {},
    CSS: { escape: s => String(s) }, history: { replaceState() {} },
    localStorage: { getItem: () => null, setItem() {} },
    URLSearchParams,
    MentisAgents,
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: { operator: { name: 'Operator' } },
    agents: [{ name: 'Operator' }, { name: 'Vega', role: 'member' }],
    rooms: [{
      room: 'lobby', signed: true, encrypted: false, invited: [], banned: [],
      members: [{ agent: 'Operator', role: 'operator' }, { agent: 'Vega', role: 'participant' }],
    }],
  };
  state.room = 'lobby';
  return { context, run: code => vm.runInContext(code, context) };
}

test('chatMessage renders /me bodies italic with The Conductor for the operator and the agent name otherwise', () => {
  const { context } = page();
  const opHtml = context.chatMessage({
    id: '1', from: 'Operator', room: 'lobby', createdAt: '2027-01-02T12:00:00Z',
    text: '/me feels happy', signed: true, verified: true, encrypted: false,
  });
  assert.match(opHtml, /<span class="portrait"/, 'keeps portrait');
  assert.match(opHtml, /<div class="head"><strong>Operator<\/strong><span>[^<]+<\/span><\/div>/, 'keeps normal head');
  assert.match(opHtml, /<div class="body action"><em>The Conductor feels happy<\/em><\/div>/);

  const agentHtml = context.chatMessage({
    id: '2', from: 'Vega', room: 'lobby', createdAt: '2027-01-02T12:01:00Z',
    text: '/me feels happy', signed: true, verified: true, encrypted: false,
  });
  assert.match(agentHtml, /<div class="head"><strong>Vega<\/strong><span>[^<]+<\/span><\/div>/);
  assert.match(agentHtml, /<div class="body action"><em>Vega feels happy<\/em><\/div>/);

  // Signature badge is kept on the head.
  const badSig = context.chatMessage({
    id: '3', from: 'Vega', room: 'lobby', createdAt: '2027-01-02T12:02:00Z',
    text: '/me waves', signed: true, verified: false, encrypted: false,
  });
  assert.match(badSig, /bad signature/);
  assert.match(badSig, /<div class="body action"><em>Vega waves<\/em><\/div>/);

  // CSS styles the action body italic.
  assert.match(css, /\.chat \.msg \.body\.action\s*\{\s*font-style:\s*italic;/);
});

test('chatMessage escapes /me text and sender names, and leaves non-actions and ciphertext untouched', () => {
  const { context } = page();
  const evil = context.chatMessage({
    id: '4', from: '<Vega>', room: 'lobby', createdAt: '2027-01-02T12:03:00Z',
    text: '/me waves <img src=x onerror=alert(1)> & "cheers"', signed: true, verified: true, encrypted: false,
  });
  assert.doesNotMatch(evil, /<img/);
  assert.match(evil, /<div class="body action"><em>&lt;Vega&gt; waves &lt;img src=x onerror=alert\(1\)&gt; &amp; &quot;cheers&quot;<\/em><\/div>/);

  for (const text of ['/me', '/me   ', '/meeting at 3', 'hello']) {
    const out = context.chatMessage({
      id: '5', from: 'Vega', room: 'lobby', createdAt: '2027-01-02T12:04:00Z',
      text, signed: true, verified: true, encrypted: false,
    });
    assert.doesNotMatch(out, /class="body action"/, text);
    assert.doesNotMatch(out, /<em>/, text);
  }

  const sealed = context.chatMessage({
    id: '6', from: 'Vega', room: 'vault', createdAt: '2027-01-02T12:05:00Z',
    text: '/me secret', signed: true, verified: true, encrypted: true,
  });
  assert.match(sealed, /<span class="muted">ciphertext<\/span>/);
  assert.doesNotMatch(sealed, /<em>/);
});

test('paletteContext marks direct boxes (mail, note) as direct and room chat as inRoom', () => {
  const { context } = page();
  const chat = context.paletteContext('chat');
  assert.equal(chat.inRoom, true);
  assert.equal(chat.direct, false);

  for (const id of ['mail', 'note']) {
    const ctx = context.paletteContext(id);
    assert.equal(ctx.inRoom, false, id);
    assert.equal(ctx.direct, true, id);
  }
});
