// GLSL of the World view (WebGL2, GLSL ES 3.00). Everything solid is painted by one surface
// shader, texel by texel, lit by the look's light; a post pass draws the sky, the pixel-art
// outlines and the glow of what shines. Robots and effects are drawn over the finished picture.
// Colours are sRGB from end to end.

import { INKS, CELL, PAD, POSES, KINDS, PROP_ROWS, OPERATOR_CELL, OPERATOR_POSES, FIXED_INKS, BADGE_LEFT, FACE_FRAME } from './robots.js';
import { TYPING, SEATED_POSE, TYPING_POSES, TYPING_RATE_MIN, TYPING_RATE_SPAN, TYPING_PHASE_SPREAD, TYPING_BOB_SCALE, TYPING_BOB_AMP } from './typing.js';
import { AVATAR_TILE_PERCENT } from './avatar.js';
import { TILE, KIND } from './geo.js';
import { PROP_SLACK } from './leaders.js';

/** Seconds a building takes to rise or change size. */
export const RISE_SECONDS = 1.4;

const COMMON = /* glsl */ `
  uniform float uPx;        // screen pixels to a world unit
  uniform float uTime;      // seconds since the view opened
  uniform vec2 uHover;      // building and agent under the pointer, -1 none
  uniform float uFocus;     // building chosen with the keyboard, -1 none
  uniform float uSnap;      // 1 while the picture is drawn, 0 for picking
  uniform float uReduced;   // 1 with reduced motion: nothing moves on its own
  uniform vec2 uScreen;     // drawn pixels

  // Whole-pixel corners, as on hardware without subpixel precision.
  vec4 snap(vec4 clip) {
    if (uSnap < 0.5 || clip.w <= 0.0) return clip;
    vec2 half_ = uScreen * 0.5;
    return vec4(floor(clip.xy / clip.w * half_ + 0.5) / half_ * clip.w, clip.zw);
  }
  float flag(float flags, float bit) { return mod(floor(flags / bit), 2.0); }
  float ambient() { return uReduced > 0.5 ? 0.0 : uTime; }
`;

export const PICK_OUT = /* glsl */ `
  flat in uint vPick;
  layout(location = 0) out highp vec4 outColor;
  void main() {
    outColor = vec4(uvec4(vPick, vPick >> 8, vPick >> 16, vPick >> 24) & 255u) / 255.0;
  }
`;

// 8x8 pixel glyphs, one row per uint (top row first, bit 7 the left column).
const GLYPHS = /* glsl */ `
  const uint BELL[8] = uint[8](0x18u, 0x3Cu, 0x7Eu, 0x7Eu, 0x7Eu, 0xFFu, 0xFFu, 0x18u);
  const uint PLANE[8] = uint[8](0x00u, 0x80u, 0xE0u, 0x78u, 0x3Fu, 0x78u, 0xE0u, 0x80u);
  const uint Z[8] = uint[8](0x00u, 0x7Eu, 0x06u, 0x0Cu, 0x18u, 0x30u, 0x7Eu, 0x00u);
  float glyph(uint rows[8], vec2 uv) {
    if (uv.x < 0.0 || uv.y < 0.0 || uv.x >= 1.0 || uv.y >= 1.0) return 0.0;
    int x = int(uv.x * 8.0), y = 7 - int(uv.y * 8.0);
    return float((rows[y] >> uint(7 - x)) & 1u);
  }
`;

// ── Surfaces ───────────────────────────────────────────────────────────────

export const SURFACE_VERTEX = /* glsl */ `
  ${COMMON}
  uniform highp sampler2D uBuildings;   // glow, born, from
  uniform vec2 uMarked;     // the slots under the pointer and chosen with the keyboard, -1 none
  in vec2 uvs, dim;
  in vec3 tint;
  in vec4 paint;            // kind, seed, lit, brand
  in float room;            // the building's index, -1 for the rest
  out vec2 vUv, vDim;
  out vec3 vColor, vNormal, vAt;
  out vec4 vPaint;
  out float vBusy;
  flat out float vHover;
  flat out uint vPick;
  void main() {
    mat4 model = modelMatrix;
    #ifdef USE_INSTANCING
      model = modelMatrix * instanceMatrix;
    #endif
    vec4 world = model * vec4(position, 1.0);
    vBusy = 0.0;
    vHover = 0.0;
    vPick = 0u;
    if (room >= 0.0) {
      int at = int(room + 0.5);
      vec4 state = texelFetch(uBuildings, ivec2(at % 256, at / 256), 0);
      // Rising, or growing to a new size, in steps.
      float k = uReduced > 0.5 ? 1.0 : clamp((uTime - state.g) / ${RISE_SECONDS.toFixed(1)}, 0.0, 1.0);
      world.y *= mix(state.b, 1.0, ceil(k * 9.0) / 9.0);
      vBusy = state.r;
      vHover = abs(room - uMarked.x) < 0.5 || abs(room - uMarked.y) < 0.5 ? 1.0 : 0.0;
      vPick = uint(at + 1);
    }
    vUv = uvs;
    vDim = dim;
    vColor = tint;
    vPaint = paint;
    vNormal = normalize(mat3(model) * normal);
    vAt = world.xyz * ${TILE.toFixed(1)};
    gl_Position = projectionMatrix * viewMatrix * world;
  }
`;

