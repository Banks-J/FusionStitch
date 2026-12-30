// SPDX-License-Identifier: GPL-3.0-only
import { GpuExport, canExport, joinChapters } from './export.js';
import { Aligner, Matcher, Pair, View, follow, fromView, lensTurns, multiply } from './view.js';

const $ = id => document.getElementById(id);
const STYLES = { natural: [0.3, 50], steady: [1, 100], glide: [4, 100] };
const SIZES = {
  360: [[3840, '4K (3840 × 1920)'], [5120, '5K (5120 × 2560)'], [1920, 'Small (1920 × 960)']],
  flat: [[1920, '1080p'], [2560, '1440p'], [3840, '4K'], [1280, '720p']],
};

const files = new Map();       // number -> File; the server only knows the numbers
let clips = [];
let socket, token, view, pair, clip, info, poses;
let calibrationFile = null;    // number of the last file picked for its calibration
let turn = 0, measured = null, seamTouched = false;
let look = { yaw: 0, pitch: 0, fov: 90 };  // where the user looks in the 360 preview
let dirty = false, exporting = false;
let cut = [0, 1];              // first frame, and the one after the last
let keys = [];                 // directions at certain frames, in order
let shownKey = null;           // frame whose direction the sliders show
let running = null;            // export on the graphics card
const matcher = new Matcher(), aligner = new Aligner();
let matchedAt = null, light = null, depth = null;

function problem(text) {
  $('problem-text').textContent = text || '';
  $('problem').hidden = !text;
}

// --- Connection -------------------------------------------------------------

function connect() {
  socket = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
  socket.binaryType = 'arraybuffer';
  socket.onmessage = event => handle(JSON.parse(event.data));
  socket.onclose = () => {
    token = null;
    setExporting(false);
    problem('The connection to FusionStitch was lost. Start it again, then reload this page.');
  };
}

const send = message => socket.send(JSON.stringify(message));

async function sendPiece({ request, file, offset, length }) {
  try {
    const data = new Uint8Array(await files.get(file).slice(offset, offset + length).arrayBuffer());
    const out = new Uint8Array(4 + data.length);
    new DataView(out.buffer).setUint32(0, request, true);
    out.set(data, 4);
    socket.send(out);
  } catch {
    send({ type: 'unreadable', request });
    problem('A recording can no longer be read. Was it moved, or its card removed?');
  }
}

function handle(m) {
  if (m.type === 'read') return sendPiece(m);
  if (m.type === 'session') {
    token = m.token;
    $('version').textContent = m.version;
    return;
  }
  if (m.type === 'progress') return showProgress(m);
  if (m.type === 'assembling') return running?.begin();
  if (m.type === 'assembled') {
    m.seconds = (performance.now() - running.since) / 1000;
    running = null;
  }
  if (m.type === 'exported' || m.type === 'assembled') {
    setExporting(false);
    $('export-result').textContent = `Finished in ${clock(m.seconds)}. Your browser saved the video with its downloads.`;
    return;
  }
  if (m.type === 'export_failed') {
    running?.stop();
    running = null;
    setExporting(false);
    $('export-result').textContent = m.text;
    return;
  }
  if (m.turn !== turn) return;  // about a clip that has been closed
  if (m.type === 'no_calibration') {
    $('calibration').hidden = false;
    note('Waiting for a lens calibration');
  } else if (m.type === 'open_failed') {
    note('');
    problem(`This clip can't be opened: ${m.text}`);
  } else if (m.type === 'opened') opened(m);
  else if (m.type === 'seam') {
    measured = m.adjust;
    info.measured = true;
    if (!seamTouched) useMeasured();
    showSeam();
  }
}

async function getIndex(file, kind) {
  const answer = await fetch(`/s/${token}/index/${file}/${kind}`);
  if (!answer.ok) throw Error(await answer.text());
  return answer.json();
}

async function ask(what, body) {
  const answer = await fetch(`/s/${token}/${what}`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
  });
  if (!answer.ok) throw Error(await answer.text());
  return answer;
}

// --- Choosing files ----------------------------------------------------------

