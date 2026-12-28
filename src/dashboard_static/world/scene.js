// WebGL side of the World view: an orthographic view of pixel-art geometry (island.js,
// buildings.js, halls.js), robots and effects drawn over the finished picture, and GPU picking.
// Positions here are in tiles; the geometry is in art units and scaled down to them.
import * as THREE from './vendor/three.module.min.js';
import * as GLSL from './shaders.js';
import { FOV } from './camera.js';
import { TILE } from './geo.js';
import { LOOKS, drawingFor } from './looks.js';
import { sea, plaza, mark, plantModels, islandSteps, boat, gull, wing, carModel, carAt, CAR_COLORS, PLANT_KINDS } from './island.js';
import { coastAt } from './layout.js';
import { robotAtlas, ART, OPERATOR_ART, FAR_PIXEL, figureTexel } from './robots.js';
import { HAT_RISE } from './leaders.js';

/** Buildings drawn together in one mesh. */
const CHUNK = 25;
/** Side, in device pixels, of the square around the pointer that is picked. */
const PICK_SIZE = 9;
const AGENT_BIT = 1 << 29;
/** Effects in flight at once; the oldest slot is reused. */
export const FX_CAP = 2048;
/** The grid the Mentis mark is rasterised to. */
const MARK_GRID = [56, 36];
/** A tile to an art unit. */
const art = 1 / TILE;

/** sRGB hex to [r, g, b] in 0..1, as the shaders read colours. */
export function rgb(hex) {
  return [(hex >> 16 & 255) / 255, (hex >> 8 & 255) / 255, (hex & 255) / 255];
}

function quad() {
  const g = new THREE.InstancedBufferGeometry();
  g.setAttribute('position', new THREE.BufferAttribute(new Float32Array([-1, -1, 0, 1, -1, 0, 1, 1, 0, -1, 1, 0]), 3));
  g.setIndex([0, 1, 2, 0, 2, 3]);
  return g;
}

/** A quad from x -0.5..0.5 and y 0..1, for sprites standing on the ground. */
function standingQuad() {
  const g = new THREE.InstancedBufferGeometry();
  g.setAttribute('position', new THREE.BufferAttribute(new Float32Array([-0.5, 0, 0, 0.5, 0, 0, 0.5, 1, 0, -0.5, 1, 0]), 3));
  g.setIndex([0, 1, 2, 0, 2, 3]);
  return g;
}

/** The buffers of a `Geo`, all of it belonging to building `room` (-1 for none). */
export function bufferOf(geo, room = -1) {
  const g = new THREE.BufferGeometry();
  const set = (name, list, width) => g.setAttribute(name, new THREE.Float32BufferAttribute(list, width));
  set('position', geo.position, 3);
  set('normal', geo.normal, 3);
  set('uvs', geo.uv, 2);
  set('dim', geo.dim, 2);
  set('tint', geo.color, 3);
  set('paint', geo.meta, 4);
  g.setAttribute('room', new THREE.BufferAttribute(new Float32Array(geo.vertices).fill(room), 1));
  g.setIndex(new THREE.BufferAttribute(new Uint32Array(geo.index), 1));
  return g;
}

/** The standing buildings `members` (`[{ building, slot, x, z }]`) as one geometry in tiles. */
function merged(members) {
  let vertices = 0, indices = 0;
  for (const { building: { geo } } of members) {
    vertices += geo.vertices;
    indices += geo.index.length;
  }
  const widths = { position: 3, normal: 3, uvs: 2, dim: 2, tint: 3, paint: 4, room: 1 };
  const arrays = Object.fromEntries(Object.entries(widths).map(([name, width]) => [name, new Float32Array(vertices * width)]));
  const index = new Uint32Array(indices);
  let vertex = 0, at = 0;
  for (const { building: { geo }, slot, x, z } of members) {
    for (let i = 0; i < geo.position.length; i += 3) {
      const to = vertex * 3 + i;
      arrays.position[to] = geo.position[i] * art + x;
      arrays.position[to + 1] = geo.position[i + 1] * art;
      arrays.position[to + 2] = geo.position[i + 2] * art + z;
    }
    arrays.normal.set(geo.normal, vertex * 3);
    arrays.uvs.set(geo.uv, vertex * 2);
    arrays.dim.set(geo.dim, vertex * 2);
    arrays.tint.set(geo.color, vertex * 3);
    arrays.paint.set(geo.meta, vertex * 4);
    arrays.room.fill(slot, vertex, vertex + geo.vertices);
    for (const i of geo.index) index[at++] = i + vertex;
    vertex += geo.vertices;
  }
  const g = new THREE.BufferGeometry();
  for (const [name, width] of Object.entries(widths)) g.setAttribute(name, new THREE.BufferAttribute(arrays[name], width));
  g.setIndex(new THREE.BufferAttribute(index, 1));
  return g;
}

/** A mesh of art-unit geometry placed at (x, y, z) tiles. */
function artMesh(geometry, material) {
  const mesh = new THREE.Mesh(geometry, material);
  mesh.scale.setScalar(art);
  return mesh;
}