export const SURFACE_FRAGMENT = /* glsl */ `
  uniform float uTime, uBrand, uReduced;
  uniform vec3 uAmb, uLift, uLand, uSand, uWater, uRampA, uRampB, uRampC;
  in vec2 vUv, vDim;
  in vec3 vColor, vNormal, vAt;
  in vec4 vPaint;
  in float vBusy;
  flat in float vHover;
  layout(location = 0) out highp vec4 outColor;    // alpha: how much it glows
  layout(location = 1) out highp vec4 outNormal;

  float h1(vec3 p) { return fract(sin(dot(p, vec3(12.9898, 78.233, 37.719))) * 43758.5453); }
  // The Mentis look maps a colour's brightness onto a ramp from navy to pale blue.
  vec3 brand(vec3 c, float k) {
    float l = dot(c, vec3(0.3, 0.59, 0.11));
    vec3 ramp = l < 0.5 ? mix(uRampA, uRampB, l * 2.0) : mix(uRampB, uRampC, l * 2.0 - 1.0);
    return mix(c, ramp, uBrand * k);
  }

  void main() {
    int kind = int(vPaint.x + 0.5);
    float seed = vPaint.y, lit = vPaint.z, bk = vPaint.w, time = uReduced > 0.5 ? 0.0 : uTime;
    vec2 p = floor(vUv);
    vec3 c = vColor;
    float g = 0.0;
    if (kind >= ${KIND.brick}) {
      // Brickwork: a mortar line every third row, joints every sixth column, half a brick
      // over in every other course.
      kind -= ${KIND.brick};
      float course = floor(p.y / 3.0), along = p.x + mod(course, 2.0) * 3.0;
      c = mod(p.y, 3.0) < 1.0 || mod(along, 6.0) < 1.0
        ? mix(c * 0.72, vec3(0.8, 0.74, 0.7), 0.3)
        : c * (0.9 + 0.24 * h1(vec3(floor(along / 6.0), course, seed + 1.0)));
      // The mortar is the wall's only banding.
      seed = min(seed, 0.45);
    }
    if (kind == ${KIND.glass}) {
      // A glass front: panes between mullions.
      vec2 q = mod(p, vec2(6.0, 11.0)), id = floor(p / vec2(6.0, 11.0));
      float a = h1(vec3(id, seed + vNormal.x));
      c = brand(c, bk);
      if (q.x >= 1.0 && q.y >= 2.0) {
        if (a < lit * 0.55) { c = a < lit * 0.4 ? vec3(1.0, 0.9, 0.62) : vec3(0.62, 0.95, 0.95); g = 0.32; }
        else c = mix(vec3(0.2, 0.42, 0.66), vec3(0.5, 0.78, 0.92), step(0.5, fract((p.x + p.y) / 38.0 + seed)) * 0.45 + a * 0.25);
      }
    } else if (kind == ${KIND.wall} || kind == ${KIND.boards} || kind == ${KIND.upper}) {
      // A wall with windows; the ground floor has a door, boarded up while the room is paused.
      vec2 cell = vec2(8.0, 11.0), q = p - vec2(3.0, 5.0), id = floor(q / cell);
      q -= id * cell;
      float up = vDim.y - 1.0 - p.y;
      bool upper = kind == ${KIND.upper};
      if (seed > 0.45 && mod(p.y, 3.0) < 1.0) c *= 0.9;
      bool fits = id.x >= 0.0 && id.y >= 0.0 && (id.x + 1.0) * cell.x + 1.0 < vDim.x && (up > 16.0 || upper && up > 6.0);
      c = brand(c, bk);
      if (fits && q.x < 4.0 && q.y < 6.0) {
        float r = h1(vec3(id, seed)), tick = floor(time / 7.0 + r * 9.0);
        if (h1(vec3(id + tick * 0.37, seed + vNormal.x * 3.0 + vNormal.z)) < lit) {
          c = r < 0.4 ? vec3(1.0, 0.91, 0.63) : r < 0.65 ? vec3(1.0, 0.8, 0.4) : r < 0.88 ? vec3(0.62, 0.95, 0.95) : vec3(0.19, 0.94, 0.8);
          c *= q.y > 4.5 ? 0.82 : 1.0;
          g = 0.42;
        } else {
          c = brand(q.x < 1.0 || q.y < 1.0 ? vec3(0.5, 0.8, 0.95) : vec3(0.33, 0.62, 0.76), bk * 0.7);
        }
      } else if (fits && q.y < 7.0 && q.x < 5.0) c *= 1.28;
      if (!upper && up <= 16.0 && up >= 0.0) {
        float a = abs(p.x + 0.5 - floor(vDim.x * 0.5));
        if (a < 10.0 && up < 16.0) {
          if (kind == ${KIND.boards}) c = mod(up, 6.0) < 3.0 ? vec3(0.69, 0.48, 0.27) : vec3(0.35, 0.23, 0.13);
          else if (lit < 0.45) c = a < 0.8 ? vec3(0.08) : a > 8.0 || up > 14.0 ? vec3(0.8, 0.7, 0.45) : vec3(0.45, 0.24, 0.17);
          else if (a > 8.0 || up > 14.0) c = vec3(0.84, 0.87, 0.98);
          else { c = vec3(1.0, 0.9, 0.62); g = 0.85; }
        } else c *= up < 2.0 ? 0.6 : 0.86;
      }
      if (kind == ${KIND.boards} && up > 18.0 && p.y > 18.0 && (mod(p.x + p.y, 26.0) < 3.0 || mod(p.x - p.y + 400.0, 26.0) < 3.0)) { c = vec3(0.72, 0.53, 0.31); g = 0.0; }
      if (p.x < 1.0 || p.y < 1.0) c *= 1.25;
      if (p.x > vDim.x - 2.0) c *= 0.8;
    } else if (kind == ${KIND.roof}) {
      c = brand(c, bk) * (mod(p.x, 12.0) < 1.0 || mod(p.y, 12.0) < 1.0 ? 0.86 : 1.0);
      if (min(min(p.x, p.y), min(vDim.x - 1.0 - p.x, vDim.y - 1.0 - p.y)) < 2.0) c *= 1.35;
    } else if (kind == ${KIND.light}) {
      c *= vNormal.y > 0.5 ? 1.15 : abs(vNormal.x) > abs(vNormal.z) ? 0.78 : 1.0;
      g = lit;
    } else if (kind == ${KIND.vault}) {
      vec2 m = mod(p, vec2(16.0, 14.0));
      c *= (m.x < 1.0 || m.y < 1.0) ? 0.62 : ((m.x == 3.0 || m.x == 13.0) && (m.y == 3.0 || m.y == 11.0)) ? 1.7 : 1.0;
    } else if (kind == ${KIND.water}) {
      c = mod(p.x * 3.0 + p.y * 5.0 + floor(time * 5.0), 23.0) < 3.0 ? vec3(0.75, 0.97, 1.0) : vec3(0.2, 0.66, 0.86);
    } else if (kind == ${KIND.grass}) {
      // Broad patches, tufts and flowers.
      vec2 w = floor(vAt.xz), q = floor(w / 22.0);
      float a = h1(vec3(q, 3.0)), b = h1(vec3(floor(w / 2.0), 5.0));
      c = uLand * (a < 0.3 ? 0.9 : a > 0.75 ? 1.1 : 1.0);
      if (b < 0.05) c *= 0.8;
      else if (b > 0.975) c *= 1.25;
      if (b > 0.9965) {
        float f = h1(vec3(floor(w / 2.0), 9.0));
        c = f < 0.3 ? vec3(1.0, 0.82, 0.29) : f < 0.6 ? vec3(1.0, 0.54, 0.62) : f < 0.8 ? vec3(0.96) : vec3(0.19, 0.94, 0.8);
        g = 0.1;
      }
    } else if (kind == ${KIND.sand}) {
      c = uSand * (h1(vec3(floor(vAt.xz / 2.0), 2.0)) < 0.08 ? 0.9 : 1.0);
      if (vNormal.y < 0.5) c *= 0.8;
    } else if (kind == ${KIND.sea}) {
      // Broken lines of swell.
      vec2 w = floor(vAt.xz / 2.0);
      float t = floor(time * 3.0), line = mod(w.y + floor(sin(w.x * 0.11 + t * 0.12) * 3.0), 16.0);
      c = uWater;
      if (line < 1.0 && h1(vec3(floor(w.x / 9.0 + t * 0.15), floor(w.y / 16.0), 4.0)) < 0.34) c *= 1.35;
    } else c = brand(c, bk);
    // A busy room's lights burn brighter; the one under the pointer is picked out.
    if (g > 0.0) g = min(1.0, g * (1.0 + vBusy));
    float side = vNormal.y > 0.5 ? 1.08 : abs(vNormal.x) > abs(vNormal.z) ? 0.74 : 0.93;
    vec3 shaded = g >= 0.01 ? c : c * side * uAmb + uLift;
    outColor = vec4(shaded * (1.0 + 0.22 * vHover), g);
    outNormal = vec4(vNormal * 0.5 + 0.5, 1.0);
  }
`;

