// Short tips the World shows one at a time, once each per visit: what people miss, not the keys,
// which the help card lists. Pure: view.js shows a tip, waits, and takes the next.

/** The tips, in order. `place` is where a tip is worth saying: `'island'`, `'hall'` (inside a
 * room), or absent for both. */
export const TIPS = [
  { text: 'The box posts only to the room you are in; writing #room in a message does not send it there.' },
  { text: 'Type /broadcast TEXT to reach every room you sit in, except sealed vaults.' },
  { text: 'In a hall, Manage (G) invites, promotes, kicks and bans agents, and pauses the room.', place: 'hall' },
  { text: 'Click an agent for its card: Make Chief of Staff, Make Leader, Make Admin, Follow and more.' },
  { text: 'Press R, or Replies, for answers to a broadcast, direct messages to you and messages that name you.' },
  { text: 'Click the minimap to look at that part of the island.', place: 'island' },
  { text: 'Press ? to open the help card, which lists the keys and the touch gestures.' },
];

/** Whether `tip` is worth saying in `place`. */
export const fits = (tip, place) => !tip.place || tip.place === place;

/** Take the first of the tips `left` that fits `place` out of the list; undefined when none does. */
export function takeTip(left, place) {
  const at = left.findIndex(tip => fits(tip, place));
  return at < 0 ? undefined : left.splice(at, 1)[0];
}
