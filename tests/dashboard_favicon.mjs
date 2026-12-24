// Every dashboard page carries the Mentis logo as its tab icon, the same one
// the MentisDB dashboard uses, inline so it needs no extra request (the CSP
// allows data: images) and works before sign-in.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

for (const page of ['index', 'login', 'setup']) {
  test(`${page}.html has the Mentis logo as its favicon`, () => {
    const html = readFileSync(new URL(`../src/dashboard_static/${page}.html`, import.meta.url), 'utf8');
    const icon = html.match(/<link rel="icon" href="([^"]+)"/);
    assert.ok(icon, 'a <link rel="icon">');
    assert.ok(icon[1].startsWith('data:image/svg+xml,'), 'an inline SVG, no extra request');
    assert.ok(icon[1].includes('%2330f0cc'), 'the Mentis teal');
    assert.ok(html.indexOf('rel="icon"') < html.indexOf('</head>'), 'inside <head>');
  });
}