const LOGO = [
  'M305 1273 c-122 -44 -214 -127 -268 -241 l-32 -67 -3 -287 c-3 -236 -1 -298 12 -348 55 -214 268 -354 488 -322 130 20 158 40 563 412 l370 340 3 -203 2 -203 34 -33 c32 -31 36 -32 63 -19 l28 13 3 332 2 331 -32 11 c-36 13 -17 27 -213 -155 -71 -66 -222 -205 -335 -310 -113 -104 -244 -224 -290 -268 -111 -103 -150 -121 -260 -121 -68 0 -94 4 -131 23 -61 30 -121 90 -151 149 -23 47 -23 54 -23 343 0 290 0 296 23 340 30 57 75 105 131 137 52 31 166 43 234 23 58 -16 97 -48 343 -279 l205 -194 47 46 46 47 -79 72 c-44 40 -154 142 -244 227 -203 190 -246 214 -391 218 -72 3 -107 -1 -145 -14z',
  'M1420 1268 c-81 -29 -79 -27 -243 -178 l-137 -125 42 -42 c23 -24 45 -43 48 -43 3 0 61 52 130 116 151 140 194 164 300 164 127 0 224 -62 279 -179 26 -55 26 -60 29 -308 3 -213 1 -262 -13 -310 -44 -149 -172 -242 -319 -231 -94 8 -139 34 -270 156 -66 62 -123 112 -128 112 -11 0 -88 -70 -88 -80 0 -4 57 -61 128 -125 89 -82 146 -127 189 -147 171 -81 363 -49 496 83 64 64 110 151 127 238 13 72 13 492 -1 566 -24 132 -119 254 -245 316 -60 30 -78 34 -163 37 -80 2 -107 -1 -161 -20z',
  'M448 984 l-28 -15 0 -325 0 -325 36 -15 c36 -15 37 -15 65 12 l29 28 0 214 0 214 101 -93 c55 -52 125 -116 156 -143 l55 -49 44 44 44 45 -172 160 c-95 89 -198 184 -228 212 -30 28 -59 51 -65 51 -5 0 -22 -7 -37 -15z'
];

/** `logo.svg` rasterised to a `W` by `H` grid, as runs `[x, y, length]` of filled cells. */
function logoRuns([W, H]) {
  const c = document.createElement('canvas');
  c.width = W;
  c.height = H;
  const g = c.getContext('2d', { willReadFrequently: true });
  g.setTransform(W / 2000, 0, 0, -H / 1288, 0, H);
  g.fillStyle = '#fff';
  for (const d of LOGO) g.fill(new Path2D(d));
  const px = g.getImageData(0, 0, W, H).data, runs = [];
  for (let y = 0; y < H; y++) {
    for (let x = 0; x < W; x++) {
      if (px[(y * W + x) * 4 + 3] < 128) continue;
      let end = x;
      while (end < W && px[(y * W + end) * 4 + 3] >= 128) end++;
      runs.push([x, y, end - x]);
      x = end;
    }
  }
  return runs;
}

/** Instanced attributes that grow by doubling; `count` instances are drawn. */
class Instances {
  constructor(scene, base, layout, material, pickScene = null, pickMaterial = null, order = 0) {
    this.base = base;
    this.layout = layout; // [[name, width]]
    this.capacity = 0;
    this.count = 0;
    this.geometry = null;
    this.scene = scene;
    this.material = material;
    this.pickScene = pickScene;
    this.pickMaterial = pickMaterial;
    this.order = order;
    this.arrays = {};
    this.attributes = {};
  }

  ensure(count) {
    if (count <= this.capacity && this.geometry) return;
    let capacity = Math.max(16, this.capacity);
    while (capacity < count) capacity *= 2;
    this.dispose();
    const g = new THREE.InstancedBufferGeometry();
    g.index = this.base.index;
    for (const name of Object.keys(this.base.attributes)) g.setAttribute(name, this.base.attributes[name]);
    for (const [name, width] of this.layout) {
      const old = this.arrays[name];
      const array = new Float32Array(capacity * width);
      if (old) array.set(old.subarray(0, Math.min(old.length, array.length)));
      const attribute = new THREE.InstancedBufferAttribute(array, width);
      attribute.setUsage(THREE.DynamicDrawUsage);
      g.setAttribute(name, attribute);
      this.arrays[name] = array;
      this.attributes[name] = attribute;
    }
    this.geometry = g;
    this.capacity = capacity;
    this.mesh = new THREE.Mesh(g, this.material);
    this.mesh.frustumCulled = false;
    this.mesh.renderOrder = this.order;
    this.scene.add(this.mesh);
    if (this.pickScene) {
      this.pickMesh = new THREE.Mesh(g, this.pickMaterial);
      this.pickMesh.frustumCulled = false;
      this.pickScene.add(this.pickMesh);
    }
  }

  setCount(count) {
    this.ensure(count);
    this.count = count;
    this.geometry.instanceCount = count;
  }

  touch(...names) {
    for (const name of names.length ? names : Object.keys(this.attributes)) this.attributes[name].needsUpdate = true;
  }

  set visible(on) {
    if (this.mesh) this.mesh.visible = on;
    if (this.pickMesh) this.pickMesh.visible = on;
  }

  dispose() {
    this.mesh?.removeFromParent();
    this.pickMesh?.removeFromParent();
    this.geometry?.dispose();
    this.geometry = null;
  }
}

