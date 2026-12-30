// Run with node --test tests/dashboard_styles.mjs. A block left open does not fail loudly: the
// browser nests the rules after it inside, where they match nothing, and drops them in silence.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const ROOT = new URL('../src/dashboard_static/', import.meta.url);
const files = readdirSync(ROOT, { recursive: true });

/** Every style sheet of the dashboard: the `.css` files and the `<style>` blocks of its pages. */
const sheets = [
  ...files.filter(f => f.endsWith('.css')).map(f => [f, readFileSync(new URL(f, ROOT), 'utf8')]),
  ...files.filter(f => f.endsWith('.html')).flatMap(f =>
    [...readFileSync(new URL(f, ROOT), 'utf8').matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m, i) => [`${f} <style> ${i + 1}`, m[1]])),
];

/** The first line of `css` whose block never closes or closes twice, or null. */
function unbalanced(css) {
  const open = [];
  // Comments and strings may hold a bracket; blank them, keeping the lines.
  const bare = css.replace(/\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'/g, s => s.replace(/[^\n]/g, ' '));
  for (const [i, line] of bare.split('\n').entries()) {
    for (const c of line) {
      if (c === '{') open.push(i + 1);
      else if (c === '}' && open.pop() === undefined) return i + 1;
    }
  }
  return open[0] ?? null;
}

test('every block in every dashboard style sheet is closed', () => {
  assert.ok(sheets.some(([name]) => name.endsWith('world.css')), 'the World has a style sheet');
  for (const [name, css] of sheets) assert.equal(unbalanced(css), null, `${name}: a block opened or closed on this line has no partner`);
});

test('a missing or extra bracket is found, and one in a comment or a string is not', () => {
  assert.equal(unbalanced('a { b: c; }\n@media (x) {\n  a { b: c; }\n'), 2);
  assert.equal(unbalanced('a { b: c; }\n}\n'), 2);
  assert.equal(unbalanced('/* { */\na::after { content: "}"; }\n'), null);
});
