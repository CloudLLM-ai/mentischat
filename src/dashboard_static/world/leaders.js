// A room's leaders in the World view: who they are, and the top hat and megaphone that mark them
// out from the other robots. Pure: no DOM, no WebGL, so tests/world_leaders.mjs runs it under node.
//
// A leader is an admin of a room (the TUI stars them), or an agent that is a lead: it announced
// itself so with `role: lead` at register (or `set_role`), or the Operator marked it. In a hall
// the admins of that room, and the leads that are members of it, lead it; on the island one leads
// if it is an admin of any room it is in, or a lead in any room. The Operator is never one: the
// Conductor has his own look.
//
// A leader wears a tall black top hat with a gold band where its antenna would be, and holds a
// brass megaphone up at its shoulder, the bell tipped up and out beside its head, where a chair's back or a
// table's edge does not hide it. While a bubble of its own is up it brings the megaphone down to
// its mouth, pointing out, as the Conductor raises his arms.
//
// The props are drawn at the atlas's own size, outlined, over the robot's finished picture, in
// ink letters of their own whose colours are fixed (as the Conductor's are); `O` is the robots'
// outline and `p P q` their joints, in the agent's colour.

/** The sprite flag of a leader. A leader whose megaphone is up has the Conductor's raised flag
 * too, 64. */
export const LEADER = 128;
export const RAISED = 64;

/** How much nearer than a leader's feet (world units, tiles) something may stand and still not
 * hide its hat and megaphone: its chair's back and the table's edge, not a wall or a building. */
export const PROP_SLACK = 1;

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

/** The megaphone pointing right, as it is held up to the mouth: the mouthpiece at the left, the
 * bell's rim at the right, as tall as the face. */
const SPEAKING = [
  '........OO',
  '......OOYO',
  '....OOYYyO',
  '..OOYYYYyO',
  'OOYYYYYYyO',
  'OnyyyyyyyO',
  'OOnnnnnnnO',
  '..OOnnnnnO',
  '....OOnnnO',
  '......OOnO',
  '........OO',
];
/** The megaphone held up at the shoulder, its handle in the hand and its bell tipped up and out
 * beside the head: high enough to show over a chair's back and a table's edge. */
const HELD = [
  '.....OO.....',
  '....OYYO....',
  '....OYyYO...',
  '...OYyyyYO..',
  '...OYyyyyYO.',
  '..OYyyyyynYO',
  '..OYyyynnnYO',
  '.OYyynnnnOO.',
  '.OYynnnOO...',
  'OYynnOO.....',
  'OnnOO.......',
  'OOO.........',
];

/** Its sound going out of the bell, to the right of it while the megaphone is at the mouth. */
const SOUND = [
  'O..',
  'YO.',
  'OYO',
  '.YO',
  '.YO',
  '.YO',
  'OYO',
  'YO.',
  'O..',
];

/** Each prop of a view, `[rows, x, y]` with `x, y` where its top left goes in the robot's
 * picture (which is `ART` in robots.js, 24 by 42); `rows` may run past the picture into the cell's
 * border. The arm that holds the megaphone is raised in both: `down` holds it upright at the
 * shoulder, `up` at the mouth, pointing out. The back is the front seen from behind. */
const arm = ['.OO.', 'OPqO', 'OPqO', 'OPqO', 'OPqO', '.OO.'];
const sideArm = ['..OO', '.OPq', 'OPqO', 'OPqO', 'OqO.', '.O..'];
const ART_W = 24;
const behind = props => props.map(([rows, x, y]) => [mirror(rows), ART_W - x - rows[0].length, y]);
const FRONT = {
  down: [[arm, 20, 18], [HELD, 19, 8]],
  up: [[arm, 19, 18], [SPEAKING, 18, 9], [SOUND, 28, 10]],
};
export const PROPS = {
  down: { front: FRONT.down, side: [[sideArm, 16, 18], [HELD, 18, 8]], back: behind(FRONT.down) },
  up: { front: FRONT.up, side: [[sideArm, 15, 18], [SPEAKING, 18, 9], [SOUND, 28, 10]], back: behind(FRONT.up) },
};

/** The arm that holds the megaphone is raised: `[row, column, ink]` puts `ink` at that place of
 * the robot's body rows (coarse, before `finer`), in place of the hanging arm and its hand. */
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
    // A room admin leads its room; an agent that announced itself as a lead (its role, set at
    // register or by the Operator) leads every room it is a member of.
    const eligible = key => members.has(key) && !world.agents.get(key)?.operator && key !== lower(world.operator ?? '');
    for (const admin of room.admins || []) if (eligible(lower(admin))) out.add(lower(admin));
    for (const name of room.members || []) if (world.agents.get(lower(name))?.lead && eligible(lower(name))) out.add(lower(name));
  }
  return out;
}
