// SPDX-License-Identifier: GPL-3.0-only
// Export on the graphics card: decodes, stitches and encodes in the browser. The
// server only puts the finished packets into an MP4 download.
import { Aligner, Matcher, View, follow, fromView, lensTurns } from './view.js';

/** Codec names with the smallest level that allows the picture size. */
function codecName(h265, width, height) {
  const area = width * height;
  if (h265) return `hvc1.1.6.L${area <= 2228224 ? 123 : area <= 8912896 ? 153 : 183}.B0`;
  return `avc1.6400${area <= 2228224 ? '2A' : area <= 9437184 ? '34' : '3C'}`;
}

/** Megabits per second for each quality setting at 4K and 30 frames per second. */
const RATES = { 14: 180, 16: 110, 19: 75, 23: 40 };

function encoderSetup({ h265, width, height, quality, fps }) {
  const share = (width * height * fps) / (3840 * 1920 * 30);
  const bitrate = Math.round(RATES[quality] * 1e6 * share ** 0.75 * (h265 ? 0.7 : 1));
  return {
    codec: codecName(h265, width, height), width, height, bitrate, framerate: fps,
    hardwareAcceleration: 'prefer-hardware', latencyMode: 'quality',
    ...(h265 ? { hevc: { format: 'hevc' } } : { avc: { format: 'avc' } }),
  };
}

/** Whether this browser can export with these settings on the graphics card. */
export async function canExport(options) {
  if (!globalThis.VideoEncoder || !globalThis.VideoDecoder) return false;
  try {
    return (await VideoEncoder.isConfigSupported(encoderSetup(options))).supported === true;
  } catch { return false; }
}

const wait = (target, event) => new Promise(done => target.addEventListener(event, done, { once: true }));

/** Joins the indexes of a lens' chapters. Packets get their chapter's number. */
export function joinChapters(indexes) {
  if (indexes.some(i => !i)) return null;
  const [{ scale, setup }] = indexes, packets = [];
  let start = 0;
  indexes.forEach((index, chapter) => {
    if (index.scale !== scale || index.setup.join() !== setup.join()) {
      throw Error('The chapters were recorded in different formats.');
    }
    let length = 0;
    for (const [offset, size, time, duration, key] of index.packets) {
      packets.push([offset, size, time + start, duration, key, chapter]);
      length += duration;
    }
    start += length;
  });
  return { scale, setup, packets };
}

/** Hands out the frames of a recording one after another, from a given one on. */
class Reader {
  constructor(files, index, first) {
    this.files = files;
    // Frames are numbered in the order they are shown, packets in the order they
    // are stored. Decoding has to begin at a key frame before the first one.
    const times = index.packets.map(p => p[2]).sort((a, b) => a - b), from = times[first];
    const start = index.packets.findLastIndex(p => p[4] && p[2] <= from);
    this.packets = index.packets.slice(Math.max(0, start));
    this.from = (from - index.packets[0][3] / 2) / index.scale * 1e6;
    this.scale = index.scale;
    this.next = 0;
    this.frames = [];
    this.waiting = null;
    this.block = null;
    const setup = new Uint8Array(index.setup);
    const hex = n => n.toString(16).padStart(2, '0');
    this.decoder = new VideoDecoder({
      output: frame => {
        if (this.closed || frame.timestamp < this.from) return frame.close();
        this.frames.push(frame);
        this.wake();
      },
      error: e => { this.failed = e; this.wake(); },
    });
    this.decoder.configure({
      codec: `avc1.${hex(setup[1])}${hex(setup[2])}${hex(setup[3])}`, description: setup,
      hardwareAcceleration: 'no-preference', optimizeForLatency: false,
    });
    this.feeding = this.feed().catch(e => { this.failed = e; this.wake(); });
  }

  wake() { this.waiting?.(); this.waiting = null; }

