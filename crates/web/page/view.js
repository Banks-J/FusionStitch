// SPDX-License-Identifier: GPL-3.0-only
// Live preview: plays both lens videos and stitches them on the graphics card.
// The maths matches crates/core (geom.rs, lens.rs and stitch.rs).

const VERTEX = `#version 300 es
in vec2 corner;
out vec2 at;
void main() { at = corner * vec2(0.5, -0.5) + 0.5; gl_Position = vec4(corner, 0.0, 1.0); }`;

const COMMON = `#version 300 es
precision highp float;
precision highp int;
in vec2 at;
uniform sampler2D images[2];
uniform mat3 turn[2], rows[10];  // rows: like turn, at 5 moments of the readout
uniform bool rolling;
uniform vec4 depth[90];  // shift of close objects around the seam, see parallax.rs
uniform bool close;
uniform vec4 poly[2];
uniform vec2 center[2], size[2];
const float PI = 3.14159265358979;
const vec3 LUMA = vec3(0.2126, 0.7152, 0.0722);

// Position in the lens image, and the angle from the lens axis.
vec3 project(int i, vec3 d) {
  float side = length(d.xy), a = atan(side, d.z);
  float r = a * (poly[i].x + a * (poly[i].y + a * (poly[i].z + a * poly[i].w)));
  vec2 p = side > 1e-6 ? d.xy / side * r : vec2(0.0);
  return vec3(center[i] + vec2(p.x, -p.y) * size[i], a);
}

// The same for a direction in the picture, allowing for movement during the
// readout. See StitchMap::new in stitch.rs.
vec3 find(int i, vec3 d) {
  vec3 hit = project(i, turn[i] * d);
  if (rolling) for (int n = 0; n < 2; n++) {
    float row = clamp(hit.y, 0.0, 1.0) * 4.0;
    int k = min(int(row), 3);
    hit = project(i, mix(rows[i * 5 + k] * d, rows[i * 5 + k + 1] * d, row - float(k)));
  }
  return hit;
}

// Half the shift between the lenses for a direction from the front lens.
float parallax(vec3 d) {
  float off = degrees(atan(d.z, length(d.xy)));
  float fade = 1.0 - smoothstep(0.0, 1.0, (abs(off) - 5.0) / 25.0);
  float place = fract(atan(d.y, d.x) / (2.0 * PI)) * 360.0;
  int i = int(place) % 360, j = (i + 1) % 360;
  return fade * 0.5 * mix(depth[i / 4][i % 4], depth[j / 4][j % 4], fract(place));
}

// Moves a direction towards the front by an angle.
vec3 forward(vec3 d, float by) {
  float side = length(d.xy), off = atan(d.z, side) + by;
  return vec3(d.xy / max(side, 1e-6) * cos(off), sin(off));
}`;

const FRAGMENT = `${COMMON}
out vec4 color;
uniform float aspect, spread, feather;  // spread 0 shows the whole sphere
uniform float overall, local[32];       // brightness difference, see exposure.rs
uniform bool fine;                      // bicubic sampling, for exports

vec3 direction() {
  if (spread == 0.0) {
    float lon = (at.x - 0.5) * 2.0 * PI, lat = (0.5 - at.y) * PI;
    return vec3(cos(lat) * sin(lon), sin(lat), cos(lat) * cos(lon));
  }
  return normalize(vec3((2.0 * at.x - 1.0) * spread, (1.0 - 2.0 * at.y) * spread / aspect, 1.0));
}

vec4 weights(float t) {
  float t2 = t * t, t3 = t2 * t;
  return vec4(-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0, -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2);
}

vec3 look(int n, vec2 p) {
  if (!fine) return n == 0 ? textureLod(images[0], p, 0.0).rgb : textureLod(images[1], p, 0.0).rgb;
  ivec2 whole = n == 0 ? textureSize(images[0], 0) : textureSize(images[1], 0);
  vec2 q = p * vec2(whole) - 0.5, f = fract(q);
  ivec2 first = ivec2(floor(q)) - 1;
  vec4 wx = weights(f.x), wy = weights(f.y);
  vec3 sum = vec3(0.0);
  for (int j = 0; j < 4; j++) for (int i = 0; i < 4; i++) {
    ivec2 c = clamp(first + ivec2(i, j), ivec2(0), whole - 1);
    sum += (n == 0 ? texelFetch(images[0], c, 0).rgb : texelFetch(images[1], c, 0).rgb) * wx[i] * wy[j];
  }
  return clamp(sum, 0.0, 1.0);
}

vec3 adjust(vec3 c, float gain) {
  float y = dot(c, LUMA);
  return y * gain / (1.0 + (gain - 1.0) * y) + (c - y) * gain / (1.0 + (gain - 1.0) * 0.4);
}

void main() {
  vec3 dir = direction(), body = turn[0] * dir;
  float shift = close ? parallax(body) : 0.0;
  bool move = shift != 0.0;
  vec3 f = find(0, move ? forward(body, -shift) * turn[0] : dir);
  vec3 b = find(1, move ? forward(body, shift) * turn[0] : dir);
  float apart = b.z - f.z, share = smoothstep(0.0, 1.0, apart / (2.0 * feather) + 0.5);
  float reach = 1.0 - smoothstep(0.0, 1.0, abs(apart) / 2.0 / radians(40.0));
  float place = fract(atan(body.y, body.x) / (2.0 * PI)) * 32.0;
  int k = int(place) % 32;
  float gain = exp((overall + reach * mix(local[k], local[(k + 1) % 32], fract(place))) / 2.0);
  vec3 sum = vec3(0.0);
  if (share > 0.0) sum += share * adjust(look(0, f.xy), 1.0 / gain);
  if (share < 1.0) sum += (1.0 - share) * adjust(look(1, b.xy), gain);
  color = vec4(clamp(sum, 0.0, 1.0), 1.0);
}`;