/** Same rules as crates/core/src/clips.rs. */
function parseName(name) {
  const m = /^(?:GP(FR|BK)|G([FB])(\d\d))(\d{4})((?:[^0-9a-z].*)?)\.(MP4|LRV)$/i.exec(name);
  if (!m) return null;
  const side = (m[1] || m[2]).toUpperCase().startsWith('F') ? 0 : 1;
  return { side, part: Number(m[3] || 0), number: m[4], extra: m[5], small: m[6].toUpperCase() === 'LRV' };
}

function register(file) {
  const id = files.size + 1;
  files.set(id, file);
  return id;
}

function addFiles(list) {
  const known = new Set([...files.values()].map(f => `${f.name}/${f.size}/${f.lastModified}`));
  const added = [];
  for (const file of list) {
    const name = parseName(file.name);
    if (!name || known.has(`${file.name}/${file.size}/${file.lastModified}`)) continue;
    const id = register(file);
    added.push([id, file.size]);
    const key = `${name.number}/${name.extra}`;
    let entry = clips.find(c => c.key === key);
    if (!entry) clips.push(entry = { key, number: name.number, extra: name.extra, video: [[], []], small: [[], []] });
    const chapters = entry[name.small ? 'small' : 'video'][name.side];
    if (chapters[name.part]) entry.twice = true;
    else chapters[name.part] = id;
  }
  if (added.length) send({ type: 'files', files: added });
  clips.sort((a, b) => a.key.localeCompare(b.key));
  problem(clips.length ? '' : 'No Fusion recordings found. Their names start with GPFR and GPBK, or GF and GB.');
  showClips();
}

const title = c => `Clip ${c.number}`;
const present = list => list.filter(Boolean);
/** Small copies are only useful if there is one for every chapter. */
const hasSmall = c => [0, 1].every(i => c.video[i].every((v, n) => !v || c.small[i][n]));

/** What is wrong with a clip's files, or nothing. */
function trouble(c) {
  if (c.twice) return 'Two different files have the same name. Add one folder at a time.';
  const lost = [];
  ['front', 'back'].forEach((name, i) => {
    const list = c.video[i];
    if (!present(list).length) return lost.push(`the ${name} .MP4`);
    const first = list.findIndex(Boolean);
    for (let n = first; n < list.length; n++) if (!list[n]) lost.push(`${name} chapter ${n + 1}`);
  });
  const starts = c.video.map(list => list.findIndex(Boolean));
  if (!lost.length && starts[0] !== starts[1]) {
    lost.push(`${starts[0] > starts[1] ? 'front' : 'back'} chapter ${Math.min(...starts) + 1}`);
  }
  return lost.length ? `Missing: ${lost.join(', ')}` : '';
}

function showClips() {
  $('clips').replaceChildren(...clips.map(c => {
    const wrong = trouble(c), count = present(c.video[0]).length, first = c.video[0].findIndex(Boolean);
    const item = document.createElement('li');
    const text = document.createElement('span');
    const detail = document.createElement('small');
    text.textContent = title(c);
    detail.textContent = wrong || [
      c.extra.replace(/^[-_. ]+/, ''), count > 1 && `${count} chapters`, first > 0 && `starts at chapter ${first + 1}`,
      hasSmall(c) ? 'with preview files' : 'no .LRV preview files',
    ].filter(Boolean).join(', ');
    text.append(detail);
    const button = document.createElement('button');
    button.textContent = 'Open';
    button.disabled = Boolean(wrong);
    button.onclick = () => open(c);
    item.append(text, button);
    return item;
  }));
}

async function droppedFiles(transfer) {
  const out = [];
  const walk = async entry => {
    if (entry.isFile) return out.push(await new Promise((ok, no) => entry.file(ok, no)));
    const reader = entry.createReader();
    for (;;) {
      // Folders are handed over in batches.
      const batch = await new Promise((ok, no) => reader.readEntries(ok, no));
      if (!batch.length) break;
      for (const e of batch) await walk(e);
    }
  };
  const entries = [...transfer.items].map(i => i.webkitGetAsEntry?.()).filter(Boolean);
  if (!entries.length) return [...transfer.files];
  for (const e of entries) await walk(e);
  return out;
}

