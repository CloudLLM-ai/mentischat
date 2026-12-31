// Orbit camera of the World view, after the MentisDB dashboard's 3D memory view: a goal the
// user steers and a `now` that follows it with a short lag, eased flights that rise on long
// trips, and an `instant` mode for reduced motion. No WebGL and no DOM.

export const FOV = 36;
const MIN_PITCH = 0.18, MAX_PITCH = 1.45;
const HALF_TAN = Math.tan((FOV * Math.PI) / 360);
const KEYS = ['x', 'z', 'zoom', 'yaw', 'pitch', 'roll'];

const clamp = (v, low, high) => Math.min(high, Math.max(low, v));
const ease = t => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

export class OrbitCamera {
  constructor() {
    this.goal = { x: 0, z: 0, zoom: 60, yaw: 0.6, pitch: 0.85, roll: 0 };
    this.now = { ...this.goal };
    /** The target stays within `radius` of the centre; zoom within [minZoom, maxZoom]. */
    this.bounds = { radius: 40, minZoom: 6, maxZoom: 260 };
    this.flight = null;
    this.instant = false;
  }

  setBounds(radius, minZoom, maxZoom) {
    Object.assign(this.bounds, { radius, minZoom, maxZoom });
    this.constrain(this.goal);
  }

  constrain(s) {
    const b = this.bounds;
    s.zoom = clamp(s.zoom, b.minZoom, b.maxZoom);
    s.pitch = clamp(s.pitch, MIN_PITCH, MAX_PITCH);
    s.roll = clamp(s.roll, -Math.PI / 2, Math.PI / 2);
    const r = Math.hypot(s.x, s.z);
    if (r > b.radius) { s.x *= b.radius / r; s.z *= b.radius / r; }
    return s;
  }

  jump(view) {
    this.flight = null;
    this.constrain(Object.assign(this.goal, view));
    Object.assign(this.now, this.goal);
  }

  /** Glide to a view; long trips rise on the way. */
  flyTo(view, seconds = 0) {
    const to = this.constrain({ ...this.now, roll: this.goal.roll, ...view });
    to.yaw = this.now.yaw + Math.atan2(Math.sin(to.yaw - this.now.yaw), Math.cos(to.yaw - this.now.yaw));
    if (this.instant) { this.jump(to); return; }
    const from = { ...this.now };
    const trip = Math.hypot(to.x - from.x, to.z - from.z) / Math.max(10, this.visibleWidth(Math.max(from.zoom, to.zoom)));
    const duration = seconds || clamp(0.6 + 0.3 * Math.log2(1 + trip * 2), 0.6, 1.8);
    this.flight = { from, to, duration, at: 0, rise: Math.min(1.2, 0.6 * Math.log2(1 + Math.max(0, trip - 0.3))) };
    Object.assign(this.goal, to);
  }

  /** The user's hand always wins over a flight. */
  grab() {
    if (this.flight) { this.flight = null; Object.assign(this.goal, this.now); }
  }

  visibleWidth(zoom = this.now.zoom) {
    return 2 * HALF_TAN * zoom * 1.6;
  }

  orbit(dx, dy) {
    this.grab();
    this.goal.yaw -= dx * 0.0062;
    this.goal.pitch += dy * 0.0046;
    this.constrain(this.goal);
  }

  /** Positive angles turn the map clockwise on the screen. */
  rollBy(radians) {
    this.grab();
    this.goal.roll += radians;
    this.constrain(this.goal);
  }

  level() {
    this.jump({ roll: 0 });
  }

  /** The lookAt up vector: rotate the level screen's up toward its left. */
  up() {
    const { yaw, pitch, roll } = this.now;
    const tilt = Math.sin(pitch) * Math.cos(roll), left = Math.sin(roll);
    return [
      -Math.sin(yaw) * tilt - Math.cos(yaw) * left,
      Math.cos(pitch) * Math.cos(roll),
      -Math.cos(yaw) * tilt + Math.sin(yaw) * left,
    ];
  }

  /** Move the target with the pointer: `dx`, `dy` in pixels of a view `height` high. */
  pan(dx, dy, height) {
    this.grab();
    const { goal, now } = this;
    const unit = (2 * HALF_TAN * now.zoom) / height;
    const cos = Math.cos(now.yaw), sin = Math.sin(now.yaw);
    const c = Math.cos(now.roll), s = Math.sin(now.roll);
    const right = -(dx * c + dy * s) * unit;
    const ahead = (dy * c - dx * s) * unit / Math.max(0.35, Math.sin(now.pitch));
    goal.x += right * cos - ahead * sin;
    goal.z += -right * sin - ahead * cos;
    this.constrain(goal);
  }

  /** Move the target by a step in screen directions (keyboard): `forward`, `side` in world units. */
  step(forward, side) {
    this.grab();
    const cos = Math.cos(this.now.yaw), sin = Math.sin(this.now.yaw);
    this.goal.x += side * cos - forward * sin;
    this.goal.z += -side * sin - forward * cos;
    this.constrain(this.goal);
  }

  zoomBy(factor) {
    this.grab();
    this.goal.zoom *= factor;
    this.constrain(this.goal);
  }

  /** Advance by `dt` seconds; true while anything still moves. */
  update(dt) {
    const { now, goal } = this;
    if (this.flight) {
      const f = this.flight;
      f.at = Math.min(1, f.at + dt / f.duration);
      const t = ease(f.at);
      for (const key of KEYS) now[key] = f.from[key] + (f.to[key] - f.from[key]) * t;
      const log = Math.log(f.from.zoom) * (1 - t) + Math.log(f.to.zoom) * t;
      now.zoom = Math.exp(log + f.rise * Math.sin(Math.PI * t) ** 2);
      if (f.at === 1) { this.flight = null; Object.assign(now, f.to); }
      return true;
    }
    const k = this.instant ? 1 : 1 - Math.exp(-dt * 12);
    let moving = false;
    for (const key of KEYS) {
      const delta = goal[key] - now[key];
      const small = key === 'zoom' ? now.zoom * 1e-4 : 1e-4;
      if (Math.abs(delta) > small) { now[key] += delta * k; moving = true; } else now[key] = goal[key];
    }
    return moving;
  }

  /** Camera position relative to the target. */
  offset(s = this.now) {
    const flat = Math.cos(s.pitch) * s.zoom;
    return [Math.sin(s.yaw) * flat, Math.sin(s.pitch) * s.zoom, Math.cos(s.yaw) * flat];
  }
}
