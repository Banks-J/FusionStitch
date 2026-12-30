// SPDX-License-Identifier: GPL-3.0-only
// Live preview: plays both lens videos and stitches them on the graphics card.
// The maths matches crates/core (geom.rs, lens.rs and stitch.rs).

const VERTEX = `#version 300 es
in vec2 corner;
out vec2 at;
void main() { at = corner * vec2(0.5, -0.5) + 0.5; gl_Position = vec4(corner, 0.0, 1.0); }`;

const FRAGMENT = `#version 300 es
precision highp float;
in vec2 at;
out vec4 color;
uniform sampler2D images[2];
uniform mat3 turn[2];
uniform vec4 poly[2];
uniform vec2 center[2], size[2];
uniform float aspect, spread, feather;  // spread 0 shows the whole sphere
const float PI = 3.14159265358979;

vec3 direction() {
  if (spread == 0.0) {
    float lon = (at.x - 0.5) * 2.0 * PI, lat = (0.5 - at.y) * PI;
    return vec3(cos(lat) * sin(lon), sin(lat), cos(lat) * cos(lon));
  }
  return normalize(vec3((2.0 * at.x - 1.0) * spread, (1.0 - 2.0 * at.y) * spread / aspect, 1.0));
}

// Position in the lens image, and the angle from the lens axis.
vec3 project(int i, vec3 dir) {
  vec3 d = turn[i] * dir;
  float side = length(d.xy), a = atan(side, d.z);
  float r = a * (poly[i].x + a * (poly[i].y + a * (poly[i].z + a * poly[i].w)));
  vec2 p = side > 1e-6 ? d.xy / side * r : vec2(0.0);
  return vec3(center[i] + vec2(p.x, -p.y) * size[i], a);
}

void main() {
  vec3 dir = direction(), f = project(0, dir), b = project(1, dir);
  float share = smoothstep(0.0, 1.0, (b.z - f.z) / (2.0 * feather) + 0.5);
  color = vec4(mix(textureLod(images[1], b.xy, 0.0).rgb, textureLod(images[0], f.xy, 0.0).rgb, share), 1.0);
}`;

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
    const gl = this.gl = canvas.getContext('webgl2', { antialias: false, preserveDrawingBuffer: true });
    if (!gl) throw Error('This browser has WebGL turned off, which the preview needs.');
    const program = gl.createProgram();
    for (const [type, text] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, text);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw Error(gl.getShaderInfoLog(shader));
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    gl.useProgram(program);
    this.at = name => gl.getUniformLocation(program, name);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const corner = gl.getAttribLocation(program, 'corner');
    gl.enableVertexAttribArray(corner);
    gl.vertexAttribPointer(corner, 2, gl.FLOAT, false, 0, 0);
    this.textures = [0, 1].map(i => {
      const texture = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      for (const [key, value] of [[gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
        [gl.TEXTURE_MIN_FILTER, gl.LINEAR], [gl.TEXTURE_MAG_FILTER, gl.LINEAR]]) {
        gl.texParameteri(gl.TEXTURE_2D, key, value);
      }
      gl.uniform1i(this.at(`images[${i}]`), i);
      return texture;
    });
  }

  upload(i, video) {
    const gl = this.gl;
    gl.activeTexture(gl.TEXTURE0 + i);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, video);
  }

  /** `turns`: rotation from the picture to each lens. `fov` 0 shows the whole sphere. */
  draw(lenses, turns, fov, feather, aspect) {
    const { gl, canvas } = this;
    const ratio = Math.min(devicePixelRatio || 1, 2);
    const [w, h] = [Math.round(canvas.clientWidth * ratio), Math.round(canvas.clientHeight * ratio)];
    if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
    const shape = aspect || w / h;
    const [pw, ph] = w / h > shape ? [Math.round(h * shape), h] : [w, Math.round(w / shape)];
    gl.viewport(0, 0, w, h);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.viewport((w - pw) >> 1, (h - ph) >> 1, pw, ph);
    lenses.forEach((lens, i) => {
      gl.uniformMatrix3fv(this.at(`turn[${i}]`), true, turns[i].flat());
      gl.uniform4fv(this.at(`poly[${i}]`), lens.poly);
      gl.uniform2fv(this.at(`center[${i}]`), lens.center);
      gl.uniform2fv(this.at(`size[${i}]`), lens.scale);
    });
    gl.uniform1f(this.at('aspect'), shape);
    gl.uniform1f(this.at('spread'), fov ? Math.tan(radians(fov) / 2) : 0);
    gl.uniform1f(this.at('feather'), radians(feather));
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }
}