// Both lenses' brightness for the same directions around the seam.
const RING = [720, 9];
const RING_FRAGMENT = `${COMMON}
out vec4 color;
float bright(int n, vec2 p) {
  float sum = 0.0;
  vec2 unit = 1.0 / vec2(n == 0 ? textureSize(images[0], 0) : textureSize(images[1], 0));
  for (int j = -1; j <= 1; j++) for (int i = -1; i <= 1; i++) {
    vec2 q = p + vec2(i, j) * unit;
    sum += dot(n == 0 ? textureLod(images[0], q, 0.0).rgb : textureLod(images[1], q, 0.0).rgb, LUMA);
  }
  return sum / 9.0;
}
void main() {
  float a = floor(gl_FragCoord.x) / ${RING[0]}.0 * 2.0 * PI;
  float off = radians((floor(gl_FragCoord.y) / ${RING[1] - 1}.0 * 2.0 - 1.0) * 4.0);
  vec3 dir = vec3(cos(off) * cos(a), cos(off) * sin(a), sin(off));
  color = vec4(bright(0, project(0, turn[0] * dir).xy), bright(1, project(1, turn[1] * dir).xy), 0.0, 1.0);
}`;

// The surroundings of the seam for finding close objects, see parallax.rs.
const BAND = [360, 49];
const BAND_FRAGMENT = `${COMMON}
out vec4 color;
void main() {
  vec2 cell = floor(gl_FragCoord.xy), sum = vec2(0.0);
  for (int j = 0; j < 3; j++) for (int i = 0; i < 4; i++) {
    float off = radians((cell.y - 24.0 + float(j) - 1.0) * 0.25);
    float a = radians(cell.x + (float(i) + 0.5) / 4.0 - 0.5);
    vec3 dir = vec3(cos(off) * cos(a), cos(off) * sin(a), sin(off));
    sum.x += dot(textureLod(images[0], project(0, turn[0] * dir).xy, 0.0).rgb, LUMA);
    sum.y += dot(textureLod(images[1], project(1, turn[1] * dir).xy, 0.0).rgb, LUMA);
  }
  color = vec4(sum / 12.0, 0.0, 1.0);
}`;

/** Finds the shift of close objects around the seam. Mirrors parallax.rs. */
export class Aligner {
  constructor() { this.reset(); }

  reset() { this.matches = this.shown = null; }

