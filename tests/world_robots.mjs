// Run with node --test tests/world_robots.mjs. The robots of the dashboard's World view
// (src/dashboard_static/world/robots.js): the pictures and the atlas made from them.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { avatarFor, avatarCell } from '../src/dashboard_static/world/avatar.js';
import { FACE, FACE_TOP, finer, rowsFor, cellFor, robotAtlas, robotFor, INKS, VIEWS, POSES, KINDS, ART, CELL, PAD } from '../src/dashboard_static/world/robots.js';

const all = [];
for (const view of VIEWS) for (let pose = 0; pose < POSES; pose++) for (let kind = 0; kind < KINDS; kind++) all.push([view, pose, kind]);

test('every picture is made of known inks and is twice as fine as it is drawn', () => {
  for (const [view, pose, kind] of all) {
    const rows = rowsFor(view, pose, kind);
    assert.ok(rows.every(r => r.length === 11 && [...r].every(c => c === '.' || INKS.includes(c))), `${view} ${pose} ${kind}`);
    const art = finer(rows);
    assert.equal(art.length, rows.length * 2 + 2);
    assert.ok(art.every(r => r.length === ART.w));
  }
  assert.equal(finer(rowsFor('front', 0, 0)).length, ART.h);
});

test('a picture is outlined in the dark ink', () => {
  const art = finer(['EE']);
  assert.deepEqual(art, ['.OOOO.', 'OEEEEO', 'OWEEEO', '.OOOO.']);
});

test('a seated robot has no legs and stands on the same line', () => {
  assert.equal(rowsFor('front', 3, 0).length, rowsFor('front', 0, 0).length - 5);
  const lowest = data => { for (let y = CELL.h - 1; y >= 0; y--) for (let x = 0; x < CELL.w; x++) { const ink = data[(y * CELL.w + x) * 4]; if (ink && ink !== INKS.indexOf('S') + 1) return y; } return -1; };
  assert.equal(lowest(cellFor('front', 3, 0)), lowest(cellFor('front', 0, 0)));
  assert.equal(lowest(cellFor('front', 0, 0)), CELL.h - PAD - 1);
});

test('the walk has two steps that differ from standing', () => {
  for (const view of VIEWS) {
    assert.notDeepEqual(cellFor(view, 1, 0), cellFor(view, 0, 0));
    assert.notDeepEqual(cellFor(view, 2, 0), cellFor(view, 1, 0));
  }
});

test('the atlas holds every cell, with halos round the lights', () => {
  const atlas = robotAtlas();
  assert.equal(atlas.width, VIEWS.length * POSES * CELL.w);
  assert.equal(atlas.height, KINDS * CELL.h);
  assert.equal(atlas.data.length, atlas.width * atlas.height * 4);
  const front = cellFor('front', 0, 0);
  assert.ok(front.some((v, i) => i % 4 === 1 && v > 0), 'eyes and lamp glow');
});

test('only the Operator wears the crown', () => {
  const crown = INKS.indexOf('G') + 1;
  const has = kind => cellFor('front', 0, kind).some((v, i) => i % 4 === 0 && v === crown);
  assert.equal(robotFor(12345, true).kind, KINDS - 1);
  assert.ok(has(KINDS - 1));
  for (let h = 0; h < 4096; h += 97) {
    const r = robotFor(h << 5, false);
    assert.ok(r.kind < KINDS - 1 && !has(r.kind));
  }
});

test('names are spread over the three shapes', () => {
  const shapes = new Set();
  for (let h = 0; h < 1 << 16; h += 257) shapes.add(Math.floor(robotFor(h, false).kind / 4));
  assert.deepEqual([...shapes].sort(), [0, 1, 2]);
  assert.notDeepEqual(cellFor('front', 0, 0), cellFor('front', 0, 4));
  assert.notDeepEqual(cellFor('front', 0, 0), cellFor('front', 0, 8));
});

test('the face shows the pattern of the chat portrait', () => {
  const names = ['Red', 'Blue', 'Violet', 'Teal', 'grok-voice', 'Operator'];
  for (const name of names) {
    const avatar = avatarFor(name, name === 'Operator');
    for (let kind = 0; kind < KINDS; kind++) {
      const data = cellFor('front', 0, kind), top = CELL.h - PAD - finer(rowsFor('front', 0, kind)).length;
      for (let r = 0; r < 5; r++) {
        for (let c = 0; c < 5; c++) {
          // Each cell of the pattern is two pixels square, inside the screen's border.
          for (const [dx, dy] of [[0, 0], [1, 0], [0, 1], [1, 1]]) {
            const x = PAD + FACE.front.left + 1 + c * 2 + dx, y = top + FACE_TOP + 1 + r * 2 + dy;
            const at = (y * CELL.w + x) * 4;
            assert.equal(data[at], INKS.indexOf('V') + 1, `${kind}: the screen at ${r},${c}`);
            assert.equal(data[at + 1], 0, 'no glow on the face');
            const lit = (avatar.pattern >> (data[at + 3] - 1) & 1) === 1;
            assert.equal(lit, avatarCell(avatar, r, c), `${name} ${kind} at ${r},${c}`);
          }
        }
      }
    }
  }
});

test('the back has no face', () => {
  assert.ok(cellFor('back', 0, 0).every((v, i) => i % 4 !== 3 || v === 0));
});