export class WorldScene {
  constructor(canvas) {
    this.renderer = new THREE.WebGLRenderer({ canvas, antialias: false, alpha: false, powerPreference: 'high-performance' });
    this.renderer.autoClear = false;
    this.renderer.info.autoReset = false;
    this.camera = new THREE.OrthographicCamera(-1, 1, 1, -1, 0.1, 1000);
    this.pixels = new Uint8Array(PICK_SIZE * PICK_SIZE * 4);
    this.size = { width: 1, height: 1 };
    this.disposables = [];
    /** The island's clock, in seconds, set by the view each frame: what moves on the island goes
     * by it, and it stands still while motion is off or a hall is open. */
    this.clock = 0;
    this.u = {
      uPx: { value: 1 }, uArtPixel: { value: 1 }, uTime: { value: 0 }, uHover: { value: new THREE.Vector2(-1, -1) }, uFocus: { value: -1 }, uMarked: { value: new THREE.Vector2(-1, -1) },
      uSnap: { value: 1 }, uReduced: { value: 0 }, uScreen: { value: new THREE.Vector2(1, 1) },
      uBuildings: { value: null }, uRobots: { value: null }, uDepth: { value: null },
      uClip: { value: new THREE.Vector2(1, 2) }, uYaw: { value: 0 }, uFine: { value: new THREE.Vector2(1, 1) },
      uBrand: { value: 1 }, uAmb: { value: new THREE.Vector3(1, 1, 1) }, uLift: { value: new THREE.Vector3() },
      uLand: { value: new THREE.Vector3() }, uSand: { value: new THREE.Vector3() }, uWater: { value: new THREE.Vector3() },
      uRampA: { value: new THREE.Vector3() }, uRampB: { value: new THREE.Vector3() }, uRampC: { value: new THREE.Vector3() },
    };
    this.logo = { runs: logoRuns(MARK_GRID), width: MARK_GRID[0], height: MARK_GRID[1] };
    this.mode = 'island';
    this.radius = 12;
    this.list = [];
    this.slots = new Map();   // room key → its slot, kept while the room lasts
    this.indexOf = new Map(); // slot → place in the list
    this.chunks = new Map();
    this.moving = [];
    this.ids = new WeakMap();
    this.lastId = 0;
    this.work = {
      position: new THREE.Vector3(), turn: new THREE.Euler(), quaternion: new THREE.Quaternion(),
      stretch: new THREE.Vector3(), matrix: new THREE.Matrix4(),
    };
    this.buildPasses();
    this.buildWorlds();
    this.u.uDepth.value = this.target.depthTexture;
    this.setBuildings([]);
    this.setLook(LOOKS.mentis);
  }

  /** Recolour the island and the halls, by uniforms only. `look`: one of `LOOKS`, or a mix of two. */
  setLook(look) {
    const u = this.u;
    u.uBrand.value = look.brand;
    u.uAmb.value.set(...look.amb);
    u.uLift.value.set(...look.lift);
    for (const [uniform, hex] of [['uLand', look.land], ['uSand', look.sand], ['uWater', look.water],
      ['uRampA', look.ramp[0]], ['uRampB', look.ramp[1]], ['uRampC', look.ramp[2]]]) u[uniform].value.set(...rgb(hex));
    const post = this.post.uniforms;
    post.uGlow.value = look.glow;
    post.uStars.value = look.stars;
    post.uSkyA.value.set(...rgb(look.sky[0]));
    post.uSkyB.value.set(...rgb(look.sky[1]));
  }

  material(vertexShader, fragmentShader, options = {}) {
    const { uniforms = this.u, ...rest } = options;
    const m = new THREE.ShaderMaterial({ vertexShader, fragmentShader, glslVersion: THREE.GLSL3, ...rest });
    m.uniforms = uniforms;
    this.disposables.push(m);
    return m;
  }

  buildPasses() {
    // Colour (alpha: glow) and face normals in one pass; the post pass reads both and the depth.
    this.target = new THREE.WebGLRenderTarget(4, 4, {
      count: 2, depthBuffer: true, depthTexture: new THREE.DepthTexture(4, 4, THREE.UnsignedIntType),
      minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter,
    });
    this.pickTarget = new THREE.WebGLRenderTarget(PICK_SIZE, PICK_SIZE, { minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter });
    this.disposables.push(this.target, this.pickTarget);
    this.screen = new THREE.BufferGeometry();
    this.screen.setAttribute('position', new THREE.BufferAttribute(new Float32Array([-1, -1, 0, 3, -1, 0, -1, 3, 0]), 3));
    this.disposables.push(this.screen);
    this.post = this.material(GLSL.SCREEN_VERTEX, GLSL.POST_FRAGMENT, {
      depthTest: false, depthWrite: false,
      uniforms: {
        uColor: { value: this.target.textures[0] }, uNormals: { value: this.target.textures[1] },
        uDepth: { value: this.target.depthTexture }, uTexel: { value: new THREE.Vector2() }, uGlow: { value: 1 },
        uStars: { value: 1 }, uDeep: { value: 1 },
        uSkyA: { value: new THREE.Vector3() }, uSkyB: { value: new THREE.Vector3() },
      },
    });
    this.postScene = new THREE.Scene();
    const full = new THREE.Mesh(this.screen, this.post);
    full.frustumCulled = false;
    this.postScene.add(full);
    this.flat = new THREE.Camera();
  }