const ink = letter => INKS.indexOf(letter) + 1;

const ROBOT_SHAPE = /* glsl */ `
  const vec2 CELL = vec2(${CELL.w}.0, ${CELL.h}.0);
  const vec2 OPERATOR_CELL = vec2(${OPERATOR_CELL.w}.0, ${OPERATOR_CELL.h}.0);
  const float PAD = ${PAD}.0;
  uniform float uArtPixel;              // screen pixels to one art pixel of a figure
`;

export const SPRITE_VERTEX = /* glsl */ `
  ${COMMON}
  ${ROBOT_SHAPE}
  uniform float uYaw;         // the camera's
  uniform vec2 uFine;         // pixels of the screen it is drawn on
  in vec4 aPlace;   // x, y, z, index
  in vec4 aLook;    // kind + 16 * face pattern, flags, phase, heading
  in vec3 aColor;
  out vec2 vAt;             // texels within the cell, from its top left
  out float vDepth;
  flat out vec2 vCell;
  flat out vec4 vLook;
  flat out vec3 vColor;
  flat out float vHover;
  flat out uint vPick;
  void main() {
    float flags = aLook.y;
    float listening = flag(flags, 1.0), seated = flag(flags, 8.0), slumped = flag(flags, 16.0), walking = flag(flags, 32.0);
    // The card is laid out on the screen round the robot's feet, all at their depth, so it is
    // upright and its pixels are even wherever it stands.
    vec4 feet = viewMatrix * vec4(aPlace.xyz, 1.0);
    float depth = max(-feet.z, 0.01);
    // Which side shows: the way it heads against the way the camera looks.
    float rel = aLook.w - uYaw;
    float view = cos(rel) > 0.4 ? 0.0 : cos(rel) < -0.4 ? 2.0 : 1.0;
    float operator = flag(flags, 2.0), raised = flag(flags, 64.0), leader = flag(flags, 128.0), badge = flag(flags, 256.0), chief = flag(flags, 512.0), typing = flag(flags, ${TYPING}.0);
    float typingActive = seated * listening * (1.0 - slumped) * typing * (1.0 - leader * raised);
    float rate = ${TYPING_RATE_MIN.toFixed(1)} + fract(aLook.z) * ${TYPING_RATE_SPAN.toFixed(1)};
    float typingPose = uReduced > 0.5 ? ${TYPING_POSES[0]}.0 : ${TYPING_POSES[0]}.0 + mod(floor(ambient() * rate + fract(aLook.z) * ${TYPING_PHASE_SPREAD.toFixed(1)}), ${TYPING_POSES.length}.0);
    float pose = seated > 0.5 ? (typingActive > 0.5 ? typingPose : ${SEATED_POSE}.0) : walking > 0.5 ? 1.0 + mod(floor(ambient() * 5.0), 2.0) : 0.0;
    vec2 size = operator > 0.5 ? OPERATOR_CELL : CELL;
    // Where the picture starts in the atlas, in texels: a Leader's robot is in the rows with the
    // hat (at rest, or with the megaphone raised), a Chief of Staff's in the row with the headset and
    // clipboard, and a room admin's in the second block of columns with the police badge on its
    // chest. A Leader or Chief of Staff that is also an admin is in both.
    float propRow = chief > 0.5 ? 3.0 : leader * (1.0 + raised);
    vCell = operator > 0.5
      ? vec2((view * ${OPERATOR_POSES}.0 + pose) * OPERATOR_CELL.x, ${PROP_ROWS.length * KINDS}.0 * CELL.y + raised * OPERATOR_CELL.y)
      : vec2(view * ${POSES}.0 + pose, mod(aLook.x, 16.0) + propRow * ${KINDS}.0) * CELL + vec2(badge * ${BADGE_LEFT}.0, 0.0);
    // The side picture faces right; mirrored it faces left.
    float mirror = view == 1.0 && sin(rel) < 0.0 ? 1.0 : 0.0;
    vec2 q = vec2(position.x * size.x, position.y * size.y - PAD);
    // Slumped: leaning over, a little lower.
    if (slumped > 0.5) { float a = 0.5; q = vec2(q.x * cos(a) - q.y * sin(a), q.x * sin(a) + q.y * cos(a)); q.y -= 2.0; }
    float bob = typingActive > 0.5
      ? (uReduced > 0.5 ? 0.0 : abs(sin(ambient() * rate * ${TYPING_BOB_SCALE.toFixed(2)} + aLook.z * 6.283)) * ${TYPING_BOB_AMP.toFixed(2)})
      : listening * (1.0 - slumped) * abs(sin(ambient() * (walking > 0.5 ? 9.0 : 2.2) + aLook.z * 6.283)) * (walking > 0.5 ? 2.0 : 1.0);
    q.y += floor(bob + 0.5);
    vDepth = depth;
    vAt = vec2(mirror > 0.5 ? 0.5 - position.x : position.x + 0.5, 1.0 - position.y) * size;
    vLook = aLook;
    vColor = aColor;
    vHover = abs(aPlace.w - uHover.y) < 0.5 ? 1.0 : 0.0;
    vPick = (1u << 29) | uint(aPlace.w);
    gl_Position = projectionMatrix * vec4(feet.xy + q * uArtPixel / uPx, feet.z, 1.0);
    #ifndef PICK
      // The feet on a whole pixel of the screen.
      vec4 base = projectionMatrix * feet;
      if (base.w > 0.0) {
        vec2 half_ = uFine * 0.5;
        gl_Position.xy += (floor(base.xy / base.w * half_ + 0.5) / half_ - base.xy / base.w) * gl_Position.w;
      }
    #endif
  }
`;