  /** Reads ahead in larger blocks, as single reads are slow. */
  async bytes(offset, size, chapter) {
    const b = this.block;
    if (!b || b.chapter !== chapter || offset < b.at || offset + size > b.at + b.data.byteLength) {
      const data = await this.files[chapter].slice(offset, offset + Math.max(size, 4 << 20)).arrayBuffer();
      this.block = { at: offset, data, chapter };
    }
    return new Uint8Array(this.block.data, offset - this.block.at, size);
  }

  async feed() {
    for (const [offset, size, time, duration, key, chapter] of this.packets) {
      while (!this.closed && (this.decoder.decodeQueueSize > 8 || this.frames.length > 6)) {
        await (this.frames.length > 6 ? new Promise(done => { this.taken = done; }) : wait(this.decoder, 'dequeue'));
      }
      if (this.closed || this.failed) return;
      this.decoder.decode(new EncodedVideoChunk({
        type: key ? 'key' : 'delta', timestamp: Math.round(time / this.scale * 1e6),
        duration: Math.round(duration / this.scale * 1e6), data: await this.bytes(offset, size, chapter),
      }));
    }
    await this.decoder.flush();
    this.ended = true;
    this.wake();
  }

  /** The next frame, or null at the end. The caller has to close it. */
  async frame() {
    while (!this.frames.length) {
      if (this.failed) throw Error(`Decoding failed: ${this.failed.message}`);
      if (this.ended || this.closed) return null;
      await new Promise(done => { this.waiting = done; });
    }
    const frame = this.frames.shift();
    this.taken?.();
    this.taken = null;
    return frame;
  }

  close() {
    this.closed = true;
    this.taken?.();
    this.frames.forEach(f => f.close());
    this.frames = [];
    if (this.decoder.state !== 'closed') this.decoder.close();
    this.wake();
  }
}

/** Colour matrix numbers used in MP4 files. */
const MATRICES = { bt709: 1, bt470bg: 5, smpte170m: 6 };

export class GpuExport {
  /**
   * `job`: files (chapters of each lens), indexes, audio, info, poses, settings, options and name.
   * `link`: ask, send, socket and download, which connect to the server.
   */
  constructor(job, link, onProgress) {
    Object.assign(this, { job, link, onProgress });
    this.stopped = false;
    this.ready = new Promise(done => { this.begin = done; });
  }

  stop() {
    this.stopped = true;
    this.begin();
  }

  async packet(isAudio, key, duration, data) {
    const socket = this.link.socket;
    const out = new Uint8Array(12 + data.byteLength), head = new DataView(out.buffer);
    head.setUint32(0, 0xffffffff, true);
    out[4] = isAudio ? 1 : 0;
    out[5] = key ? 1 : 0;
    head.setUint32(8, duration, true);
    out.set(data instanceof Uint8Array ? data : new Uint8Array(data), 12);
    // Don't pile up video in memory while the download is slower.
    while (socket.bufferedAmount > 32 << 20 && !this.stopped) await new Promise(done => setTimeout(done, 20));
    if (socket.readyState !== WebSocket.OPEN) throw Error('The connection was lost.');
    socket.send(out);
  }

  /** Sends the sound up to a time in seconds. */
  async sound(until) {
    const { audio, files } = this.job;
    if (!audio) return;
    if (!this.audioAt) {
      // Leave out the sound before the first frame.
      const { first } = this.job.settings, { scale, packets } = this.job.indexes[0];
      const skip = first * packets[0][3] / scale;
      let n = 0;
      for (let time = 0; n < audio.packets.length && time + 0.01 < skip; n++) time += audio.packets[n][3] / audio.scale;
      this.audioAt = { n, time: 0 };
    }
    const at = this.audioAt;
    while (at.n < audio.packets.length && at.time < until) {
      // Neighbouring packets are read together where possible.
      const [offset, size, , duration, , chapter] = audio.packets[at.n];
      await this.packet(true, true, duration, await files[0][chapter].slice(offset, offset + size).arrayBuffer());
      at.time += duration / audio.scale;
      at.n++;
    }
  }

