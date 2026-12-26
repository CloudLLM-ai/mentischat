// The World's looks, as colours for the shaders, and the choices a viewer has among them.
// Pure data. Mentis, the default, is the dashboard's navy and teal; Mentis night keeps the
// island's own colours under a violet sky.
//
// Colours are sRGB `0xrrggbb`. `brand` is how far buildings are recoloured onto `ramp`, `amb`
// multiplies and `lift` adds to every surface that does not shine, `glow` scales the light that
// spills from what does, `sky` is its top and bottom, `stars` 1 where it has them.

export const LOOKS = {
  mentis: {
    brand: 1, glow: 0.95, stars: 1, amb: [0.8, 0.84, 1.06], lift: [0, 0.01, 0.05],
    land: 0x23907a, sand: 0x8fa6ee, water: 0x1a2f86, ramp: [0x101a50, 0x3a54b4, 0xa9c0ff], sky: [0x060a20, 0x1c3a86],
  },
  mnight: {
    brand: 0, glow: 1.15, stars: 1, amb: [0.4, 0.38, 0.7], lift: [0.03, 0.02, 0.09],
    land: 0x62b070, sand: 0xe0c898, water: 0x3a6cc0, ramp: [0, 0, 0], sky: [0x0c0822, 0x4a2a78],
  },
};

/** What a viewer may choose, `[value, label]`, the default first. */
export const LOOK_CHOICES = [['mentis', 'Mentis'], ['mnight', 'Mentis night']];

/** Where the choice and the Day & Night switch are kept in the browser, and the event that says one
 * of them changed on this page. */
export const LOOK_KEY = 'mentis-look', DAY_NIGHT_KEY = 'mentis-day-night';

/** The stored choice, or the default for anything else. */
export const choiceOf = stored => (LOOK_CHOICES.some(([value]) => value === stored) ? stored : 'mentis');

/** Whether the stored Day & Night switch is on; it is off unless stored so. */
export const dayNightOf = stored => stored === 'on';

/** The pixels a stage of `width` × `height` CSS pixels is drawn with. The World is pixel art: its
 * picture has one pixel to two of the stage's, and the canvas one to one, which leaves the robots
 * twice the picture's resolution. Neither the CRT switch nor the display's pixel ratio bears on it. */
export function drawingFor(width, height) {
  const whole = n => Math.max(1, Math.floor(n));
  return { canvas: [whole(width), whole(height)], picture: [whole(width / 2), whole(height / 2)] };
}

/** The look to show at `hour` (0 to 23): the chosen one, or with Day & Night on Mentis from 07:00
 * to 19:00 and Mentis night otherwise. */
export function lookAt(choice, dayNight, hour) {
  if (!dayNight) return choiceOf(choice);
  return hour >= 7 && hour < 19 ? 'mentis' : 'mnight';
}

/** The two controls as the browser holds them. */
export function storedLook() {
  try { return { choice: choiceOf(localStorage.getItem(LOOK_KEY)), dayNight: dayNightOf(localStorage.getItem(DAY_NIGHT_KEY)) }; } catch { return { choice: choiceOf(null), dayNight: false }; }
}

/** Keep both controls and tell the rest of the page. */
export function storeLook(choice, dayNight) {
  try {
    localStorage.setItem(LOOK_KEY, choiceOf(choice));
    localStorage.setItem(DAY_NIGHT_KEY, dayNight ? 'on' : 'off');
  } catch { /* storage is off */ }
  document.dispatchEvent(new Event(LOOK_KEY));
}

/** The look `t` of the way (0 to 1) from look `a` to look `b`. */
export function mixLook(a, b, t) {
  const num = (x, y) => x * (1 - t) + y * t;
  const color = (x, y) => [16, 8, 0].reduce((sum, bit) => sum | (Math.round(num(x >> bit & 255, y >> bit & 255)) << bit), 0);
  const list = (x, y, f) => x.map((v, i) => f(v, y[i]));
  return {
    brand: num(a.brand, b.brand), glow: num(a.glow, b.glow), stars: num(a.stars, b.stars),
    amb: list(a.amb, b.amb, num), lift: list(a.lift, b.lift, num),
    land: color(a.land, b.land), sand: color(a.sand, b.sand), water: color(a.water, b.water),
    ramp: list(a.ramp, b.ramp, color), sky: list(a.sky, b.sky, color),
  };
}