export const SPRITE_FRAGMENT = /* glsl */ `
  ${COMMON}
  ${GLYPHS}
  ${ROBOT_SHAPE}
  uniform highp sampler2D uRobots, uDepth;
  uniform vec2 uClip, uFine;
  in vec2 vAt;
  in float vDepth;
  flat in vec2 vCell;
  flat in vec4 vLook;
  flat in vec3 vColor;
  flat in float vHover;
  #ifdef PICK
    flat in uint vPick;
  #endif
  layout(location = 0) out highp vec4 outColor;

  vec3 hex(int c) { return vec3((c >> 16) & 255, (c >> 8) & 255, c & 255) / 255.0; }
  // The light, middle and dark tone of a colour.
  vec3 tone(vec3 c, int which) {
    return which == 0 ? mix(c, vec3(1.0), 0.3) : which == 1 ? c : mix(c, hex(0x1a1c50), 0.38);
  }
  // The whole robot is in the agent's colour: the shell lighter than the body, the joints and
  // feet darker. The Operator's inks and the leaders' props (hat, megaphone, badge) come after the
  // robots' and keep their own colours.
  const int FIXED_INKS[${FIXED_INKS.length}] = int[](${FIXED_INKS.map(([, c]) => c).join(', ')});
  vec3 inkColor(int k) {
    if (k > ${INKS.length}) return hex(FIXED_INKS[k - ${INKS.length + 1}]);
    vec3 navy = hex(0x1a1c50);
    if (k <= ${ink('j')}) return tone(mix(vColor, vec3(1.0), 0.2), k - ${ink('h')});
    if (k <= ${ink('u')}) return tone(vColor, k - ${ink('t')});
    if (k <= ${ink('q')}) return tone(mix(vColor, navy, 0.5), k - ${ink('p')});
    if (k == ${ink('V')} || k == ${ink('v')}) return hex(0x0c1030);
    if (k == ${ink('E')}) return hex(0x5cffe0);
    if (k == ${ink('W')}) return hex(0xf4fffc);
    if (k == ${ink('A')}) return mix(vColor, vec3(1.0), 0.5);
    if (k == ${ink('B')}) return mix(vColor, navy, 0.68);
    if (k == ${ink('M')}) return mix(vColor, vec3(1.0), 0.75);
    if (k == ${ink('S')}) return hex(0x24507a);
    return hex(0x0c1030);
  }
  // The face screen is the agent's avatar card (robots.js, faceColour): a pixel of the pattern in
  // the avatar colour, the rest in its tile, the colour at ${AVATAR_TILE_PERCENT}% rounded down.
  // mark is the atlas's A channel there, pattern the avatar's 15 bits.
  vec3 faceColour(int mark, int pattern) {
    if (mark < ${FACE_FRAME} && (pattern >> (mark - 1) & 1) == 1) return vColor;
    return floor((round(vColor * 255.0) * ${AVATAR_TILE_PERCENT}.0 + 0.5) / 100.0) / 255.0;
  }

  void main() {
    float flags = vLook.y;
    float listening = flag(flags, 1.0), operator = flag(flags, 2.0), shared = flag(flags, 4.0), slumped = flag(flags, 16.0);
    vec2 size = operator > 0.5 ? OPERATOR_CELL : CELL;
    ivec2 cell = ivec2(vCell);
    #ifndef PICK
      // Listening agents are bright; the others dim; shared names flicker.
      float t = ambient();
      float bright = listening > 0.5 || operator > 0.5 ? 1.0 : 0.8;
      if (shared > 0.5 && step(0.6, fract(t * 3.0 + vLook.z)) > 0.5) bright *= 0.55;
      if (slumped > 0.5) bright *= 0.9;
      // Asleep: a "z" drifting up and away.
      float rise = fract(t * 0.35 + vLook.z);
      bool asleep = listening < 0.5 && operator < 0.5 && rise < 0.8;
    #endif
    // A screen pixel's footprint on the picture, in texels. A figure is seldom a whole number of
    // screen pixels to a texel, so a pixel shows the mean of what is under it, taken at 4x4 points
    // of its footprint, or at one where they all fall in the same texel.
    float foot = 1.0 / uArtPixel;
    int n = floor(vAt - foot * 0.375) == floor(vAt + foot * 0.375) ? 1 : 4;
    vec3 color = vec3(0.0), halo = vec3(0.0);
    int covered = 0, shadow = 0, held = 0;
    for (int i = 0; i < n; i++) for (int j = 0; j < n; j++) {
      vec2 p = vAt + ((vec2(i, j) + 0.5) / float(n) - 0.5) * foot;
      if (any(lessThan(p, vec2(0.0))) || any(greaterThanEqual(p, size))) continue;
      vec4 texel = texelFetch(uRobots, cell + ivec2(p), 0);
      int k = int(texel.r * 255.0 + 0.5);
      // On the face screen, the agent's avatar.
      int face = int(texel.a * 255.0 + 0.5);
      #ifdef PICK
        if (k > 0 && k != ${ink('S')}) covered++;
      #else
        if (asleep && glyph(Z, (vec2(p.x, CELL.y - p.y) - vec2(CELL.x * 0.5 + 6.0, CELL.y - PAD - 10.0 + rise * 6.0)) / 10.0) > 0.5) {
          color += vec3(0.86, 0.9, 1.0);
          covered++;
        } else if (k > 0) {
          color += (face > 0 ? faceColour(face, int(vLook.x) / 16) : inkColor(k)) * bright * (1.0 + 0.25 * vHover);
          covered++;
          if (k == ${ink('S')}) shadow++;
          // A prop's pixel, its outline too, is marked by a full blue with no glow.
          if (texel.g == 0.0 && texel.b == 1.0) held++;
        }
        if (texel.g > 0.0) halo += inkColor(int(texel.b * 255.0 + 0.5)) * texel.g * 0.5 * bright;
      #endif
    }
    // A hard edge: a pixel is the figure's where the figure covers half of it or more.
    bool solid = covered * 2 >= n * n;
    #ifdef PICK
      if (!solid) discard;
      outColor = vec4(uvec4(vPick, vPick >> 8, vPick >> 16, vPick >> 24) & 255u) / 255.0;
    #else
      if (!solid && halo == vec3(0.0)) discard;
      // Hidden by whatever the world drew nearer.
      float d = texelFetch(uDepth, ivec2(gl_FragCoord.xy / uFine * vec2(textureSize(uDepth, 0))), 0).r;
      // The shadow lies on the ground, which is a little nearer than the feet below them. A
      // lead's hat and megaphone are held up over the back of its chair and the table's edge; an
      // admin's badge is on its chest and is hidden where the chest is.
      float slack = shadow * 2 > covered ? 1.5 : held * 2 >= covered ? ${PROP_SLACK.toFixed(1)} : 0.5;
      if (vDepth > uClip.x + d * (uClip.y - uClip.x) + slack) discard;
      // A halo only adds light and hides nothing behind it.
      gl_FragDepth = solid ? gl_FragCoord.z : 0.999999;
      outColor = vec4((solid ? color / float(covered) : vec3(0.0)) + halo / float(n * n), solid ? 1.0 : 0.0);
    #endif
  }
`;

