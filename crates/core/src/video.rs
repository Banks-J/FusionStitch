// SPDX-License-Identifier: GPL-3.0-only
//! Video in and out through FFmpeg. Frames travel over pipes, never via files.

use crate::{
    calib::Calibration,
    exposure::ExposureMatcher,
    geom::Projection,
    motion::Track,
    spherical,
    stitch::{Plane, PlaneKind, StitchMap, View},
    Error, Result,
};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver},
    thread,
};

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

#[derive(Debug, Clone)]
pub struct Job {
    pub front: PathBuf,
    pub back: PathBuf,
    pub output: PathBuf,
    pub view: View,
    /// Output size; both sides must be even.
    pub size: (usize, usize),
    pub codec: Codec,
    pub crf: u8,
    pub preset: String,
    pub match_exposure: bool,
    /// Steadies the view; `view.rotation` is then relative to the steadied one.
    pub track: Option<Track>,
    /// Stop after this many frames.
    pub limit: Option<u64>,
}

fn ffmpeg(program: &str) -> Command {
    let mut c = Command::new(program);
    c.args(["-v", "error"]).stdin(Stdio::null());
    c
}

/// Paths are passed as `file:` URLs so that odd names can't act as options or protocols.
fn file_arg(path: &Path) -> std::ffi::OsString {
    let mut s = std::ffi::OsString::from("file:");
    s.push(path);
    s
}

fn start(mut c: Command) -> Result<Child> {
    let name = c.get_program().to_string_lossy().into_owned();
    c.spawn().map_err(|e| Error::Ffmpeg(format!("can't start {name}: {e}")))
}

pub fn probe(path: &Path) -> Result<VideoInfo> {
    let mut c = ffmpeg("ffprobe");
    c.args(["-select_streams", "v:0", "-of", "default=nw=1"])
        .args(["-show_entries", "stream=width,height,r_frame_rate,nb_frames"])
        .arg(file_arg(path))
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
        _ => Err(Error::Ffmpeg(format!("no readable video in {}", path.display()))),
    }
}

type Frame = [Plane; 3];

/// Plane sizes of a 4:2:0 image.
fn plane_sizes((w, h): (usize, usize)) -> [(usize, usize); 3] {
    let half = (w.div_ceil(2), h.div_ceil(2));
    [(w, h), half, half]
}

