// Run with node --test tests/world_operator.mjs. The Operator of the dashboard's World view
// (src/dashboard_static/world/operator.js) is an eccentric conductor: a white-tie tailcoat cut
// short at the front with two long tails behind, and wild white hair.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { OPERATOR_HAIR, OPERATOR_INKS, OPERATOR_PICTURES } from '../src/dashboard_static/world/operator.js';

const ARMS = ['down', 'up'], VIEWS = ['front', 'side', 'back'];
const COAT = 'tTu', TROUSERS = 'pPq', SHOE = 'B';
const pictures = ARMS.flatMap(arm => VIEWS.flatMap(view => OPERATOR_PICTURES[arm][view].map((rows, pose) => ({ arm, view, pose, rows }))));
const colour = new Map(OPERATOR_INKS);

/** Every `[x, y]` of `rows` in one of `letters`. */
const pixels = (rows, letters) => rows.flatMap((row, y) => [...row].flatMap((c, x) => (letters.includes(c) ? [[x, y]] : [])));
const firstRow = (rows, letters) => rows.findIndex(row => [...row].some(c => letters.includes(c)));
const lastRow = (rows, letters) => rows.findLastIndex(row => [...row].some(c => letters.includes(c)));
const luma = c => (0.2126 * (c >> 16) + 0.7152 * ((c >> 8) & 255) + 0.0722 * (c & 255)) / 255;

// The waist is where the trousers start in front, the knees about two thirds down to the shoes.
const standing = OPERATOR_PICTURES.down.front[0];
const WAIST = firstRow(standing, TROUSERS), SHOES = firstRow(standing, SHOE);

test('every picture has the size of the others and only known inks', () => {
  const letters = new Set(OPERATOR_INKS.map(([letter]) => letter));
  assert.equal(letters.size, OPERATOR_INKS.length, 'no ink letter twice');
  const h = standing.length, w = standing[0].length;
  for (const { arm, view, pose, rows } of pictures) {
    assert.equal(rows.length, h, `${arm} ${view} ${pose}`);
    for (const row of rows) {
      assert.equal(row.length, w, `${arm} ${view} ${pose}`);
      for (const c of row) assert.ok(c === '.' || letters.has(c), `${arm} ${view} ${pose}: unknown ink ${c}`);
    }
  }
});

test('the hair is white, wild and the same in every frame of a view', () => {
  for (const letter of OPERATOR_HAIR) assert.ok(colour.has(letter), `hair ink ${letter}`);
  // White and light grey for the hair, a darker grey only for its shadow.
  for (const letter of OPERATOR_HAIR.slice(0, 2)) assert.ok(luma(colour.get(letter)) > 0.85, `${letter} is white`);
  for (const { arm, view, pose, rows } of pictures) {
    const hair = pixels(rows, OPERATOR_HAIR);
    assert.ok(hair.length > 250, `${arm} ${view} ${pose}: a full head of hair`);
    // Tufts stand out over the top of the head and past both sides of it.
    const top = Math.min(...hair.map(([, y]) => y)), left = Math.min(...hair.map(([x]) => x)), right = Math.max(...hair.map(([x]) => x));
    // The face and neck, over the shoulders of the figure with its arms down (raised hands are
    // skin too).
    const down = OPERATOR_PICTURES.down[view][pose], skin = pixels(down.slice(0, firstRow(down, COAT)), 'sSd');
    assert.ok(top <= 5, `${arm} ${view} ${pose}: tufts on top`);
    if (view !== 'side') {
      assert.ok(left < Math.min(...skin.map(([x]) => x)) - 4, `${arm} ${view} ${pose}: a tuft out on the left`);
      assert.ok(right > Math.max(...skin.map(([x]) => x)) + 4, `${arm} ${view} ${pose}: a tuft out on the right`);
    }
  }
  // Messy, not combed: one side sticks out further than the other.
  const front = pixels(standing, OPERATOR_HAIR), mirrored = new Set(front.map(([x, y]) => `${41 - x},${y}`));
  assert.ok(front.filter(([x, y]) => !mirrored.has(`${x},${y}`)).length > 20, 'the hair is not symmetric');
  // The walk does not touch the hair, so it never flickers.
  for (const view of VIEWS) {
    const hairOf = rows => rows.map(row => row.replace(new RegExp(`[^${OPERATOR_HAIR}]`, 'g'), '.')).join('\n');
    const frames = OPERATOR_PICTURES.down[view].map(hairOf);
    assert.ok(frames.every(f => f === frames[0]), `${view}: the hair holds still while walking`);
  }
});