  buildWorlds() {
    const both = { side: THREE.DoubleSide };
    const glow = {
      transparent: true, depthWrite: false, side: THREE.DoubleSide, blending: THREE.CustomBlending,
      blendSrc: THREE.OneFactor, blendDst: THREE.OneMinusSrcAlphaFactor,
    };
    const pick = { blending: THREE.NoBlending, side: THREE.DoubleSide, defines: { PICK: 1 } };
    this.materials = {
      surface: this.material(GLSL.SURFACE_VERTEX, GLSL.SURFACE_FRAGMENT, both),
      // Premultiplied, so that a halo adds its light; depth sorts the robots among themselves.
      sprite: this.material(GLSL.SPRITE_VERTEX, GLSL.SPRITE_FRAGMENT, { ...glow, depthWrite: true }),
      fx: this.material(GLSL.FX_VERTEX, GLSL.FX_FRAGMENT, glow),
      pickBuilding: this.material(GLSL.SURFACE_VERTEX, GLSL.PICK_OUT, pick),
      pickSprite: this.material(GLSL.SPRITE_VERTEX, GLSL.SPRITE_FRAGMENT, pick),
    };
    this.island = new THREE.Scene();
    this.hall = new THREE.Scene();
    this.folk = new THREE.Scene();    // robots and effects
    this.pickIsland = new THREE.Scene();
    this.pickFolk = new THREE.Scene();
    for (const scene of [this.island, this.hall, this.folk, this.pickIsland, this.pickFolk]) scene.matrixWorldAutoUpdate = true;

    this.sprites = new Instances(this.folk, standingQuad(), [['aPlace', 4], ['aLook', 4], ['aColor', 3]], this.materials.sprite, this.pickFolk, this.materials.pickSprite, 2);
    const atlas = robotAtlas();
    const robots = new THREE.DataTexture(atlas.data, atlas.width, atlas.height);
    robots.needsUpdate = true;
    this.u.uRobots.value = robots;
    this.disposables.push(robots);
    const fxLayout = [['aFrom', 4], ['aTo', 4], ['aKind', 4], ['aColor', 3]];
    this.fx = new Instances(this.folk, quad(), fxLayout, this.materials.fx, null, null, 5);
    this.fx.setCount(FX_CAP);
    // Every slot starts finished: a start far in the past.
    for (let i = 0; i < FX_CAP; i++) { this.fx.arrays.aFrom[i * 4 + 3] = -1e6; this.fx.arrays.aTo[i * 4 + 3] = 1; }
    this.fx.touch();
    this.fxHead = 0;
    this.buildScenery();
  }

  /** What is there whatever the rooms are: the sea, the plaza and its mark, boats and gulls. */
  buildScenery() {
    const surface = this.materials.surface;
    const place = geo => {
      const g = bufferOf(geo);
      this.disposables.push(g);
      const mesh = artMesh(g, surface);
      this.island.add(mesh);
      return mesh;
    };
    place(sea());
    place(plaza());
    this.mark = place(mark(this.logo.runs, this.logo.width, this.logo.height));
    this.boats = [0xff6f86, 0xffd24a, 0x7cc7ff].map(color => place(boat(color)));
    this.gulls = Array.from({ length: 6 }, () => {
      const bird = new THREE.Group();
      bird.scale.setScalar(art);
      const g = bufferOf(gull()), wings = [1, -1].map(side => bufferOf(wing(side)));
      this.disposables.push(g, ...wings);
      bird.add(new THREE.Mesh(g, surface));
      bird.wings = wings.map(geometry => new THREE.Mesh(geometry, surface));
      bird.add(...bird.wings);
      this.island.add(bird);
      return bird;
    });
    this.models = Object.fromEntries(Object.entries(plantModels()).map(([kind, geo]) => [kind, bufferOf(geo)]));
    this.disposables.push(...Object.values(this.models));
    this.ground = null;
    this.plants = [];
    this.carModels = CAR_COLORS.map(color => bufferOf(carModel(color)));
    this.disposables.push(...this.carModels);
    this.cars = [];
  }

  /** Size the drawing for a stage of `width` × `height` CSS pixels, as `drawingFor` says. */
  resize(width, height) {
    const { canvas: [cw, ch], picture: [w, h] } = drawingFor(width, height);
    this.size = { width, height };
    this.renderer.setPixelRatio(1);
    this.renderer.setSize(width, height, false);
    this.u.uFine.value.set(cw, ch);
    this.target.setSize(w, h);
    this.post.uniforms.uTexel.value.set(1 / w, 1 / h);
    this.u.uScreen.value.set(w, h);
  }

  // ── Data ─────────────────────────────────────────────────────────────────

