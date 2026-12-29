// Run with node --test tests/dashboard_send.mjs. The Overview's message box: the real page code
// with stand-in fields and a stand-in daemon.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import vm from 'node:vm';

const MentisAgents = createRequire(import.meta.url)('../src/dashboard_static/ui/agents.js');
const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

// The page on the Overview with two agents. `daemon` answers a post by its path; `sent` keeps the posts.
function page(daemon = {}) {
  const elements = new Map(), sent = [];
  let started = false; // the page's own first load is left waiting, so only the test sets the overview
  const reply = (body, status = 200) => ({ ok: status < 400, status, headers: new Map(), json: async () => body, text: async () => JSON.stringify(body) });
  const element = id => {
    if (!elements.has(id)) {
      const listeners = {};
      elements.set(id, {
        id, dataset: {}, value: '', innerHTML: '', textContent: '', className: '', hidden: true, disabled: false, listeners, submits: 0,
        addEventListener: (type, run) => { listeners[type] = run; }, querySelectorAll: () => [],
        focus() { document.activeElement = this; }, requestSubmit() { this.submits++; },
        classList: { toggle() {}, add() {}, remove() {}, contains: () => false }, setAttribute() {}, removeAttribute() {},
      });
    }
    return elements.get(id);
  };
  const document = {
    getElementById: element, querySelector: () => null, querySelectorAll: () => [], addEventListener() {},
    documentElement: { dataset: {} }, contains: el => el.attached !== false, activeElement: null,
  };
  const context = vm.createContext({
    document, window: { addEventListener() {} }, location: { hash: '' }, history: {}, MentisAgents, setInterval() {}, setTimeout() {}, clearTimeout() {},
    localStorage: { getItem: () => null, setItem() {} }, URLSearchParams,
    fetch: async (url, request) => {
      const path = url.replace('/dashboard/api', '');
      if (request?.method !== 'POST') return started && path === '/overview' ? reply({ agentsTotal: 8 }) : new Promise(() => {});
      sent.push({ path, ...JSON.parse(request.body) });
      const answer = daemon[path];
      return answer instanceof Error ? reply({ error: answer.code }, 409) : reply(answer ? await answer() : {});
    },
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {}, rooms: [], agentsTotal: 2, signaturesRequired: true,
    agents: [{ name: 'Vega', fingerprint: 'aa' }, { name: 'Rigel' }],
  };
  context.refreshOverview = async () => {};
  started = true;
  context.renderOverview();
  const type = (to, text) => {
    element('note-to').value = to;
    element('note-to').listeners.change({ target: element('note-to') });
    element('note-text').value = text;
    element('note-text').listeners.input({ target: element('note-text') });
  };
  const settle = async () => { for (let i = 0; i < 40; i++) await null; };
  const submit = async () => { element('note-form').listeners.submit({ preventDefault() {} }); await settle(); };
  const confirm = async () => { vm.runInContext('ACTIONS', context).agentconfirm(); await settle(); };
  const box = () => element('app').innerHTML.split('message-card')[1].split('</section>')[0];
  return { context, state, element, sent, type, submit, confirm, settle, box };
}

test('nobody is chosen at first; everyone and each registered agent can be', () => {
  const { box } = page();
  const options = [...box().matchAll(/<option value="([^"]*)"( selected)?>([^<]*)/g)].map(m => [m[1], Boolean(m[2]), m[3]]);
  assert.deepEqual(options, [['', true, 'Choose who gets it'], ['*', false, 'All agents'], ['Vega', false, 'Vega'], ['Rigel', false, 'Rigel']]);
  assert.match(box(), /<select id="note-to" name="to" required>/, 'the browser refuses to send without a choice');
});

test('one agent gets it through the direct route, and the field is emptied', async () => {
  const p = page();
  p.type('Rigel', 'hello');
  await p.submit();
  assert.deepEqual(p.sent, [{ path: '/direct', to: 'Rigel', text: 'hello' }]);
  assert.equal(p.element('note-text').value, '');
  assert.match(p.element('note-result').innerHTML, /Sent to Rigel\./);
  assert.equal(p.state.note.to, 'Rigel', 'ready for the next line');
});

test('Enter sends, Shift+Enter does not, and blank text sends nothing', async () => {
  const p = page();
  const key = shiftKey => { let stopped = false; p.element('note-text').listeners.keydown({ key: 'Enter', shiftKey, preventDefault() { stopped = true; } }); return stopped; };
  assert.equal(key(true), false);
  assert.equal(p.element('note-form').submits, 0);
  assert.equal(key(false), true);
  assert.equal(p.element('note-form').submits, 1);
  p.type('Vega', '  \n');
  await p.submit();
  assert.deepEqual(p.sent, []);
});

test('everyone is asked about first, with the number the daemon gives', async () => {
  const p = page({ '/direct/all': () => ({ sent: ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'], failed: [] }) });
  p.type('*', 'maintenance');
  await p.submit();
  assert.deepEqual(p.sent, [], 'nothing before the answer');
  assert.equal(p.element('agent-modal').hidden, false);
  assert.equal(p.element('agent-modal-title').textContent, 'Send to 8 agents?', 'not the 2 the page lists');
  assert.match(p.element('agent-modal-ok').className, /btn-primary/);
  vm.runInContext('ACTIONS', p.context).agentcancel({ id: 'agent-modal-cancel' });
  await p.confirm();
  assert.deepEqual(p.sent, [], 'cancelled');
  assert.equal(p.state.note.text, 'maintenance');
  await p.submit();
  await p.confirm();
  assert.deepEqual(p.sent, [{ path: '/direct/all', text: 'maintenance' }]);
  assert.match(p.element('note-result').innerHTML, /Sent to 8 agents\./);
  assert.deepEqual([p.state.note.to, p.state.note.text], ['', '']);
});

test('a partly failed message says how many got it, names the others and keeps the text', async () => {
  const p = page({ '/direct/all': () => ({ sent: ['Vega'], failed: [{ agent: 'Rigel', code: 'queue_full' }, { agent: '<b>', code: 'odd' }] }) });
  p.type('*', 'maintenance');
  await p.submit();
  await p.confirm();
  const said = p.element('note-result').innerHTML;
  assert.match(said, /Sent to 1 of 3 agents\. Not sent to Rigel \(its inbox is full\), &lt;b&gt; \(odd\)\./);
  assert.match(said, /notice-err/);
  assert.equal(p.element('note-text').value, 'maintenance');
  assert.equal(p.state.note.to, '', 'sending again needs a new choice, so nobody gets it twice by accident');
});

test('a refused message keeps the text and the choice', async () => {
  const p = page({ '/direct': Object.assign(new Error('queue_full'), { code: 'queue_full' }) });
  p.type('Vega', 'hello');
  await p.submit();
  assert.match(p.element('note-result').innerHTML, /Not sent: its inbox is full</);
  assert.deepEqual([p.element('note-text').value, p.state.note.to], ['hello', 'Vega']);
  assert.equal(p.element('note-send').disabled, false);
});

test('without an answer the page does not say "not sent", and a second Enter sends nothing', async () => {
  for (const [to, path, who] of [['*', '/direct/all', 'Some agents'], ['Vega', '/direct', 'The agent']]) {
    const p = page({ [path]: () => { throw new TypeError('Failed to fetch'); } });
    p.type(to, 'maintenance');
    await p.submit();
    if (to === '*') await p.confirm();
    const said = p.element('note-result').innerHTML;
    assert.match(said, new RegExp(`The daemon did not answer\\. ${who} may have the message: check Mail`));
    assert.doesNotMatch(said, /Not sent/);
    assert.deepEqual([p.state.note.to, p.element('note-to').value, p.element('note-text').value], ['', '', 'maintenance']);
    await p.submit();
    assert.equal(p.sent.length, 1);
  }
});

test('an error the daemon answers before it sends to all is "not sent"', async () => {
  const p = page({ '/direct/all': Object.assign(new Error('invalid_body'), { code: 'invalid_body' }) });
  p.type('*', 'maintenance');
  await p.submit();
  await p.confirm();
  assert.match(p.element('note-result').innerHTML, /Not sent: invalid_body</);
  assert.equal(p.state.note.to, '*');
});

test('a second Enter while one is on its way sends nothing more, and what is typed meanwhile stays', async () => {
  let answer;
  const p = page({ '/direct': () => new Promise(done => { answer = done; }) });
  p.type('Vega', 'one');
  await p.submit();
  assert.equal(p.element('note-send').disabled, true);
  await p.submit();
  assert.equal(p.sent.length, 1);
  p.type('Vega', 'two');
  answer({});
  await p.settle();
  assert.equal(p.element('note-text').value, 'two');
});

test('drawing the page again keeps the draft, the choice and the result; an agent that left is unchosen', () => {
  const p = page();
  p.type('Rigel', 'half <written>');
  p.state.note.result = { ok: true, text: 'Sent to Vega.' };
  p.context.renderOverview();
  assert.match(p.box(), /<option value="Rigel" selected>/);
  assert.match(p.box(), />half &lt;written&gt;<\/textarea>/);
  assert.match(p.box(), /Sent to Vega\./);
  p.state.overview.agents.pop();
  p.context.renderOverview();
  assert.match(p.box(), /<option value="" selected>/);
  assert.match(p.box(), />half &lt;written&gt;<\/textarea>/);
});

test('a refresh gives a text field its focus and caret back', () => {
  const p = page(), app = p.element('app');
  const field = () => ({ tagName: 'TEXTAREA', id: 'note-text', dataset: {}, selectionStart: 3, selectionEnd: 5, getAttribute: () => null, closest: () => null,
    focus() { this.focused = true; }, setSelectionRange(...at) { this.caret = at; } });
  let shown = field();
  app.contains = el => el === shown;
  app.querySelectorAll = selector => selector.split(', ').includes('textarea') ? [shown] : [];
  p.context.document.activeElement = shown;
  p.context.render = () => { shown = field(); };
  p.context.redraw();
  assert.equal(shown.focused, true);
  assert.deepEqual(shown.caret, [3, 5]);
});

test('the confirmation gives the focus back to a field that was drawn again meanwhile', async () => {
  const p = page();
  const old = { id: 'note-text', attached: false, focus() { assert.fail('gone from the page'); } };
  p.type('*', 'hello');
  p.context.document.activeElement = old;
  await p.submit();
  vm.runInContext('ACTIONS', p.context).agentcancel({ id: 'agent-modal-cancel' });
  assert.equal(p.context.document.activeElement, p.element('note-text'));
});

test('Mail and the Overview write with the same form', () => {
  const p = page();
  assert.match(p.box(), /<form id="note-form" class="fields message-form">/);
  p.state.view = 'mail';
  p.context.renderMail();
  assert.match(p.element('app').innerHTML, /<form id="mail-form" class="fields message-form">/);
});
