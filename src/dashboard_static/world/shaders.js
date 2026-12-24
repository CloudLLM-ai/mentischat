// GLSL of the World view (WebGL2, GLSL ES 3.00). The sky, the bloom passes, the output with
// its CRT mode (whole-pixel corners, dithered 15-bit colour) and the picking output come from
// the MentisDB dashboard's 3D memory view; the island, the buildings, the sprites and the
// effects are the World's own. Every colour is in linear light.

const COMMON = /* glsl */ `
  uniform float uPx;        // pixels per world unit at distance 1
  uniform float uPixelRatio;
  uniform float uTime;      // seconds since the view opened
  uniform vec2 uHover;      // building and agent under the pointer, -1 none
  uniform float uFocus;     // building chosen with the keyboard, -1 none
  uniform vec2 uFog;        // start, end
  uniform float uRetro;     // 1 while the CRT is on
  uniform float uReduced;   // 1 with reduced motion: nothing moves on its own
  uniform vec2 uScreen;     // drawn pixels
  uniform float uMode;      // 0 the island, 1 a room's hall
  uniform float uSpriteScale;

  // Whole-pixel corners, as on hardware without subpixel precision.
  vec4 snap(vec4 clip) {
    if (uRetro < 0.5 || clip.w <= 0.0) return clip;
    vec2 half_ = uScreen * 0.5;
    return vec4(floor(clip.xy / clip.w * half_ + 0.5) / half_ * clip.w, clip.zw);
  }
  float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
  float flag(float flags, float bit) { return mod(floor(flags / bit), 2.0); }
  float ambient() { return uReduced > 0.5 ? 0.0 : uTime; }
`;

const SKY = /* glsl */ `
  // The dashboard's banded sky: blue at the horizon, in hard steps to navy.
  vec3 sky(vec3 dir) {
    float up = floor(clamp(dir.y / 0.42, 0.0, 1.0) * 7.0 + 0.5) / 7.0;
    float down = floor(clamp(-dir.y / 0.30, 0.0, 1.0) * 6.0 + 0.5) / 6.0;
    vec3 horizon = vec3(0.0075, 0.0225, 0.1100);
    if (uMode > 0.5) horizon = vec3(0.006, 0.004, 0.012);
    return dir.y > 0.0 ? mix(horizon, vec3(0.0018, 0.0030, 0.0160), up) : mix(horizon, vec3(0.0024, 0.0042, 0.0210), down);
  }
  float fogAmount(float d) { return smoothstep(uFog.x, uFog.y, d); }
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
  const uint LOCK[8] = uint[8](0x3Cu, 0x42u, 0x42u, 0xFFu, 0xE7u, 0xE7u, 0xFFu, 0x7Eu);
  const uint BELL[8] = uint[8](0x18u, 0x3Cu, 0x7Eu, 0x7Eu, 0x7Eu, 0xFFu, 0xFFu, 0x18u);
  const uint SHIELD[8] = uint[8](0xFFu, 0xC3u, 0xDBu, 0xDBu, 0xC3u, 0x66u, 0x3Cu, 0x18u);
  const uint BOARD[8] = uint[8](0x00u, 0xFFu, 0x81u, 0xBDu, 0x81u, 0xFFu, 0x24u, 0x24u);
  const uint PLANE[8] = uint[8](0x00u, 0x80u, 0xE0u, 0x78u, 0x3Fu, 0x78u, 0xE0u, 0x80u);
  const uint Z[8] = uint[8](0x00u, 0x7Eu, 0x06u, 0x0Cu, 0x18u, 0x30u, 0x7Eu, 0x00u);
  float glyph(uint rows[8], vec2 uv) {
    if (uv.x < 0.0 || uv.y < 0.0 || uv.x >= 1.0 || uv.y >= 1.0) return 0.0;
    int x = int(uv.x * 8.0), y = 7 - int(uv.y * 8.0);
    return float((rows[y] >> uint(7 - x)) & 1u);
  }
`;

