// A room's leaders in the World view: who they are, and what marks them out from the other
// robots. Pure: no DOM, no WebGL, so tests/world_leaders.mjs runs it under node.
//
// Three marks, for the chain of command and room management. A Chief of Staff (`role:
// chief_of_staff`) wears a dark-charcoal and silver single-ear comms headset with a small boom
// mic and holds a clipboard at its side, keeping its own head top. A Leader (`role: lead`) wears
// a tall black top hat and holds a brass megaphone. A room admin (the TUI stars them) wears a
// police badge on its chest. A Chief of Staff is never a Leader, and either can also be a room
// admin (wearing the badge on the chest as well). In a hall the Chiefs of Staff and Leaders that
// are members of that room, and its admins, are marked and sit at the head table; on the island a
// Chief of Staff anywhere, a Leader in any room it is a member of, and an admin of any room it is
// in. The Operator is never any of them: the Conductor has his own look.
//
// The hat has a gold band where the antenna would be; the brass megaphone has a flared bell rim
// and a dark pistol grip held up at the shoulder, tipped up and out beside the head, where a
// chair's back or a table's edge does not hide it. While a bubble of its own is up a Leader
// brings the megaphone level to its mouth, pointing out, as the Conductor raises his arms. The
// Chief of Staff's headset and clipboard are marked the same way so they stay clear of chairs and
// table edges. The badge is a small gold star on the chest, under the face and clear of the arm,
// megaphone and clipboard; seen from the side a sliver of it shows at the chest's edge, from the
// back none.
//
// The marks are drawn at the atlas's own size, outlined, over the robot's finished picture, in
// ink letters of their own whose colours are fixed (as the Conductor's are); `O` is the robots'
// outline and `p P q` their joints, in the agent's colour.

/** The sprite flag of a Leader, in the hat with the megaphone. A Leader whose megaphone is up has
 * the Conductor's raised flag too, 64. A room admin's robot has `BADGE`, 256. A Chief of Staff
 * has `CHIEF`, 512, which combines with `BADGE` and never with `LEADER`. */
export const LEADER = 128;
export const RAISED = 64;
export const BADGE = 256;
export const CHIEF = 512;

/** How much nearer than a leader's feet (world units, tiles) something may stand and still not
 * hide its hat and megaphone: its chair's back and the table's edge, not a wall or a building. */
export const PROP_SLACK = 1;

/** The props' own inks: the hat's black, its sheen and brim, the band's gold and shade, the
 * megaphone's brass, light to dark, then the Chief of Staff's silver headset, cyan comms indicator,
 * warm wood clipboard, ivory paper and written lines. The badge uses the band's gold and brass. */