// --- Opening a clip -------------------------------------------------------------

function open(c) {
  if (!token) return;
  closeClip();
  clip = c;
  turn++;
  $('start').hidden = true;
  $('editor').hidden = false;
  $('back-to-clips').hidden = false;
  $('clip-name').textContent = title(c);
  try {
    view ??= new View($('picture'));
  } catch (e) { problem(e.message); }
  requestOpen();
}

function requestOpen() {
  const small = clip.small.map(present), video = clip.video.map(present);
  note('Reading the recordings…');
  $('calibration').hidden = true;
  send({
    type: 'open', turn, front: video[0], back: video[1],
    preview: hasSmall(clip) ? small : video,
    calibration: [calibrationFile, ...small.flat()].filter(Boolean),
  });
}

function closeClip() {
  pair?.close();
  pair = info = poses = measured = light = depth = matchedAt = shownKey = null;
  keys = [];
  $('save').hidden = $('load').hidden = true;
  seamTouched = false;
  look = { yaw: 0, pitch: 0, fov: 90 };
  hideStill();
  problem('');
  $('export-result').textContent = '';
  setSliders({ 'seam-yaw': 0, 'seam-pitch': 0, 'seam-roll': 0 });
  $('export').disabled = $('full').disabled = $('play').disabled = true;
}

function opened(m) {
  info = m;
  $('time').max = Math.max(0, m.frames - 1);
  $('time').value = 0;
  cut = [0, m.frames];
  $('save').hidden = $('load').hidden = false;
  showCut();
  $('steady-group').disabled = !m.has_motion;
  if (!m.has_motion) setStyle('off');
  $('export').disabled = exporting;
  $('full').disabled = false;
  showSeam();
  showClock();
  if (m.apart > 1) problem(`The front and back recordings differ in length by ${clock(m.apart)}. Is a chapter missing at the end? Only the part that both have is used.`);
  const chosen = (hasSmall(clip) ? clip.small : clip.video).map(list => present(list).map(id => files.get(id)));
  if (view) {
    pair = new Pair(chosen, m.previews, (i, video) => {
      view.upload(i, video);
      if (i === 0 && pair?.playing) {
        $('time').value = currentFrame();
        showClock();
        if (currentFrame() >= cut[1] - 1 && cut[1] < info.frames) togglePlay();
      }
      dirty = true;
    });
    const mine = pair;
    mine.ready.then(() => {
      if (mine !== pair) return;
      note('');
      $('play').disabled = false;
      mine.seek(0);
      mine.onEnd = () => { mine.pause(); $('play').textContent = 'Play'; };
      dirty = true;
    }, e => { if (mine === pair) { note(''); problem(e.message); } });
  }
  if (!view) note('No preview in this browser. Full-quality frames and exports still work.');
  loadPoses();
  showMethod();
}

// --- Settings ---------------------------------------------------------------------

const num = id => Number($(id).value);
const mode = () => document.querySelector('[name=mode]:checked').value;
const style = () => document.querySelector('[name=style]:checked').value;

const steady = () => style() === 'off' || !info?.has_motion ? null : {
  fixed_heading: $('fixed').checked, smoothness: num('smoothness'),
  horizon: num('horizon') / 100, sync_ms: num('sync'), readout_ms: num('readout'),
};

const settings = () => ({
  flat_fov: mode() === 'flat' ? num('fov') : null,
  yaw: num('yaw'), pitch: num('pitch'), roll: num('roll'),
  steady: steady(), feather: num('feather'), match_exposure: $('exposure').checked, align_close: $('close').checked,
  back_adjust: ['seam-yaw', 'seam-pitch', 'seam-roll'].map(num),
  keys, first: cut[0], frames: cut[1] - cut[0],
});

const UNITS = {
  smoothness: v => `${v.toFixed(1)} s`, horizon: v => `${v}%`, sync: v => `${v} ms`, readout: v => (v ? `${v} ms` : 'off'),
  'seam-yaw': v => `${v.toFixed(2)}°`, 'seam-pitch': v => `${v.toFixed(2)}°`, 'seam-roll': v => `${v.toFixed(2)}°`,
};