// ── The island floor (and the hall's floor) ─────────────────────────────────

export const FLOOR_VERTEX = /* glsl */ `
  uniform float uRange;
  uniform vec3 uCenter;
  out vec3 vWorld;
  void main() {
    vWorld = vec3(position.x * uRange + uCenter.x, 0.0, position.y * uRange + uCenter.z);
    gl_Position = projectionMatrix * viewMatrix * vec4(vWorld, 1.0);
  }
`;

export const FLOOR_FRAGMENT = /* glsl */ `
  ${COMMON}
  ${SKY}
  uniform float uIsland;    // radius of the land, or half the hall's side
  uniform float uPlaza;
  uniform vec3 uCarpet;     // colour of the hall's carpet
  in vec3 vWorld;
  layout(location = 0) out highp vec4 outColor;
  void main() {
    vec2 p = vWorld.xz;
    vec2 tile = floor(p);
    vec2 f = fract(p);
    float checker = mod(tile.x + tile.y, 2.0);
    float dist = distance(cameraPosition, vWorld);
    // Lines between tiles, fading when they get thinner than a pixel.
    vec2 w = fwidth(p);
    vec2 edge = smoothstep(vec2(0.0), w * 1.5, f) * smoothstep(vec2(0.0), w * 1.5, 1.0 - f);
    float grid = 1.0 - min(edge.x, edge.y);
    grid *= 1.0 - smoothstep(0.08, 0.3, max(w.x, w.y));
    vec3 color;
    if (uMode > 0.5) {
      // The hall: stone flags inside the walls, a round carpet under the table.
      float inside = step(max(abs(p.x), abs(p.y)), uIsland);
      vec3 stone = mix(vec3(0.050, 0.040, 0.075), vec3(0.070, 0.058, 0.100), checker);
      stone *= 0.85 + 0.3 * hash(tile);
      float r = length(p);
      float carpet = step(r, uPlaza);
      float rim = step(uPlaza - 0.35, r) * carpet;
      color = mix(stone, uCarpet * (0.55 + 0.1 * checker), carpet);
      color = mix(color, vec3(0.55, 0.40, 0.08), rim);
      color *= 1.0 - grid * 0.35;
      color = mix(vec3(0.004, 0.003, 0.010), color, inside);
    } else {
      // A pixel coastline: each tile is land when its centre is inside a wobbly circle.
      float wobble = (hash(tile * 0.37) - 0.5) * 2.2 + sin(atan(tile.y + 0.5, tile.x + 0.5) * 5.0) * 1.1;
      float d = length(tile + 0.5) - wobble;
      float land = step(d, uIsland);
      float sand = land * step(uIsland - 1.6, d);
      float plaza = step(length(tile + 0.5), uPlaza);
      vec3 grass = mix(vec3(0.030, 0.140, 0.040), vec3(0.040, 0.175, 0.050), checker);
      float flower = step(0.965, hash(tile + 17.0)) * step(abs(f.x - 0.5), 0.12) * step(abs(f.y - 0.5), 0.12);
      grass += vec3(0.5, 0.35, 0.05) * flower;
      vec3 stone = mix(vec3(0.20, 0.18, 0.14), vec3(0.25, 0.22, 0.17), checker);
      vec3 sandColor = mix(vec3(0.42, 0.33, 0.15), vec3(0.47, 0.37, 0.17), checker);
      // Water: deep blue with drifting light lines, in steps.
      float wave = step(0.92, fract(p.y * 0.25 + sin(p.x * 0.35 + ambient() * 0.6) * 0.35 + ambient() * 0.05));
      vec3 water = mix(vec3(0.004, 0.020, 0.090), vec3(0.006, 0.028, 0.120), checker) + vec3(0.03, 0.08, 0.20) * wave * 0.5;
      float shore = (1.0 - land) * step(d, uIsland + 1.2);
      water = mix(water, vec3(0.05, 0.16, 0.30), shore * 0.6);
      color = land > 0.5 ? (plaza > 0.5 ? stone : (sand > 0.5 ? sandColor : grass)) : water;
      color *= 1.0 - grid * (land > 0.5 ? 0.30 : 0.10);
    }
    vec3 ray = normalize(vWorld - cameraPosition);
    color = mix(color, sky(ray), fogAmount(dist));
    outColor = vec4(color, 1.0);
  }
`;