export const PROP_INKS = [
  ['K', 0x24212e],
  ['k', 0x4a4560],
  ['G', 0xf4c63a],
  ['g', 0xa87a1a],
  ['R', 0xfff9e2],
  ['Y', 0xfff0b0],
  ['y', 0xe8b43c],
  ['n', 0x9a6414],
  ['c', 0xc8d2e0],
  ['C', 0x7d8a9e],
  ['m', 0x3ce8d8],
  ['b', 0xb5763c],
  ['d', 0x7a4820],
  ['r', 0xf7f3e6],
  ['l', 0x8c93a8],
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

/** The megaphone pointing right, held level at the mouth while speaking: a narrow dark mouthpiece
 * at the left, a long brass cone widening to a bright flared bell rim framing a dark hollow
 * opening at the right, and a distinct dark pistol grip hanging below the cone. */
export const SPEAKING = [
  '.........OOO.',
  '.......OORRKO',
  '.....OOYYRYKO',
  '...OOYYyyRYKO',
  'OOOYYyyyyRYKO',
  'OkKYyyyyyRYKO',
  'OKKyyyyynRYKO',
  'OOOnnnnnnRYKO',
  '...OOkKOnRYKO',
  '....OkKOORYKO',
  '....OkKO.RRKO',
  '....OKKO.OOO.',
  '...OkKO......',
  '...OkKO......',
  '....OO.......',
];
/** The megaphone held lower at the side while resting: the same long bullhorn with widening brass
 * cone, bright flared rim, dark hollow opening and separated dark pistol grip below the cone. */
export const HELD = [
  '.........OOO.',
  '.......OORRKO',
  '.....OOYYRYKO',
  '...OOYYyyRYKO',
  'OOOYYyyyyRYKO',
  'OkKYyyyyyRYKO',
  'OKKyyyyynRYKO',
  'OOOnnnnnnRYKO',
  '...OOkKOnRYKO',
  '....OkKOORYKO',
  '....OkKO.RRKO',
  '....OKKO.OOO.',
  '...OkKO......',
  '...OkKO......',
  '....OO.......',
];

/** Each prop of a view, `[rows, x, y]` with `x, y` where its top left goes in the robot's
 * picture (which is `ART` in robots.js, 24 by 42); `rows` may run past the picture into the cell's
 * border. The arm reaches out from the shoulder and closes its hand over the middle of the dark
 * pistol grip, leaving the grip visible both above (under the cone) and below the fist. `down`
 * holds the megaphone lowered at the shoulder; `up` raises it to the mouth. Back mirrors front. */
const armDown = [
  '.OOOO.',
  'OPPPqO',
  'OPqqOO',
  '.OO...',
];
const armUp = [
  '...OOO',
  '..OPqO',
  '.OPqO.',
  'OPqO..',
  'OPqO..',
  'OqO...',
  '.O....',
];
const sideArmDown = [
  '.OOOO..',
  'OPPPqOO',
  '.OOOOOO',
];
const sideArmUp = [
  '....OOO',
  '...OPqO',
  '..OPqO.',
  '.OPqO..',
  'OPqO...',
  '.OO....',
];
const gripHand = [
  '.OOO.',
  'OpPqO',
  '.OOO.',
];
const ART_W = 24;
const behind = props => props.map(([rows, x, y]) => [mirror(rows), ART_W - x - rows[0].length, y]);
const FRONT = {
  down: [[armDown, 18, 21], [HELD, 18, 10], [gripHand, 21, 20]],
  up: [[armUp, 18, 16], [SPEAKING, 18, 5], [gripHand, 21, 15]],
};
export const PROPS = {
  down: { front: FRONT.down, side: [[sideArmDown, 16, 20], [HELD, 18, 10], [gripHand, 21, 20]], back: behind(FRONT.down) },
  up: { front: FRONT.up, side: [[sideArmUp, 16, 15], [SPEAKING, 18, 5], [gripHand, 21, 15]], back: behind(FRONT.up) },
};

/** The arm that holds the megaphone is raised: `[row, column, ink]` puts `ink` at that place of
 * the robot's body rows (coarse, before `finer`), in place of the hanging arm and its hand. */
export const RAISED_ARM = {
  front: [[2, 9, '..'], [3, 9, '..'], [4, 9, '..'], [5, 9, '..']],
  side: [[5, 4, 'Tu']],
  back: [[2, 0, '..'], [3, 0, '..'], [4, 0, '..'], [5, 0, '..']],
};

/** The Chief of Staff's comms headset earpiece with a small boom mic, and its clipboard held at
 * the side. The earpiece sits on the side of the head (keeping the robot's own antenna) with the
 * boom curving along the jaw below the face screen; the clipboard sits beside the body with a
 * silver clip at top and lined ivory paper, clear of the chest badge in every view. */
const HEADSET_FRONT = [
  '.....OOO.....',
  '...OOccO.....',
  '..OccCO......',
  '.OOCcO.......',
  'OccKKO.......',
  'OcmKKO.......',
  'OcKKKO.......',
  'OCKKKO.......',
  '.OCKO........',
  '..OcO........',
  '...OcO.......',
  '....OcO......',
  '.....OccOOO..',
  '......OOcKmO.',
  '........OOO..',
];
const HEADSET_BACK = [
  'OOO....',
  'OccOO..',
  '.OCccO.',
  '..OcCOO',
  '.OKKccO',
  '.OKKmcO',
  '.OKKKcO',
  '.OKKKCO',
  '..OKCO.',
  '...OO..',
];
const HEADSET_SIDE = [
  '...OOO...........',
  '..OccO...........',
  '..OcCO...........',
  '.OOcCO...........',
  '.OccCKO..........',
  'OcCKKKO..........',
  'OcmKcKO..........',
  'OcKKKKO..........',
  'OCKKKCO..........',
  '.OCKCO...........',
  '..OOcO...........',
  '....OcO........O.',
  '.....OcOOOOOOOmO.',
  '......OcccccccKO.',
  '.......OOOOOOOO..',
];
const CLIPBOARD_FRONT = [
  '...OOOO...',
  'OOOOccOOOO',
  'ObbOCCObdO',
  'ObrrrrrrdO',
  'ObrllllrdO',
  'ObrrrrrrdO',
  'ObrlllrrdO',
  'ObrrrrrrdO',
  'ObrllllrdO',
  'ObrrrrrrdO',
  'ObbbbbbbdO',
  'OddddddddO',
  'OOOOOOOOOO',
];
const CLIPBOARD_SIDE = [
  '..OOOO...',
  'OOOccOOOO',
  'ObOCCObdO',
  'OrrrrrrdO',
  'OrllllrdO',
  'OrrrrrrdO',
  'OrlllrrdO',
  'OrrrrrrdO',
  'OrllllrdO',
  'OrrrrrrdO',
  'ObbbbbbdO',
  'OdddddddO',
  'OOOOOOOOO',
];
const CLIPBOARD_BACK = [
  '...OOOO...',
  'OOOOccOOOO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'ObbbbbbbdO',
  'OddddddddO',
  'OOOOOOOOOO',
];
const chiefSideArm = ['.OOOO', 'OPPqO', '.OOO.'];
export const CHIEF_PROPS = {
  front: [[HEADSET_FRONT, -2, 6], [CLIPBOARD_FRONT, 19, 15]],
  side: [[HEADSET_SIDE, 6, 5], [chiefSideArm, 15, 27], [CLIPBOARD_SIDE, 19, 15]],
  back: [[HEADSET_BACK, 19, 6], [CLIPBOARD_BACK, -5, 15]],
};

/** The lower hanging hand is tucked behind the clipboard so no spare hand dangles beneath it. */
export const CHIEF_ARM = {
  front: [[4, 9, '..'], [5, 9, '..']],
  side: [[5, 4, 'Tu']],
  back: [[4, 0, '..'], [5, 0, '..']],
};

function mirror(rows) {
  return rows.map(r => [...r].reverse().join(''));
}

/** The badge on the chest: a gold five-pointed star, its points' far sides darker, a glint on its
 * top point and left arm. `BADGE_PROPS` puts it in each view's picture, `[rows, x, y]` as `PROPS`
 * does: in front on the middle of the chest, over the body's own emblem, under the face's screen
 * and left of the arm that holds the megaphone; from the side its edge, a gold sliver at the
 * chest's edge toward the viewer; from the back nothing. */
export const BADGE_PICTURE = [
  '...O...',
  '..OYO..',
  'OOOYOOO',
  'OYYGGgO',
  '.OGGgO.',
  '.OgOgO.',
  '.OO.OO.',
];
const BADGE_SIDE = [
  'OO.',
  'YgO',
  'GgO',
  'gO.',
  'O..',
];
export const BADGE_PROPS = {
  front: [[BADGE_PICTURE, 9, 21]],
  side: [[BADGE_SIDE, 16, 22]],
  back: [],
};

/** Who of the room shown is marked, and how: `pick(room, key, agent)` says it of a member. */
function marked(world, hall, pick) {
  const out = new Set();
  const lower = s => String(s).toLowerCase();
  const rooms = hall == null ? [...world.rooms.values()] : [world.rooms.get(hall)].filter(Boolean);
  for (const room of rooms) {
    const admins = new Set((room.admins || []).map(lower));
    for (const name of room.members || []) {
      const key = lower(name), agent = world.agents.get(key);
      if (agent?.operator || key === lower(world.operator ?? '')) continue;
      if (pick(admins.has(key), agent)) out.add(key);
    }
  }
  return out;
}

/** The chain-of-command role of an agent record (`role`, falling back to legacy `lead`). */
function roleOf(agent) {
  if (typeof agent?.role === 'string' && agent.role) return agent.role.toLowerCase();
  return agent?.lead ? 'lead' : 'member';
}

/**
 * The keys (lower case) of the Chiefs of Staff that wear the headset and clipboard: in the hall
 * of room `hall` each Chief of Staff that is a member of it; on the island (`hall` null) every
 * Chief of Staff. Never the Operator.
 */
export function chiefKeys(world, hall) {
  if (hall != null) return marked(world, hall, (_, agent) => roleOf(agent) === 'chief_of_staff');
  const out = new Set();
  const op = String(world.operator ?? '').toLowerCase();
  for (const [key, agent] of world.agents) {
    if (agent?.operator || key === op) continue;
    if (roleOf(agent) === 'chief_of_staff') out.add(key);
  }
  return out;
}

/**
 * The keys (lower case) of the Leaders that wear the hat and megaphone: in the hall of room `hall`
 * (a key) each Leader that is a member of it; on the island (`hall` null) each Leader that is a
 * member of any room. `world` is the World's model (state.js): `rooms` by key with `admins` and
 * `members`, `agents` by key with `role` (or legacy `lead`), the Operator marked `operator`; it
 * is never one, and a Chief of Staff is never one.
 */
export function leadKeys(world, hall) {
  return marked(world, hall, (_, agent) => roleOf(agent) === 'lead');
}

/** The keys (lower case) of the room admins that wear the police badge: in a hall the admins of
 * that room that are in it; on the island (`hall` null) every agent that is an admin of a room it
 * is in. Never the Operator. */
export function adminKeys(world, hall) {
  return marked(world, hall, admin => admin);
}

/** Every leader of what is shown, Chief of Staff, Leader or admin: they sit at the head table. */
export function leaderKeys(world, hall) {
  return new Set([...chiefKeys(world, hall), ...leadKeys(world, hall), ...adminKeys(world, hall)]);
}

/** The three marks as small icons, for the agent card's "Chain of command" and "Chatroom
 * Management" lines: the Leader's top hat with its gold band, the Chief of Staff's headset with
 * its boom mic and cyan light, and the room admin's gold star badge. Rows of `PROP_INKS` letters,
 * `.` clear, all nine wide. */
export const INSIGNIA = Object.freeze({
  hat: [
    '..KKKKK..',
    '..KkKKK..',
    '..KkKKK..',
    '..KkKKK..',
    '..GGGGG..',
    '..ggggg..',
    'KKKKKKKKK',
  ],
  headset: [
    '..CcccC..',
    '.C.....C.',
    'C.......C',
    'cc.....cc',
    'cc.....cc',
    'cC....Cc.',
    '.....Cm..',
  ],
  badge: [
    '....G....',
    '...GYG...',
    'GGGGYGGGG',
    '.GGGYGGG.',
    '..GGGGG..',
    '.GGg.gGG.',
    '.Gg...gG.',
  ],
});

/** Icon `kind` (`hat`, `headset` or `badge`) as the cells to paint: `{ width, height, cells:
 * [{ x, y, fill }] }`, `fill` a `#rrggbb` colour; `null` for another kind. The card draws them
 * as an SVG built element by element (the World never parses markup). */
export function insigniaCells(kind) {
  const art = INSIGNIA[kind];
  if (!art) return null;
  const inks = new Map(PROP_INKS.map(([letter, n]) => [letter, '#' + (n >>> 0).toString(16).padStart(6, '0')]));
  const cells = art.flatMap((row, y) => [...row].flatMap((ch, x) => (inks.has(ch) ? [{ x, y, fill: inks.get(ch) }] : [])));
  return { width: art[0].length, height: art.length, cells };
}

/**
 * What an agent holds, for its card: `{ chain: { role, label, icon }, rooms: { admin, other } }`.
 * `chain` is its chain-of-command role (`role` a wire role as roleaction.js reads it) with the
 * mark it wears (`hat`, `headset`, or `null` for a Member). `rooms.admin` names the rooms of
 * `world` it is an admin of, sorted, and `rooms.other` counts those it is only a participant in.
 */
export function qualifications(world, key, role) {
  const wire = role === 'chief_of_staff' || role === 'lead' ? role : 'member';
  const chain = {
    chief_of_staff: { role: wire, label: 'Chief of Staff', icon: 'headset' },
    lead: { role: wire, label: 'Leader', icon: 'hat' },
    member: { role: wire, label: 'Member', icon: null },
  }[wire];
  const lower = s => String(s).toLowerCase();
  const admin = [];
  let other = 0;
  for (const room of world?.rooms?.values?.() ?? []) {
    if (!(room.members || []).some(m => lower(m) === lower(key))) continue;
    if ((room.admins || []).some(m => lower(m) === lower(key))) admin.push(room.name);
    else other += 1;
  }
  admin.sort((a, b) => lower(a).localeCompare(lower(b)));
  return { chain, rooms: { admin, other } };
}
