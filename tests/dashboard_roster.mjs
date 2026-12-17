// Run with node --test tests/dashboard_roster.mjs. Render the real page code
// against an in-memory roster without starting a daemon or a browser.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../src/dashboard_static/index.html', import.meta.url), 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];

function overview() {
  const app = { addEventListener() {}, querySelectorAll() { return []; } };
  const context = vm.createContext({
    document: {getElementById: () => app, addEventListener() {}},
    window: {addEventListener() {}}, location: {}, setInterval() {},
    fetch: () => new Promise(() => {}),
  });
  vm.runInContext(script, context);
  const state = vm.runInContext('state', context);
  state.overview = {
    dashboard: {}, rooms: [], agentsTotal: 3,
    agents: [
      {name: 'Vega', provider: 'openai', fingerprint: 'aa',
       directory: {display: 'GPT-Vega', id: 'F6M2', project: 'DiarioBitcoin', role: 'maintainer'}},
      {name: 'Rigel', provider: 'anthropic', fingerprint: 'bb',
       directory: {display: 'Claude-Rigel', id: 'X4H7', project: 'DiarioBitcoin', role: 'editor'}},
      {name: 'Worker'},
    ],
  };
  return { state, context, render(filters) {
    Object.assign(state.roster, filters);
    context.renderOverview();
    return app.innerHTML;
  }};
}

test('group, intersect filters and preserve action targets', () => {
  const {render, context} = overview();
  const first = render();
  assert.match(first, /DiarioBitcoin · 2/);
  assert.match(first, /Unassigned · 1/);
  assert.match(first, /GPT-Vega \[F6M2\]/);
  assert.match(first, /data-act="message" data-name="Vega"/);
  assert.match(context.agentOptions(), /value="Vega">GPT-Vega/);
  const filtered = render({group:'role', provider:'openai', project:'DiarioBitcoin'});
  assert.match(filtered, /maintainer · 1/);
  assert.doesNotMatch(filtered, /Claude-Rigel|Worker/);
  assert.match(render({role:'editor'}), /No agents match/);
  assert.match(render({provider:'', group:'provider'}), /anthropic · 1/);
});

test('escape all local directory labels in headers, options and rows', () => {
  const {state, render, context} = overview();
  const entry = state.overview.agents[0].directory;
  for (const key of Object.keys(entry)) entry[key] = '"><img>';
  for (const markup of [render(), context.agentOptions()]) {
    assert.doesNotMatch(markup, /<img>/);
    assert.match(markup, /&quot;&gt;&lt;img&gt;/);
  }
});