export const SKY_VERTEX = /* glsl */ `
  out vec3 vRay;
  void main() {
    vec4 far = inverse(projectionMatrix) * vec4(position.xy, 1.0, 1.0);
    vRay = transpose(mat3(viewMatrix)) * (far.xyz / far.w);
    gl_Position = vec4(position.xy, 1.0, 1.0);
  }
`;

export const SKY_FRAGMENT = /* glsl */ `
  uniform vec2 uFog;
  uniform float uMode;
  ${SKY}
  in vec3 vRay;
  layout(location = 0) out highp vec4 outColor;
  float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
  void main() {
    vec3 ray = normalize(vRay);
    vec3 color = sky(ray);
    // A few square stars above the horizon.
    vec2 cell = vec2(atan(ray.z, ray.x) * 40.0, ray.y * 40.0), at = fract(cell) - 0.5;
    float pick = hash(floor(cell));
    float star = step(0.955, pick) * step(max(abs(at.x), abs(at.y)), 0.05) * step(0.06, ray.y) * (1.0 - uMode);
    outColor = vec4(color + vec3(0.35, 0.55, 0.9) * star * (pick - 0.93) * 12.0, 1.0);
  }
`;

// ── Buildings: one per room ─────────────────────────────────────────────────
// Flags: 1 private, 2 paused, 4 secure, 8 has members, 16 roof (this instance is the roof),
// 32 prop (a plain block of the hall: wall, table, bench).

export const BUILDING_VERTEX = /* glsl */ `
  ${COMMON}
  in vec4 aPlace;   // x, z, side, height
  in vec3 aColor;
  in vec4 aState;   // glow 0..1, flags, phase, index
  out vec3 vLocal, vWorld;
  flat out vec3 vNormal, vHalf, vColor;
  flat out vec4 vState;
  flat out float vHover;
  flat out uint vPick;
  void main() {
    float roof = flag(aState.y, 16.0), prop = flag(aState.y, 32.0);
    // A prop (a block of a hall) carries its depth in aState.z; a building is square.
    float depth = prop > 0.5 ? aState.z : aPlace.z;
    vHalf = vec3(aPlace.z * 0.5, aPlace.w * 0.5, depth * 0.5);
    vec3 base = vec3(aPlace.x, 0.0, aPlace.y);
    vec3 p;
    if (roof > 0.5) {
      // A pyramid on top: the geometry's apex is at y = 1, its base a unit square at y = 0.
      float secure = flag(aState.y, 4.0);
      float rise = aPlace.z * mix(0.42, 0.06, secure);
      p = vec3(position.x * (aPlace.z + 0.5), aPlace.w + position.y * rise, position.z * (aPlace.z + 0.5));
      vLocal = p - vec3(0.0, aPlace.w, 0.0);
    } else {
      p = vec3(position.x * aPlace.z, (position.y + 0.5) * aPlace.w, position.z * depth);
      vLocal = position * 2.0 * vHalf;
    }
    vHover = (abs(aState.w - uHover.x) < 0.5 || abs(aState.w - uFocus) < 0.5) ? 1.0 : 0.0;
    vWorld = base + p;
    vNormal = normal;
    vColor = aColor;
    vState = aState;
    vPick = uint(aState.w) + 1u;
    gl_Position = projectionMatrix * viewMatrix * vec4(vWorld, 1.0);
    #ifndef PICK
      gl_Position = snap(gl_Position);
    #endif
  }
`;

