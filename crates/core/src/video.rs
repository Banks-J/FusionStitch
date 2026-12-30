// SPDX-License-Identifier: GPL-3.0-only
//! Video in and out through FFmpeg. Frames travel over pipes, never via files.

use crate::{
    aim::{aim_at, Keyframe},
    calib::Calibration,
    exposure::ExposureMatcher,
    geom::Projection,
    motion::Track,
    mux::StreamMuxer,
    parallax::Aligner,
    seam::{self, SeamFit},
    spherical,
    stitch::{Plane, PlaneKind, StitchMap, View},
    Error, Result,
};
use std::{
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver},
    thread,
};

/// A recording that FFmpeg can open.
#[derive(Debug, Clone, PartialEq)]
pub struct Input(OsString);

impl Input {
    /// Marked as a file, so that odd names can't act as options or protocols.
    pub fn file(path: &Path) -> Self {
        let mut s = OsString::from("file:");
        s.push(path);
        Self(s)
    }

    /// A recording served over HTTP by this program itself.
    pub fn local_url(port: u16, path: &str) -> Self {
        Self(format!("http://127.0.0.1:{port}/{path}").into())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub width: usize,
    pub height: usize,
    /// Frame rate as a fraction, e.g. `30000/1001`.
    pub fps: String,
    pub frames: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// Everything that decides how a picture looks.
#[derive(Debug, Clone)]
pub struct Job {
    /// Chapters of each lens, in order.
    pub front: Vec<Input>,
    pub back: Vec<Input>,
    pub view: View,
    /// Output size; both sides must be even.
    pub size: (usize, usize),
    pub match_exposure: bool,
    /// Aligns close objects at the seam.
    pub align_close: bool,
    /// Steadies the view; `view.rotation` is then relative to the steadied one.
    pub track: Option<Track>,
    /// Seconds the sensor takes to read a frame from top to bottom.
    pub readout: f64,
    /// Replaces the view's direction where given; has to be in order.
    pub keys: Vec<Keyframe>,
    /// First frame to use.
    pub first: u64,
    /// Stop after this many frames.
    pub limit: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Encoding {
    pub codec: Codec,
    pub crf: u8,
    pub preset: String,
}

/// Where a finished video goes.
pub enum Output {
    File(PathBuf),
    /// Written strictly from start to end.
    Stream(Box<dyn Write + Send>),
}

fn ffmpeg(program: &str) -> Command {
    let mut c = Command::new(program);
    c.args(["-v", "error"]).stdin(Stdio::null());
    c
}

fn start(mut c: Command) -> Result<Child> {
    let name = c.get_program().to_string_lossy().into_owned();
    c.spawn().map_err(|e| Error::Ffmpeg(format!("can't start {name}: {e}")))
}

pub fn probe(input: &Input) -> Result<VideoInfo> {
    let mut c = ffmpeg("ffprobe");
    c.args(["-select_streams", "v:0", "-of", "default=nw=1"])
        .args(["-show_entries", "stream=width,height,r_frame_rate,nb_frames"])
        .arg(&input.0)
        .stdout(Stdio::piped());
    let out = start(c)?.wait_with_output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let get = |key: &str| {
        text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(str::to_owned)
    };
    let num = |key| get(key).and_then(|v| v.parse::<usize>().ok()).filter(|v| *v > 0);
    match (out.status.success(), num("width"), num("height"), get("r_frame_rate")) {
        (true, Some(width), Some(height), Some(fps)) => {
            Ok(VideoInfo { width, height, fps, frames: num("nb_frames").map(|n| n as u64) })
        }
        _ => Err(Error::Ffmpeg("a recording has no readable video".into())),
    }
}

/// The chapters of one lens, with the number of frames in each.
type Parts = Vec<(Input, u64)>;

/// Checks that the chapters of a recording fit together.
fn probe_parts(inputs: &[Input]) -> Result<(VideoInfo, Parts)> {
    let mut whole: Option<VideoInfo> = None;
    let mut parts = Vec::new();
    for input in inputs {
        let info = probe(input)?;
        // The length only matters for finding the start of the next chapter.
        let frames = match info.frames {
            Some(n) => n,
            None if inputs.len() == 1 => u64::MAX,
            None => return Err(Error::Unsupported("a chapter has no frame count".into())),
        };
        parts.push((input.clone(), frames));
        whole = Some(match whole {
            None => info,
            Some(w) if (w.width, w.height, &w.fps) == (info.width, info.height, &info.fps) => {
                VideoInfo { frames: w.frames.zip(info.frames).map(|(a, b)| a + b), ..w }
            }
            Some(_) => {
                return Err(Error::Unsupported("the chapters have different formats".into()))
            }
        });
    }
    Ok((whole.ok_or_else(|| Error::Unsupported("no recording given".into()))?, parts))
}

/// Checks that two recordings belong together and returns their format.
///
/// Each lens writes to its own card, so the two may be split into chapters at
/// different points. They are joined separately and matched frame by frame.
fn probe_pair(front: &[Input], back: &[Input]) -> Result<(VideoInfo, Parts, Parts)> {
    let ((mut info, front), (other, back)) = (probe_parts(front)?, probe_parts(back)?);
    if (info.width, info.height, &info.fps) != (other.width, other.height, &other.fps) {
        return Err(Error::Unsupported("the two recordings have different formats".into()));
    }
    info.frames = info.frames.zip(other.frames).map(|(a, b)| a.min(b));
    Ok((info, front, back))
}

/// Format of a whole recording, and the total number of frames of each lens.
pub fn probe_recording(front: &[Input], back: &[Input]) -> Result<(VideoInfo, [u64; 2])> {
    let (info, front, back) = probe_pair(front, back)?;
    let total = |parts: &Parts| parts.iter().fold(0u64, |sum, p| sum.saturating_add(p.1));
    Ok((info, [total(&front), total(&back)]))
}

type Frame = [Plane; 3];

/// Plane sizes of a 4:2:0 image.
fn plane_sizes((w, h): (usize, usize)) -> [(usize, usize); 3] {
    let half = (w.div_ceil(2), h.div_ceil(2));
    [(w, h), half, half]
}

/// Starts FFmpeg on one chapter.
fn decoder(input: &Input, fps: &str, first: u64, limit: Option<u64>) -> Result<Child> {
    let mut c = ffmpeg("ffmpeg");
    if first > 0 {
        // Aim between two frames, so that rounding can't pick the wrong one.
        let at = (first as f64 - 0.5) * frame_seconds(fps)?;
        c.args(["-ss", &format!("{at:.6}")]);
    }
    c.arg("-i").arg(&input.0);
    // The camera records full-range 4:2:0; keep it untouched.
    c.args(["-map", "0:v:0", "-fps_mode", "passthrough", "-pix_fmt", "yuvj420p"])
        .stdout(Stdio::piped());
    if let Some(n) = limit {
        c.args(["-frames:v", &n.to_string()]);
    }
    c.args(["-f", "rawvideo", "pipe:1"]);
    start(c)
}

/// Decodes all chapters in a row on a separate thread, a few frames ahead.
fn decode(
    parts: &Parts,
    info: &VideoInfo,
    mut first: u64,
    mut limit: Option<u64>,
) -> Receiver<Result<Frame>> {
    let (parts, size, fps) = (parts.clone(), (info.width, info.height), info.fps.clone());
    let (tx, rx) = sync_channel(3);
    thread::spawn(move || {
        for (input, frames) in parts {
            if first >= frames {
                first -= frames;
                continue;
            }
            if limit == Some(0) {
                return;
            }
            let mut child = match decoder(&input, &fps, first, limit) {
                Ok(child) => child,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            first = 0;
            let mut pipe = child.stdout.take().expect("stdout is piped");
            loop {
                let mut frame = plane_sizes(size).map(|(w, h)| Plane::new(w, h, 0));
                if frame.iter_mut().try_for_each(|p| pipe.read_exact(&mut p.data)).is_err() {
                    break; // the end of the chapter or a decoder failure
                }
                if tx.send(Ok(frame)).is_err() {
                    // The receiver has stopped early.
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                limit = limit.map(|n| n.saturating_sub(1));
            }
            if !child.wait().is_ok_and(|s| s.success()) {
                let _ = tx.send(Err(Error::Ffmpeg("decoding failed".into())));
                return;
            }
        }
    });
    rx
}

/// Adds a recording as an input whose chapters play in a row.
fn add_input(c: &mut Command, inputs: &[Input]) {
    if let [single] = inputs {
        c.arg("-i").arg(&single.0);
        return;
    }
    let mut list = OsString::from("data:text/plain,ffconcat version 1.0\n");
    for input in inputs {
        let name = input.0.to_string_lossy().replace('\'', "'\\''");
        list.push(format!("file '{name}'\n"));
    }
    c.args(["-f", "concat", "-safe", "0", "-protocol_whitelist", "file,data,http,tcp", "-i"]);
    c.arg(list);
}

/// Turns a frame rate like `30000/1001` into the length of a frame.
pub fn frame_seconds(fps: &str) -> Result<f64> {
    let (a, b) = fps.split_once('/').unwrap_or((fps, "1"));
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) if a > 0. && b > 0. => Ok(b / a),
        _ => Err(Error::Ffmpeg(format!("unexpected frame rate {fps}"))),
    }
}

/// Produces stitched frames one after another.
struct Stitcher<'a> {
    job: &'a Job,
    cal: &'a Calibration,
    info: VideoInfo,
    seconds_per_frame: f64,
    maps: Option<[StitchMap; 2]>,
    exposure: Option<ExposureMatcher>,
    aligner: Option<Aligner>,
    front: Receiver<Result<Frame>>,
    back: Receiver<Result<Frame>>,
    done: u64,
}

impl<'a> Stitcher<'a> {
    fn new(job: &'a Job, cal: &'a Calibration) -> Result<Self> {
        if job.size.0 == 0 || job.size.1 == 0 || job.size.0 % 2 != 0 || job.size.1 % 2 != 0 {
            return Err(Error::Unsupported("the output size must be even".into()));
        }
        let (info, front, back) = probe_pair(&job.front, &job.back)?;
        let src = (info.width, info.height);
        Ok(Self {
            seconds_per_frame: frame_seconds(&info.fps)?,
            maps: None,
            exposure: job.match_exposure.then(|| ExposureMatcher::new(cal, src)),
            aligner: job.align_close.then(|| Aligner::new(cal, src)),
            front: decode(&front, &info, job.first, job.limit),
            back: decode(&back, &info, job.first, job.limit),
            done: 0,
            job,
            cal,
            info,
        })
    }

    fn total(&self) -> Option<u64> {
        let left = self.info.frames.map(|n| n.saturating_sub(self.job.first));
        match (left, self.job.limit) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn next(&mut self) -> Result<Option<Frame>> {
        if self.job.limit.is_some_and(|n| self.done >= n) {
            return Ok(None);
        }
        let (Ok(f), Ok(b)) = (self.front.recv(), self.back.recv()) else { return Ok(None) };
        let (f, b) = (f?, b?);
        let moving = self.aligner.is_some() || self.job.track.is_some() || self.job.keys.len() > 1;
        if moving || self.maps.is_none() {
            let mut view = self.job.view;
            if let Some(aim) = aim_at(&self.job.keys, self.job.first + self.done) {
                view.rotation = aim.rotation();
                view.projection = aim.projection(view.projection);
            }
            if let Some(track) = &self.job.track {
                let time = (self.job.first + self.done) as f64 * self.seconds_per_frame;
                view.rotation = track.rotation(time).mul(&view.rotation);
                if self.job.readout > 0. {
                    view.rows = track.rows(time, self.job.readout);
                }
            }
            if let Some(aligner) = &mut self.aligner {
                view.parallax = aligner.update(&f[0], &b[0]);
            }
            let src = (self.info.width, self.info.height);
            let (out, planes) = (plane_sizes(self.job.size), plane_sizes(src));
            self.maps =
                Some([0, 1].map(|i| {
                    StitchMap::new(self.cal, &view, self.job.size, src, out[i], planes[i])
                }));
        }
        let [luma, chroma] = self.maps.as_ref().expect("made above");
        let light = self.exposure.as_mut().map(|e| e.update(&f[0], &b[0])).unwrap_or_default();
        self.done += 1;
        Ok(Some([
            luma.render(&f[0], &b[0], &light, PlaneKind::Luma),
            chroma.render(&f[1], &b[1], &light, PlaneKind::Chroma),
            chroma.render(&f[2], &b[2], &light, PlaneKind::Chroma),
        ]))
    }
}

/// FFmpeg reading raw stitched frames from its standard input.
fn raw_input(size: (usize, usize), fps: &str) -> Command {
    let mut c = ffmpeg("ffmpeg");
    c.args(["-y", "-f", "rawvideo", "-pix_fmt", "yuvj420p", "-framerate", fps])
        .args(["-video_size", &format!("{}x{}", size.0, size.1), "-i", "pipe:0"])
        .stdin(Stdio::piped());
    c
}

fn send(frame: &Frame, sink: &mut impl Write) -> Result<()> {
    frame
        .iter()
        .try_for_each(|p| sink.write_all(&p.data))
        .map_err(|_| Error::Ffmpeg("the export was stopped".into()))
}

fn encoder(job: &Job, how: &Encoding, info: &VideoInfo, total: Option<u64>) -> Result<Command> {
    let mut c = raw_input(job.size, &info.fps);
    let seconds = frame_seconds(&info.fps)?;
    if job.first > 0 {
        c.args(["-ss", &format!("{:.6}", job.first as f64 * seconds)]);
    }
    add_input(&mut c, &job.front);
    c.args(["-map", "0:v:0", "-map", "1:a:0?", "-shortest"]);
    // Copied sound can start before the wanted point, by seconds with several
    // chapters, and run on after the end. Drop what lies outside.
    let end = total.map_or(String::new(), |n| format!("+gte(pts*tb\\,{:.6})", n as f64 * seconds));
    c.args(["-bsf:a", &format!("noise=drop=lt(pts*tb\\,-0.011){end}")]);
    // Location, time and camera details stay behind.
    c.args(["-map_metadata", "-1", "-map_chapters", "-1", "-c:a", "copy"]);
    // Players handle limited range more reliably.
    c.args(["-vf", "scale=in_range=full:out_range=limited,format=yuv420p"]);
    c.args(["-color_range", "tv", "-colorspace", "bt709"]);
    c.args(["-color_primaries", "bt709", "-color_trc", "bt709"]);
    match how.codec {
        Codec::H264 => c.args(["-c:v", "libx264"]),
        Codec::H265 => {
            // By default x265 leaves most of a large processor idle.
            let cores = thread::available_parallelism().map_or(4, |n| n.get());
            let threads = (cores / 3).clamp(1, 8);
            let options = format!(
                "log-level=error:ctu=32:frame-threads={threads}:lookahead-slices={threads}"
            );
            c.args(["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", &options])
        }
    };
    c.args(["-crf", &how.crf.to_string(), "-preset", &how.preset]);
    Ok(c)
}

/// Stitches a recording. `progress` receives (frames done, total if known) and
/// returns whether to go on.
pub fn stitch(
    job: &Job,
    how: &Encoding,
    cal: &Calibration,
    output: Output,
    mut progress: impl FnMut(u64, Option<u64>) -> bool,
) -> Result<u64> {
    let mut frames = Stitcher::new(job, cal)?;
    let total = frames.total();
    let is_360 = job.view.projection == Projection::Equirectangular;
    let mut c = encoder(job, how, &frames.info, total)?;
    let (mut child, writer, path) = match output {
        Output::File(path) => {
            c.args(["-f", "mp4"]).arg(Input::file(&path).0);
            (start(c)?, None, Some(path))
        }
        Output::Stream(out) => {
            c.args(["-movflags", "+empty_moov+default_base_moof+negative_cts_offsets"])
                .args(["-frag_duration", "1000000", "-f", "mp4", "pipe:1"])
                .stdout(Stdio::piped());
            let mut child = start(c)?;
            let pipe = child.stdout.take().expect("stdout is piped");
            (child, Some(thread::spawn(move || forward(pipe, out, is_360))), None)
        }
    };
    let mut sink = child.stdin.take().expect("stdin is piped");
    let result = (|| -> Result<()> {
        while let Some(frame) = frames.next()? {
            send(&frame, &mut sink)?;
            if !progress(frames.done, total) {
                return Err(Error::Ffmpeg("the export was stopped".into()));
            }
        }
        if frames.done == 0 {
            return Err(Error::Ffmpeg("the recordings contain no frames".into()));
        }
        Ok(())
    })();
    if result.is_err() {
        // Without this, FFmpeg would complete the file as if nothing happened.
        let _ = child.kill();
    }
    drop(sink);
    let status = child.wait()?;
    let written = writer.map(|w| {
        w.join().unwrap_or_else(|_| Err(Error::Ffmpeg("writing the export failed".into())))
    });
    result?;
    if !status.success() {
        return Err(Error::Ffmpeg("encoding failed".into()));
    }
    written.transpose()?;
    if let (Some(path), true) = (path, is_360) {
        spherical::tag_file(&mut std::fs::OpenOptions::new().read(true).write(true).open(path)?)?;
    }
    Ok(frames.done)
}

/// Rewrites the encoder's fragments and passes them on.
fn forward(mut pipe: impl Read, mut out: Box<dyn Write + Send>, is_360: bool) -> Result<()> {
    let mut mux = StreamMuxer::new(is_360);
    let mut buffer = vec![0; 1 << 18];
    loop {
        let n = pipe.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        out.write_all(&mux.feed(&buffer[..n])?)?;
    }
    out.write_all(&mux.finish()?)?;
    out.flush()?;
    Ok(())
}

/// Renders the first frame of a job as a JPEG image.
pub fn still(job: &Job, cal: &Calibration) -> Result<Vec<u8>> {
    let job = Job { limit: Some(1), ..job.clone() };
    let frame = Stitcher::new(&job, cal)?
        .next()?
        .ok_or_else(|| Error::Ffmpeg("there is no frame at this point".into()))?;
    let mut c = raw_input(job.size, "1");
    c.args(["-frames:v", "1", "-q:v", "2", "-f", "mjpeg", "pipe:1"]).stdout(Stdio::piped());
    let mut child = start(c)?;
    let mut sink = child.stdin.take().expect("stdin is piped");
    let feed = thread::spawn(move || send(&frame, &mut sink));
    let out = child.wait_with_output()?;
    let _ = feed.join();
    if out.status.success() && !out.stdout.is_empty() {
        Ok(out.stdout)
    } else {
        Err(Error::Ffmpeg("making the image failed".into()))
    }
}

/// Measures the seam correction from frames spread over a recording.
pub fn measure_seam(front: &[Input], back: &[Input], cal: &Calibration) -> Result<Option<SeamFit>> {
    const FRAMES: u64 = 8;
    let (info, front, back) = probe_pair(front, back)?;
    let total = info.frames.unwrap_or(1).max(1);
    let count = FRAMES.min(total);
    // All at once, as most of the time goes into starting and seeking.
    let started = (0..count)
        .map(|i| {
            let at = (2 * i + 1) * total / (2 * count);
            (decode(&front, &info, at, Some(1)), decode(&back, &info, at, Some(1)))
        })
        .collect::<Vec<_>>();
    let mut pairs = Vec::new();
    for (f, b) in started {
        if let (Ok(f), Ok(b)) = (f.recv(), b.recv()) {
            let ([f, ..], [b, ..]) = (f?, b?);
            pairs.push((f, b));
        }
    }
    Ok(seam::measure(cal, &pairs))
}