// ── Effects: sparks, paper planes, bells, rings, icons ──────────────────────
// Kinds: 0 spark (speaker to building), 1 paper plane (agent to agent), 2 ring on the ground,
// 3 bell over a building.

export const FX_VERTEX = /* glsl */ `
  ${COMMON}
  in vec4 aFrom;    // x, y, z, start (s)
  in vec4 aTo;      // x, y, z, duration (s)
  in vec4 aKind;    // kind, arc height, size, seed
  in vec3 aColor;
  out vec2 vUv;
  flat out vec4 vKind;
  flat out vec3 vColor;
  flat out float vAge, vDist;
  void main() {
    float kind = aKind.x;
    float age = aTo.w > 0.0 ? (uTime - aFrom.w) / aTo.w : 0.5;
    vAge = age;
    vKind = aKind;
    vColor = aColor;
    vUv = position.xy;
    if (age < 0.0 || age > 1.0) { gl_Position = vec4(2.0, 2.0, 2.0, 1.0); return; }
    float e = age * age * (3.0 - 2.0 * age);
    vec3 at = mix(aFrom.xyz, aTo.xyz, kind < 1.5 ? e : 0.0) + vec3(0.0, aKind.y * 4.0 * e * (1.0 - e), 0.0);
    vDist = -(viewMatrix * vec4(at, 1.0)).z;
    if (kind > 1.5 && kind < 2.5) {
      // A ring flat on the ground, growing.
      float r = aKind.z * (0.3 + 0.7 * age);
      vec3 p = at + vec3(position.x * r, 0.03, position.y * r);
      gl_Position = projectionMatrix * viewMatrix * vec4(p, 1.0);
      return;
    }
    float px = uPx;
    float size = max(aKind.z, (kind < 0.5 ? 6.0 : 12.0) / px);
    vec4 view = viewMatrix * vec4(at, 1.0);
    vec2 corner = position.xy;
    if (kind > 2.5 && kind < 3.5) {
      // The bell swings.
      float a = sin(uTime * 14.0) * 0.45 * (1.0 - age);
      corner = vec2(corner.x * cos(a) - corner.y * sin(a), corner.x * sin(a) + corner.y * cos(a));
    }
    if (kind > 0.5 && kind < 1.5) {
      // A paper plane points along its flight, on screen.
      vec4 ahead = projectionMatrix * viewMatrix * vec4(mix(aFrom.xyz, aTo.xyz, min(1.0, e + 0.02)) + vec3(0.0, aKind.y * 4.0 * min(1.0, e + 0.02) * (1.0 - min(1.0, e + 0.02)), 0.0), 1.0);
      vec4 here = projectionMatrix * view;
      vec2 dir = normalize(ahead.xy / ahead.w - here.xy / here.w + 1e-5);
      corner = vec2(corner.x * dir.x - corner.y * dir.y, corner.x * dir.y + corner.y * dir.x);
    }
    view.xy += corner * size * 0.5;
    gl_Position = snap(projectionMatrix * view);
  }
`;