export const BUILDING_FRAGMENT = /* glsl */ `
  ${COMMON}
  ${SKY}
  in vec3 vLocal, vWorld;
  flat in vec3 vNormal, vHalf, vColor;
  flat in vec4 vState;
  flat in float vHover;
  layout(location = 0) out highp vec4 outColor;

  void main() {
    float glow = vState.x, flags = vState.y;
    float isPrivate = flag(flags, 1.0), paused = flag(flags, 2.0), secure = flag(flags, 4.0);
    float roof = flag(flags, 16.0), prop = flag(flags, 32.0);
    vec3 toCamera = cameraPosition - vWorld;
    float dist = length(toCamera);
    // Light from the upper left, one flat tone per face.
    vec3 n = normalize(vNormal);
    float tone = n.y > 0.5 ? 1.0 : n.y < -0.5 ? 0.2 : abs(n.z) > 0.5 ? (n.z > 0.0 ? 0.62 : 0.4) : (n.x < 0.0 ? 0.52 : 0.34);
    vec3 color;
    float pulse = 0.65 + 0.35 * sin(ambient() * (2.0 + glow * 4.0) + vState.z * 6.283);
    if (prop > 0.5) {
      vec3 toEdge = vHalf - abs(vLocal) + abs(n) * 1e3;
      float e = min(toEdge.x, min(toEdge.y, toEdge.z));
      float line = 1.0 - smoothstep(0.03, 0.03 + fwidth(e) * 1.5, e);
      color = vColor * tone * (1.0 - 0.45 * line);
    } else if (roof > 0.5) {
      vec3 hue = secure > 0.5 ? vec3(0.16, 0.17, 0.20) : vColor;
      // Shingles: rows of darker lines.
      float rows = step(0.82, fract(vLocal.y * 3.0 + 0.5 * step(0.5, fract(vLocal.x * 1.5))));
      color = hue * (0.35 + 0.65 * tone) * (1.0 - 0.25 * rows);
      color *= mix(0.55, 1.0, paused > 0.5 ? 0.3 : 1.0);
    } else {
      vec3 wall = secure > 0.5 ? vec3(0.22, 0.24, 0.28) : mix(vec3(0.30, 0.27, 0.24), vColor, 0.18);
      vec3 toEdge = vHalf - abs(vLocal) + abs(n) * 1e3;
      float e = min(toEdge.x, min(toEdge.y, toEdge.z));
      float line = 1.0 - smoothstep(0.05, 0.05 + fwidth(e) * 1.5, e);
      // Bricks on stone walls, rivets on a vault.
      vec2 face = abs(n.z) > 0.5 ? vLocal.xy : vLocal.zy;
      vec2 brick = vec2(face.x * 2.0 + 0.5 * step(0.5, fract(face.y * 2.5)), face.y * 2.5);
      float mortar = step(0.9, fract(brick.x)) + step(0.86, fract(brick.y));
      float rivet = secure * step(length(fract(face * 1.5) - 0.5), 0.09);
      color = wall * tone * (1.0 - 0.18 * min(mortar, 1.0)) + rivet * 0.08;
      color = mix(color, wall * 0.25, line * 0.8);
      float side = abs(n.y) < 0.5 ? 1.0 : 0.0;
      // Windows on every wall: lit by traffic, dark when the room is quiet or paused.
      vec2 win = vec2(fract(face.x * 0.8 + 0.5), face.y);
      float windows = side * (1.0 - secure) * step(abs(win.x - 0.5), 0.16) * step(abs(face.y - vHalf.y * 1.25), 0.22) * step(0.9, vHalf.y);
      float lit = clamp(glow, 0.0, 1.0) * (1.0 - paused);
      color = mix(color, vec3(0.02, 0.02, 0.04) + vec3(1.0, 0.72, 0.25) * lit * pulse * 1.6, windows);
      // The front (toward +z) has the door.
      float front = step(0.5, n.z);
      vec2 d = vec2(vLocal.x, vLocal.y + vHalf.y);
      float doorW = clamp(vHalf.x * 0.32, 0.32, 0.7), doorH = min(1.25, vHalf.y * 1.2);
      float door = front * step(abs(d.x), doorW) * step(d.y, doorH);
      if (secure > 0.5) {
        // A vault: a round steel door with a dial, never a window.
        vec2 c = vec2(d.x, d.y - doorH * 0.6);
        float r = length(c);
        float ring = front * step(r, doorW * 1.25) * step(doorW * 1.0, r);
        float spokes = front * step(r, doorW * 0.95) * step(abs(sin(atan(c.y, c.x) * 3.0 + ambient() * 0.3 * glow)), 0.12);
        float hub = front * step(r, doorW * 0.25);
        color = mix(color, vec3(0.45, 0.48, 0.55), ring + hub);
        color = mix(color, vec3(0.30, 0.32, 0.38), spokes);
        color += vec3(0.25, 0.7, 1.0) * hub * glow * pulse * 0.8;
      } else if (paused > 0.5) {
        // Boarded up: two planks across a closed door.
        float plank = step(abs(d.y - doorH * 0.35 - d.x * 0.5), 0.09) + step(abs(d.y - doorH * 0.7 + d.x * 0.5), 0.09);
        color = mix(color, vec3(0.10, 0.06, 0.03), door);
        color = mix(color, vec3(0.42, 0.27, 0.12), door * min(plank, 1.0));
      } else if (isPrivate > 0.5) {
        // Private: a closed wooden door with a gold handle.
        float handle = step(length(d - vec2(doorW * 0.55, doorH * 0.5)), 0.07);
        color = mix(color, vec3(0.28, 0.16, 0.07) * (0.8 + 0.2 * step(0.5, fract(d.x * 4.0))), door);
        color = mix(color, vec3(1.0, 0.75, 0.2), door * handle);
      } else {
        // Public: the door stands open on a warm, busy hall.
        color = mix(color, vec3(0.03, 0.015, 0.01) + vec3(1.0, 0.55, 0.18) * (0.15 + 0.85 * glow) * pulse, door);
      }
    }
    // Quiet rooms dim, busy ones glow.
    float awake = prop > 0.5 ? 1.0 : mix(0.55, 1.0, clamp(glow * 2.0 + 0.25, 0.0, 1.0));
    color *= awake;
    color += vColor * vHover * 0.18 * (1.0 - prop);
    color = mix(color, sky(-toCamera / dist), fogAmount(dist));
    outColor = vec4(color, 1.0);
  }
`;

