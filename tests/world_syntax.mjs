// Run with node --test tests/world_syntax.mjs. Every script the dashboard serves parses.
// Most page tests import pure modules only: view.js, world.js and scene.js pull in three.js and
// are never loaded under node, so a merge that drops a closing brace there passed every test
// and broke the World in the browser. `node --check` parses each file without running it.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';

const WORLD = new URL('../src/dashboard_static/world/', import.meta.url).pathname;
const UI = new URL('../src/dashboard_static/ui/', import.meta.url).pathname;

const scripts = dir => readdirSync(dir).filter(f => f.endsWith('.js')).map(f => join(dir, f));

test('every World and dashboard script parses', () => {
  const files = [...scripts(WORLD), ...scripts(UI)];
  assert.ok(files.some(f => f.endsWith('/view.js')), 'view.js is among them');
  for (const file of files) {
    const run = spawnSync(process.execPath, ['--check', file], { encoding: 'utf8' });
    assert.equal(run.status, 0, `${file} does not parse:\n${run.stderr}`);
  }
});

test('the check catches a missing closing brace', () => {
  const run = spawnSync(process.execPath, ['--check', '--input-type=module', '-'], {
    input: 'class A {\n  a() {\n    return 1;\n  b() {}\n}\n', encoding: 'utf8',
  });
  assert.notEqual(run.status, 0);
});
