// The agents as pixel robots, as data. Pure: no DOM, no WebGL, so tests/world_robots.mjs can
// run it under node.
//
// Each picture is drawn as rows of ink letters, made twice as fine by `finer`, and packed into
// one atlas that every agent shares. A texel holds which ink it is, never a colour: the shader
// colours the inks for each agent, so the atlas is built once.
//
// There are three shapes, round, screen and one-eyed; the name picks one, and how it is topped.
//
// Inks: h H j shell, t T u body in the agent's colour, p P q joints (each light, mid, dark),
// V visor, v its shine, E eye, W glint, A lamp, B foot, M chest emblem, O outline, S shadow on
// the ground. The face screen is painted as the agent's avatar card: see `faceColour`.
//
// A Leader is the same robot in a top hat, raising a megaphone while it speaks, a Chief of Staff wears a comms
// headset and holds a clipboard, and a room admin wears a police badge on its chest (leaders.js);
// a Leader or Chief of Staff that is also an admin wears the badge as well. The atlas has every
// robot four times, plain, Leader at rest, Leader with the megaphone up, and Chief of Staff,
// in a block of columns; beside it a second block has the same robots with the badge.
//
// The Operator is not a robot: its pictures are in operator.js, in cells of their own at the foot
// of the same atlas.

import { TILE } from './geo.js';
import { avatarTile } from './avatar.js';
import { OPERATOR_INKS, OPERATOR_MIDDLE, OPERATOR_PICTURES } from './operator.js';
import { BADGE_PROPS, CHIEF_ARM, CHIEF_PROPS, HAT, HAT_LEFT, HEAD_LINE, MEGAPHONE, PROP_INKS, RAISED_ARM } from './leaders.js';

export const INKS = 'hHjtTupPqVvEWABMOS';
/** The inks of fixed colour, numbered on from the robots': the Operator's, then the props'. */
export const FIXED_INKS = [...OPERATOR_INKS, ...PROP_INKS];

const ROUND_HEAD = {
  front: ['..hhHHHHj..', '.hHHHHHHHj.', '.HVVVVVVVj.', 'THVEEVEEVju', 'THVEEVEEVju', '.HHVVVVVHj.', '..jHHHHjj..'],
  side: ['..hhHHHHj..', '.hHHHHHHHj.', '.HHHHHVVVV.', '.HHTuHVEEV.', '.HHTuHVEEV.', '.HHHHHHVVj.', '..jHHHHjj..'],
  back: ['..hhHHHHj..', '.hHHHHHHHj.', '.HHHHHHHHj.', 'THHjjjjjHju', 'THHjHHHjHju', '.HHjjjjjHj.', '..jHHHHjj..'],
};
/** What stands on the head: the name picks one of four. */
const TOPS = [['.....A.....', '.....q.....'], ['..A.....A..', '..q.....q..'], ['...........', '...AAAAA...'], ['.......A...', '......qq...']];
/** Under a lead's hat the head is bare; an admin with only the badge keeps its own top. */
const BARE = ['...........', '...........'];
const ROUND_BODY = {
  front: ['....pPq....', '.ttTTTTTuu.', 'pPtTTMMTuPq', 'pPtTTMMTuPq', 'PqtTTTTTuqq', 'hj.uTTTu.hj'],
  side: ['....pPq....', '...tTTTu...', '..tTpPTTu..', '..tTpPTTu..', '..tTPqTTu..', '...uhjuu...'],
  back: ['....pPq....', '.ttTTTTTuu.', 'pPtTqqqTuPq', 'pPtTqMqTuPq', 'PqtTqqqTuqq', 'hj.uTTTu.hj'],
};
const SCREEN_HEAD = {
  front: ['.hHHHHHHHj.', 'hHVVVVVVVHj', 'hHVVVVVVVHj', 'hHVEEVEEVHj', 'hHVEEVEEVHj', 'hHVVVVVVVHj', '.jjjjjjjjj.'],
  side: ['..hHHHHHj..', '..hHHHHHVV.', '..hHqqHHVV.', '..hHqqHHVE.', '..hHHHHHVE.', '..hHHHHHVV.', '..jjjjjjj..'],
  back: ['.hHHHHHHHj.', 'hHHHHHHHHHj', 'hHqqqqqqqHj', 'hHHHHHHHHHj', 'hHqqqqqqqHj', 'hHHHHHHHHHj', '.jjjjjjjjj.'],
};
const SCREEN_BODY = {
  front: ['....pPq....', '..tTTTTTu..', 'pPtTMMMTuPq', 'pPtTTTTTuPq', 'PqtTTTTTuqq', 'hj.uuuuu.hj'],
  side: ROUND_BODY.side,
  back: ['....pPq....', '..tTTTTTu..', 'pPtqqqqquPq', 'pPtTTTTTuPq', 'Pqtqqqqquqq', 'hj.uuuuu.hj'],
};
const LENS_HEAD = {
  front: ['..hhHHHHj..', '.hHVVVVVHj.', 'hHVVEEEVVHj', 'hHVVEEEVVHj', 'hHVVEEEVVHj', '.HHVVVVVHj.', '..jHHHHjj..'],
  side: ['..hhHHHHj..', '.hHHHHVVVj.', '.HHHHVVEEV.', '.HHHHVVEEV.', '.HHHHVVEEV.', '.HHHHHVVVj.', '..jHHHHjj..'],
  back: ROUND_HEAD.back,
};
const SHAPES = [{ head: ROUND_HEAD, body: ROUND_BODY }, { head: SCREEN_HEAD, body: SCREEN_BODY }, { head: LENS_HEAD, body: ROUND_BODY }];