// ── Sprites: agents ──────────────────────────────────────────────────────────
// A sprite is 7 by 21 pixels: legs and tunic in rows 0-7, the avatar's head in rows 8-14 (a
// 7x7 tile from the atlas: the 5x5 face on its tile colour, as on the dashboard page), a crown
// or a "Zzz" above. Flags: 1 listening, 2 operator, 4 shared, 8 seated, 16 slumped, 32 walking.

const SPRITE_SHAPE = /* glsl */ `
  const vec2 SPRITE = vec2(0.7, 2.1);
`;

export const SPRITE_VERTEX = /* glsl */ `
  ${COMMON}
  ${SPRITE_SHAPE}
  in vec4 aPlace;   // x, y, z, index
  in vec4 aLook;    // atlas cell, flags, phase, unused
  in vec3 aColor;
  out vec2 vUv;
  flat out vec4 vLook;
  flat out vec3 vColor;
  flat out float vHover, vDist;
  flat out uint vPick;
  void main() {
    vec3 center = aPlace.xyz;
    float flags = aLook.y;
    float listening = flag(flags, 1.0), slumped = flag(flags, 16.0), walking = flag(flags, 32.0);
    float dist = distance(cameraPosition, center);
    float px = uPx / max(dist, 0.01);
    // From afar a sprite keeps at least a few pixels, so a crowd still reads.
    float grow = max(uSpriteScale, 9.0 / max(px * SPRITE.x, 0.001));
    vec2 size = SPRITE * grow;
    vec3 right = normalize(vec3(viewMatrix[0][0], 0.0, viewMatrix[2][0]));
    vec2 q = vec2(position.x, position.y);
    // Slumped: leaning over, a little lower.
    if (slumped > 0.5) { float a = 0.5; q = vec2(q.x * cos(a) - q.y * sin(a), q.x * sin(a) + q.y * cos(a)); q.y -= 0.12; }
    float t = ambient();
    float bob = listening * (1.0 - slumped) * abs(sin(t * (walking > 0.5 ? 9.0 : 2.2) + aLook.z * 6.283)) * (walking > 0.5 ? 0.12 : 0.04);
    vec3 p = center + right * q.x * size.x + vec3(0.0, q.y * size.y + bob, 0.0);
    vUv = position.xy + vec2(0.5, 0.0);
    vLook = aLook;
    vColor = aColor;
    vHover = abs(aPlace.w - uHover.y) < 0.5 ? 1.0 : 0.0;
    vDist = dist;
    vPick = (1u << 29) | uint(aPlace.w);
    gl_Position = projectionMatrix * viewMatrix * vec4(p, 1.0);
    #ifndef PICK
      gl_Position = snap(gl_Position);
    #endif
  }
`;