  /**
   * One building per room: `[{ key, x, z, building, born, from, flags }]`, `building` as
   * `buildingFor` gives it, `born` the time it began to move, `from` the height it moves from as
   * a share of its own. A building's place in the list is its index.
   *
   * A room keeps a slot for as long as it lasts. Buildings that stand still are drawn together,
   * `CHUNK` slots to a mesh, so that a change rebuilds only its chunk; one that rises or grows
   * is lifted out until it is done. The parts that move are drawn together by kind.
   */
  setBuildings(list) {
    const keys = new Set(list.map(b => b.key));
    for (const key of [...this.slots.keys()]) if (!keys.has(key)) this.slots.delete(key);
    const taken = new Set(this.slots.values());
    let free = 0;
    for (const { key } of list) {
      if (this.slots.has(key)) continue;
      while (taken.has(free)) free++;
      taken.add(free);
      this.slots.set(key, free);
    }
    this.list = list.map(b => ({ ...b, slot: this.slots.get(b.key), paused: !!(b.flags & 2) }));
    this.indexOf = new Map(this.list.map((b, i) => [b.slot, i]));
    const rows = Math.floor(Math.max(0, ...taken) / 256) + 1;
    if (this.u.uBuildings.value?.image.height !== rows) {
      this.u.uBuildings.value?.dispose();
      const texture = new THREE.DataTexture(new Float32Array(256 * rows * 4), 256, rows, THREE.RGBAFormat, THREE.FloatType);
      this.u.uBuildings.value = texture;
    }
    const state = this.u.uBuildings.value.image.data;
    for (const b of this.list) state.set([b.born, b.from], b.slot * 4 + 1);
    this.commitGlow();
    this.buildChunks();
    this.buildMoving();
  }

  /** Whether `b` is still on its way up. */
  rising(b) {
    return !this.u.uReduced.value && this.u.uTime.value - b.born < GLSL.RISE_SECONDS;
  }

  /** Make the meshes of the standing buildings match the list, keeping those that do. */
  buildChunks() {
    const groups = new Map();
    this.settling = false;
    for (const b of this.list) {
      const alone = this.rising(b);
      this.settling ||= alone;
      const name = alone ? `rising ${b.slot}` : `chunk ${Math.floor(b.slot / CHUNK)}`;
      if (!groups.has(name)) groups.set(name, []);
      groups.get(name).push(b);
    }
    for (const [name, chunk] of this.chunks) if (!groups.has(name)) this.dropChunk(name, chunk);
    for (const [name, members] of groups) {
      members.sort((a, b) => a.slot - b.slot);
      const key = members.map(b => `${b.slot}:${b.x}:${b.z}:${this.idOf(b.building)}`).join();
      const old = this.chunks.get(name);
      if (old?.key === key) continue;
      if (old) this.dropChunk(name, old);
      const geometry = merged(members);
      const chunk = { key, geometry, mesh: new THREE.Mesh(geometry, this.materials.surface), picked: new THREE.Mesh(geometry, this.materials.pickBuilding) };
      this.island.add(chunk.mesh);
      this.pickIsland.add(chunk.picked);
      this.chunks.set(name, chunk);
    }
  }

  idOf(building) {
    if (!this.ids.has(building)) this.ids.set(building, ++this.lastId);
    return this.ids.get(building);
  }

  dropChunk(name, chunk) {
    this.island.remove(chunk.mesh);
    this.pickIsland.remove(chunk.picked);
    chunk.geometry.dispose();
    this.chunks.delete(name);
  }

  /** The moving parts of all buildings, one instanced mesh to each kind. */
  buildMoving() {
    this.dropMoving();
    const kinds = new Map();
    for (const b of this.list) {
      for (const part of b.building.moving) {
        if (!kinds.has(part.move)) kinds.set(part.move, []);
        kinds.get(part.move).push({ b, part });
      }
    }
    for (const [move, items] of kinds) {
      // The parts of one kind are alike: the first one's shape serves them all.
      const geometry = bufferOf(items[0].part.geo);
      geometry.setAttribute('room', new THREE.InstancedBufferAttribute(Float32Array.from(items, i => i.b.slot), 1));
      const mesh = new THREE.InstancedMesh(geometry, this.materials.surface, items.length);
      mesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
      mesh.frustumCulled = false;
      this.island.add(mesh);
      this.moving.push({ move, items, mesh });
    }
  }

  dropMoving() {
    for (const { mesh } of this.moving) {
      this.island.remove(mesh);
      mesh.geometry.dispose();
      mesh.dispose();
    }
    this.moving = [];
  }

  /** Glow of building `i` (0..1); call `commitGlow()` once after a batch. */
  setGlow(i, glow) {
    this.u.uBuildings.value.image.data[this.list[i].slot * 4] = glow;
  }

  commitGlow() {
    this.u.uBuildings.value.needsUpdate = true;
  }

  /** The island of `plan` (`planIsland`, with `plots` a list): its ground, greenery and cars. */
  setIsland(plan) {
    const { plots, radius, stage } = plan;
    this.radius = radius;
    // The ground depends on the stage, where the plots are and who may enter, not on who is in them.
    const key = `${stage}|${radius}|${plots.map(p => `${p.x}:${p.z}:${+p.private}`).join()}`;
    if (key === this.islandKey) return;
    this.islandKey = key;
    this.building = islandSteps(plan);
    // The first island is built at once; a change to it over the next frames.
    if (!this.ground) this.buildGround(Infinity);
  }

