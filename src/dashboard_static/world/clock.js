// The hall's wall clock. Coordinates are canvas pixels, with a–f clockwise from
// the top and g across the middle.
export const CLOCK_WIDTH = 48, CLOCK_HEIGHT = 18;
const bars = {
  a: [1, 0, 6, 2], b: [6, 1, 2, 6], c: [6, 7, 2, 6], d: [1, 12, 6, 2],
  e: [0, 7, 2, 6], f: [0, 1, 2, 6], g: [1, 6, 6, 2],
};
const digits = ['abcdef', 'bc', 'abdeg', 'abcdg', 'bcfg', 'acdfg', 'acdefg', 'abc', 'abcdefg', 'abcdfg'];

/** The lit bars of one decimal digit. */
export function segments(digit) {
  return digits[digit];
}

/** Local HH:MM, leaving room for the colon while it is off. */
export function clockText(now, reduced = false) {
  const two = n => String(n).padStart(2, '0');
  return two(now.getHours()) + (reduced || now.getSeconds() % 2 === 0 ? ':' : ' ') + two(now.getMinutes());
}

/** Repaint and upload only when the visible face changes. */
export function clockPainter(ctx, texture) {
  let shown;
  return (now, reduced) => {
    const text = clockText(now, reduced);
    if (text === shown) return;
    shown = text;
    ctx.fillStyle = '#000';
    ctx.fillRect(0, 0, CLOCK_WIDTH, CLOCK_HEIGHT);
    ctx.fillStyle = '#ff2424';
    if (text[2] === ':') {
      ctx.fillRect(23, 5, 2, 2);
      ctx.fillRect(23, 11, 2, 2);
    }
    for (const i of [0, 1, 3, 4]) {
      const left = [2, 12, 0, 28, 38][i];
      for (const bar of segments(text[i])) {
        const [x, y, w, h] = bars[bar];
        ctx.fillRect(left + x, 2 + y, w, h);
      }
    }
    texture.needsUpdate = true;
  };
}

/** One face per World view, moved to the hall's clock wall on each hall build.
 * The scene's two render targets take colour with glow, and the surface normal. */
export function wallClock(THREE) {
  const canvas = document.createElement('canvas');
  canvas.width = CLOCK_WIDTH;
  canvas.height = CLOCK_HEIGHT;
  const texture = new THREE.CanvasTexture(canvas);
  texture.magFilter = texture.minFilter = THREE.NearestFilter;
  texture.generateMipmaps = false;
  const paint = clockPainter(canvas.getContext('2d'), texture);
  const material = new THREE.ShaderMaterial({
    glslVersion: THREE.GLSL3,
    uniforms: { face: { value: texture } },
    vertexShader: `
      out vec2 pixel;
      void main() {
        pixel = uv;
        gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
      }`,
    fragmentShader: `
      uniform sampler2D face;
      in vec2 pixel;
      layout(location = 0) out vec4 colour;
      layout(location = 1) out vec4 surface;
      void main() {
        vec3 rgb = texture(face, pixel).rgb;
        colour = vec4(rgb, rgb.r * 0.6);
        surface = vec4(0.5, 0.5, 1.0, 1.0);
      }`,
  });
  const mesh = new THREE.Mesh(new THREE.PlaneGeometry(CLOCK_WIDTH, CLOCK_HEIGHT), material);
  let second, motion;
  return {
    mount(wall, position, turn) {
      mesh.position.set(...position);
      mesh.rotation.y = turn;
      wall.add(mesh);
    },
    frame(reduced) {
      const tick = Math.floor(Date.now() / 1000);
      if (second === tick && motion === reduced) return;
      second = tick;
      motion = reduced;
      paint(new Date(tick * 1000), reduced);
    },
    dispose() {
      mesh.removeFromParent();
      mesh.geometry.dispose();
      material.dispose();
      texture.dispose();
    },
  };
}