export const SPRITE_FRAGMENT = /* glsl */ `
  ${COMMON}
  ${SKY}
  ${GLYPHS}
  uniform sampler2D uAtlas;
  uniform vec2 uAtlasCells; // cells across, cells down
  in vec2 vUv;
  flat in vec4 vLook;
  flat in vec3 vColor;
  flat in float vHover, vDist;
  #ifdef PICK
    flat in uint vPick;
  #endif
  layout(location = 0) out highp vec4 outColor;
  void main() {
    float flags = vLook.y;
    float listening = flag(flags, 1.0), operator = flag(flags, 2.0), shared = flag(flags, 4.0);
    float seated = flag(flags, 8.0), slumped = flag(flags, 16.0);
    vec2 px = floor(vUv * vec2(7.0, 21.0));
    vec3 color;
    float solid = 0.0;
    float t = ambient();
    if (px.y < 8.0) {
      // Body: a tunic in the avatar's colour, a belt, two legs (hidden when seated).
      float torso = step(1.0, px.x) * step(px.x, 5.0) * step(3.0, px.y);
      float arms = step(2.0, px.y) * step(px.y, 6.0) * (step(abs(px.x - 0.0), 0.5) + step(abs(px.x - 6.0), 0.5));
      float legs = (1.0 - seated) * step(px.y, 2.0) * (step(abs(px.x - 2.0), 0.5) + step(abs(px.x - 4.0), 0.5));
      float belt = torso * step(abs(px.y - 4.0), 0.5);
      solid = clamp(torso + arms * step(3.0, px.y) + legs, 0.0, 1.0);
      color = vColor * 0.55;
      color = mix(color, vColor * 0.3, belt);
      color = mix(color, vec3(0.12, 0.09, 0.07), legs);
      color = mix(color, vec3(0.85, 0.62, 0.45) * 0.6, arms * step(px.y, 3.0));
    } else if (px.y < 15.0) {
      // Head: the avatar's 7x7 tile from the atlas.
      vec2 at = vec2(px.x, px.y - 8.0);
      float cell = vLook.x;
      vec2 cellXY = vec2(mod(cell, uAtlasCells.x), floor(cell / uAtlasCells.x));
      vec2 uv = (cellXY * 7.0 + vec2(at.x, 6.0 - at.y) + 0.5) / (uAtlasCells * 7.0);
      vec4 texel = texture(uAtlas, uv);
      color = texel.rgb;
      solid = texel.a;
    } else {
      vec2 above = vec2(px.x, px.y - 15.0);
      if (operator > 0.5) {
        // A gold crown with three points and a red jewel.
        float band = step(above.y, 1.0) * step(1.0, above.x) * step(above.x, 5.0);
        float points = step(above.y, 3.0) * (step(abs(above.x - 1.0), 0.5) + step(abs(above.x - 3.0), 0.5) + step(abs(above.x - 5.0), 0.5));
        solid = clamp(band + points, 0.0, 1.0);
        color = vec3(1.0, 0.74, 0.12) * 1.6;
        color = mix(color, vec3(1.0, 0.1, 0.1) * 1.4, step(abs(above.x - 3.0), 0.5) * step(abs(above.y - 1.0), 0.5));
      } else if (listening < 0.5) {
        // Asleep: a "z" drifting up and away.
        float rise = fract(t * 0.35 + vLook.z);
        vec2 g = (vUv * vec2(7.0, 21.0) - vec2(3.0, 15.0 + rise * 3.5)) / 4.0;
        solid = glyph(Z, g) * (1.0 - rise * rise);
        color = vec3(0.7, 0.8, 1.0);
      }
    }
    if (solid < 0.5) discard;
    // Listening agents are bright; the others dim; shared names flicker.
    float bright = listening > 0.5 || operator > 0.5 ? 1.0 : 0.42;
    if (shared > 0.5 && step(0.6, fract(t * 3.0 + vLook.z)) > 0.5 && px.y < 15.0) bright *= 0.25;
    color *= bright * (1.0 + 0.45 * vHover);
    if (slumped > 0.5) color *= 0.7;
    #ifdef PICK
      outColor = vec4(uvec4(vPick, vPick >> 8, vPick >> 16, vPick >> 24) & 255u) / 255.0;
    #else
      vec3 ray = normalize(vec3(0.0, 0.1, 1.0));
      color = mix(color, sky(ray), fogAmount(vDist));
      outColor = vec4(color, 1.0);
    #endif
  }
`;