  /** Carry on with a pending island for `ms` (one step at least), and show it when it is done:
   * the view does so each frame, before it places anyone on it. */
  buildGround(ms) {
    if (!this.building) return;
    const until = performance.now() + ms;
    let step = this.building.next();
    while (!step.done && performance.now() < until) step = this.building.next();
    if (!step.done) return;
    this.building = null;
    const { geo, plants, ponds, cars } = step.value;
    // What a figure on the island walks round, in tiles.
    this.solid = [...ponds.map(([x, z, r]) => [x * art, z * art, r * art]),
      ...plants.map(p => [p.x * art, p.z * art, (p.kind.startsWith('bush') ? 6 : 8) * p.scale * art])];
    if (this.ground) {
      this.island.remove(this.ground);
      this.ground.geometry.dispose();
    }
    this.ground = artMesh(bufferOf(geo), this.materials.surface);
    this.ground.frustumCulled = false;
    this.island.add(this.ground);
    for (const mesh of this.plants) { this.island.remove(mesh); mesh.dispose(); }
    const matrix = new THREE.Matrix4();
    this.roadCars = cars;
    this.setCars(cars);
    this.plants = PLANT_KINDS.flatMap(kind => {
      const list = plants.filter(p => p.kind === kind);
      if (!list.length) return [];
      const mesh = new THREE.InstancedMesh(this.models[kind], this.materials.surface, list.length);
      list.forEach((p, i) => mesh.setMatrixAt(i, matrix.makeScale(p.scale * art, p.scale * art, p.scale * art).setPosition(p.x * art, 0, p.z * art)));
      mesh.frustumCulled = false;
      this.island.add(mesh);
      return [mesh];
    });
  }

  /** The cars, one instanced mesh to each colour; they are not there to be picked. */
  setCars(cars) {
    for (const { mesh } of this.cars) { this.island.remove(mesh); mesh.dispose(); }
    this.cars = CAR_COLORS.flatMap((_, color) => {
      const list = cars.filter(c => c.color === color);
      if (!list.length) return [];
      const mesh = new THREE.InstancedMesh(this.carModels[color], this.materials.surface, list.length);
      mesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
      mesh.frustumCulled = false;
      this.island.add(mesh);
      return [{ list, mesh }];
    });
    this.driveCars(this.clock);
  }

  driveCars(t) {
    const { position, turn, stretch, matrix, quaternion } = this.work;
    for (const { list, mesh } of this.cars) {
      list.forEach((car, i) => {
        const at = carAt(car, t);
        position.set(at.x * art, 0.6 * art, at.z * art);
        mesh.setMatrixAt(i, matrix.compose(position, quaternion.setFromEuler(turn.set(0, at.turn, 0)), stretch.setScalar(art)));
      });
      mesh.instanceMatrix.needsUpdate = true;
    }
  }

  /**
   * A room's hall as `hallFor` gives it: `{ fixed, walls }` round the middle of the room; `walls`
   * lists `{ geo, x, z }` with the way the wall faces from the middle, so that it is left out
   * while the camera looks through it. Null takes the hall down.
   */
  setHall(hall) {
    for (const child of [...this.hall.children]) {
      this.hall.remove(child);
      child.geometry.dispose();
    }
    this.walls = [];
    if (!hall) return;
    const add = geo => {
      const mesh = artMesh(bufferOf(geo), this.materials.surface);
      this.hall.add(mesh);
      return mesh;
    };
    add(hall.fixed);
    this.walls = hall.walls.map(w => ({ mesh: add(w.geo), x: w.x, z: w.z }));
  }

  /** `list`: `[{ x, y, z, look, flags, phase, heading, color }]`, `color` in sRGB. */
  setSprites(list) {
    this.sprites.setCount(list.length);
    const { aPlace, aLook, aColor } = this.sprites.arrays;
    list.forEach((s, i) => {
      aPlace.set([s.x, s.y ?? 0, s.z, i], i * 4);
      aLook.set([s.look, s.flags, s.phase, s.heading], i * 4);
      aColor.set(s.color, i * 3);
    });
    this.sprites.touch();
  }

  /** Move sprite `i` (call `commitSprites()` after a batch). */
  moveSprite(i, x, y, z) {
    const a = this.sprites.arrays.aPlace;
    a[i * 4] = x; a[i * 4 + 1] = y; a[i * 4 + 2] = z;
  }

  setSpriteFlags(i, flags) {
    this.sprites.arrays.aLook[i * 4 + 1] = flags;
  }

  setSpriteHeading(i, heading) {
    this.sprites.arrays.aLook[i * 4 + 3] = heading;
  }

  commitSprites() {
    this.sprites.touch('aPlace', 'aLook');
  }

  /** Launch an effect: `{ from: [x,y,z], to: [x,y,z], start, duration, kind, arc, size, seed, color }`. */
  addFx(e) {
    const i = this.fxHead;
    this.fxHead = (this.fxHead + 1) % FX_CAP;
    const { aFrom, aTo, aKind, aColor } = this.fx.arrays;
    aFrom.set([...e.from, e.start], i * 4);
    aTo.set([...e.to, e.duration], i * 4);
    aKind.set([e.kind, e.arc ?? 0, e.size ?? 0.5, e.seed ?? 0], i * 4);
    aColor.set(e.color ?? [1, 1, 1], i * 3);
    this.fxDirty = true;
  }

