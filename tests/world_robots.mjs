// Run with node --test tests/world_robots.mjs. The robots of the dashboard's World view
// (src/dashboard_static/world/robots.js): the pictures and the atlas made from them.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { OPERATOR_INKS, OPERATOR_MIDDLE, OPERATOR_PICTURES } from '../src/dashboard_static/world/operator.js';
import { avatarFor, avatarCell, avatarTile, AVATAR_TILE_PERCENT } from '../src/dashboard_static/world/avatar.js';
import { paintAvatar } from '../src/dashboard_static/world/hud.js';
import { SPRITE_FRAGMENT } from '../src/dashboard_static/world/shaders.js';
import { FACE, FACE_FRAME, FACE_TOP, faceColour, finer, rowsFor, cellFor, robotAtlas, robotFor, INKS, VIEWS, POSES, KINDS, ART, CELL, PAD, ARMS, PROP_ROWS, OPERATOR_ART, OPERATOR_CELL, OPERATOR_POSES, operatorCell, operatorAt, PIXEL, FAR_PIXEL, figureTexel } from '../src/dashboard_static/world/robots.js';
import { FOV } from '../src/dashboard_static/world/camera.js';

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
  // Two blocks across, without and with an admin's badge; four prop rows down (plain, lead down/up, chief).
  assert.deepEqual(PROP_ROWS, [null, 'down', 'up', 'chief']);
  assert.equal(atlas.width, 2 * VIEWS.length * POSES * CELL.w);
  assert.equal(atlas.height, PROP_ROWS.length * KINDS * CELL.h + ARMS.length * OPERATOR_CELL.h);
  assert.ok(atlas.width <= 4096 && atlas.height <= 4096, 'fits mobile GPU texture limits');
  assert.equal(atlas.data.length, atlas.width * atlas.height * 4);
  const front = cellFor('front', 0, 0);
  assert.ok(front.some((v, i) => i % 4 === 1 && v > 0), 'eyes and lamp glow');
  // Chief of Staff keeps its own head top (not bare like a Leader under a top hat).
  assert.deepEqual(rowsFor('front', 0, 0, 'chief').slice(0, 2), rowsFor('front', 0, 0).slice(0, 2));
  assert.notDeepEqual(cellFor('front', 0, 0, 'chief'), front);
  assert.notDeepEqual(cellFor('front', 0, 0, 'chief'), cellFor('front', 0, 0, 'down'));
  // Each Operator cell lies where the shader looks for it.
  ARMS.forEach((arm, a) => VIEWS.forEach((view, v) => {
    for (let pose = 0; pose < OPERATOR_POSES; pose++) {
      const at = operatorAt(a, v, pose), cell = operatorCell(arm, view, pose);
      assert.ok(at.x + OPERATOR_CELL.w <= atlas.width && at.y + OPERATOR_CELL.h <= atlas.height);
      for (let y = 0; y < OPERATOR_CELL.h; y++) {
        const from = ((at.y + y) * atlas.width + at.x) * 4;
        assert.deepEqual(atlas.data.subarray(from, from + OPERATOR_CELL.w * 4), cell.subarray(y * OPERATOR_CELL.w * 4, (y + 1) * OPERATOR_CELL.w * 4), `${arm} ${view} ${pose}`);
      }
    }
  }));
});

