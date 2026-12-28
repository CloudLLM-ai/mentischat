// A room's leaders in the World view: who they are, and the top hat and megaphone that mark them
// out from the other robots. Pure: no DOM, no WebGL, so tests/world_leaders.mjs runs it under node.
//
// A leader is an admin of a room (the TUI stars them). In a hall the admins of that room lead
// it; on the island one leads if it is an admin of any room it is in. The Operator is never one:
// the Conductor has his own look.
//
// A leader wears a tall black top hat with a gold band where its antenna would be, and holds a
// small brass megaphone at its side. While a bubble of its own is up it raises the megaphone to
// its mouth, as the Conductor raises his arms.
//
// The props are drawn at the atlas's own size, outlined, over the robot's finished picture, in
// ink letters of their own whose colours are fixed (as the Conductor's are); `O` is the robots'
// outline and `p P q` their joints, in the agent's colour.

/** The sprite flag of a leader. A leader whose megaphone is up has the Conductor's raised flag
 * too, 64. */
export const LEADER = 128;
export const RAISED = 64;

/** The props' own inks: the hat's black, its sheen and brim, the band's gold and shade, the
 * megaphone's brass, light to dark. */
export const PROP_INKS = [
  ['K', 0x24212e],
  ['k', 0x4a4560],
  ['G', 0xf4c63a],
  ['g', 0xa87a1a],
  ['Y', 0xfff0b0],
  ['y', 0xe8b43c],
  ['n', 0x9a6414],
];

/** The hat, `HAT_LEFT` columns into the robot's picture, its bottom row on the line over the
 * head (the head's outline). A cylinder looks the same from every side. */
export const HAT = [
  '..OOOOOOOOOOOO..',
  '..OkkkkKKKKKKO..',
  '..OkKKKKKKKKKO..',
  '..OkKKKKKKKKKO..',
  '..OkKKKKKKKKKO..',
  '..OkKKKKKKKKKO..',
  '..OGGGGGGGGGgO..',
  '..OGGGGGGGGGgO..',
  'OOOkKKKKKKKKKOOO',
  'OkkKKKKKKKKKKKKO',
  'OOOOOOOOOOOOOOOO',
];
export const HAT_LEFT = 4;
/** The robot's picture row with the outline over its head. */
export const HEAD_LINE = 4;
/** How many pixels of the hat stand over the top of a robot's picture. */
export const HAT_RISE = HAT.length - 1 - HEAD_LINE;

/** The megaphone pointing right: the mouthpiece at the left, the bell's rim at the right. */
const MEGAPHONE = [
  '.......OOO',
  '.....OOYyO',
  '...OOYYYyO',
  'OOOYYYYYyO',
  'OnyyyyyynO',
  'OOOnnnnnnO',
  '...OOnnnnO',
  '.....OOnnO',
  '.......OOO',
];

/** Each prop of a view, `[rows, x, y]` with `x, y` where its top left goes in the robot's
 * picture (which is `ART` in robots.js, 24 by 42); `rows` may run past the picture into the cell's
 * border. `down` holds the megaphone at the hand, `up` at the mouth with the forearm raised. */
const arm = ['.OO.', 'OPqO', 'OPqO', 'OPqO', 'OPqO', '.OO.'];
const sideArm = ['..OO', '.OPq', 'OPqO', 'OPqO', 'OqO.', '.O..'];
export const PROPS = {
  down: {
    front: [[MEGAPHONE, 21, 25]],
    side: [[MEGAPHONE, 11, 26]],
    back: [[mirror(MEGAPHONE), -7, 25]],
  },
  up: {
    front: [[arm, 20, 19], [MEGAPHONE, 20, 12]],
    side: [[sideArm, 13, 21], [MEGAPHONE, 19, 12]],
    back: [[mirror(arm), 0, 19], [mirror(MEGAPHONE), -6, 12]],
  },
};

/** Where the megaphone is up, the arm that holds it is raised: `[row, column, ink]` puts `ink` at
 * that place of the robot's body rows (coarse, before `finer`), in place of the hanging arm and its
 * hand. */
export const RAISED_ARM = {
  front: [[2, 9, '..'], [3, 9, '..'], [4, 9, '..'], [5, 9, '..']],
  side: [[5, 4, 'Tu']],
  back: [[2, 0, '..'], [3, 0, '..'], [4, 0, '..'], [5, 0, '..']],
};

function mirror(rows) {
  return rows.map(r => [...r].reverse().join(''));
}

/**
 * The keys (lower case) of those who lead in what is shown: in the hall of room `hall` (a key)
 * its admins; on the island (`hall` null) every agent that is an admin of a room it is in. `world`
 * is the World's model (state.js): `rooms` by key with `admins` and `members`, `agents` by key,
 * the Operator marked `operator`.
 */
export function leaderKeys(world, hall) {
  const out = new Set();
  const lower = s => String(s).toLowerCase();
  const rooms = hall == null ? [...world.rooms.values()] : [world.rooms.get(hall)].filter(Boolean);
  for (const room of rooms) {
    const members = new Set((room.members || []).map(lower));
    for (const admin of room.admins || []) {
      const key = lower(admin), agent = world.agents.get(key);
      if (members.has(key) && !agent?.operator && lower(admin) !== lower(world.operator ?? '')) out.add(key);
    }
  }
  return out;
}