export const FX_FRAGMENT = /* glsl */ `
  ${COMMON}
  ${GLYPHS}
  uniform highp sampler2D uDepth;
  uniform vec2 uClip, uFine;
  in vec2 vUv;
  flat in vec4 vKind;
  flat in vec3 vColor;
  flat in float vAge, vDist;
  layout(location = 0) out highp vec4 outColor;
  void main() {
    // Hidden by whatever the world drew nearer.
    float d = texelFetch(uDepth, ivec2(gl_FragCoord.xy / uFine * vec2(textureSize(uDepth, 0))), 0).r;
    if (vDist > uClip.x + d * (uClip.y - uClip.x) + 0.6) discard;
    float kind = vKind.x;
    vec2 uv = vUv * 0.5 + 0.5;
    float a = 0.0;
    vec3 color = vColor;
    if (kind < 0.5) {
      // A spark: a bright diamond with a soft halo.
      float d = abs(vUv.x) + abs(vUv.y);
      a = step(d, 0.45) + exp(-d * d * 6.0) * 0.5;
      color = mix(vColor, vec3(1.0), step(d, 0.2)) * 2.4;
      a *= 1.0 - smoothstep(0.85, 1.0, vAge);
    } else if (kind < 1.5) {
      a = glyph(PLANE, uv);
      color = mix(vec3(0.95, 0.97, 1.0), vColor, step(0.5, uv.y) * 0.25) * 1.4;
    } else if (kind < 2.5) {
      float r = length(vUv);
      a = step(abs(r - 0.9), 0.08) * (1.0 - vAge);
      color = vColor * 2.0;
    } else {
      a = glyph(BELL, uv);
      color = vec3(1.0, 0.78, 0.2) * (1.6 + 0.6 * sin(uTime * 20.0));
      a *= 1.0 - smoothstep(0.85, 1.0, vAge);
    }
    if (a < 0.02) discard;
    a = clamp(a, 0.0, 1.0);
    outColor = vec4(color * a, a);
  }
`;