  async run() {
    const { files, indexes, audio, info, poses, settings: s, options, name } = this.job;
    const { width, height, h265 } = options;
    const view = new View(new OffscreenCanvas(width, height));
    const readers = files.map((f, i) => new Reader(f, indexes[i], s.first));
    const matcher = s.match_exposure ? new Matcher() : null, aligner = s.align_close ? new Aligner() : null;
    // Whole frame durations, as the camera stores them.
    const { scale, packets } = indexes[0], duration = packets[0][3];
    const total = Math.min(s.frames, ...[info.frames, ...indexes.map(i => i.packets.length)].map(n => n - s.first));
    const seconds = duration / scale;
    let queue = Promise.resolve(), failed = null, sent = 0;
    const begin = performance.now();

    const start = async meta => {
      const colour = meta.decoderConfig.colorSpace || {};
      await this.link.ask('assemble', {
        width, height, h265, scale, is_360: !s.flat_fov,
        codec: [...new Uint8Array(meta.decoderConfig.description)],
        matrix: MATRICES[colour.matrix] || 1, full_range: colour.fullRange === true,
        audio: audio && [audio.setup, audio.scale],
      });
      this.link.download(name);
      await this.ready;  // the server has the download open
    };
    const encoder = new VideoEncoder({
      output: (chunk, meta) => {
        const data = new Uint8Array(chunk.byteLength);
        chunk.copyTo(data);
        const first = sent === 0, number = sent++;
        // Packets have to leave in order, and sending may have to wait.
        queue = queue.then(async () => {
          if (failed || this.stopped) return;
          if (Math.round(chunk.timestamp / 1e6 / seconds) !== number) throw Error('The encoder returned frames out of order.');
          if (first) await start(meta);
          if (this.stopped) return;
          await this.packet(false, chunk.type === 'key', duration, data);
          await this.sound((number + 1) * seconds);
          this.onProgress(number + 1, total, (performance.now() - begin) / 1000);
        }).catch(e => { failed ??= e; });
      },
      error: e => { failed ??= e; },
    });
    try {
      encoder.configure(encoderSetup(options));
      for (let n = 0; n < total && !this.stopped && !failed; n++) {
        const frames = await Promise.all(readers.map(r => r.frame()));
        if (frames.includes(null)) { frames.forEach(f => f?.close()); break; }
        frames.forEach((f, i) => { view.upload(i, f); f.close(); });
        const light = matcher?.update(view.measure('ring', info.lenses, s.back_adjust));
        const depth = aligner?.update(view.measure('band', info.lenses, s.back_adjust));
        const frame = s.first + n;
        const aim = s.keys.length ? follow(s.keys, frame) : { ...s, fov: s.flat_fov };
        const wanted = fromView(aim.yaw, aim.pitch, aim.roll);
        view.draw(info.lenses, lensTurns(info.lenses, poses, [frame, frame], wanted, s.back_adjust), {
          fov: s.flat_fov ? aim.fov : 0, feather: s.feather, light, depth, fine: true,
        });
        const picture = new VideoFrame(view.canvas, {
          timestamp: Math.round(n * seconds * 1e6), duration: Math.round(seconds * 1e6),
        });
        encoder.encode(picture, { keyFrame: n % 60 === 0 });
        picture.close();
        while (encoder.encodeQueueSize > 4 && !failed && !this.stopped) await wait(encoder, 'dequeue');
        if (n - sent > 60) await queue;
      }
      if (!failed && !this.stopped) await encoder.flush();
      await queue;
      if (failed) throw failed;
      if (this.stopped) return false;
      if (!sent) throw Error('The recordings contain no frames.');
      await this.sound(sent * seconds);
      this.link.send({ type: 'packets_done' });
      return true;
    } finally {
      readers.forEach(r => r.close());
      if (encoder.state !== 'closed') encoder.close();
      view.gl.getExtension('WEBGL_lose_context')?.loseContext();
    }
  }
}