/// Decodes on its own thread, a few frames ahead.
fn decode(
    path: &Path,
    size: (usize, usize),
    limit: Option<u64>,
) -> Result<Receiver<Result<Frame>>> {
    let mut c = ffmpeg("ffmpeg");
    c.arg("-i").arg(file_arg(path));
    // The camera records full-range 4:2:0; keep it untouched.
    c.args(["-map", "0:v:0", "-fps_mode", "passthrough", "-pix_fmt", "yuvj420p"])
        .stdout(Stdio::piped());
    if let Some(n) = limit {
        c.args(["-frames:v", &n.to_string()]);
    }
    c.args(["-f", "rawvideo", "pipe:1"]);
    let mut child = start(c)?;
    let mut pipe = child.stdout.take().expect("stdout is piped");
    let (tx, rx) = sync_channel(3);
    thread::spawn(move || {
        loop {
            let mut frame = plane_sizes(size).map(|(w, h)| Plane::new(w, h, 0));
            let read = frame.iter_mut().try_for_each(|p| pipe.read_exact(&mut p.data));
            if read.is_err() {
                // Either the end of the video or a decoder failure.
                if !child.wait().is_ok_and(|s| s.success()) {
                    let _ = tx.send(Err(Error::Ffmpeg("decoding failed".into())));
                }
                return;
            }
            if tx.send(Ok(frame)).is_err() {
                break; // the receiver has stopped early
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    });
    Ok(rx)
}

fn encode(job: &Job, fps: &str) -> Result<Child> {
    let mut c = ffmpeg("ffmpeg");
    c.args(["-y", "-f", "rawvideo", "-pix_fmt", "yuvj420p", "-framerate", fps]).args([
        "-video_size",
        &format!("{}x{}", job.size.0, job.size.1),
        "-i",
        "pipe:0",
    ]);
    c.arg("-i").arg(file_arg(&job.front));
    c.args(["-map", "0:v:0", "-map", "1:a:0?", "-shortest"]);
    // Location, time and camera details stay behind.
    c.args(["-map_metadata", "-1", "-map_chapters", "-1", "-c:a", "copy"]);
    // Players handle limited range more reliably.
    c.args(["-vf", "scale=in_range=full:out_range=limited,format=yuv420p"]);
    c.args(["-color_range", "tv", "-colorspace", "bt709"]);
    c.args(["-color_primaries", "bt709", "-color_trc", "bt709"]);
    match job.codec {
        Codec::H264 => c.args(["-c:v", "libx264"]),
        Codec::H265 => {
            c.args(["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "log-level=error"])
        }
    };
    c.args(["-crf", &job.crf.to_string(), "-preset", &job.preset, "-f", "mp4"]);
    c.arg(file_arg(&job.output)).stdin(Stdio::piped());
    start(c)
}

/// Turns a frame rate like `30000/1001` into the length of a frame.
fn frame_seconds(fps: &str) -> Result<f64> {
    let (a, b) = fps.split_once('/').unwrap_or((fps, "1"));
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) if a > 0. && b > 0. => Ok(b / a),
        _ => Err(Error::Ffmpeg(format!("unexpected frame rate {fps}"))),
    }
}

/// Stitches a whole recording. `progress` receives (frames done, total if known).
pub fn stitch(
    job: &Job,
    cal: &Calibration,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    if job.size.0 == 0 || job.size.1 == 0 || job.size.0 % 2 != 0 || job.size.1 % 2 != 0 {
        return Err(Error::Unsupported("the output size must be even".into()));
    }
    let (info, back) = (probe(&job.front)?, probe(&job.back)?);
    if (info.width, info.height, &info.fps) != (back.width, back.height, &back.fps) {
        return Err(Error::Unsupported("the two recordings have different formats".into()));
    }
    let src = (info.width, info.height);
    let (out_planes, src_planes) = (plane_sizes(job.size), plane_sizes(src));
    let map = |i: usize, view: &View| {
        StitchMap::new(cal, view, job.size, src, out_planes[i], src_planes[i])
    };
    let mut maps = [map(0, &job.view), map(1, &job.view)];
    let seconds_per_frame = frame_seconds(&info.fps)?;
    let mut exposure = job.match_exposure.then(|| ExposureMatcher::new(cal, src));
    let total = match (info.frames, back.frames) {
        (Some(a), Some(b)) => Some(a.min(b).min(job.limit.unwrap_or(u64::MAX))),
        _ => job.limit,
    };

    let (front_rx, back_rx) =
        (decode(&job.front, src, job.limit)?, decode(&job.back, src, job.limit)?);
    let mut encoder = encode(job, &info.fps)?;
    let mut sink = encoder.stdin.take().expect("stdin is piped");
    let mut done = 0;
    let result = (|| -> Result<()> {
        while job.limit.is_none_or(|n| done < n) {
            let (Ok(f), Ok(b)) = (front_rx.recv(), back_rx.recv()) else { break };
            let (f, b) = (f?, b?);
            let light = exposure.as_mut().map(|e| e.update(&f[0], &b[0])).unwrap_or_default();
            if let Some(track) = &job.track {
                let steady = track.rotation(done as f64 * seconds_per_frame);
                let view = View { rotation: steady.mul(&job.view.rotation), ..job.view };
                maps = [map(0, &view), map(1, &view)];
            }
            let [luma, chroma] = &maps;
            for i in 0..3 {
                let (map, kind) =
                    if i == 0 { (luma, PlaneKind::Luma) } else { (chroma, PlaneKind::Chroma) };
                let plane = map.render(&f[i], &b[i], &light, kind);
                sink.write_all(&plane.data)
                    .map_err(|_| Error::Ffmpeg("the encoder stopped early".into()))?;
            }
            done += 1;
            progress(done, total);
        }
        Ok(())
    })();
    drop(sink);
    let status = encoder.wait()?;
    result?;
    if !status.success() {
        return Err(Error::Ffmpeg("encoding failed".into()));
    }
    if done == 0 {
        return Err(Error::Ffmpeg("the recordings contain no frames".into()));
    }
    if job.view.projection == Projection::Equirectangular {
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&job.output)?;
        spherical::tag_file(&mut file)?;
    }
    Ok(done)
}