/** Plays the front and back videos in step. Times are on the front recording's clock. */
export class Pair {
  constructor(files, starts, onFrame) {
    this.times = [null, null];
    this.shift = [0, 0];
    this.onFrame = onFrame;
    this.closed = false;
    this.videos = files.map((file, i) => {
      const video = document.createElement('video');
      video.muted = i === 1;
      video.playsInline = true;
      video.preload = 'auto';
      // The type has to be given, as .LRV means nothing to a browser.
      video.src = URL.createObjectURL(file.slice(0, file.size, 'video/mp4'));
      return video;
    });
    this.ready = Promise.all(this.videos.map((video, i) => new Promise((done, fail) => {
      video.onerror = () => fail(Error('This browser can\'t play the preview (H.264 video). Exports still work.'));
      this.watch(video, i, first => {
        // Cut files may start late. Some browsers count that gap, others skip it.
        this.shift[i] = starts[i] > 0.02 && first < starts[i] / 2 ? starts[i] : 0;
        done();
      });
    })));
  }

  watch(video, i, onFirst) {
    let first = onFirst;
    const take = time => {
      if (this.closed) return;
      // The picture can be newer than the announced one. Stabilisation needs the
      // exact time, which a captured frame carries. Firefox always says 0 here.
      let frame = null;
      try { frame = new VideoFrame(video); } catch { /* not supported here */ }
      const exact = frame && frame.timestamp / 1e6;
      if (exact > 0 && Math.abs(exact - time) < 0.2) time = exact;
      if (first) { first(time); first = null; }
      this.times[i] = time + this.shift[i];
      this.onFrame(i, frame || video);
      frame?.close();
      if (i === 0) this.align();
    };
    if (video.requestVideoFrameCallback) {
      const next = (_, info) => {
        take(info.mediaTime);
        if (!this.closed) video.requestVideoFrameCallback(next);
      };
      video.requestVideoFrameCallback(next);
    } else {
      const tick = () => {
        if (this.closed) return;
        if (video.readyState >= 2 && !video.paused) take(video.currentTime);
        requestAnimationFrame(tick);
      };
      video.onloadeddata = video.onseeked = () => take(video.currentTime);
      tick();
    }
  }

  align() {
    const [front, back] = this.videos;
    if (front.paused || this.times[1] === null || back.seeking) return;
    const behind = front.currentTime + this.shift[0] - back.currentTime - this.shift[1];
    if (Math.abs(behind) > 0.4) back.currentTime += behind;
    else back.playbackRate = Math.abs(behind) > 0.012 ? 1 + Math.max(-0.25, Math.min(0.25, behind * 2)) : 1;
  }

  get playing() { return !this.videos[0].paused; }

  seek(time) {
    this.videos.forEach((v, i) => { v.currentTime = Math.max(0, time - this.shift[i]); });
  }

  async play() {
    this.videos[1].currentTime = Math.max(0, this.videos[0].currentTime + this.shift[0] - this.shift[1]);
    await Promise.all(this.videos.map(v => v.play()));
  }

  pause() {
    this.videos.forEach(v => v.pause());
    this.videos[1].playbackRate = 1;
    this.seek(this.videos[0].currentTime + this.shift[0]);
  }

  close() {
    this.closed = true;
    for (const v of this.videos) {
      v.pause();
      URL.revokeObjectURL(v.src);
      v.removeAttribute('src');
      v.load();
    }
  }
}
