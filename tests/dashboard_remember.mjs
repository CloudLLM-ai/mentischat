// Run with node --test tests/dashboard_remember.mjs. The "Keep me signed in on
// this device for 30 days" box of the login and first-PIN pages: it exists, is
// labelled and off by default, and the POST carries remember=1 only when it is
// ticked. The page script runs against a small fake document: no browser.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const pages = { login: 'login.html', setup: 'setup.html' };
const html = name => readFileSync(new URL(`../src/dashboard_static/${name}`, import.meta.url), 'utf8');

/** The checkbox tag inside its label, as written in the page. */
function rememberBox(source) {
  const label = source.match(/<label[^>]*>\s*(<input[^>]*name="remember"[^>]*>)\s*<span>([^<]*)<\/span>\s*<\/label>/);
  assert.ok(label, 'the box sits inside a label with text');
  return { tag: label[1], text: label[2] };
}

for (const [kind, file] of Object.entries(pages)) {
  test(`${kind} page: the remember box is a labelled checkbox, unchecked by default`, () => {
    const { tag, text } = rememberBox(html(file));
    assert.match(tag, /type="checkbox"/);
    assert.match(tag, /value="1"/);
    assert.doesNotMatch(tag, /\schecked\b/);
    assert.equal(text, 'Keep me signed in on this device for 30 days');
  });
}

/** Run the login page's script with a form whose data is `fields`. */
async function submit(fields) {
  const script = [...html('login.html').matchAll(/<script>([\s\S]*?)<\/script>/g)].map(m => m[1]).pop();
  let handler;
  let posted;
  const button = { disabled: false };
  const form = {
    action: '/dashboard/login',
    addEventListener: (type, fn) => { if (type === 'submit') handler = fn; },
    querySelector: () => button,
  };
  const context = {
    URLSearchParams,
    FormData: function FormData() { return Object.entries(fields); },
    document: { querySelector: () => form, getElementById: () => ({ hidden: true }) },
    location: { search: '', href: 'http://127.0.0.1:9480/dashboard/login', replace() {} },
    fetch: async (url, init) => { posted = { url, body: String(init.body) }; return { redirected: false, url }; },
    URL,
  };
  vm.runInNewContext(script, context);
  await handler({ preventDefault() {} });
  return new URLSearchParams(posted.body);
}

test('the login POST carries remember=1 only when the box is ticked', async () => {
  const ticked = await submit({ pin: '424242', remember: '1' });
  assert.equal(ticked.get('remember'), '1');
  assert.equal(ticked.get('pin'), '424242');
  const plain = await submit({ pin: '424242' });
  assert.equal(plain.has('remember'), false);
});
