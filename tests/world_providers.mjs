// Run with node --test tests/world_providers.mjs. The mark of the maker of an agent's model on its
// avatar (src/dashboard_static/world/providers.js), and the World card that paints it (hud.js).
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { MARK_SIZE, PLATE_CELLS, PROVIDER_MARKS, markCells, markSvg, paintMark, providerOf } from '../src/dashboard_static/world/providers.js';
import { paintAvatar } from '../src/dashboard_static/world/hud.js';
import { avatarFor, avatarTile } from '../src/dashboard_static/world/avatar.js';

test('the maker is known from the provider, the harness or the model, case ignored', () => {
  const cases = [
    [{ provider: 'anthropic' }, 'anthropic'], [{ provider: 'claude_code' }, 'anthropic'], [{ harness: 'Claude Code' }, 'anthropic'],
    [{ provider: 'openai' }, 'openai'], [{ provider: 'codex' }, 'openai'], [{ harness: 'codex-cli' }, 'openai'], [{ model: 'gpt-5.5' }, 'openai'],
    [{ provider: 'google' }, 'google'], [{ provider: 'gemini' }, 'google'], [{ harness: 'antigravity' }, 'google'], [{ provider: 'agy' }, 'google'],
    [{ model: 'Gemini-3-Pro' }, 'google'],
    [{ provider: 'xai' }, 'xai'], [{ provider: 'XAI' }, 'xai'], [{ provider: 'x-ai' }, 'xai'], [{ provider: 'grok' }, 'xai'], [{ model: 'grok-4' }, 'xai'],
    [{ name: 'Instinct' }, 'instinct'], [{ name: 'INSTINCT', provider: 'anthropic' }, 'instinct'], [{ provider: 'instinct-labs' }, 'instinct'],
    [{ harness: 'MyInstinctRunner' }, 'instinct'],
    // The dashboard's overview names the harness and model fields differently.
    [{ harnessName: 'claude_code', modelName: 'claude-sonnet' }, 'anthropic'], [{ modelName: 'gpt-5' }, 'openai'],
    // The provider wins over the harness and the model.
    [{ provider: 'openai', harness: 'claude_code' }, 'openai'], [{ provider: 'unknown', harness: 'gemini-cli', model: 'gpt-5' }, 'google'],
  ];
  for (const [agent, want] of cases) assert.equal(providerOf({ name: 'Agent', ...agent }), want, JSON.stringify(agent));
});

test('an unknown maker, the Operator and nothing at all have no mark', () => {
  for (const agent of [{ name: 'Vega' }, { name: 'Vega', provider: 'acme', harness: 'shell', model: 'llama-3' }, { name: 'Vega', provider: '' },
    { name: 'Vega', provider: null, harness: null, model: null }, { name: 'claude-Vega', operator: true, provider: 'anthropic' },
    // A word that only contains a maker's name is not it.
    { name: 'Vega', provider: 'megaclaude' }, { name: 'Vega', harness: 'strategy' }]) {
    assert.equal(providerOf(agent), null, JSON.stringify(agent));
  }
  assert.equal(providerOf(null), null);
  assert.equal(providerOf(undefined), null);
});

test('every mark is a small square of its own inks on a plate, and no two are alike', () => {
  const seen = new Set();
  for (const [key, mark] of Object.entries(PROVIDER_MARKS)) {
    assert.ok(mark.label, key);
    assert.equal(mark.rows.length, MARK_SIZE, key);
    assert.ok(MARK_SIZE >= 7 && MARK_SIZE <= 9);
    for (const row of mark.rows) {
      assert.equal(row.length, MARK_SIZE, `${key}: ${row}`);
      for (const letter of row) assert.ok(letter === '.' || letter in mark.inks, `${key}: ink ${letter}`);
    }
    for (const rgb of [mark.plate, ...Object.values(mark.inks)]) assert.ok(Number.isInteger(rgb) && rgb >= 0 && rgb <= 0xffffff, key);
    // The mark stands out from its plate.
    assert.ok(Object.values(mark.inks).every(rgb => rgb !== mark.plate), key);
    assert.ok(mark.rows.join('').replace(/\./g, '').length >= 9, `${key} has enough ink to read`);
    const picture = mark.rows.join('/') + JSON.stringify(mark.inks) + mark.plate;
    assert.ok(!seen.has(picture), key);
    seen.add(picture);
  }
  assert.deepEqual(Object.keys(PROVIDER_MARKS).sort(), ['anthropic', 'google', 'instinct', 'openai', 'xai']);
});