function showValue(input) {
  const output = input.parentElement.querySelector('output');
  if (output) output.textContent = (UNITS[input.id] || (v => `${Math.round(v)}°`))(Number(input.value));
}

function setSliders(values) {
  for (const [id, value] of Object.entries(values)) {
    $(id).value = value;
    showValue($(id));
  }
}

function setStyle(name) {
  document.querySelector(`[name=style][value=${name}]`).checked = true;
  if (STYLES[name]) setSliders({ smoothness: STYLES[name][0], horizon: STYLES[name][1] });
}

function useMeasured() {
  const [yaw, pitch, roll] = measured || [0, 0, 0];
  setSliders({ 'seam-yaw': yaw, 'seam-pitch': pitch, 'seam-roll': roll });
  seamTouched = false;
  changed();
}

function showSeam() {
  $('seam-state').textContent = seamTouched ? 'Adjusted by hand.'
    : measured ? 'Aligned automatically.'
    : info && !info.measured ? 'Measuring the alignment…'
    : 'Too little detail near the seam to measure. Using the factory calibration.';
  $('seam-auto').disabled = !measured;
}

function showMode() {
  document.body.className = `mode-${mode()}`;
  $('size').replaceChildren(...SIZES[mode()].map(([value, text]) => new Option(text, value)));
  showMethod();
  changed();
}

/** Export settings; the CPU export allows a few more. */
const exportOptions = () => {
  const width = Number($('size').value);
  return {
    width, height: Math.floor((mode() === 'flat' ? width * 9 / 16 : width / 2) / 2) * 2, h265: $('format').value === 'h265',
    quality: Number($('quality').value), fps: info ? 1 / info.seconds_per_frame : 30,
  };
};

let methodCount = 0;
async function showMethod() {
  const count = ++methodCount, able = await canExport(exportOptions());
  if (count !== methodCount) return;
  $('gpu').disabled = !able;
  $('gpu').textContent = able ? 'Graphics card, fastest' : 'Graphics card: not available for this size and format';
  if (!able && $('method').value === 'gpu') $('method').value = 'medium';
  else if (able && !methodChosen) $('method').value = 'gpu';
}
let methodChosen = false;

let poseTimer, poseCount = 0;
function loadPoses() {
  clearTimeout(poseTimer);
  poseTimer = setTimeout(async () => {
    const wanted = steady(), count = ++poseCount;
    if (!wanted || !token) { poses = null; dirty = true; return; }
    try {
      const data = await (await ask('track', wanted)).arrayBuffer();
      if (count === poseCount) { poses = new Float32Array(data); dirty = true; }
    } catch (e) { problem(e.message); }
  }, 80);
}

function changed() {
  hideStill();
  dirty = true;
}

// --- Picture ------------------------------------------------------------------------

const frameAt = time => Math.max(0, Math.min(info.frames - 1, Math.round(time / info.seconds_per_frame)));
const currentFrame = () => pair?.times[0] == null ? num('time') : frameAt(pair.times[0]);

function draw() {
  requestAnimationFrame(draw);
  if (!dirty || !view || !info || !pair || pair.times.includes(null)) return;
  dirty = false;
  if (keys.length && shownKey !== currentFrame()) showAim();
  const s = settings();
  let wanted = fromView(s.yaw, s.pitch, s.roll);
  const map = mode() === '360' && $('map').checked;
  if (mode() === '360' && !map) wanted = multiply(wanted, fromView(look.yaw, look.pitch, 0));
  // Each lens uses the camera's orientation at the time of its own frame, so
  // small timing differences between the two videos don't show.
  const frames = [currentFrame(), frameAt(pair.times[1])];
  const turns = lensTurns(info.lenses, poses, frames, wanted, s.back_adjust);
  if (matchedAt?.join() !== frames.join() && Math.abs(frames[0] - frames[1]) < 3) {
    // Only compare pictures that belong together: after a jump, one lens shows
    // its new frame before the other. Then start afresh instead of drifting.
    if (!matchedAt || Math.abs(frames[0] - matchedAt[0]) > 8 || !pair.playing) {
      matcher.reset();
      aligner.reset();
    }
    if (s.match_exposure) light = matcher.update(view.measure('ring', info.lenses, s.back_adjust));
    if (s.align_close) depth = aligner.update(view.measure('band', info.lenses, s.back_adjust));
    matchedAt = frames;
  }
  const flat = mode() === 'flat';
  view.fit();
  view.draw(info.lenses, turns, {
    fov: flat ? s.flat_fov : map ? 0 : look.fov, feather: s.feather, aspect: flat ? 16 / 9 : map ? 2 : 0,
    light: s.match_exposure && light, depth: s.align_close && depth,
  });
}

