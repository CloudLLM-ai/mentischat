// WebGL side of the World view: instanced buildings, sprites and effects, the island floor,
// bloom and the CRT output, GPU picking. The renderer setup, the bloom passes, the output and
// the picking read-back follow the MentisDB dashboard's 3D memory view.
import * as THREE from './vendor/three.module.min.js';
import * as GLSL from './shaders.js';
import { FOV } from './camera.js';

const BLOOM_LEVELS = 5;
/** Side, in device pixels, of the square around the pointer that is picked. */
const PICK_SIZE = 9;
const AGENT_BIT = 1 << 29;
/** Effects in flight at once; the oldest slot is reused. */
export const FX_CAP = 2048;

/** sRGB hex to linear [r, g, b]. */
export function linear(hex) {
  const c = new THREE.Color(hex);
  return [c.r, c.g, c.b];
}

function quad(depth = 0) {
  const g = new THREE.InstancedBufferGeometry();
  g.setAttribute('position', new THREE.BufferAttribute(new Float32Array([-1, -1, depth, 1, -1, depth, 1, 1, depth, -1, 1, depth]), 3));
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

function fromGeometry(source) {
  const g = new THREE.InstancedBufferGeometry();
  const s = source.index ? source : source;
  g.setAttribute('position', s.attributes.position);
  g.setAttribute('normal', s.attributes.normal);
  if (s.index) g.setIndex(s.index);
  return g;
}

/** A pyramid: unit square base at y 0 (x, z in -0.5..0.5), apex at y 1, flat normals. */
function pyramid() {
  const apex = [0, 1, 0], c = [[-0.5, 0, 0.5], [0.5, 0, 0.5], [0.5, 0, -0.5], [-0.5, 0, -0.5]];
  const pos = [], nor = [];
  for (let i = 0; i < 4; i++) {
    const a = c[i], b = c[(i + 1) % 4];
    const n = new THREE.Vector3().crossVectors(new THREE.Vector3(...b).sub(new THREE.Vector3(...a)), new THREE.Vector3(...apex).sub(new THREE.Vector3(...a))).normalize();
    pos.push(...a, ...b, ...apex);
    for (let k = 0; k < 3; k++) nor.push(n.x, n.y, n.z);
  }
  const g = new THREE.BufferGeometry();
  g.setAttribute('position', new THREE.BufferAttribute(new Float32Array(pos), 3));
  g.setAttribute('normal', new THREE.BufferAttribute(new Float32Array(nor), 3));
  return g;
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
    this.canvas = canvas;
    this.renderer = new THREE.WebGLRenderer({
      canvas, antialias: false, alpha: false, stencil: false, depth: false, powerPreference: 'high-performance',
    });
    this.renderer.autoClear = false;
    this.renderer.info.autoReset = false;
    this.camera = new THREE.PerspectiveCamera(FOV, 1, 0.1, 2000);
    this.scene = new THREE.Scene();
    this.pickScene = new THREE.Scene();
    this.disposables = [];
    this.size = { width: 1, height: 1, ratio: 1 };
    this.pixels = new Uint8Array(PICK_SIZE * PICK_SIZE * 4);
    this.picking = false;
    this.disposed = false;
    this.u = {
      uPx: { value: 1 }, uPixelRatio: { value: 1 }, uTime: { value: 0 }, uHover: { value: new THREE.Vector2(-1, -1) },
      uFocus: { value: -1 }, uFog: { value: new THREE.Vector2(200, 600) }, uRetro: { value: 0 }, uReduced: { value: 0 },
      uScreen: { value: new THREE.Vector2(1, 1) }, uMode: { value: 0 }, uRange: { value: 400 }, uCenter: { value: new THREE.Vector3() },
      uIsland: { value: 30 }, uPlaza: { value: 5 }, uCarpet: { value: new THREE.Vector3(0.3, 0.05, 0.08) },
      uAtlas: { value: null }, uAtlasCells: { value: new THREE.Vector2(1, 1) }, uSpriteScale: { value: 1.3 },
    };
    this.buildMaterials();
    this.buildStatic();
    this.buildPost();
  }

  material(vertexShader, fragmentShader, options = {}) {
    const m = new THREE.ShaderMaterial({ vertexShader, fragmentShader, glslVersion: THREE.GLSL3, ...options });
    m.uniforms = options.uniforms ?? this.u;
    this.disposables.push(m);
    return m;
  }

  buildMaterials() {
    const glow = {
      transparent: true, depthWrite: false, side: THREE.DoubleSide, blending: THREE.CustomBlending,
      blendSrc: THREE.OneFactor, blendDst: THREE.OneMinusSrcAlphaFactor,
    };
    const pick = { blending: THREE.NoBlending, side: THREE.DoubleSide, defines: { PICK: 1 } };
    this.materials = {
      floor: this.material(GLSL.FLOOR_VERTEX, GLSL.FLOOR_FRAGMENT, { side: THREE.DoubleSide }),
      sky: this.material(GLSL.SKY_VERTEX, GLSL.SKY_FRAGMENT, { depthTest: false, depthWrite: false }),
      building: this.material(GLSL.BUILDING_VERTEX, GLSL.BUILDING_FRAGMENT),
      sprite: this.material(GLSL.SPRITE_VERTEX, GLSL.SPRITE_FRAGMENT, { side: THREE.DoubleSide }),
      fx: this.material(GLSL.FX_VERTEX, GLSL.FX_FRAGMENT, glow),
      pickBuilding: this.material(GLSL.BUILDING_VERTEX, GLSL.PICK_OUT, pick),
      pickSprite: this.material(GLSL.SPRITE_VERTEX, GLSL.SPRITE_FRAGMENT, pick),
    };
  }

  buildStatic() {
    this.screen = new THREE.BufferGeometry();
    this.screen.setAttribute('position', new THREE.BufferAttribute(new Float32Array([-1, -1, 0, 3, -1, 0, -1, 3, 0]), 3));
    const sky = new THREE.Mesh(this.screen, this.materials.sky);
    sky.frustumCulled = false;
    sky.renderOrder = -10;
    this.scene.add(sky);
    const floorGeometry = quad();
    floorGeometry.instanceCount = 1;
    const floor = new THREE.Mesh(floorGeometry, this.materials.floor);
    floor.frustumCulled = false;
    floor.renderOrder = -5;
    this.scene.add(floor);
    const box = new THREE.BoxGeometry(1, 1, 1);
    const cylinder = new THREE.CylinderGeometry(0.5, 0.5, 1, 20, 1);
    cylinder.translate(0, 0, 0);
    const roof = pyramid();
    this.disposables.push(this.screen, floorGeometry, box, cylinder, roof);
    const blockLayout = [['aPlace', 4], ['aColor', 3], ['aState', 4]];
    const M = this.materials;
    this.buildings = new Instances(this.scene, fromGeometry(box), blockLayout, M.building, this.pickScene, M.pickBuilding, 0);
    this.roofs = new Instances(this.scene, fromGeometry(roof), blockLayout, M.building, this.pickScene, M.pickBuilding, 0);
    this.props = new Instances(this.scene, fromGeometry(box), blockLayout, M.building, null, null, 0);
    this.rounds = new Instances(this.scene, fromGeometry(cylinder), blockLayout, M.building, null, null, 0);
    this.sprites = new Instances(this.scene, standingQuad(), [['aPlace', 4], ['aLook', 4], ['aColor', 3]], M.sprite, this.pickScene, M.pickSprite, 2);
    const fxLayout = [['aFrom', 4], ['aTo', 4], ['aKind', 4], ['aColor', 3]];
    this.fx = new Instances(this.scene, quad(), fxLayout, M.fx, null, null, 5);
    this.fx.setCount(FX_CAP);
    this.fx.arrays.aTo.fill(0);
    // Every slot starts finished: a start far in the past.
    for (let i = 0; i < FX_CAP; i++) { this.fx.arrays.aFrom[i * 4 + 3] = -1e6; this.fx.arrays.aTo[i * 4 + 3] = 1; }
    this.fx.touch();
    this.fxHead = 0;
    this.icons = new Instances(this.scene, quad(), fxLayout, M.fx, null, null, 4);
  }

  buildPost() {
    const half = this.renderer.extensions.has('EXT_color_buffer_float') || this.renderer.extensions.has('EXT_color_buffer_half_float');
    const type = half ? THREE.HalfFloatType : THREE.UnsignedByteType;
    const target = (options = {}) => {
      const t = new THREE.WebGLRenderTarget(4, 4, { type, depthBuffer: false, ...options });
      this.disposables.push(t);
      return t;
    };
    this.main = target({ depthBuffer: true, samples: 4 });
    this.down = Array.from({ length: BLOOM_LEVELS }, () => target());
    this.pickTarget = target({ type: THREE.UnsignedByteType, depthBuffer: true, minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter });
    this.pickTarget.setSize(PICK_SIZE, PICK_SIZE);
    const off = { depthTest: false, depthWrite: false };
    const source = () => ({ uSource: { value: null }, uTexel: { value: new THREE.Vector2() } });
    this.post = {
      down: this.material(GLSL.SCREEN_VERTEX, GLSL.DOWN_FRAGMENT, { ...off, uniforms: { ...source(), uFirst: { value: 0 } } }),
      up: this.material(GLSL.SCREEN_VERTEX, GLSL.UP_FRAGMENT, {
        ...off, transparent: true, blending: THREE.CustomBlending, blendSrc: THREE.OneFactor, blendDst: THREE.OneFactor,
        uniforms: { ...source(), uGain: { value: 1 } },
      }),
      out: this.material(GLSL.SCREEN_VERTEX, GLSL.OUTPUT_FRAGMENT, {
        ...off, uniforms: { uSource: { value: null }, uBloom: { value: null }, uGlow: { value: 0.5 }, uRetro: this.u.uRetro },
      }),
    };
    this.postScene = new THREE.Scene();
    this.postMesh = new THREE.Mesh(this.screen, this.post.out);
    this.postMesh.frustumCulled = false;
    this.postScene.add(this.postMesh);
    this.flat = new THREE.Camera();
  }

  /** `retro` snaps corners to whole pixels and draws in dithered 15-bit colour. */
  resize(width, height, ratio, retro = false) {
    this.size = { width, height, ratio };
    this.u.uRetro.value = retro ? 1 : 0;
    this.u.uPixelRatio.value = Math.max(ratio, 0.8);
    this.renderer.setPixelRatio(ratio);
    this.renderer.setSize(width, height, false);
    const w = Math.max(1, Math.floor(width * ratio)), h = Math.max(1, Math.floor(height * ratio));
    this.main.setSize(w, h);
    this.u.uScreen.value.set(w, h);
    this.down.forEach((t, i) => t.setSize(Math.max(1, w >> (i + 1)), Math.max(1, h >> (i + 1))));
    this.camera.aspect = width / height;
  }

  // ── Data ─────────────────────────────────────────────────────────────────

  /** `list`: `[{ x, z, side, height, color: [r,g,b] linear, glow, flags, phase, index }]`, buildings and their roofs. */
  setBuildings(list) {
    for (const [set, roof] of [[this.buildings, false], [this.roofs, true]]) {
      set.setCount(list.length);
      const { aPlace, aColor, aState } = set.arrays;
      list.forEach((b, i) => {
        aPlace.set([b.x, b.z, b.side, b.height], i * 4);
        aColor.set(b.color, i * 3);
        aState.set([b.glow, b.flags | (roof ? 16 : 0), b.phase, b.index], i * 4);
      });
      set.touch();
    }
  }

  /** Glow of building `i` (0..1); call `commitGlow()` once after a batch. */
  setGlow(i, glow) {
    this.buildings.arrays.aState[i * 4] = glow;
    this.roofs.arrays.aState[i * 4] = glow;
  }

  commitGlow() {
    this.buildings.touch('aState');
    this.roofs.touch('aState');
  }

  /** `boxes` and `rounds`: `[{ x, y, z, sx, sy, sz, color }]` plain blocks of a hall (y is the bottom). */
  setProps(boxes, rounds) {
    for (const [set, list] of [[this.props, boxes], [this.rounds, rounds]]) {
      set.setCount(list.length);
      const { aPlace, aColor, aState } = set.arrays;
      // A prop reuses the building shader: width sx, height sy, and its depth sz in aState.z.
      list.forEach((b, i) => {
        aPlace.set([b.x, b.z, b.sx, b.sy], i * 4);
        aColor.set(b.color, i * 3);
        aState.set([1, 32, b.sz, -10], i * 4);
      });
      set.touch();
    }
  }

  /** `list`: `[{ x, y, z, cell, flags, phase, color }]`. */
  setSprites(list) {
    this.sprites.setCount(list.length);
    const { aPlace, aLook, aColor } = this.sprites.arrays;
    list.forEach((s, i) => {
      aPlace.set([s.x, s.y ?? 0, s.z, i], i * 4);
      aLook.set([s.cell, s.flags, s.phase, 0], i * 4);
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

  commitSprites() {
    this.sprites.touch('aPlace', 'aLook');
  }

  /** The avatar atlas: a canvas of `cellsX` by `cellsY` heads of 6x6 pixels. */
  setAtlas(canvas, cellsX, cellsY) {
    this.u.uAtlas.value?.dispose();
    const t = new THREE.CanvasTexture(canvas);
    t.magFilter = THREE.NearestFilter;
    t.minFilter = THREE.NearestFilter;
    t.generateMipmaps = false;
    t.colorSpace = THREE.SRGBColorSpace;
    t.flipY = false;
    this.u.uAtlas.value = t;
    this.u.uAtlasCells.value.set(cellsX, cellsY);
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

  /** Icons that stay: `[{ at: [x,y,z], kind, size, color }]`. */
  setIcons(list) {
    this.icons.setCount(list.length);
    const { aFrom, aTo, aKind, aColor } = this.icons.arrays;
    list.forEach((e, i) => {
      aFrom.set([...e.at, 0], i * 4);
      aTo.set([...e.at, 0], i * 4);
      aKind.set([e.kind, 0, e.size ?? 1, 0], i * 4);
      aColor.set(e.color ?? [1, 1, 1], i * 3);
    });
    this.icons.touch();
  }

  /** Which sets are drawn: the island's or the hall's. */
  setMode(mode) {
    const island = mode === 'island';
    this.u.uMode.value = island ? 0 : 1;
    this.u.uSpriteScale.value = island ? 1.3 : 1.1;
    this.buildings.visible = island;
    this.roofs.visible = island;
    this.icons.visible = island;
    this.props.visible = !island;
    this.rounds.visible = !island;
  }

  // ── Camera ───────────────────────────────────────────────────────────────

  aim(orbit, range) {
    const { u, camera } = this, { now } = orbit;
    const [ox, oy, oz] = orbit.offset();
    camera.near = Math.max(0.1, now.zoom * 0.02);
    camera.far = now.zoom * 6 + range * 2 + 100;
    camera.position.set(now.x + ox, oy, now.z + oz);
    camera.lookAt(now.x, 0, now.z);
    camera.updateProjectionMatrix();
    camera.updateMatrixWorld();
    u.uPx.value = (this.size.height * this.size.ratio) / (2 * Math.tan((FOV * Math.PI) / 360));
    u.uFog.value.set(now.zoom * 1.6 + range * 0.8, now.zoom * 4 + range * 2.2);
    u.uRange.value = range * 1.6 + now.zoom * 2 + 60;
    u.uCenter.value.set(now.x, 0, now.z);
  }

  /** Project world coordinates to CSS pixels; null behind the camera. */
  project(x, y, z) {
    const p = new THREE.Vector3(x, y, z).applyMatrix4(this.camera.matrixWorldInverse);
    if (p.z > -0.05) return null;
    const depth = -p.z;
    p.applyMatrix4(this.camera.projectionMatrix);
    return { x: (p.x * 0.5 + 0.5) * this.size.width, y: (0.5 - p.y * 0.5) * this.size.height, depth };
  }

  /** The ground point `[x, z]` under a point of the screen, or null. */
  groundAt(px, py) {
    const ray = new THREE.Vector3((px / this.size.width) * 2 - 1, 1 - (py / this.size.height) * 2, 0.5)
      .unproject(this.camera).sub(this.camera.position).normalize();
    const t = -this.camera.position.y / ray.y;
    if (!(t > 0) || t > 5000) return null;
    return [this.camera.position.x + ray.x * t, this.camera.position.z + ray.z * t];
  }

  // ── Drawing ──────────────────────────────────────────────────────────────

  pass(material, target) {
    this.postMesh.material = material;
    this.renderer.setRenderTarget(target);
    this.renderer.render(this.postScene, this.flat);
  }

  render() {
    if (this.fxDirty) { this.fx.touch(); this.fxDirty = false; }
    const { renderer: r, down, post } = this;
    r.info.reset();
    r.setRenderTarget(this.main);
    r.clear();
    r.render(this.scene, this.camera);
    let source = this.main;
    down.forEach((target, i) => {
      const u = post.down.uniforms;
      u.uSource.value = source.texture;
      u.uTexel.value.set(1 / source.width, 1 / source.height);
      u.uFirst.value = i === 0 ? 1 : 0;
      this.pass(post.down, target);
      source = target;
    });
    for (let i = down.length - 1; i > 0; i--) {
      const u = post.up.uniforms;
      u.uSource.value = down[i].texture;
      u.uTexel.value.set(1 / down[i].width, 1 / down[i].height);
      u.uGain.value = 0.72;
      this.pass(post.up, down[i - 1]);
    }
    post.out.uniforms.uSource.value = this.main.texture;
    post.out.uniforms.uBloom.value = down[0].texture;
    this.pass(post.out, null);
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
      const { renderer: r, camera } = this, { width, height } = this.size, ratio = Math.max(1, this.size.ratio);
      const half = (PICK_SIZE - 1) / 2;
      const retro = this.u.uRetro.value;
      this.u.uRetro.value = 0;
      camera.setViewOffset(width * ratio, height * ratio, Math.round(x * ratio) - half, Math.round(y * ratio) - half, PICK_SIZE, PICK_SIZE);
      r.setRenderTarget(this.pickTarget);
      r.setClearColor(0x000000, 0);
      r.clear();
      r.render(this.pickScene, camera);
      camera.clearViewOffset();
      this.u.uRetro.value = retro;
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
      return building !== null ? { building } : null;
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
    for (const set of [this.buildings, this.roofs, this.props, this.rounds, this.sprites, this.fx, this.icons]) set.dispose();
    this.u.uAtlas.value?.dispose();
    for (const item of this.disposables) item.dispose();
    this.renderer.dispose();
    this.renderer.forceContextLoss();
  }
}