  update(pixels) {
    const P = 360, S = 41, LEAST = -8, fresh = new Float32Array(S * P), columns = new Float64Array(5 * P);
    const front = new Float64Array(49 * P), back = new Float64Array(49 * P);
    for (let n = 0; n < 49 * P; n++) { front[n] = pixels[4 * n]; back[n] = pixels[4 * n + 1]; }
    for (let s = 0; s < S; s++) {
      const shift = s + LEAST, less = Math.floor(shift / 2), f = 16 - less, b = 16 + shift - less;
      columns.fill(0);
      for (let r = 0; r < 17; r++) for (let i = 0; i < P; i++) {
        const p = front[(f + r) * P + i], q = back[(b + r) * P + i], c = 5 * i;
        columns[c] += p; columns[c + 1] += q; columns[c + 2] += p * p; columns[c + 3] += q * q; columns[c + 4] += p * q;
      }
      for (let i = 0; i < P; i++) {
        let p = 0, q = 0, pp = 0, qq = 0, pq = 0;
        for (let k = -3; k <= 3; k++) {
          const c = 5 * ((i + P + k) % P);
          p += columns[c]; q += columns[c + 1]; pp += columns[c + 2]; qq += columns[c + 3]; pq += columns[c + 4];
        }
        p /= 119; q /= 119;
        const spread = (Math.max(0, pp / 119 - p * p) + 6) * (Math.max(0, qq / 119 - q * q) + 6);
        fresh[s * P + i] = Math.max(0, (pq / 119 - p * q) / Math.sqrt(spread) - 0.35);
      }
    }
    const matches = this.matches ??= fresh.slice();
    for (let n = 0; n < S * P; n++) matches[n] += 0.15 * (fresh[n] - matches[n]);
    const steps = this.path(this.matches, P, S, LEAST);
    const weights = Array.from({ length: 9 }, (_, k) => Math.exp(-((k - 4) ** 2) / 4.5));
    const unit = radians(0.25) / weights.reduce((a, b) => a + b), old = this.shown;
    this.shown = new Float32Array(P).map((_, i) => {
      const v = weights.reduce((sum, w, k) => sum + w * steps[(i + P + k - 4) % P], 0) * unit;
      return old ? old[i] + 0.3 * (v - old[i]) : v;
    });
    return this.shown;
  }

  /** The shifts that match best without jumping between neighbours. */
  path(matches, P, S, LEAST) {
    const costs = new Float64Array(S * P), best = new Float64Array(S), came = new Uint8Array(S);
    for (let n = 0; n < S * P; n++) costs[n] = 0.1 * Math.min(Math.abs(Math.floor(n / P) + LEAST), 4) / 4 - matches[n];
    const from = new Uint8Array(3 * P * S), out = new Float32Array(P);
    let total = Float64Array.from({ length: S }, (_, s) => costs[s * P]), next = new Float64Array(S);
    for (let place = 1; place < 3 * P; place++) {
      // Cheapest way to each shift: from the best one overall, or step by step
      // from its neighbours. The same as trying all pairs, but faster.
      let low = 0;
      for (let s = 1; s < S; s++) if (total[s] < total[low]) low = s;
      const most = total[low] + 0.48;
      for (let s = 0; s < S; s++) { best[s] = total[s]; came[s] = s; }
      for (let s = 1; s < S; s++) if (best[s - 1] + 0.06 < best[s]) { best[s] = best[s - 1] + 0.06; came[s] = came[s - 1]; }
      for (let s = S - 2; s >= 0; s--) if (best[s + 1] + 0.06 < best[s]) { best[s] = best[s + 1] + 0.06; came[s] = came[s + 1]; }
      const i = place % P;
      for (let s = 0; s < S; s++) {
        const far = most < best[s];
        next[s] = (far ? most : best[s]) + costs[s * P + i];
        from[place * S + s] = far ? low : came[s];
      }
      [total, next] = [next, total];
    }
    let s = total.indexOf(Math.min(...total));
    for (let place = 3 * P - 1; place >= 0; place--) {
      if (place >= P && place < 2 * P) out[place - P] = s + LEAST;
      s = from[place * S + s];
    }
    return out;
  }
}

/** Follows the brightness difference between the lenses. Mirrors exposure.rs. */
export class Matcher {
  constructor() { this.reset(); }

  reset() { this.state = null; }

  update(pixels) {
    const odds = v => { const c = Math.min(247, Math.max(8, v)); return Math.log(c / (255 - c)); };
    const middle = list => list.sort((a, b) => a - b)[list.length >> 1];
    const clamp = (v, m) => Math.min(m, Math.max(-m, v));
    const usual = v => v >= 45 && v <= 225;
    const sectors = Array.from({ length: 32 }, () => []), mid = [];
    for (let i = 0; i < RING[0] * RING[1]; i++) {
      const [f, b] = [pixels[4 * i], pixels[4 * i + 1]], diff = odds(f) - odds(b);
      sectors[Math.round((i % RING[0]) / RING[0] * 32) % 32].push(diff);
      if (usual(f) && usual(b)) mid.push(diff);
    }
    const old = this.state;
    const overall = mid.length > RING[0] * RING[1] / 20 ? clamp(middle(mid), 1.4) : old ? old.overall : 0;
    const raw = sectors.map(s => clamp(middle(s) - overall, 1.2));
    const local = raw.map((v, i) => (raw[(i + 31) % 32] + 2 * v + raw[(i + 1) % 32]) / 4);
    const follow = (a, b) => a + 0.25 * (b - a);
    this.state = old ? { overall: follow(old.overall, overall), local: local.map((v, i) => follow(old.local[i], v)) }
      : { overall, local };
    return this.state;
  }
}

