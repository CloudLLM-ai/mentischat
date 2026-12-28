// Run with node --test tests/world_operator.mjs. The Conductor of the dashboard's World view (the
// operator's figure, src/dashboard_static/world/operator.js) is a concert conductor in white tie: a
// white bow tie and waistcoat, a dark grey tailcoat cut short at the front with two long tails
// behind, grey trousers, and a full white mane.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  CONDUCTOR, OPERATOR_BOW_TIE, OPERATOR_COAT, OPERATOR_HAIR, OPERATOR_INKS, OPERATOR_LAPEL, OPERATOR_PICTURES,
  OPERATOR_TROUSERS, OPERATOR_WAISTCOAT, worldName,
} from '../src/dashboard_static/world/operator.js';

const ARMS = ['down', 'up'], VIEWS = ['front', 'side', 'back'];
const COAT = OPERATOR_COAT, TROUSERS = OPERATOR_TROUSERS, SHOE = 'B';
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
      assert.ok(pixels(rows.slice(WAIST - 3, WAIST), OPERATOR_WAISTCOAT).length > 0, `${name}: the white waistcoat under the cut`);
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

test('the mane is big: wide past the shoulders, down to the collar, and white', () => {
  for (const { arm, view, pose, rows } of pictures) {
    const name = `${arm} ${view} ${pose}`, hair = pixels(rows, OPERATOR_HAIR);
    assert.ok(hair.length > 500, `${name}: a full mane (${hair.length})`);
    const light = hair.filter(([x, y]) => 'hH'.includes(rows[y][x])).length;
    assert.ok(light > hair.length * 0.6, `${name}: mostly white`);
    // The shoulders of the coat (arms down), and how far the hair reaches past them and down.
    const shoulders = pixels(OPERATOR_PICTURES.down[view][pose], COAT).filter(([, y]) => y <= WAIST - 6);
    const width = Math.max(...hair.map(([x]) => x)) - Math.min(...hair.map(([x]) => x)) + 1;
    if (view !== 'side') {
      const shoulderWidth = Math.max(...shoulders.map(([x]) => x)) - Math.min(...shoulders.map(([x]) => x)) + 1;
      assert.ok(width >= 34 && width > shoulderWidth + 10, `${name}: the mane flares wider than the shoulders (${width})`);
    } else {
      assert.ok(width >= 26, `${name}: the mane sweeps far back (${width})`);
    }
    // Swept back and down: seen from the side or the back, hair lies below the top of the coat.
    const collar = firstRow(OPERATOR_PICTURES.down[view][0], COAT);
    if (view !== 'front') assert.ok(hair.some(([, y]) => y >= collar + 1), `${name}: hair over the collar`);
  }
  // In the back view the hair lies over the collar in the middle, in front of the coat.
  for (const rows of OPERATOR_PICTURES.down.back) {
    const collar = firstRow(rows, COAT);
    assert.ok(pixels(rows.slice(collar, collar + 3), OPERATOR_HAIR).some(([x]) => x >= 18 && x <= 23), 'over the collar at the back');
  }
});

test('he wears white tie: white bow tie, white waistcoat with buttons, grey tails and trousers', () => {
  const grey = c => { const r = c >> 16, g = (c >> 8) & 255, b = c & 255; return Math.max(r, g, b) - Math.min(r, g, b) <= 24; };
  for (const letter of OPERATOR_BOW_TIE[0] + OPERATOR_WAISTCOAT.slice(0, 1)) assert.ok(luma(colour.get(letter)) > 0.9, `${letter} is white`);
  for (const letter of COAT + TROUSERS) assert.ok(grey(colour.get(letter)), `${letter} is grey, not navy or black`);
  assert.ok(luma(colour.get('T')) < 0.4, 'the tailcoat is a dark grey');
  assert.ok(luma(colour.get('p')) > luma(colour.get('T')), 'the trousers are lighter than the coat');
  assert.ok(luma(colour.get(OPERATOR_LAPEL)) < luma(colour.get('u')), 'satin lapels darker than the coat');
  for (const { arm, view, pose, rows } of pictures) {
    const name = `${arm} ${view} ${pose}`;
    if (view !== 'front') continue;
    // The bow: two white wings either side of a knot, outlined, right under the chin.
    const knot = pixels(rows, '@'), wings = pixels(rows, OPERATOR_BOW_TIE[0]);
    assert.equal(knot.length, 2, `${name}: the knot`);
    const [ky] = [knot[0][1]], chin = lastRow(rows.slice(0, ky), 'sSd');
    assert.ok(ky - chin <= 3, `${name}: under the chin`);
    assert.ok(wings.filter(([x]) => x < 20).length >= 4 && wings.filter(([x]) => x > 21).length >= 4, `${name}: both wings`);
    assert.equal(rows[ky - 1][20] + rows[ky + 1][20], 'OO', `${name}: the knot pinches the bow`);
    // The waistcoat buttons: a short column down the middle, one row apart.
    const buttons = pixels(rows, 'b');
    assert.ok(buttons.length >= 3 && buttons.every(([x]) => x === buttons[0][0]), `${name}: a column of buttons`);
    assert.ok(buttons.every(([, y], i) => i === 0 || y - buttons[i - 1][1] === 2), `${name}: evenly spaced`);
    assert.ok(pixels(rows, OPERATOR_WAISTCOAT.slice(0, 2)).length >= 15, `${name}: the white waistcoat`);
    assert.ok(pixels(rows, OPERATOR_LAPEL).length >= 12, `${name}: the lapels`);
  }
});

test('the baton and the gold still mark the Conductor', () => {
  for (const { arm, view, pose, rows } of pictures) {
    const name = `${arm} ${view} ${pose}`;
    if (view === 'front') assert.ok(pixels(rows, '1').length > 6, `${name}: white shirt front and cuffs`);
    if (arm === 'up') assert.ok(pixels(rows, '8').length > 6 && pixels(rows, '6').length > 0, `${name}: the baton with its gold grip`);
  }
});

test('the World calls the operator the Conductor, and nobody else', () => {
  assert.equal(CONDUCTOR, 'Conductor');
  assert.equal(worldName('Operator', 'Operator'), 'Conductor');
  assert.equal(worldName('operator', 'Operator'), 'Conductor', 'any case');
  assert.equal(worldName('Maestro', 'maestro'), 'Conductor', 'whatever the operator is named');
  assert.equal(worldName('Alpha', 'Operator'), 'Alpha');
  assert.equal(worldName('Operator', null), 'Operator', 'no operator known');
  assert.equal(worldName('Operators', 'Operator'), 'Operators');
});