const FRONT_LEGS = [
  ['..uuuuuuu..', '...pq.pq...', '...pq.pq...', '..hHj.hHj..', '..BBB.BBB..'],
  ['..uuuuuuu..', '...pq.pq...', '..hHj.pq...', '..BBB.hHj..', '......BBB..'],
  ['..uuuuuuu..', '...pq.pq...', '...pq.hHj..', '..hHj.BBB..', '..BBB......'],
];
const LEGS = {
  front: FRONT_LEGS,
  side: [
    ['...uuuuu...', '....pPq....', '....pPq....', '....hHj....', '...BBBBB...'],
    ['...uuuuu...', '...pq.pq...', '..pq...pq..', '..hj...hj..', '..BBB..BBB.'],
    ['...uuuuu...', '....pPq....', '....pPq....', '...hjhHj...', '...BBBBB...'],
  ],
  back: FRONT_LEGS,
};

export const VIEWS = ['front', 'side', 'back'];
/** Standing, the two steps of a walk, seated idle, and the two alternating seated typing poses. */
export const POSES = 6;
/** The robots of each view and pose: every shape with every top. */
export const KINDS = SHAPES.length * TOPS.length;
/** Each robot plain, as a Leader at rest, then with the megaphone up, then as a Chief of Staff: the
 * atlas's rows of robots, `KINDS` each. */
export const PROP_ROWS = [null, 'down', 'up', 'chief'];

/** Arm overlays for the two alternating seated typing poses (poses 4 and 5), in coarse body rows:
 * hands move quickly up and down over the table keyboard in front of the robot while keeping the
 * chest intact for any admin badge. */