  clearFx() {
    for (let i = 0; i < FX_CAP; i++) this.fx.arrays.aFrom[i * 4 + 3] = -1e6;
    this.fxDirty = true;
  }

  /** Which world is drawn: the island or a room's hall. */
  setMode(mode) {
    this.mode = mode;
  }

  // ── Camera ───────────────────────────────────────────────────────────────

  /** Stand the camera by `orbit`: orthographic, showing at the target what the orbit's zoom
   * names, resting on whole pixels so that a pan does not make the art crawl. */
  aim(orbit, range) {
    const { u, camera } = this, { now } = orbit, { width, height } = this.size;
    const tall = 2 * now.zoom * Math.tan((FOV * Math.PI) / 360), wide = (tall * width) / height;
    const away = range * 3 + now.zoom + 60;
    camera.left = -wide / 2;
    camera.right = wide / 2;
    camera.top = tall / 2;
    camera.bottom = -tall / 2;
    camera.near = 0.1;
    camera.far = away * 2;
    const [ox, oy, oz] = orbit.offset();
    const out = away / now.zoom;
    camera.position.set(now.x + ox * out, oy * out, now.z + oz * out);
    camera.lookAt(now.x, 0, now.z);
    camera.updateMatrixWorld();
    const pixel = tall / this.target.height, m = camera.matrixWorld.elements;
    for (const [x, y, z] of [[m[0], m[1], m[2]], [m[4], m[5], m[6]]]) {
      const along = camera.position.x * x + camera.position.y * y + camera.position.z * z;
      camera.position.addScaledVector(new THREE.Vector3(x, y, z), Math.round(along / pixel) * pixel - along);
    }
    camera.updateProjectionMatrix();
    camera.updateMatrixWorld();
    u.uClip.value.set(camera.near, camera.far);
    u.uYaw.value = now.yaw;
    u.uPx.value = u.uFine.value.y / tall;
    u.uArtPixel.value = figureTexel(u.uPx.value, this.mode === 'hall' ? 0 : FAR_PIXEL);
    this.post.uniforms.uDeep.value = (camera.far - camera.near) * TILE;
  }

  /** Project world coordinates to CSS pixels; null behind the camera. */
  project(x, y, z) {
    const p = new THREE.Vector3(x, y, z).applyMatrix4(this.camera.matrixWorldInverse);
    if (p.z > -0.05) return null;
    const depth = -p.z;
    p.applyMatrix4(this.camera.projectionMatrix);
    return { x: (p.x * 0.5 + 0.5) * this.size.width, y: (0.5 - p.y * 0.5) * this.size.height, depth };
  }

  /** The point at the top of a robot standing or seated at `(x, y, z)`, as it is drawn, over a
   * leader's hat with `hat`: its art pixel is the one SPRITE_VERTEX draws with. */
  figureTop(x, y, z, operator, seated, hat = false) {
    const tall = (operator ? OPERATOR_ART.h : ART.h - (seated ? 10 : 0)) + (hat ? HAT_RISE : 0);
    const height = (tall * this.u.uArtPixel.value) / this.u.uPx.value;
    const up = this.camera.matrixWorld.elements;
    return [x + up[4] * height, y + up[5] * height, z + up[6] * height];
  }

  /** The ground point `[x, z]` under a point of the screen, or null. */
  groundAt(px, py) {
    const from = new THREE.Vector3((px / this.size.width) * 2 - 1, 1 - (py / this.size.height) * 2, -1).unproject(this.camera);
    const ray = this.camera.getWorldDirection(new THREE.Vector3());
    const t = -from.y / ray.y;
    if (!(t > 0)) return null;
    return [from.x + ray.x * t, from.z + ray.z * t];
  }

  // ── Drawing ──────────────────────────────────────────────────────────────

  /** What moves by itself: the mark, boats, gulls, cars and the parts of buildings, by the
   * island's clock. */
  animate() {
    const t = this.clock, shore = coastAt(0, this.radius);
    this.mark.position.y = (20 + Math.round(Math.sin(t * 1.2) * 2)) * art;
    this.mark.rotation.y = Math.PI / 4 + Math.sin(t * 0.35) * 0.9;
    this.driveCars(t);
    this.boats.forEach((boatMesh, q) => {
      const turn = q % 2 ? 1 : -1, a = t * 0.035 * turn + q * 2.2, r = shore * (1.16 + q * 0.07);
      boatMesh.position.set(Math.cos(a) * r, (-9 + Math.round(Math.sin(t * 1.5 + q))) * art, Math.sin(a) * r);
      boatMesh.rotation.y = -a - (turn * Math.PI) / 2;
    });
    this.gulls.forEach((bird, q) => {
      const a = t * 0.22, r = shore * 0.62, k = q - 2.5;
      const x = Math.cos(a) * r + (Math.abs(k) * 12 * Math.sin(a) + Math.cos(a) * k * 13) * art;
      const z = Math.sin(a) * r + (-Math.abs(k) * 12 * Math.cos(a) + Math.sin(a) * k * 13) * art;
      bird.position.set(x, (150 + Math.sin(t + q) * 3) * art, z);
      bird.rotation.y = -a - Math.PI / 2;
      bird.wings.forEach((w, side) => { w.rotation.x = (side ? 1 : -1) * Math.sin(t * 7 + q) * 0.6; });
    });
    for (const { move, items, mesh } of this.moving) {
      items.forEach(({ b, part }, i) => mesh.setMatrixAt(i, this.pose(move, b, part, t)));
      mesh.instanceMatrix.needsUpdate = true;
    }
  }