// ── The finished picture ───────────────────────────────────────────────────

export const SCREEN_VERTEX = /* glsl */ `
  out vec2 vUv;
  void main() { vUv = position.xy * 0.5 + 0.5; gl_Position = vec4(position.xy, 0.0, 1.0); }
`;

export const POST_FRAGMENT = /* glsl */ `
  uniform sampler2D uColor, uNormals, uDepth;
  uniform vec2 uTexel;
  uniform float uGlow, uStars;
  uniform float uDeep;      // art units from the near plane to the far one
  uniform vec3 uSkyA, uSkyB;
  in vec2 vUv;
  layout(location = 0) out highp vec4 outColor;
  float depth(vec2 o) { return texture(uDepth, vUv + o * uTexel).r; }
  vec3 face(vec2 o) { return texture(uNormals, vUv + o * uTexel).rgb; }
  float bayer(vec2 p) {
    p = mod(p, 4.0);
    float a = mod(p.x, 2.0), b = mod(p.y, 2.0), c = floor(p.x / 2.0), d = floor(p.y / 2.0);
    return (4.0 * mod(2.0 * a + 3.0 * b, 4.0) + mod(2.0 * c + 3.0 * d, 4.0)) / 16.0;
  }
  void main() {
    vec2 px = floor(vUv / uTexel);
    float d = depth(vec2(0.0));
    vec4 t = texture(uColor, vUv);
    vec3 c = t.rgb;
    if (d >= 1.0) {
      // The sky in hard steps, with a few stars in the dark looks.
      c = mix(uSkyB, uSkyA, floor((vUv.y + (bayer(px) - 0.5) * 0.05) * 9.0) / 8.0);
      vec2 s = floor(px / 2.0);
      if (uStars > 0.5 && fract(sin(dot(s, vec2(12.98, 78.2))) * 43758.5) > 0.9985) c = vec3(0.85, 0.95, 1.0);
    } else {
      // A dark line round what stands before something else, a light one along a corner.
      float step_ = max(depth(vec2(1, 0)) + depth(vec2(-1, 0)) - 2.0 * d, depth(vec2(0, 1)) + depth(vec2(0, -1)) - 2.0 * d) * uDeep;
      vec3 n = face(vec2(0.0));
      float turn = max(distance(n, face(vec2(1, 0))), distance(n, face(vec2(0, -1))));
      if (step_ > 9.0) c *= t.a > 0.05 ? 0.8 : 0.42;
      else if (turn > 0.25 && t.a < 0.05) c = min(c * 1.4 + 0.03, vec3(1.0));
    }
    // What shines spills round it.
    vec3 spill = vec3(0.0);
    for (int i = 0; i < 20; i++) {
      float a = float(i) * 2.4, r = 1.5 + float(i) * 0.62;
      vec4 s = texture(uColor, vUv + vec2(cos(a), sin(a)) * r * uTexel);
      spill += s.rgb * s.a * (1.0 - float(i) / 22.0);
    }
    c += floor(spill * uGlow * 0.17 * 18.0 + bayer(px)) / 18.0 * (1.0 - t.a * 0.8);
    // Dithered 15-bit colour.
    c = floor(c * 31.0 + bayer(px)) / 31.0;
    outColor = vec4(c, 1.0);
  }
`;