/** Aims for the middle of a frame, so that rounding can't show its neighbour. */
const seekFrame = frame => pair?.seek((frame + 0.5) * info.seconds_per_frame);

const note = text => { $('stage-note').textContent = text; };

function clock(seconds) {
  const s = Math.max(0, Math.round(seconds));
  const pad = n => String(n).padStart(2, '0');
  return s >= 3600 ? `${Math.floor(s / 3600)}:${pad(Math.floor(s / 60) % 60)}:${pad(s % 60)}`
    : `${Math.floor(s / 60)}:${pad(s % 60)}`;
}

function showClock() {
  showKeys();
  if (info) $('clock').textContent = `${clock(num('time') * info.seconds_per_frame)} / ${clock(info.frames * info.seconds_per_frame)}`;
}

let stillCount = 0;
function hideStill() {
  stillCount++;
  if ($('still').hidden) return;
  URL.revokeObjectURL($('still').src);
  $('still').removeAttribute('src');
  $('still').hidden = true;
}

async function showStill() {
  if (pair?.playing) togglePlay();
  hideStill();
  const count = stillCount;
  note('Rendering this frame…');
  $('full').disabled = true;
  try {
    const answer = await ask('still', { look: settings(), width: Number($('size').value), frame: currentFrame() });
    const image = await answer.blob();
    if (count === stillCount) {
      $('still').src = URL.createObjectURL(image);
      $('still').hidden = false;
    }
  } catch (e) { problem(e.message); }
  $('full').disabled = false;
  note('');
}

function togglePlay() {
  if (!pair) return;
  hideStill();
  if (!pair.playing && currentFrame() >= cut[1] - 1) seekFrame(cut[0]);
  if (pair.playing) pair.pause();
  else pair.play().catch(e => problem(e.message));
  $('play').textContent = pair.playing ? 'Pause' : 'Play';
}

// --- Trimming and keyframes ------------------------------------------------------------

const AIM = ['yaw', 'pitch', 'roll', 'fov'];

function showCut() {
  if (!info) return;
  const place = frame => `${frame / Math.max(1, info.frames - 1) * 100}%`;
  $('kept').style.left = place(cut[0]);
  $('kept').style.right = `${100 - (cut[1] - 1) / Math.max(1, info.frames - 1) * 100}%`;
  $('marks').querySelectorAll('i').forEach(i => i.remove());
  for (const k of keys) {
    const mark = document.createElement('i');
    mark.style.left = place(k.frame);
    mark.title = `Keyframe at ${clock(k.frame * info.seconds_per_frame)}`;
    mark.onclick = () => goTo(k);
    $('marks').append(mark);
  }
  const whole = cut[0] === 0 && cut[1] === info.frames;
  $('cut-reset').disabled = whole;
  $('cut-length').textContent = whole ? '' : `Exports ${((cut[1] - cut[0]) * info.seconds_per_frame).toFixed(1)} s`;
  showKeys();
}

function showKeys() {
  if (!info) return;
  const here = keys.some(k => k.frame === currentFrame());
  $('key-add').textContent = here ? 'Remove keyframe' : 'Add keyframe';
  $('key-clear').hidden = !keys.length;
  $('key-prev').disabled = !keys.some(k => k.frame < currentFrame());
  $('key-next').disabled = !keys.some(k => k.frame > currentFrame());
  $('key-state').textContent = keys.length
    ? `${keys.length} keyframe${keys.length > 1 ? 's' : ''}. Changing the direction sets one here.`
    : 'Keyframes change the direction during the video.';
}