  /** Where a moving part of building `b` is at time `t`; a paused room's stand still. */
  pose(move, b, part, t) {
    const { position, turn, stretch, matrix } = this.work, [x, y, z] = part.at, wide = part.wide ?? 1;
    const at = b.paused ? 0 : t;
    let dx = 0, dy = 0, dz = 0, size = 1;
    turn.set(0, part.turn ?? 0, 0);
    if (move === 'smoke') {
      const f = (at * 0.2 + part.phase) % 1;
      [dx, dy, dz] = [f * 10, f * 24, -f * 6];
      size = b.paused || this.u.uReduced.value ? 0 : Math.sin(f * Math.PI);
    }
    position.set(b.x + (x + dx) * wide * art, (y + dy) * art, b.z + (z + dz) * wide * art);
    stretch.set(wide, 1, wide).multiplyScalar(size * art);
    return matrix.compose(position, this.work.quaternion.setFromEuler(turn), stretch);
  }

  render() {
    if (this.fxDirty) { this.fx.touch(); this.fxDirty = false; }
    const r = this.renderer, hall = this.mode === 'hall';
    r.info.reset();
    if (hall) {
      // A wall between the camera and the room is left out: `x`, `z` point into the room.
      const look = this.camera.getWorldDirection(new THREE.Vector3());
      for (const wall of this.walls ?? []) wall.mesh.visible = wall.x * look.x + wall.z * look.z < 0.05;
    } else {
      // What has finished rising goes back into its chunk.
      if (this.settling) this.buildChunks();
      const hover = this.u.uHover.value.x, focus = this.u.uFocus.value;
      this.u.uMarked.value.set(this.list[hover]?.slot ?? -1, this.list[focus]?.slot ?? -1);
      this.animate();
    }
    r.setRenderTarget(this.target);
    r.setClearColor(0x000000, 0);
    r.clear();
    r.render(hall ? this.hall : this.island, this.camera);
    r.setRenderTarget(null);
    r.clear();
    r.render(this.postScene, this.flat);
    // The robots and effects go over the finished picture, among themselves by depth.
    r.clearDepth();
    r.render(this.folk, this.camera);
  }

  /**
   * What is under a point (CSS pixels): `{ building }`, `{ agent }` (instance indexes) or null.
   * Draws ids into a 9x9 target and reads it back without stalling; while a read is pending,
   * further calls return undefined.
   */
  async pick(x, y) {
    if (this.picking || this.disposed) return undefined;
    this.picking = true;
    try {
      const { renderer: r, camera } = this, { width, height } = this.size;
      const half = (PICK_SIZE - 1) / 2;
      // The picking pass has pixels of its own: nothing in it snaps to the picture's.
      this.u.uSnap.value = 0;
      camera.setViewOffset(width, height, Math.round(x) - half, Math.round(y) - half, PICK_SIZE, PICK_SIZE);
      r.setRenderTarget(this.pickTarget);
      r.setClearColor(0x000000, 0);
      r.clear();
      if (this.mode === 'island') r.render(this.pickIsland, camera);
      r.render(this.pickFolk, camera);
      camera.clearViewOffset();
      this.u.uSnap.value = 1;
      r.setRenderTarget(null);
      await r.readRenderTargetPixelsAsync(this.pickTarget, 0, 0, PICK_SIZE, PICK_SIZE, this.pixels);
      let building = null, agent = null, bAt = 99, aAt = 99;
      for (let i = 0; i < PICK_SIZE * PICK_SIZE; i++) {
        const o = i * 4, p = this.pixels;
        const id = (p[o] | (p[o + 1] << 8) | (p[o + 2] << 16) | (p[o + 3] << 24)) >>> 0;
        if (!id) continue;
        const d = Math.hypot((i % PICK_SIZE) - half, Math.floor(i / PICK_SIZE) - half);
        if (id & AGENT_BIT) { if (d < aAt) { aAt = d; agent = id & ~AGENT_BIT; } } else if (d < bAt) { bAt = d; building = id - 1; }
      }
      // A sprite in front of a building wins.
      if (agent !== null) return { agent };
      return building !== null ? { building: this.indexOf.get(building) } : null;
    } catch {
      return null;
    } finally {
      this.picking = false;
    }
  }

  /** Give the context up without touching its objects, which a loss already destroyed. */
  abandon() {
    this.disposed = true;
    this.renderer.forceContextLoss();
  }

  dispose() {
    this.disposed = true;
    for (const [name, chunk] of this.chunks) this.dropChunk(name, chunk);
    this.dropMoving();
    this.setHall(null);
    this.sprites.dispose();
    this.fx.dispose();
    this.ground?.geometry.dispose();
    for (const mesh of this.plants) mesh.dispose();
    for (const { mesh } of this.cars) mesh.dispose();
    this.u.uBuildings.value?.dispose();
    for (const item of this.disposables) item.dispose();
    this.renderer.dispose();
    this.renderer.forceContextLoss();
  }
}
