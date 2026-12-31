// Run with node --test tests/world_methods.mjs. A class that declares a method twice keeps only the
// last one, without a word.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const DIR = new URL('../src/dashboard_static/world/', import.meta.url);

test('no class of the World declares a method twice', () => {
  const twice = [];
  let classes = 0;
  for (const file of readdirSync(DIR).filter(f => f.endsWith('.js'))) {
    for (const [, name, body] of readFileSync(new URL(file, DIR), 'utf8').matchAll(/^(?:export )?class (\w+)[^\n]*\{\n([\s\S]*?)^\}/gm)) {
      classes++;
      const seen = new Set();
      for (const [, method] of body.matchAll(/^  ((?:static |async |get |set )*#?\w+)\(/gm)) {
        const key = method.replace('async ', '');
        if (seen.has(key)) twice.push(`${file} ${name}.${key}`);
        seen.add(key);
      }
    }
  }
  assert.ok(classes > 3, `${classes} classes read`);
  assert.deepEqual(twice, []);
});