// ── Effects: sparks, paper planes, bells, rings, icons ──────────────────────
// Kinds: 0 spark (speaker to building), 1 paper plane (agent to agent), 2 ring on the ground,
// 3 bell over a building, 4 lock icon, 5 shield icon, 6 boards icon. Icons (4-6) never end.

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
    vDist = distance(cameraPosition, at);
    if (kind > 1.5 && kind < 2.5) {
      // A ring flat on the ground, growing.
      float r = aKind.z * (0.3 + 0.7 * age);
      vec3 p = at + vec3(position.x * r, 0.03, position.y * r);
      gl_Position = projectionMatrix * viewMatrix * vec4(p, 1.0);
      return;
    }
    float px = uPx / max(vDist, 0.01);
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
  ${SKY}
  ${GLYPHS}
  in vec2 vUv;
  flat in vec4 vKind;
  flat in vec3 vColor;
  flat in float vAge, vDist;
  layout(location = 0) out highp vec4 outColor;
  void main() {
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
    } else if (kind < 3.5) {
      a = glyph(BELL, uv);
      color = vec3(1.0, 0.78, 0.2) * (1.6 + 0.6 * sin(uTime * 20.0));
      a *= 1.0 - smoothstep(0.85, 1.0, vAge);
    } else if (kind < 4.5) {
      a = glyph(LOCK, uv);
      color = vec3(1.0, 0.78, 0.25) * 1.3;
    } else if (kind < 5.5) {
      a = glyph(SHIELD, uv);
      color = vec3(0.45, 0.8, 1.0) * 1.3;
    } else {
      a = glyph(BOARD, uv);
      color = vec3(0.6, 0.38, 0.16);
    }
    if (a < 0.02) discard;
    a = clamp(a, 0.0, 1.0) * (1.0 - fogAmount(vDist));
    outColor = vec4(color * a, a);
  }
`;

// ── Post-processing: bloom and output (as in the MentisDB dashboard) ───────────

export const SCREEN_VERTEX = /* glsl */ `
  out vec2 vUv;
  void main() { vUv = position.xy * 0.5 + 0.5; gl_Position = vec4(position.xy, 0.0, 1.0); }