const TYPING_ARMS = [
  {
    front: [[2, 0, 'hj'], [2, 9, '..'], [3, 0, 'Pq'], [3, 9, 'Pq'], [4, 0, '..'], [4, 9, 'Pq'], [5, 0, '..'], [5, 9, 'hj']],
    side: [[2, 4, 'pPTThj'], [3, 4, 'PqTTPq'], [4, 4, 'TTTTuhj'], [5, 3, 'uTTTu...']],
    back: [[2, 0, '..'], [2, 9, 'hj'], [3, 0, 'pP'], [3, 9, 'Pq'], [4, 0, 'pP'], [4, 9, '..'], [5, 0, 'hj'], [5, 9, '..']],
  },
  {
    front: [[2, 0, '..'], [2, 9, 'hj'], [3, 0, 'pP'], [3, 9, 'Pq'], [4, 0, 'pP'], [4, 9, '..'], [5, 0, 'hj'], [5, 9, '..']],
    side: [[2, 4, 'TpPTu'], [3, 4, 'TPqThj'], [4, 4, 'TTTuPq'], [5, 3, 'uTTTu.hj']],
    back: [[2, 0, 'hj'], [2, 9, '..'], [3, 0, 'Pq'], [3, 9, 'Pq'], [4, 0, '..'], [4, 9, 'Pq'], [5, 0, '..'], [5, 9, 'hj']],
  },
];

/** The rows of one picture before it is made finer; `prop` is null, `down` or `up` for a Leader
 * (whose head is bare under its hat, `up` with its arm raised for the megaphone), or `chief` for a
 * Chief of Staff (who keeps its own head top and holds a clipboard at its side). */
export function rowsFor(view, pose, kind, prop = null) {
  const shape = SHAPES[Math.floor(kind / TOPS.length)];
  const isLead = prop === 'down' || prop === 'up';
  const top = isLead ? BARE : TOPS[kind % TOPS.length];
  const body = shape.body[view].slice();
  const typing = pose >= 4 ? TYPING_ARMS[pose - 4]?.[view] : null;
  if (typing) {
    for (const [row, column, ink] of typing) body[row] = body[row].slice(0, column) + ink + body[row].slice(column + ink.length);
  }
  const arm = prop === 'up' ? RAISED_ARM[view] : prop === 'chief' ? CHIEF_ARM[view] : null;
  if (arm) {
    for (const [row, column, ink] of arm) body[row] = body[row].slice(0, column) + ink + body[row].slice(column + ink.length);
  }
  return [...top, ...shape.head[view], ...body, ...(pose >= 3 ? [] : LEGS[view][pose])];
}

/** The ink number of `letter` in a prop: a robot's own ink, or one of the props' fixed ones. */
function propInk(letter) {
  const own = INKS.indexOf(letter);
  return own >= 0 ? own + 1 : INKS.length + 1 + OPERATOR_INKS.length + PROP_INKS.findIndex(([l]) => l === letter);
}

/** The same picture with twice the pixels each way: corners rounded, shine and glints added,
 * outlined. It grows by one more pixel on every side for the outline. */
export function finer(rows) {
  const at = (g, x, y) => (g[y] || '')[x] || '.';
  const w = rows[0].length;
  const two = Array.from({ length: rows.length * 2 }, () => Array(w * 2));
  rows.forEach((row, y) => {
    for (let x = 0; x < w; x++) {
      const p = row[x], a = at(rows, x, y - 1), b = at(rows, x + 1, y), c = at(rows, x - 1, y), d = at(rows, x, y + 1);
      const X = x * 2, Y = y * 2;
      two[Y][X] = c === a && c !== d && a !== b ? a : p;
      two[Y][X + 1] = a === b && a !== c && b !== d ? b : p;
      two[Y + 1][X] = d === c && d !== b && c !== a ? c : p;
      two[Y + 1][X + 1] = b === d && b !== a && d !== c ? d : p;
    }
  });
  return Array.from({ length: two.length + 2 }, (_, y) => Array.from({ length: w * 2 + 2 }, (_, x) => {
    const q = at(two, x - 1, y - 1), n = at(two, x - 1, y - 2), l = at(two, x - 2, y - 1);
    if (q === '.') return [n, l, at(two, x, y - 1), at(two, x - 1, y)].some(k => k !== '.') ? 'O' : '.';
    if (q === 'E' && at(two, x - 1, y - 3) !== 'E' && n === 'E' && l !== 'E') return 'W';
    if (q === 'V' && n !== 'V' && n !== 'E') return 'v';
    return q;
  }).join(''));
}