const radians = d => d * Math.PI / 180;
export const multiply = (a, b) =>
  a.map((_, r) => b[0].map((_, c) => a[r].reduce((sum, v, k) => sum + v * b[k][c], 0)));
export const transpose = m => m[0].map((_, c) => m.map(row => row[c]));

/** Orientation from yaw, pitch and roll in degrees, like Mat3::from_view. */
export function fromView(yaw, pitch, roll) {
  const [sy, cy] = [Math.sin(radians(yaw)), Math.cos(radians(yaw))];
  const [sp, cp] = [Math.sin(radians(-pitch)), Math.cos(radians(-pitch))];
  const [sr, cr] = [Math.sin(radians(-roll)), Math.cos(radians(-roll))];
  return multiply(multiply([[cy, 0, sy], [0, 1, 0], [-sy, 0, cy]], [[1, 0, 0], [0, cp, -sp], [0, sp, cp]]),
    [[cr, -sr, 0], [sr, cr, 0], [0, 0, 1]]);
}

export class View {
  constructor(canvas) {
    this.canvas = canvas;
    const gl = this.gl = canvas.getContext('webgl2', {
      alpha: false, antialias: false, preserveDrawingBuffer: true, powerPreference: 'high-performance',
    });
    if (!gl) throw Error('This browser has WebGL turned off, which the preview needs.');
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    this.main = this.program(FRAGMENT);
    this.ring = this.surroundings(RING_FRAGMENT, RING);
    this.band = this.surroundings(BAND_FRAGMENT, BAND);
    this.textures = [0, 1].map(i => {
      const texture = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      for (const [key, value] of [[gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
        [gl.TEXTURE_MIN_FILTER, gl.LINEAR], [gl.TEXTURE_MAG_FILTER, gl.LINEAR]]) {
        gl.texParameteri(gl.TEXTURE_2D, key, value);
      }
      return texture;
    });
  }

  /** A small picture of the area around the seam, for measuring. */
  surroundings(fragment, size) {
    const gl = this.gl, target = gl.createFramebuffer(), texture = gl.createTexture();
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, ...size);
    gl.bindFramebuffer(gl.FRAMEBUFFER, target);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return { ...this.program(fragment), target, size, pixels: new Uint8Array(4 * size[0] * size[1]) };
  }

