// Deterministic avatars for the World view: the same algorithm as src/avatar.rs and the
// dashboard page (index.html), never a different one. FNV-1a 32 over the UTF-8 bytes of the
// name with only ASCII A-Z folded to lowercase; the colour is bits 0-3, the 15 pattern bits
// are bits 4-18 (row r, column c of the three left columns in bit r*3+c, mirrored to five
// columns), the terminal glyph is bits 19-22. The operator is not hashed: gold, with a crown.
// tests/world_avatar.mjs checks this file against tests/fixtures/avatar_vectors.json and
// against the page's own copy.

export const AVATAR_PALETTE = [0xe77b6a, 0xf6c38e, 0xe7d86a, 0xdbf68e, 0x98e76a, 0x8ef68f, 0x6ae79a, 0x8ef6dd,
  0x6ad6e7, 0x8ec1f6, 0x6a78e7, 0xa98ef6, 0xb96ae7, 0xf68ef5, 0xe76ab7, 0xf68ea7];
export const AVATAR_OPERATOR = Object.freeze({ hash: 0, colour: 0, pattern: 0x71FD, glyph: 0, rgb: 0xffd24a, operator: true });

export function utf8Bytes(str) {
  const out = [];
  for (const ch of String(str)) {
    let c = ch.codePointAt(0);
    if (c >= 0xD800 && c <= 0xDFFF) c = 0xFFFD;
    if (c < 0x80) out.push(c);
    else if (c < 0x800) out.push(0xC0 | c >> 6, 0x80 | c & 63);
    else if (c < 0x10000) out.push(0xE0 | c >> 12, 0x80 | c >> 6 & 63, 0x80 | c & 63);
    else out.push(0xF0 | c >> 18, 0x80 | c >> 12 & 63, 0x80 | c >> 6 & 63, 0x80 | c & 63);
  }
  return out;
}

export function avatarFor(name, isOperator) {
  if (isOperator) return AVATAR_OPERATOR;
  let h = 0x811c9dc5;
  for (let b of utf8Bytes(name)) {
    if (b >= 65 && b <= 90) b += 32;
    h = Math.imul(h ^ b, 0x01000193) >>> 0;
  }
  const colour = h & 15;
  return { hash: h, colour, pattern: (h >>> 4) & 0x7fff, glyph: (h >>> 19) & 15, rgb: AVATAR_PALETTE[colour], operator: false };
}

/** Whether cell (row r, column c) of the 5x5 face is set: the three left columns, mirrored. */
export function avatarCell(avatar, r, c) {
  return (avatar.pattern >> (r * 3 + (c > 2 ? 4 - c : c)) & 1) === 1;
}

/** The tile colour behind the face: the avatar colour at 38%, as on the page. */
export function avatarTile(avatar) {
  const k = v => (v * 38 / 100) | 0;
  return k(avatar.rgb >> 16 & 255) << 16 | k(avatar.rgb >> 8 & 255) << 8 | k(avatar.rgb & 255);
}