`;

export const DOWN_FRAGMENT = /* glsl */ `
  uniform sampler2D uSource;
  uniform vec2 uTexel;
  uniform float uFirst;
  in vec2 vUv;
  layout(location = 0) out highp vec4 outColor;
  vec3 at(float x, float y) { return min(texture(uSource, vUv + uTexel * vec2(x, y)).rgb, vec3(12.0)); }
  // Weighting by brightness keeps single hot pixels from sparkling.
  vec3 tame(vec3 c) { return c / (1.0 + max(c.r, max(c.g, c.b))); }
  void main() {
    vec3 a = at(-2.0, 2.0), b = at(0.0, 2.0), c = at(2.0, 2.0);
    vec3 d = at(-2.0, 0.0), e = at(0.0, 0.0), f = at(2.0, 0.0);
    vec3 g = at(-2.0, -2.0), h = at(0.0, -2.0), i = at(2.0, -2.0);
    vec3 j = at(-1.0, 1.0), k = at(1.0, 1.0), l = at(-1.0, -1.0), m = at(1.0, -1.0);
    vec3 color;
    if (uFirst > 0.5) {
      color = tame((j + k + l + m) * 0.25) * 0.5 + (tame((a + b + d + e) * 0.25) + tame((b + c + e + f) * 0.25)
        + tame((d + e + g + h) * 0.25) + tame((e + f + h + i) * 0.25)) * 0.125;
      color /= max(1.0 - max(color.r, max(color.g, color.b)), 0.05);
      float v = max(color.r, max(color.g, color.b));
      color *= smoothstep(0.16, 0.95, v);
    } else {
      color = e * 0.125 + (a + c + g + i) * 0.03125 + (b + d + f + h) * 0.0625 + (j + k + l + m) * 0.125;
    }
    outColor = vec4(color, 1.0);
  }
`;

export const UP_FRAGMENT = /* glsl */ `
  uniform sampler2D uSource;
  uniform vec2 uTexel;
  uniform float uGain;
  in vec2 vUv;
  layout(location = 0) out highp vec4 outColor;
  vec3 at(float x, float y) { return texture(uSource, vUv + uTexel * vec2(x, y)).rgb; }
  void main() {
    vec3 color = at(0.0, 0.0) * 4.0 + (at(-1.0, 0.0) + at(1.0, 0.0) + at(0.0, -1.0) + at(0.0, 1.0)) * 2.0
      + at(-1.0, -1.0) + at(1.0, -1.0) + at(-1.0, 1.0) + at(1.0, 1.0);
    outColor = vec4(color / 16.0 * uGain, 1.0);
  }
`;

export const OUTPUT_FRAGMENT = /* glsl */ `
  uniform sampler2D uSource, uBloom;
  uniform float uGlow, uRetro;
  in vec2 vUv;
  layout(location = 0) out highp vec4 outColor;
  // Identity up to 0.6, then a soft shoulder that keeps the hue.
  vec3 tone(vec3 c) {
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.6) return c;
    float mapped = 1.0 - 0.16 / (peak - 0.6 + 0.4);
    vec3 scaled = c * mapped / peak;
    return mix(scaled, vec3(mapped), clamp((peak - 1.0) * 0.16, 0.0, 0.6));
  }
  vec3 encode(vec3 c) {
    return mix(c * 12.92, 1.055 * pow(max(c, 1e-5), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
  }
  void main() {
    vec3 color = texture(uSource, vUv).rgb + texture(uBloom, vUv).rgb * uGlow;
    vec2 q = vUv - 0.5;
    color *= 1.0 - dot(q, q) * 0.35;
    color = encode(tone(color));
    if (uRetro > 0.5) {
      // 15-bit color with a 4 by 4 ordered dither.
      ivec2 at = ivec2(gl_FragCoord.xy) & 3, x = at ^ at.yy;
      int rank = ((x.x & 1) << 3) | ((at.y & 1) << 2) | (x.x & 2) | ((at.y & 2) >> 1);
      outColor = vec4(floor(color * 31.0 + (float(rank) + 0.5) / 16.0) / 31.0, 1.0);
      return;
    }
    // Dithering hides the steps of a dark 8-bit gradient.
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
    outColor = vec4(color + (noise - 0.5) / 255.0, 1.0);
  }
`;