/** Shows the direction that the keyframes give at the current frame. */
function showAim() {
  shownKey = currentFrame();
  const aim = follow(keys, shownKey);
  setSliders({ yaw: wrap(aim.yaw), pitch: aim.pitch, roll: aim.roll, fov: aim.fov });
  showKeys();
}

function setKey() {
  const frame = currentFrame();
  keys = keys.filter(k => k.frame !== frame);
  keys.push({ frame, ...Object.fromEntries(AIM.map(id => [id, num(id)])) });
  keys.sort((a, b) => a.frame - b.frame);
  shownKey = frame;
  showCut();
}

/** With keyframes in use, a new direction belongs to the current frame. */
function aimed() {
  if (!keys.length) return;
  if (pair?.playing) togglePlay();
  setKey();
}

function toggleKey() {
  if (pair?.playing) togglePlay();
  const frame = currentFrame();
  if (keys.some(k => k.frame === frame)) {
    keys = keys.filter(k => k.frame !== frame);
    shownKey = null;
    showCut();
  } else setKey();
  changed();
}

function goTo(key) {
  if (!key) return;
  if (pair?.playing) togglePlay();
  hideStill();
  $('time').value = key.frame;
  seekFrame(key.frame);
  showClock();
}

// --- Settings file ---------------------------------------------------------------------

const SLIDERS = ['yaw', 'pitch', 'roll', 'fov', 'smoothness', 'horizon', 'sync', 'readout', 'feather'];
const SEAM = ['seam-yaw', 'seam-pitch', 'seam-roll'];
const CHECKS = ['fixed', 'exposure', 'close'];
const CHOICES = ['quality', 'format', 'method'];

function saveSettings() {
  const values = ids => Object.fromEntries(ids.map(id => [id, num(id)]));
  const data = {
    fusionstitch: 1, mode: mode(), style: style(), sliders: values(SLIDERS),
    // The measured seam belongs to the clip, so only a manual one is kept.
    seam: seamTouched ? values(SEAM) : null,
    checks: Object.fromEntries(CHECKS.map(id => [id, $(id).checked])),
    export: Object.fromEntries([...CHOICES, 'size'].map(id => [id, $(id).value])),
    cut: cut[0] === 0 && cut[1] === info.frames ? null : cut, keys,
  };
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }));
  link.download = `fusion_${clip.number}_settings.json`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 10000);
}

function loadSettings(data) {
  if (data?.fusionstitch !== 1) throw Error('not a settings file');
  const number = v => typeof v === 'number' && Number.isFinite(v);
  const frame = v => Math.max(0, Math.min(info.frames - 1, Math.round(v)));
  const sliders = (ids, from) => setSliders(Object.fromEntries(ids.filter(id => number(from?.[id])).map(id => [id, from[id]])));
  // Everything is checked first, so that a bad file changes nothing.
  const newKeys = (data.keys || []).map(k => {
    if (![k.frame, ...AIM.map(id => k[id])].every(number)) throw Error('bad keyframe');
    return { frame: frame(k.frame), ...Object.fromEntries(AIM.map(id => [id, k[id]])) };
  });
  const newCut = data.cut ? [frame(data.cut[0]), frame(data.cut[1] - 1) + 1] : [0, info.frames];
  if (!newCut.every(number) || newCut[0] >= newCut[1]) throw Error('bad range');
  if (['360', 'flat'].includes(data.mode)) document.querySelector(`[name=mode][value="${data.mode}"]`).checked = true;
  if (info.has_motion && ['off', ...Object.keys(STYLES)].includes(data.style)) setStyle(data.style);
  sliders(SLIDERS, data.sliders);
  for (const id of CHECKS) if (typeof data.checks?.[id] === 'boolean') $(id).checked = data.checks[id];
  if (data.seam) { sliders(SEAM, data.seam); seamTouched = true; showSeam(); }
  showMode();
  for (const id of [...CHOICES, 'size']) {
    if ([...$(id).options].some(o => o.value === data.export?.[id])) $(id).value = data.export[id];
  }
  methodChosen = Boolean(data.export?.method);
  keys = newKeys.sort((a, b) => a.frame - b.frame).filter((k, i, all) => k.frame !== all[i + 1]?.frame);
  cut = newCut;
  shownKey = null;
  showCut();
  showMethod();
  loadPoses();
  changed();
}

