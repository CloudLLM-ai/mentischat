// Who makes an agent's model, as a small mark in a corner of its avatar. Pure: no DOM, so
// tests/world_providers.mjs runs it under node; the World's card (hud.js) and the dashboard page
// (index.html, which loads this module) both draw from it.
//
// The marks are original pixel art in each maker's well-known colours. They suggest the maker; they
// are not, and must not become, copies of anyone's logo.

/** One mark: `rows` of `MARK_SIZE` letters, '.' clear and every other letter an ink of `inks`
 * (`0xRRGGBB`), on a rounded plate of colour `plate`. `label` says whose it is. */
export const MARK_SIZE = 7;

export const PROVIDER_MARKS = Object.freeze({
  // An eight-armed spark in a warm orange, on cream.
  anthropic: {
    label: 'Anthropic (Claude)', plate: 0xf3ede2, inks: { o: 0xd97757, d: 0xb35a3c },
    rows: ['o..o..o', '.o.o.o.', '..ooo..', 'ooodooo', '..ooo..', '.o.o.o.', 'o..o..o'],
  },
  // A white hexagonal ring with a knot of three spokes, on green.
  openai: {
    label: 'OpenAI (GPT)', plate: 0x10a37f, inks: { w: 0xffffff },
    rows: ['..www..', '.w...w.', 'w..w..w', 'w.www.w', 'w..w..w', '.w...w.', '..www..'],
  },
  // A four-pointed sparkle running from blue to violet, on white.
  google: {
    label: 'Google (Gemini)', plate: 0xffffff, inks: { b: 0x4285f4, m: 0x7a7ee8, v: 0xa06bd6 },
    rows: ['...b...', '...b...', '..bbb..', 'mmmmmmm', '..vvv..', '...v...', '...v...'],
  },
  // A bold white slash crossed by a short grey one, on black.
  xai: {
    label: 'xAI (Grok)', plate: 0x101010, inks: { w: 0xffffff, g: 0x8a8a8a },
    rows: ['g....ww', '.g..ww.', '..gww..', '..ww...', '.ww.g..', 'ww...g.', 'w.....g'],
  },
  // A gold lightning bolt, on deep violet.
  instinct: {
    label: 'Instinct', plate: 0x3b1d6e, inks: { y: 0xffc83d, l: 0xfff0b0 },
    rows: ['....yy.', '...yl..', '..yy...', '.yyyyy.', '...yy..', '..yy...', '.y.....'],
  },
});

/** The words that name each maker, in a provider, harness or model string. A word matches a
 * whole word of the string, or the start of one (`gpt` in `gpt-5.5`, `claude` in `claude_code`). */
const MAKER_WORDS = [
  ['anthropic', ['anthropic', 'claude']],
  ['openai', ['openai', 'chatgpt', 'gpt', 'codex']],
  ['google', ['google', 'gemini', 'antigravity', 'agy']],
  ['xai', ['xai', 'grok']],
];

/** The maker `text` names, or null: by its words, or the words run together (`x-ai`). */
function makerIn(text) {
  const lower = String(text ?? '').toLowerCase();
  const words = lower.split(/[^a-z0-9]+/).filter(Boolean);
  words.push(words.join(''));
  for (const [key, names] of MAKER_WORDS) {
    if (words.some(word => names.some(name => word.startsWith(name)))) return key;
  }
  return null;
}

/**
 * The key in `PROVIDER_MARKS` of the maker of `agent`'s model, or null when it is not known.
 * `agent` is a World agent record (`provider`, `harness`, `model`) or a dashboard overview agent
 * (`provider`, `harnessName`, `modelName`); both have `name`. Instinct is known by its name or by
 * a provider or harness containing `instinct`; the others by the provider, then the harness, then
 * the model, case ignored. The Operator has none.
 */
export function providerOf(agent) {
  if (!agent || agent.operator) return null;
  const provider = agent.provider, harness = agent.harness ?? agent.harnessName, model = agent.model ?? agent.modelName;
  if (String(agent.name ?? '').toLowerCase() === 'instinct'
    || [provider, harness].some(s => String(s ?? '').toLowerCase().includes('instinct'))) return 'instinct';
  for (const field of [provider, harness, model]) {
    const key = makerIn(field);
    if (key) return key;
  }
  return null;
}

/** The plate is the mark with a clear cell round it: `PLATE_CELLS` cells square. */
export const PLATE_CELLS = MARK_SIZE + 2;

/** Every cell of `key`'s plate, `[x, y, 0xRRGGBB]`, the plate first and then the mark over it,
 * on a grid of `PLATE_CELLS`; the plate's corner cells are left clear, so it reads as rounded.
 * Empty for an unknown key. */
export function markCells(key) {
  const mark = PROVIDER_MARKS[key];
  if (!mark) return [];
  const last = PLATE_CELLS - 1, cells = [];
  for (let y = 0; y < PLATE_CELLS; y++) {
    for (let x = 0; x < PLATE_CELLS; x++) {
      if ((x === 0 || x === last) && (y === 0 || y === last)) continue;
      const letter = mark.rows[y - 1]?.[x - 1];
      cells.push([x, y, letter && letter !== '.' ? mark.inks[letter] : mark.plate]);
    }
  }
  return cells;
}

const hex = n => '#' + (n >>> 0).toString(16).padStart(6, '0');

/**
 * `key`'s mark as an SVG fragment built only from numbers, for an avatar whose viewBox is
 * `0 0 6 6`: a group `size` units square in its bottom right corner (a group, not a nested
 * `<svg>`, which a page's CSS for its avatars would resize). Empty for an unknown key.
 */
export function markSvg(key, size = 3) {
  const cells = markCells(key);
  if (!cells.length) return '';
  const rects = cells.map(([x, y, rgb]) => `<rect x="${x}" y="${y}" width="1" height="1" fill="${hex(rgb)}"/>`);
  return `<g class="mark" transform="translate(${6 - size} ${6 - size}) scale(${size / PLATE_CELLS})">${rects.join('')}</g>`;
}

/**
 * Paint `key`'s mark with a 2D canvas context `g` in the bottom right corner of a `width`-pixel
 * square avatar, `share` of its side. Nothing for an unknown key.
 */
export function paintMark(g, key, width, share = 0.5) {
  const cells = markCells(key);
  if (!cells.length) return;
  const side = Math.round(width * share), cell = side / PLATE_CELLS, left = width - side;
  for (const [x, y, rgb] of cells) {
    const x0 = Math.round(left + x * cell), y0 = Math.round(left + y * cell);
    g.fillStyle = hex(rgb);
    g.fillRect(x0, y0, Math.round(left + (x + 1) * cell) - x0, Math.round(left + (y + 1) * cell) - y0);
  }
}