test('the tailcoat is cut short in front and its tails hang behind to the knees', () => {
  assert.ok(WAIST > 0 && SHOES > WAIST);
  const knees = WAIST + (SHOES - WAIST) / 2;
  for (const { arm, view, pose, rows } of pictures) {
    const name = `${arm} ${view} ${pose}`;
    if (view === 'front') {
      // Below the waist only the hint of the tails shows, at the sides, outside the trousers.
      const middle = pixels(rows.slice(WAIST), COAT).filter(([x]) => x >= 15 && x <= 26);
      assert.deepEqual(middle, [], `${name}: no coat over the trousers in front`);
      assert.ok(pixels(rows.slice(WAIST), COAT).length >= 8, `${name}: the tails peek out at the sides`);
      assert.ok(pixels(rows.slice(WAIST - 3, WAIST), '12').length > 0, `${name}: the white waistcoat under the cut`);
    } else {
      assert.ok(lastRow(rows, COAT) >= knees, `${name}: the tails reach the back of the knees`);
    }
    if (view === 'side') {
      // The tails hang behind the legs (the figure faces right).
      const legs = pixels(rows.slice(WAIST + 2), TROUSERS);
      const tails = pixels(rows, COAT).filter(([, y]) => y > WAIST);
      const behind = Math.min(...legs.map(([x]) => x)), front = Math.max(...legs.map(([x]) => x));
      assert.ok(tails.length >= 15 && tails.every(([x]) => x < front - 4), `${name}: tails behind the legs`);
      assert.ok(Math.min(...tails.map(([x]) => x)) <= behind, `${name}: tails as far back as the back leg`);
    }
    if (view === 'back') {
      // Two gold buttons at the waist, then two tails split down the middle.
      assert.equal(pixels(rows.slice(WAIST - 3, WAIST), '6').length, 2, `${name}: the waist buttons`);
      for (let y = WAIST + 1; y < knees; y++) {
        const row = rows[y];
        assert.ok(COAT.includes(row[17]) && COAT.includes(row[24]), `${name}: both tails at row ${y}`);
        assert.ok(!COAT.includes(row[20]) && !COAT.includes(row[21]), `${name}: split at row ${y}`);
      }
    }
  }
  // The tails swing with the walk.
  for (const arm of ARMS) {
    const tails = OPERATOR_PICTURES[arm].side.map(rows => JSON.stringify(pixels(rows.slice(WAIST), COAT)));
    assert.notEqual(tails[1], tails[0], `${arm}: the tails swing back on the stride`);
  }
});

test('the bow tie, the gold and the baton still mark the Operator', () => {
  for (const { arm, view, pose, rows } of pictures) {
    const name = `${arm} ${view} ${pose}`;
    if (view === 'front') {
      assert.ok(pixels(rows, '@').length > 0, `${name}: bow tie`);
      assert.ok(pixels(rows, '1').length > 10, `${name}: white shirt front`);
    }
    if (view === 'front') assert.ok(pixels(rows, '6').length > 0, `${name}: gold button`);
    if (arm === 'up') assert.ok(pixels(rows, '8').length > 6 && pixels(rows, '6').length > 0, `${name}: the baton with its gold grip`);
  }
});