// --- Export ------------------------------------------------------------------------------

function setExporting(on) {
  exporting = on;
  $('exporting').hidden = !on;
  $('export').disabled = on || !info;
  if (on) {
    $('progress').removeAttribute('value');
    $('progress-text').textContent = 'Starting…';
  }
}

function showProgress({ done, total, seconds }) {
  const speed = done / seconds;
  $('progress').value = total ? done / total : 0;
  const left = total && done > 10 ? `, about ${clock((total - done) / speed)} left` : '';
  $('progress-text').textContent = `${total ? Math.floor(done / total * 100) : 0}% at ${speed.toFixed(1)} frames per second${left}`;
}

function exportName() {
  return `fusion_${clip.number}_${mode()}.mp4`;
}

function download(kind, name) {
  const link = document.createElement('a');
  link.download = name;
  link.href = `/s/${token}/${kind}/${name}`;
  document.body.append(link);
  link.click();
  link.remove();
}

async function startExport() {
  problem('');
  $('export-result').textContent = '';
  if (pair?.playing) togglePlay();
  setExporting(true);
  const options = exportOptions(), name = exportName();
  try {
    if ($('method').value === 'gpu') return await exportOnGpu(options, name);
    await ask('export', {
      look: settings(), width: options.width, h265: options.h265, crf: options.quality, preset: $('method').value,
    });
    download('export', name);
  } catch (e) {
    running = null;
    send({ type: 'cancel' });
    setExporting(false);
    $('export-result').textContent = e.message;
  }
}

async function exportOnGpu(options, name) {
  const wanted = settings();
  const video = clip.video.map(present);
  const joined = async (ids, kind) => joinChapters(await Promise.all(ids.map(id => getIndex(id, kind))));
  const [indexes, audio, orientation] = await Promise.all([
    Promise.all(video.map(ids => joined(ids, 'video'))),
    joined(video[0], 'audio'),
    wanted.steady ? ask('track', wanted.steady).then(a => a.arrayBuffer()).then(d => new Float32Array(d)) : null,
  ]);
  const job = new GpuExport({
    files: video.map(ids => ids.map(id => files.get(id))), indexes, audio, info, poses: orientation,
    settings: wanted, options, name,
  }, { ask, send, socket, download: n => download('assemble', n) }, (done, total, seconds) => {
    if (performance.now() - (job.shown || 0) < 300) return;
    job.shown = performance.now();
    showProgress({ done, total, seconds });
  });
  job.since = performance.now();
  running = job;
  if (!await job.run()) throw Error('Export stopped');
}

// --- Wiring --------------------------------------------------------------------------------

for (const id of ['pick-files', 'pick-folder']) {
  $(id).onchange = e => { addFiles([...e.target.files]); e.target.value = ''; };
}
$('pick-calibration').onchange = e => {
  const [file] = e.target.files;
  e.target.value = '';
  if (!file || !clip) return;
  calibrationFile = register(file);
  send({ type: 'files', files: [[calibrationFile, file.size]] });
  turn++;
  requestOpen();
};
addEventListener('dragover', e => { e.preventDefault(); $('drop').classList.add('over'); });
addEventListener('dragleave', e => { if (!e.relatedTarget) $('drop').classList.remove('over'); });
addEventListener('drop', async e => {
  e.preventDefault();
  $('drop').classList.remove('over');
  if (!$('start').hidden) addFiles(await droppedFiles(e.dataTransfer));
});
addEventListener('beforeunload', e => { if (exporting) e.preventDefault(); });
addEventListener('resize', () => { dirty = true; });