/** The standing picture's size in pixels, and the empty border round every cell for the halos. */
export const ART = { w: 24, h: 42 };
export const PAD = 7;
export const CELL = { w: ART.w + PAD * 2, h: ART.h + PAD * 2 };
/** One art pixel of a figure, robot or Operator, in world units. */
export const PIXEL = 0.6 / TILE;
/** On the island, the fewest screen pixels an art pixel eases to from afar, so that a figure can
 * still be seen. */
export const FAR_PIXEL = 0.65;
/** Screen pixels to one art pixel of a figure where one world unit is `perUnit` of them: its true
 * size, easing with no step to no fewer than `least` from afar. `least` is 0 in a hall. */
export const figureTexel = (perUnit, least) => ((PIXEL * perUnit) ** 4 + least ** 4) ** 0.25;
/** How far each light's halo reaches past it, in pixels. The face has none: a glow would blur
 * its pattern. */
const HALOS = { A: 7 };

/** The screen that carries the avatar, in art pixels: 12 rows from `FACE_TOP`, in front all 5
 * columns of the pattern two pixels each inside a one-pixel frame, as the card's 6 x 6 tile with
 * the pattern half a cell in; from the side the near 3. */
export const FACE_TOP = 6;
export const FACE = { front: { left: 6, width: 12 }, side: { left: 13, width: 8 } };
/** The A channel of a screen pixel that no pattern bit lights (its frame); 1 to 15 are
 * 1 + a pattern bit, and 0 is off the screen. */
export const FACE_FRAME = 16;

/** What the screen shows at `(x, y)` of its `width`: `FACE_FRAME` on its frame, else 1 + the
 * pattern bit (row * 3 + column of the three left ones, mirrored) that lights it. */
function faceBit(view, x, y) {
  const i = (x - 1) >> 1, j = (y - 1) >> 1;
  if (x < 1 || y < 1 || j > 4 || i > (view === 'front' ? 4 : 2)) return FACE_FRAME;
  return 1 + j * 3 + (i > 2 ? 4 - i : i);
}

/**
 * The colour, `0xRRGGBB`, a robot's face pixel shows for `avatar` (from avatar.js): `mark` is the
 * pixel's A channel in the atlas. As on the agent's card (hud.js `paintAvatar`, the page's
 * `avatarSvg`): a pixel its pattern lights in the avatar colour, the rest of the screen in the
 * avatar's tile colour. Null off the screen. The sprite shader (shaders.js) does the same.
 */
export function faceColour(mark, avatar) {
  if (!mark) return null;
  return mark < FACE_FRAME && (avatar.pattern >> (mark - 1) & 1) === 1 ? avatar.rgb : avatarTile(avatar);
}

/** The shadow of a standing figure in a cell of `size`, round the middle of its bottom line. */
function shadow(ink, size) {
  for (let y = -2; y <= 2; y++) {
    const half = y === -2 || y === 2 ? 7 : 10;
    for (let x = -half; x < half; x++) ink(size.w / 2 + x, size.h - PAD - 1 + y, 'S');
  }
}

/**
 * One cell, `CELL.w` × `CELL.h` texels of RGBA: R the ink (1 + its place in `INKS`, 0 empty),
 * G the strength of the halo there, B the halo's ink, A on the face screen 1 + the pattern bit
 * that lights the pixel, or `FACE_FRAME` (see `faceColour`). A picture stands on the cell's
 * bottom border, so a seated one is as far down as a standing one.
 */
/** The blue of a hat's or megaphone's pixel: the sprite shader shows these over a chair's back.
 * The badge is worn on the body and is not marked: where a table's edge hides the chest it hides
 * the badge too. */
export const PROP_MARK = 255;