  program(fragment) {
    const gl = this.gl, program = gl.createProgram();
    for (const [type, text] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, fragment]]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, text);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw Error(gl.getShaderInfoLog(shader));
      gl.attachShader(program, shader);
    }
    gl.bindAttribLocation(program, 0, 'corner');
    gl.linkProgram(program);
    const places = new Map();
    const at = name => {
      if (!places.has(name)) places.set(name, gl.getUniformLocation(program, name));
      return places.get(name);
    };
    return { program, at };
  }

  upload(i, picture) {
    const gl = this.gl;
    gl.activeTexture(gl.TEXTURE0 + i);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, picture);
  }

  use({ program, at }, lenses, turns) {
    const gl = this.gl;
    gl.useProgram(program);
    lenses.forEach((lens, i) => {
      gl.uniform1i(at(`images[${i}]`), i);
      gl.uniformMatrix3fv(at(`turn[${i}]`), true, turns[i].flat());
      gl.uniform4fv(at(`poly[${i}]`), lens.poly);
      gl.uniform2fv(at(`center[${i}]`), lens.center);
      gl.uniform2fv(at(`size[${i}]`), lens.scale);
    });
    gl.uniform1i(at('rolling'), turns.rows ? 1 : 0);
    if (turns.rows) gl.uniformMatrix3fv(at('rows[0]'), true, turns.rows.flat(3));
  }

  /** Reads `ring` (for the brightness) or `band` (for close objects). `backAdjust`
   * is the seam correction. */
  measure(what, lenses, backAdjust) {
    const { gl } = this, { target, size, pixels } = this[what];
    const turns = [lenses[0].rotation, multiply(lenses[1].rotation, transpose(fromView(...backAdjust)))];
    gl.bindFramebuffer(gl.FRAMEBUFFER, target);
    gl.viewport(0, 0, ...size);
    this.use(this[what], lenses, turns);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    gl.readPixels(0, 0, ...size, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return pixels;
  }

  /** Fits the drawing area to the space the page gives the canvas. */
  fit() {
    const ratio = Math.min(devicePixelRatio || 1, 2), canvas = this.canvas;
    const [w, h] = [Math.round(canvas.clientWidth * ratio), Math.round(canvas.clientHeight * ratio)];
    if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
  }

  /** `turns`: rotation from the picture to each lens. `fov` 0 shows the whole sphere. */
  draw(lenses, turns, { fov, feather, aspect, light, depth, fine }) {
    const { gl, canvas: { width: w, height: h } } = this;
    const shape = aspect || w / h;
    const [pw, ph] = w / h > shape ? [Math.round(h * shape), h] : [w, Math.round(w / shape)];
    gl.viewport(0, 0, w, h);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.viewport((w - pw) >> 1, (h - ph) >> 1, pw, ph);
    this.use(this.main, lenses, turns);
    const at = this.main.at;
    gl.uniform1f(at('aspect'), shape);
    gl.uniform1f(at('spread'), fov ? Math.tan(radians(fov) / 2) : 0);
    gl.uniform1f(at('feather'), radians(feather));
    gl.uniform1f(at('overall'), light ? light.overall : 0);
    gl.uniform1fv(at('local[0]'), light ? light.local : new Float32Array(32));
    gl.uniform1i(at('fine'), fine ? 1 : 0);
    gl.uniform1i(at('close'), depth ? 1 : 0);
    if (depth) gl.uniform4fv(at('depth[0]'), depth);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }
}

/** Direction at a frame, gliding between keyframes. Mirrors aim.rs. */
export function follow(keys, frame) {
  const next = keys.findIndex(k => k.frame > frame);
  if (next <= 0) return { ...(next === 0 ? keys[0] : keys[keys.length - 1]), frame };
  const [a, b] = [keys[next - 1], keys[next]];
  const x = (frame - a.frame) / (b.frame - a.frame), t = x * x * (3 - 2 * x);
  const glide = name => a[name] + (b[name] - a[name]) * t;
  const turn = (((b.yaw - a.yaw + 180) % 360) + 360) % 360 - 180;
  return { frame, yaw: a.yaw + turn * t, pitch: glide('pitch'), roll: glide('roll'), fov: glide('fov') };
}

const rows = (list, at) => [0, 3, 6].map(i => [...list.subarray(at + i, at + i + 3)]);

/** Numbers per frame in `poses`: camera and steadied orientation, and the movement
 * at 5 moments of the readout. */
const POSE = 9 * 7;

/** Rotation from the picture to each lens. `frames`: frame number shown by each
 * lens; `poses`: orientations from the server, or null. */
export function lensTurns(lenses, poses, frames, wanted, backAdjust) {
  const steadied = poses && rows(poses, frames[0] * POSE + 9);
  const moments = [];
  const turns = lenses.map((lens, i) => {
    const mount = i === 1 ? multiply(lens.rotation, transpose(fromView(...backAdjust))) : lens.rotation;
    if (!steadied) return multiply(mount, wanted);
    const start = frames[i] * POSE;
    const turn = multiply(transpose(rows(poses, start)), multiply(steadied, wanted));
    for (let k = 0; k < 5; k++) moments.push(multiply(mount, multiply(rows(poses, start + 18 + 9 * k), turn)));
    return multiply(mount, turn);
  });
  if (steadied) turns.rows = moments;
  return turns;
}

/** One lens: plays its chapters in a row with a single video element. */
class Side {
  /** `chapters`: start, length and position in the whole video, in seconds. */
  constructor(files, chapters, muted, onFrame) {
    Object.assign(this, { files, chapters, onFrame, time: null, chapter: -1, wanted: false, closed: false });
    const video = this.video = document.createElement('video');
    video.muted = muted;
    video.playsInline = true;
    video.preload = 'auto';
    this.ready = new Promise((done, fail) => {
      this.first = done;
      video.onerror = () => {
        if (!this.closed) fail(Error('This browser can\'t play the preview (H.264 video). Exports still work.'));
      };
    });
    video.onended = () => {
      if (this.chapter + 1 < this.files.length) this.load(this.chapter + 1, 0);
      else this.onEnd?.();
    };
    this.load(0, 0);
    this.watch();
  }

