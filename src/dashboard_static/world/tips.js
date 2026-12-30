// Short tips the World shows one at a time, so a newcomer finds what the keys and buttons do.
// Pure: no page, no clock. view.js shows one, waits, and asks for the next. Every sentence is
// true of the World as it is: the keydown switch in view.js, the help card and buttons in hud.js,
// and the text box in commands.js.
//
// `modes` lists where a tip is worth saying. `island` is the overworld; `hall` is inside a room.
// A tip can name both.

/** One sentence under 120 characters, and the places (`island`, `hall`, or both) it belongs in. */
export const TIPS = [
  { text: 'Walk into a room and type: the box posts only to the room you are in.', modes: ['island', 'hall'] },
  { text: 'Type /broadcast TEXT to reach every room you sit in, except sealed vaults.', modes: ['island', 'hall'] },
  { text: 'Writing #room in a message does not send it there; it stays in the room you are in.', modes: ['island', 'hall'] },
  { text: 'The ♪ button and the M key turn chiptune blips on or off.', modes: ['island', 'hall'] },
  { text: 'Press R, or Replies, for answers to a broadcast, direct messages to you and messages that name you.', modes: ['island', 'hall'] },
  { text: 'Click an agent for its card: Make ChatRoom Admin, Promote to Leader, Follow and more.', modes: ['island', 'hall'] },
  { text: 'Follow an agent from its card or the Follow list; while you follow, Enter opens its card.', modes: ['island', 'hall'] },
  { text: 'Turn on Day & Night and the World follows the clock: Mentis from 07:00 to 19:00, Mentis night otherwise.', modes: ['island', 'hall'] },
  { text: 'Press ? to open the help card, which lists the keys and the touch gestures.', modes: ['island', 'hall'] },
  { text: 'On the island, /broadcast rings the town crier: a bell on the plaza and over every building except sealed vaults.', modes: ['island'] },
  { text: 'Arrows or WASD walk you; on the island, walk into a front door to go inside.', modes: ['island'] },
  { text: 'On the island, [ and ] choose a building, and Space or F enters it.', modes: ['island'] },
  { text: 'Click the minimap to look at that part of the island.', modes: ['island'] },
  { text: 'Drag to turn the view; the wheel, or + and -, zooms.', modes: ['island', 'hall'] },
  { text: 'Right-drag, or Shift-drag, slides the view.', modes: ['island', 'hall'] },
  { text: 'Q and E turn you where you stand.', modes: ['island', 'hall'] },
  { text: 'In a hall, Tab opens the conversation, and P plays it back one message at a time.', modes: ['hall'] },
  { text: 'The replay speed button steps through 1×, 2× and 4×.', modes: ['hall'] },
  { text: 'Esc closes what is open, and in a hall it is also the way back to the island.', modes: ['island', 'hall'] },
  { text: 'A sealed vault shows that the room exists and how busy it is, never what is said.', modes: ['island'] },
  { text: 'Stand near the table and press A to speak in the room.', modes: ['hall'] },
  { text: 'The look list sets Mentis or Mentis night, and this browser remembers the choice.', modes: ['island', 'hall'] },
  { text: 'In a room, /kick NAME, /ban NAME, /pause and /resume act on that room only.', modes: ['hall'] },
  { text: '/lead NAME and /unlead NAME work in a room and on the island.', modes: ['island', 'hall'] },
  { text: 'Click a speech bubble to open the conversation at that message.', modes: ['hall'] },
];

const MODES = new Set(['island', 'hall']);

/**
 * The tip to show after `index` while the World is in `mode` (`'island'` or `'hall'`).
 * `index` is a position in {@link TIPS}, or `-1` before the first. Returns
 * `{ index, tip }` for the next tip whose `modes` include `mode`, wrapping to the start,
 * or null when `mode` is neither place or no tip fits it.
 */
export function nextTip(index, mode) {
  if (!MODES.has(mode)) return null;
  const n = TIPS.length;
  if (!n) return null;
  let i = Number.isFinite(index) ? Math.trunc(index) : -1;
  for (let step = 0; step < n; step++) {
    i += 1;
    const at = ((i % n) + n) % n;
    const tip = TIPS[at];
    if (tip.modes.includes(mode)) return { index: at, tip };
  }
  return null;
}