/** One cell; `prop` as `rowsFor` takes it, and `badge` true for a room admin's police badge. */
export function cellFor(view, pose, kind, prop = null, badge = false) {
  const art = finer(rowsFor(view, pose, kind, prop)), top = CELL.h - PAD - art.length;
  const data = new Uint8Array(CELL.w * CELL.h * 4);
  const inside = (x, y) => x >= 0 && y >= 0 && x < CELL.w && y < CELL.h;
  const ink = (x, y, letter) => { data[(y * CELL.w + x) * 4] = INKS.indexOf(letter) + 1; };

  // A shadow on the ground under a standing robot, behind its feet.
  if (pose < 3) shadow(ink, CELL);
  art.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) if (row[x] !== '.') ink(PAD + x, top + y, row[x]);
  });

  const screen = FACE[view];
  const onFace = new Set();
  if (screen) {
    for (let y = 0; y < 12; y++) {
      for (let x = 0; x < screen.width; x++) {
        const ax = screen.left + x, ay = FACE_TOP + y;
        const corner = (x === 0 || x === screen.width - 1) && (y === 0 || y === 11);
        if (corner || '.O'.includes(art[ay][ax])) continue;
        const at = ((top + ay) * CELL.w + PAD + ax) * 4;
        data[at] = INKS.indexOf('V') + 1;
        data[at + 3] = faceBit(view, x, y);
        onFace.add((top + ay) * CELL.w + PAD + ax);
      }
    }
  }

  const seen = new Set();
  art.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) {
      const light = row[x];
      if (!(light in HALOS) || seen.has(`${x},${y}`)) continue;
      // The box round this light's pixels.
      const todo = [[x, y]], box = [x, x, y, y];
      while (todo.length) {
        const [i, j] = todo.pop(), key = `${i},${j}`;
        if (seen.has(key) || art[j]?.[i] !== light) continue;
        seen.add(key);
        box[0] = Math.min(box[0], i); box[1] = Math.max(box[1], i); box[2] = Math.min(box[2], j); box[3] = Math.max(box[3], j);
        todo.push([i + 1, j], [i - 1, j], [i, j + 1], [i, j - 1]);
      }
      const R = HALOS[light];
      const x0 = box[0] - R, x1 = box[1] + 1 + R, y0 = box[2] - R, y1 = box[3] + 1 + R;
      for (let j = y0; j < y1; j++) {
        for (let i = x0; i < x1; i++) {
          if (!inside(PAD + i, top + j) || onFace.has((top + j) * CELL.w + PAD + i)) continue;
          const dx = ((i + 0.5 - x0) / (x1 - x0)) * 2 - 1, dy = ((j + 0.5 - y0) / (y1 - y0)) * 2 - 1;
          const level = Math.round((Math.floor(Math.max(0, 1 - Math.hypot(dx, dy)) * 5 + 0.5) / 5) * 255);
          const at = ((top + j) * CELL.w + PAD + i) * 4;
          if (level > data[at + 1]) { data[at + 1] = level; data[at + 2] = INKS.indexOf(light) + 1; }
        }
      }
    }
  });

  // An admin's badge on its chest, over the body's emblem; unmarked, as the body is.
  const draw = (rows, left, high, mark) => rows.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) {
      if (row[x] === '.' || !inside(PAD + left + x, top + high + y)) continue;
      data.set([propInk(row[x]), 0, mark, 0], ((top + high + y) * CELL.w + PAD + left + x) * 4);
    }
  });
  if (badge) for (const [rows, left, high] of BADGE_PROPS[view]) draw(rows, left, high, 0);

  // A Leader's hat and raised megaphone, or a Chief of Staff's headset and clipboard, over all the rest.
  if (prop === 'down' || prop === 'up') {
    // A prop's pixel says so in its blue, where the glow (none) keeps its ink.
    for (const [rows, left, high] of [[HAT, HAT_LEFT, HEAD_LINE + 1 - HAT.length], ...(prop === 'up' ? MEGAPHONE[view] : [])]) draw(rows, left, high, PROP_MARK);
  } else if (prop === 'chief') {
    for (const [rows, left, high] of CHIEF_PROPS[view]) draw(rows, left, high, PROP_MARK);
  }
  return data;
}