$('back-to-clips').onclick = () => {
  if (exporting) return problem('An export is running. Stop it first, or wait until it is finished.');
  closeClip();
  turn++;
  clip = null;
  $('editor').hidden = $('back-to-clips').hidden = true;
  $('start').hidden = false;
  $('clip-name').textContent = '';
};
$('problem-close').onclick = () => problem('');
$('play').onclick = togglePlay;
$('mute').onclick = () => {
  const on = $('mute').getAttribute('aria-pressed') !== 'true';
  $('mute').setAttribute('aria-pressed', on);
  $('mute').textContent = on ? 'Unmute' : 'Mute';
  if (pair) pair.muted = on;
};
$('time').oninput = () => { hideStill(); seekFrame(num('time')); showClock(); };
$('full').onclick = showStill;
$('cut-start').onclick = () => { cut = [currentFrame(), Math.max(cut[1], currentFrame() + 1)]; showCut(); };
$('cut-end').onclick = () => { cut = [Math.min(cut[0], currentFrame()), currentFrame() + 1]; showCut(); };
$('cut-reset').onclick = () => { cut = [0, info.frames]; showCut(); };
$('key-add').onclick = toggleKey;
$('key-prev').onclick = () => goTo(keys.findLast(k => k.frame < currentFrame()));
$('key-next').onclick = () => goTo(keys.find(k => k.frame > currentFrame()));
$('key-clear').onclick = () => { keys = []; showCut(); changed(); };
$('save').onclick = saveSettings;
$('pick-settings').onchange = async e => {
  const [file] = e.target.files;
  e.target.value = '';
  if (!file) return;
  try {
    loadSettings(JSON.parse(await file.text()));
    problem('');
  } catch { problem('This file has no usable FusionStitch settings.'); }
};
$('export').onclick = startExport;
$('cancel').onclick = () => { running?.stop(); send({ type: 'cancel' }); };
for (const id of ['size', 'quality', 'format']) $(id).onchange = showMethod;
$('method').onchange = () => { methodChosen = true; };
$('seam-auto').onclick = () => { useMeasured(); showSeam(); };

document.querySelectorAll('[name=mode]').forEach(r => { r.onchange = showMode; });
document.querySelectorAll('[name=style]').forEach(r => { r.onchange = () => { setStyle(r.value); changed(); loadPoses(); }; });
document.querySelectorAll('[data-yaw]').forEach(b => {
  b.onclick = () => { setSliders({ yaw: b.dataset.yaw }); look.yaw = look.pitch = 0; aimed(); changed(); };
});
document.querySelectorAll('.slider input').forEach(input => {
  input.oninput = () => {
    showValue(input);
    if (AIM.includes(input.id)) aimed();
    if (input.id.startsWith('seam-')) { seamTouched = true; showSeam(); }
    changed();
    if (['smoothness', 'horizon', 'sync', 'readout'].includes(input.id)) loadPoses();
  };
  showValue(input);
});
$('fixed').onchange = () => { changed(); loadPoses(); };
$('map').onchange = changed;
for (const id of ['exposure', 'close']) $(id).onchange = () => { matchedAt = null; changed(); };

let drag = null;
const wrap = a => ((a + 540) % 360) - 180;
$('picture').onpointerdown = e => { drag = [e.clientX, e.clientY]; $('picture').setPointerCapture(e.pointerId); };
$('picture').onpointerup = $('picture').onpointercancel = () => { drag = null; };
$('picture').onpointermove = e => {
  if (!drag) return;
  const [dx, dy] = [e.clientX - drag[0], e.clientY - drag[1]];
  drag = [e.clientX, e.clientY];
  const flat = mode() === 'flat';
  const degrees = (flat ? num('fov') : $('map').checked ? 360 : look.fov) / $('picture').clientWidth;
  if (flat || $('map').checked) {
    setSliders({
      yaw: wrap(num('yaw') - dx * degrees),
      pitch: Math.max(-90, Math.min(90, num('pitch') + dy * degrees)),
    });
    aimed();
  } else {
    look.yaw = wrap(look.yaw - dx * degrees);
    look.pitch = Math.max(-90, Math.min(90, look.pitch + dy * degrees));
  }
  changed();
};
$('picture').addEventListener('wheel', e => {
  e.preventDefault();
  const step = Math.sign(e.deltaY) * 4;
  if (mode() === 'flat') {
    setSliders({ fov: num('fov') + step });
    aimed();
  }
  else look.fov = Math.max(30, Math.min(130, look.fov + step));
  changed();
}, { passive: false });

setStyle('natural');
showMode();
connect();
requestAnimationFrame(draw);