test('a plate is the mark with a clear cell round it, its corners cut', () => {
  for (const [key, mark] of Object.entries(PROVIDER_MARKS)) {
    const cells = markCells(key), at = new Map(cells.map(([x, y, rgb]) => [`${x},${y}`, rgb]));
    assert.equal(cells.length, PLATE_CELLS * PLATE_CELLS - 4, key);
    for (const corner of ['0,0', `${PLATE_CELLS - 1},0`, `0,${PLATE_CELLS - 1}`, `${PLATE_CELLS - 1},${PLATE_CELLS - 1}`]) assert.ok(!at.has(corner), key);
    for (let y = 0; y < MARK_SIZE; y++) {
      for (let x = 0; x < MARK_SIZE; x++) {
        const letter = mark.rows[y][x];
        assert.equal(at.get(`${x + 1},${y + 1}`), letter === '.' ? mark.plate : mark.inks[letter], `${key} at ${x},${y}`);
      }
    }
  }
  assert.deepEqual(markCells('acme'), []);
  assert.deepEqual(markCells(null), []);
});

test('the SVG mark is numbers only, in the avatar\'s bottom right corner', () => {
  const svg = markSvg('anthropic');
  assert.match(svg, /^<g class="mark" transform="translate\(3 3\) scale\(0\.3333333333333333\)">/);
  assert.ok(svg.endsWith('</g>'));
  // Nothing but rectangles of whole cells and hex colours.
  const rects = [...svg.matchAll(/<rect x="(\d+)" y="(\d+)" width="1" height="1" fill="#[0-9a-f]{6}"\/>/g)];
  assert.equal(rects.length, PLATE_CELLS * PLATE_CELLS - 4);
  assert.equal(svg.replace(/<rect [^>]*\/>/g, '').replace(/^<g [^>]*>|<\/g>$/g, ''), '');
  assert.equal(markSvg('acme'), '');
  assert.match(markSvg('xai', 2), /translate\(4 4\)/);
});

// A 2D context that records each pixel it is painted, `size` square.
function recorder(size) {
  const pixels = Array(size * size).fill(null);
  let fill = null;
  return {
    pixels,
    set fillStyle(v) { fill = parseInt(String(v).slice(1), 16); },
    fillRect(x, y, w, h) {
      for (let j = y; j < Math.min(size, y + h); j++) for (let i = x; i < Math.min(size, x + w); i++) pixels[j * size + i] = fill;
    },
  };
}

test('the mark is painted whole in the bottom right quarter, a cell a block of pixels', () => {
  for (const key of Object.keys(PROVIDER_MARKS)) {
    const size = 36, g = recorder(size);
    paintMark(g, key, size);
    const painted = g.pixels.map((rgb, i) => [i % size, Math.floor(i / size), rgb]).filter(([, , rgb]) => rgb !== null);
    assert.ok(painted.every(([x, y]) => x >= size / 2 && y >= size / 2), key);
    // 18 pixels for 9 cells: each cell is a 2 x 2 block of its colour.
    for (const [x, y, rgb] of markCells(key)) {
      for (const [dx, dy] of [[0, 0], [1, 0], [0, 1], [1, 1]]) assert.equal(g.pixels[(18 + y * 2 + dy) * size + 18 + x * 2 + dx], rgb, `${key} ${x},${y}`);
    }
  }
  const g = recorder(12);
  paintMark(g, 'acme', 12);
  assert.ok(g.pixels.every(p => p === null));
});

test('the World card shows the maker\'s mark over the avatar, and none for the Operator', () => {
  globalThis.window ??= { devicePixelRatio: 1 };
  const paint = (name, operator, mark) => {
    const g = recorder(54);
    paintAvatar({ style: {}, getContext: () => g }, name, operator, 54, mark);
    return g.pixels;
  };
  const plain = paint('claude-Vega', false, null), marked = paint('claude-Vega', false, 'anthropic');
  const plate = PROVIDER_MARKS.anthropic.plate;
  // The top left quarter is the avatar either way; the corner carries the plate.
  for (let y = 0; y < 27; y++) for (let x = 0; x < 27; x++) assert.equal(marked[y * 54 + x], plain[y * 54 + x]);
  // Cell (0, 1) of the plate, three pixels a cell, is plate; cell (1, 1) is the mark's first ink.
  assert.equal(marked[(27 + 4) * 54 + 27 + 1], plate);
  assert.equal(marked[(27 + 4) * 54 + 27 + 4], PROVIDER_MARKS.anthropic.inks.o);
  assert.notEqual(plain[(27 + 4) * 54 + 27 + 1], plate);
  assert.equal(plain[0], avatarTile(avatarFor('claude-Vega', false)));
  // The Operator keeps its gold crown, whatever it is given.
  assert.deepEqual(paint('Operator', true, 'anthropic'), paint('Operator', true, null));
});