/** The Operator's cell: as wide as the raised baton needs, a free column to the right of it and
 * a free row over the head. Its inks follow the robots' in the atlas's ink numbers. */
export const OPERATOR_ART = { w: OPERATOR_PICTURES.up.front[0][0].length, h: OPERATOR_PICTURES.up.front[0].length };
export const OPERATOR_CELL = { w: 46, h: OPERATOR_ART.h + PAD + 1 };
export const ARMS = ['down', 'up'];
export const OPERATOR_POSES = OPERATOR_PICTURES.down.front.length;

/** One Operator cell, as `cellFor` gives a robot's: only R, the ink, is set. */
export function operatorCell(arm, view, pose) {
  const { w, h } = OPERATOR_CELL, data = new Uint8Array(w * h * 4);
  const art = OPERATOR_PICTURES[arm][view][pose];
  const left = w / 2 - OPERATOR_MIDDLE, top = h - PAD - art.length;
  const set = (x, y, n) => { data[(y * w + x) * 4] = n; };
  shadow((x, y, letter) => set(x, y, INKS.indexOf(letter) + 1), OPERATOR_CELL);
  const codes = new Map(OPERATOR_INKS.map(([letter], i) => [letter, INKS.length + 1 + i]));
  art.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) if (row[x] !== '.') set(left + x, top + y, codes.get(row[x]));
  });
  return data;
}

/** Where the second block of the atlas starts, in texels from its left: the robots with the
 * badge, beside those without. The atlas grows across, not down, so it stays as tall as before. */
export const BADGE_LEFT = VIEWS.length * Math.max(POSES * CELL.w, OPERATOR_POSES * OPERATOR_CELL.w);

/** Where the Operator's cell starts in the atlas, in texels: a row for each arm under the
 * robots, its views by their poses across. It wears no badge, so it is in the first block only. */
export function operatorAt(arm, view, pose) {
  return { x: (view * OPERATOR_POSES + pose) * OPERATOR_CELL.w, y: PROP_ROWS.length * KINDS * CELL.h + arm * OPERATOR_CELL.h };
}

/** Every cell in one picture: across, the views by their poses, without the badge and then
 * (from `BADGE_LEFT`) with it; down, the robot kinds plain, as leads at rest and with the megaphone
 * up, then the Operator's two arms. */
export function robotAtlas() {
  const width = BADGE_LEFT * 2;
  const height = PROP_ROWS.length * KINDS * CELL.h + ARMS.length * OPERATOR_CELL.h;
  const data = new Uint8Array(width * height * 4);
  const put = (cell, size, left, top) => {
    for (let y = 0; y < size.h; y++) data.set(cell.subarray(y * size.w * 4, (y + 1) * size.w * 4), ((top + y) * width + left) * 4);
  };
  VIEWS.forEach((view, v) => {
    for (let pose = 0; pose < POSES; pose++) {
      PROP_ROWS.forEach((prop, r) => {
        for (let kind = 0; kind < KINDS; kind++) {
          for (const badge of [false, true]) put(cellFor(view, pose, kind, prop, badge), CELL, (badge ? BADGE_LEFT : 0) + (v * POSES + pose) * CELL.w, (r * KINDS + kind) * CELL.h);
        }
      });
    }
    ARMS.forEach((arm, a) => {
      for (let pose = 0; pose < OPERATOR_POSES; pose++) {
        const at = operatorAt(a, v, pose);
        put(operatorCell(arm, view, pose), OPERATOR_CELL, at.x, at.y);
      }
    });
  });
  return { width, height, data };
}

/** How an agent's robot is made from its name's hash: its shape and top. The Operator has one
 * picture of its own, and its kind picks nothing. */
export function robotFor(hash, operator) {
  if (operator) return { kind: 0 };
  const shape = (hash >>> 13) % SHAPES.length, top = (hash >>> 9) % TOPS.length;
  return { kind: shape * TOPS.length + top };
}