  load(chapter, time) {
    this.chapter = chapter;
    if (this.video.src) URL.revokeObjectURL(this.video.src);
    const file = this.files[chapter], { position, start } = this.chapters[chapter];
    this.base = position;
    // Cut files may start late. Some browsers count that gap, others skip it.
    // The first frame tells which; until then, assume that it is skipped.
    this.shift = start > 0.02 && !this.countsGap ? start : 0;
    this.checkGap = start > 0.02 && time === 0;
    // The type has to be given, as .LRV means nothing to a browser.
    this.video.src = URL.createObjectURL(file.slice(0, file.size, 'video/mp4'));
    if (time > 0) this.video.currentTime = Math.max(0, time - this.shift);
    if (this.wanted) this.video.play().catch(() => {});
  }

  take(time) {
    if (this.closed) return;
    if (this.checkGap) {
      this.countsGap = time >= this.chapters[this.chapter].start / 2;
      if (this.countsGap) this.shift = 0;
      this.checkGap = false;
    }
    // The picture can be newer than the announced one. Stabilisation needs the
    // exact time, which a captured frame carries. Firefox always says 0 here.
    let frame = null;
    try { frame = new VideoFrame(this.video); } catch { /* not supported here */ }
    const exact = frame && frame.timestamp / 1e6;
    if (exact > 0 && Math.abs(exact - time) < 0.2) time = exact;
    this.time = this.base + this.shift + time;
    this.onFrame(frame || this.video);
    frame?.close();
    this.first();
  }

  watch() {
    const video = this.video;
    if (video.requestVideoFrameCallback) {
      const next = (_, info) => {
        this.take(info.mediaTime);
        if (!this.closed) video.requestVideoFrameCallback(next);
      };
      video.requestVideoFrameCallback(next);
    } else {
      const tick = () => {
        if (this.closed) return;
        if (video.readyState >= 2 && !video.paused) this.take(video.currentTime);
        requestAnimationFrame(tick);
      };
      video.onloadeddata = video.onseeked = () => this.take(video.currentTime);
      tick();
    }
  }

  /** Position in the whole video. */
  get now() { return this.base + this.shift + this.video.currentTime; }

  get settled() { return this.video.readyState >= 2 && !this.video.seeking; }

  seek(time) {
    const after = this.chapters.findIndex(c => c.position > time + 1e-3);
    const chapter = Math.min((after < 0 ? this.chapters.length : after) - 1, this.files.length - 1);
    const inside = Math.max(0, time - this.chapters[chapter].position);
    if (chapter !== this.chapter) this.load(chapter, inside);
    else this.video.currentTime = Math.max(0, inside - this.shift);
  }

  play() {
    this.wanted = true;
    return this.video.play();
  }

  pause() {
    this.wanted = false;
    this.video.pause();
  }

  close() {
    this.closed = true;
    this.pause();
    URL.revokeObjectURL(this.video.src);
    this.video.removeAttribute('src');
    this.video.load();
  }
}

/** Plays the front and back videos in step. Times are on the front recording's
 * clock. `files` and `chapters` hold a list for each lens. */
export class Pair {
  constructor(files, chapters, onFrame) {
    this.sides = files.map((list, i) => new Side(list, chapters[i], i === 1, picture => {
      onFrame(i, picture);
      if (i === 0) this.align();
    }));
    this.ready = Promise.all(this.sides.map(s => s.ready));
  }

  get times() { return this.sides.map(s => s.time); }

  align() {
    const [front, back] = this.sides;
    if (!front.wanted || back.time === null || !back.settled) return;
    const behind = front.now - back.now, video = back.video;
    if (Math.abs(behind) > 0.4) back.seek(front.now);
    else video.playbackRate = Math.abs(behind) > 0.012 ? 1 + Math.max(-0.25, Math.min(0.25, behind * 2)) : 1;
  }

  get playing() { return this.sides[0].wanted; }

  set onEnd(action) { this.sides[0].onEnd = action; }

  set muted(on) { this.sides[0].video.muted = on; }

  seek(time) { this.sides.forEach(s => s.seek(time)); }

  async play() {
    this.sides[1].seek(this.sides[0].now);
    await Promise.all(this.sides.map(s => s.play()));
  }

  pause() {
    this.sides.forEach(s => s.pause());
    this.sides[1].video.playbackRate = 1;
    this.seek(this.sides[0].now);
  }

  close() { this.sides.forEach(s => s.close()); }
}