test('the Operator fits its cell, in known inks, and raises both arms only in `up`', () => {
  const letters = new Set(OPERATOR_INKS.map(([letter]) => letter));
  const left = OPERATOR_CELL.w / 2 - OPERATOR_MIDDLE;
  assert.ok(left >= 0 && left + OPERATOR_ART.w < OPERATOR_CELL.w, 'a free column at the right');
  assert.ok(OPERATOR_CELL.h - PAD - OPERATOR_ART.h >= 1, 'a free row over the head');
  for (const arm of ARMS) {
    for (const view of VIEWS) {
      assert.equal(OPERATOR_PICTURES[arm][view].length, OPERATOR_POSES);
      for (const rows of OPERATOR_PICTURES[arm][view]) {
        assert.equal(rows.length, OPERATOR_ART.h);
        assert.ok(rows.every(r => r.length === OPERATOR_ART.w && [...r].every(c => c === '.' || letters.has(c))));
      }
      assert.notDeepEqual(operatorCell(arm, view, 1), operatorCell(arm, view, 0), `${arm} ${view} walks`);
    }
  }
  for (const view of VIEWS) assert.notDeepEqual(operatorCell('up', view, 0), operatorCell('down', view, 0));
});

test('robots are never drawn as the Operator', () => {
  assert.equal(KINDS, 12);
  for (let h = 0; h < 4096; h += 97) assert.ok(robotFor(h << 5, false).kind < KINDS);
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

// The card's portrait as paintAvatar (hud.js) paints it, `size` pixels square: its colour at each
// pixel, from a canvas that records the rectangles.
function card(name, size) {
  globalThis.window ??= { devicePixelRatio: 1 };
  const pixels = Array(size * size).fill(null);
  let fill = null;
  const g = {
    set fillStyle(v) { fill = parseInt(String(v).slice(1), 16); },
    fillRect(x, y, w, h) {
      for (let j = y; j < Math.min(size, y + h); j++) for (let i = x; i < Math.min(size, x + w); i++) pixels[j * size + i] = fill;
    },
  };
  paintAvatar({ style: {}, getContext: () => g }, name, false, size);
  return pixels;
}

// The robot's face showed the pattern in a teal of its own on a near-black screen, so it never
// looked like the agent's card (its colour on its tile). Each face pixel the shader paints (the
// same rule in JS, faceColour) is the card's pixel at the same place, in every view with a face,
// standing and seated, plain or with a lead's props.
test('the face is the agent\'s card: its colour, its tile and its pattern', () => {
  const names = ['Red', 'Blue', 'Violet', 'Teal', 'grok-voice', 'claude-Vega', 'Instinct'];
  for (const name of names) {
    const avatar = avatarFor(name, false), portrait = card(name, 12);
    for (const view of ['front', 'side']) {
      const screen = FACE[view];
      for (const pose of [0, 3]) {
        for (const prop of [null, 'chief']) {
          for (let kind = 0; kind < KINDS; kind++) {
            const data = cellFor(view, pose, kind, prop), top = CELL.h - PAD - finer(rowsFor(view, pose, kind, prop)).length;
            let marked = 0;
            for (let y = 0; y < 12; y++) {
              for (let x = 0; x < screen.width; x++) {
                const at = ((top + FACE_TOP + y) * CELL.w + PAD + screen.left + x) * 4, mark = data[at + 3];
                if (!mark) continue;
                marked++;
                assert.equal(data[at], INKS.indexOf('V') + 1, `${name} ${view} ${kind}: the screen's ink at ${x},${y}`);
                // From the side only the near three columns of the pattern show; the frame after them.
                const want = view === 'front' || x < 7 ? portrait[y * 12 + x] : avatarTile(avatar);
                assert.equal(faceColour(mark, avatar), want, `${name} ${view} ${pose} ${prop} ${kind} at ${x},${y}`);
              }
            }
            // In front the whole screen but its corners; from the side at least the lit columns.
            if (view === 'front' && prop === null) assert.equal(marked, 12 * 12 - 4, `${name} ${kind}: the whole screen`);
            else assert.ok(marked >= 6 * 10, `${name} ${view} ${kind}: the screen shows`);
          }
        }
      }
    }
    // The cells the face lights are the avatar's pattern, and nothing else.
    const data = cellFor('front', 0, 0), top = CELL.h - PAD - finer(rowsFor('front', 0, 0)).length;
    for (let r = 0; r < 5; r++) {
      for (let c = 0; c < 5; c++) {
        const at = ((top + FACE_TOP + 1 + r * 2) * CELL.w + PAD + FACE.front.left + 1 + c * 2) * 4;
        assert.equal(faceColour(data[at + 3], avatar) === avatar.rgb, avatarCell(avatar, r, c), `${name} lit at ${r},${c}`);
      }
    }
  }
  assert.equal(faceColour(0, avatarFor('Red', false)), null, 'off the screen');
  assert.equal(faceColour(FACE_FRAME, avatarFor('Red', false)), avatarTile(avatarFor('Red', false)), 'the frame');
});

test('the sprite shader paints the face by the same rule', () => {
  // It reads the frame mark and the tile's percentage from the same constants...
  assert.match(SPRITE_FRAGMENT, new RegExp(`vec3 faceColour\\(int mark, int pattern\\)`));
  assert.ok(SPRITE_FRAGMENT.includes(`mark < ${FACE_FRAME} && (pattern >> (mark - 1) & 1) == 1) return vColor;`));
  assert.ok(SPRITE_FRAGMENT.includes(`${AVATAR_TILE_PERCENT}.0 + 0.5) / 100.0) / 255.0`));
  assert.ok(SPRITE_FRAGMENT.includes('faceColour(face, int(vLook.x) / 16)'), 'with the pattern the vertex shader passes');
  // ...and no longer lights the face in the eye's ink.
  assert.doesNotMatch(SPRITE_FRAGMENT, /if \(face > 0[^\n]*k = /);
  // Its tile arithmetic, floor((v * 38 + 0.5) / 100) on whole channel values, is avatarTile's.
  for (let v = 0; v < 256; v++) {
    assert.equal(Math.floor((v * AVATAR_TILE_PERCENT + 0.5) / 100), (v * AVATAR_TILE_PERCENT / 100) | 0, `channel ${v}`);
  }
});

test('the back has no face', () => {
  assert.ok(cellFor('back', 0, 0).every((v, i) => i % 4 !== 3 || v === 0));
});

// Screen pixels to one world unit on a stage `height` CSS pixels high, at orbit zoom `zoom`.
const perUnit = (height, zoom) => height / (2 * zoom * Math.tan((FOV * Math.PI) / 360));
// The orbit's zooms from nearest to farthest, each 2% farther than the last.
const zooms = Array.from({ length: 192 }, (_, i) => Math.min(260, 6 * 1.02 ** i));
const trueSize = (height, zoom, least) => figureTexel(perUnit(height, zoom), least) / (PIXEL * perUnit(height, zoom));

test('in a hall a figure keeps its true size at every zoom', () => {
  for (const height of [640, 760]) {
    for (const zoom of zooms) assert.ok(Math.abs(trueSize(height, zoom, 0) - 1) < 1e-9, `${height}, ${zoom}`);
  }
});

test('on the island a figure only shrinks on screen as the camera draws back, with no step, and is true size close up', () => {
  assert.equal(zooms.at(-1), 260);
  for (const height of [640, 760]) {
    for (let i = 1; i < zooms.length; i++) {
      const [near, far] = [zooms[i - 1], zooms[i]];
      assert.ok(figureTexel(perUnit(height, far), FAR_PIXEL) < figureTexel(perUnit(height, near), FAR_PIXEL), `${height}, ${far}`);
      const step = trueSize(height, far, FAR_PIXEL) / trueSize(height, near, FAR_PIXEL);
      assert.ok(step >= 1 && step <= 1.02 + 1e-9, `${height}, ${far}: ${step}`);
    }
    for (const zoom of zooms) assert.ok(trueSize(height, zoom, FAR_PIXEL) >= 1, `${height}, ${zoom}`);
  }
  for (const zoom of zooms.filter(z => z <= 26)) assert.ok(trueSize(760, zoom, FAR_PIXEL) < 1.03, `${zoom}`);
});
