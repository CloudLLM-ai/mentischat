// Run with node --test tests/dashboard_room_names.mjs. The dashboard and the World show a room by
// its name alone: nothing in their scripts puts a hash before a name.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const root = new URL('../src/dashboard_static/', import.meta.url);
const sources = ['index.html', ...['ui', 'world'].flatMap(dir => readdirSync(new URL(`${dir}/`, root))
  .filter(name => name.endsWith('.js')).map(name => `${dir}/${name}`))];

/** What a hash may stand before: colours, message ids, and the invite an agent is given. */
const ALLOWED = [
  "'#' + n.toString(16)", "'#' + (n >>> 0).toString(16)", '--who:#${who}',
  'Message #${esc(h.id)}', 'Message #${h.id}', '#${esc(e.id)} ·', 'class="mono">#${esc(id)}',
  'MentisChat invite to #${t.room}',
];

test('no script writes a hash before a room name', () => {
  assert.ok(sources.length > 20);
  for (const source of sources) {
    let text = readFileSync(new URL(source, root), 'utf8');
    for (const allowed of ALLOWED) text = text.replaceAll(allowed, '');
    const found = text.match(/.{0,40}(?:'#' *\+|#\$\{|>#<).{0,40}/g);
    assert.equal(found, null, `${source}: ${found}`);
  }
});
