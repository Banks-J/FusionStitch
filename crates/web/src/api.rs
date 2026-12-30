// SPDX-License-Identifier: GPL-3.0-only
//! What the page can ask for.

use crate::{
    session::{Clip, Session, PIECE},
    Shared,
};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use bytes::Bytes;
use fusionstitch_core::{
    aim::Keyframe,
    calib::Calibration,
    geom::{Mat3, Projection},
    lens::Lens,
    motion::{Heading, Motion, Stabilization, Track},
    mp4,
    mux::{AudioSetup, PacketMuxer, VideoSetup},
    stitch::View,
    stitch::ROWS,
    video::{self, Codec, Encoding, Input, Job, Output},
};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// Pieces of a recording that are fetched ahead when FFmpeg reads it.
const AHEAD: usize = 4;

type Failure = (StatusCode, String);

fn bad(text: impl ToString) -> Failure {
    (StatusCode::BAD_REQUEST, text.to_string())
}

fn session(app: &Shared, token: &str) -> Result<Arc<Session>, Failure> {
    app.session(token).ok_or((StatusCode::NOT_FOUND, "this page is no longer connected".into()))
}

fn clip(session: &Session) -> Result<Arc<Clip>, Failure> {
    session.clip.lock().unwrap().clone().ok_or_else(|| bad("no clip is open"))
}

#[derive(Deserialize)]
pub struct Open {
    /// Chapters of each lens, in order.
    front: Vec<u32>,
    back: Vec<u32>,
    /// Files that may hold the lens calibration, best first.
    calibration: Vec<u32>,
    /// Files the page plays as a preview.
    preview: [Vec<u32>; 2],
    /// Counts up, so that the page can ignore answers about an earlier clip.
    turn: u32,
}

/// Reads everything the page needs to show a clip, then measures the seam.
pub fn open(session: &Arc<Session>, port: u16, open: Open) {
    let turn = open.turn;
    *session.clip.lock().unwrap() = None;
    let clip = match read_clip(session, port, &open) {
        Ok(Some((clip, mut message))) => {
            message["turn"] = turn.into();
            let clip = Arc::new(clip);
            *session.clip.lock().unwrap() = Some(clip.clone());
            session.tell(message);
            clip
        }
        Ok(None) => return session.tell(json!({"type": "no_calibration", "turn": turn})),
        Err(e) => {
            return session
                .tell(json!({"type": "open_failed", "turn": turn, "text": e.to_string()}))
        }
    };
    let fit = video::measure_seam(&clip.front, &clip.back, &clip.calibration).ok().flatten();
    session.tell(json!({"type": "seam", "turn": turn, "adjust": fit.map(|f| f.adjust_deg)}));
}

type OpenResult = Result<Option<(Clip, Value)>, Box<dyn std::error::Error>>;

fn read_clip(session: &Arc<Session>, port: u16, open: &Open) -> OpenResult {
    let inputs = |files: &[u32]| -> Vec<Input> {
        let url = |f: &u32| Input::local_url(port, &format!("src/{}/{f}", session.token));
        files.iter().map(url).collect()
    };
    let (front, back) = (inputs(&open.front), inputs(&open.back));
    let (info, totals) = video::probe_recording(&front, &back)?;
    let Some(calibration) = open
        .calibration
        .iter()
        .chain(&open.front)
        .chain(&open.back)
        .find_map(|f| Calibration::read(&mut session.open(*f).ok()?).ok())
    else {
        return Ok(None);
    };
    // Start, length and position in the whole video of every chapter.
    type Timings = Vec<(f64, f64, f64)>;
    let timings = |files: &[u32]| -> Result<Timings, Box<dyn std::error::Error>> {
        let (mut out, mut position) = (Vec::new(), 0.);
        for file in files {
            let (moov, _) = mp4::read_moov(&mut session.open(*file)?)?;
            let (start, length) = mp4::video_timing(&moov)?;
            out.push((start, length, position));
            position += length;
        }
        Ok(out)
    };
    let lenses_of = [timings(&open.front)?, timings(&open.back)?];
    // Motion data is a help, not a must. A chapter without it ends the data.
    let mut motion: Option<Motion> = None;
    for (file, (_, _, position)) in open.front.iter().zip(&lenses_of[0]) {
        let Ok(chapter) = Motion::read(&mut session.open(*file)?) else { break };
        match &mut motion {
            Some(all) => all.append(chapter, *position),
            None => motion = Some(chapter),
        }
    }
    let mut previews = Vec::new();
    for (files, full) in open.preview.iter().zip(&lenses_of) {
        let small = timings(files)?;
        // Positions come from the full recordings, as small copies can be cut
        // differently.
        let side = small.iter().zip(full).map(|((start, length, _), (begin, _, position))| {
            json!({"start": start - begin, "length": length, "position": position})
        });
        previews.push(side.collect::<Vec<_>>());
    }
    let step = video::frame_seconds(&info.fps)?;
    let frames =
        info.frames.unwrap_or((lenses_of[0].iter().map(|t| t.1).sum::<f64>() / step) as u64);
    let message = json!({
        "type": "opened",
        "width": info.width,
        "height": info.height,
        "seconds_per_frame": step,
        "frames": frames,
        "apart": totals[0].abs_diff(totals[1]) as f64 * step,
        "has_motion": motion.is_some(),
        "previews": previews,
        "lenses": lenses(&calibration, info.width, info.height),
    });
    let clip = Clip { front, back, calibration, motion, fps: info.fps, frames };
    Ok(Some((clip, message)))
}

/// The lens model in the form the preview shader uses.
fn lenses(cal: &Calibration, w: usize, h: usize) -> Value {
    let factory = Calibration { back_adjust_deg: [0.; 3], ..cal.clone() };
    let describe = |lens: Lens| {
        let shape = lens.shape(w, h);
        json!({
            "poly": shape.poly,
            "center": shape.center,
            "scale": shape.scale,
            "rotation": shape.body_to_lens.0,
        })
    };
    json!([describe(Lens::front(&factory, w, h)), describe(Lens::back(&factory, w, h))])
}

#[derive(Deserialize, Clone)]
pub struct Steady {
    fixed_heading: bool,
    smoothness: f64,
    horizon: f64,
    sync_ms: f64,
    /// Time the sensor takes to read a frame; 0 turns the correction off.
    readout_ms: f64,
}

#[derive(Deserialize, Clone, Copy)]
struct Key {
    frame: u64,
    yaw: f64,
    pitch: f64,
    roll: f64,
    fov: f64,
}

/// Everything about the picture that can be set in the page.
#[derive(Deserialize, Clone)]
pub struct Look {
    /// Horizontal field of view for flat video; missing for 360.
    flat_fov: Option<f64>,
    yaw: f64,
    pitch: f64,
    roll: f64,
    steady: Option<Steady>,
    back_adjust: [f64; 3],
    feather: f64,
    match_exposure: bool,
    align_close: bool,
    /// Directions at certain frames; replace the fixed one.
    keys: Vec<Key>,
    /// First frame and number of frames to export.
    first: u64,
    frames: u64,
}

fn limit(value: f64, low: f64, high: f64) -> f64 {
    if value.is_nan() {
        low
    } else {
        value.clamp(low, high)
    }
}

fn readout(steady: &Steady) -> f64 {
    limit(steady.readout_ms, 0., 100.) / 1000.
}

fn make_track(clip: &Clip, steady: &Steady) -> Option<Track> {
    let options = Stabilization {
        heading: if steady.fixed_heading { Heading::Fixed } else { Heading::Follow },
        smoothness: limit(steady.smoothness, 0., 60.),
        horizon_lock: limit(steady.horizon, 0., 1.),
        sync_offset: limit(steady.sync_ms, -1000., 1000.) / 1000.,
    };
    clip.motion.as_ref().map(|m| Track::new(m, &options))
}

fn make_job(clip: &Clip, look: &Look, width: usize) -> (Job, Calibration) {
    let width = width.clamp(320, 7680) / 16 * 16;
    let (projection, height) = match look.flat_fov {
        Some(fov) => (Projection::Flat { hfov_deg: limit(fov, 20., 150.) }, width * 9 / 16),
        None => (Projection::Equirectangular, width / 2),
    };
    let calibration = Calibration {
        back_adjust_deg: look.back_adjust.map(|v| limit(v, -10., 10.)),
        ..clip.calibration.clone()
    };
    let mut keys: Vec<Keyframe> = look
        .keys
        .iter()
        .map(|k| Keyframe {
            frame: k.frame,
            yaw: limit(k.yaw, -360., 360.),
            pitch: limit(k.pitch, -90., 90.),
            roll: limit(k.roll, -180., 180.),
            fov: limit(k.fov, 20., 150.),
        })
        .collect();
    keys.sort_by_key(|k| k.frame);
    keys.dedup_by_key(|k| k.frame);
    let first = look.first.min(clip.frames.saturating_sub(1));
    let job = Job {
        keys,
        front: clip.front.clone(),
        back: clip.back.clone(),
        view: View {
            projection,
            rotation: Mat3::from_view(
                limit(look.yaw, -360., 360.),
                limit(look.pitch, -90., 90.),
                limit(look.roll, -180., 180.),
            ),
            feather_deg: limit(look.feather, 0.5, 16.),
            ..Default::default()
        },
        size: (width, height / 2 * 2),
        match_exposure: look.match_exposure,
        align_close: look.align_close,
        readout: look.steady.as_ref().map_or(0., readout),
        track: look.steady.as_ref().and_then(|s| make_track(clip, s)),
        first,
        limit: Some(look.frames.clamp(1, clip.frames.saturating_sub(first).max(1))),
    };
    (job, calibration)
}

/// Runs heavy work outside the async threads.
async fn heavy<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let failed = |_| (StatusCode::INTERNAL_SERVER_ERROR, "something went wrong".to_string());
    tokio::task::spawn_blocking(work).await.map_err(failed)?
}

/// Camera and steadied orientation for every frame, as two 3x3 matrices of
/// little-endian 32-bit floats.
pub async fn track(
    State(app): State<Shared>,
    Path(token): Path<String>,
    Json(steady): Json<Steady>,
) -> Result<Vec<u8>, Failure> {
    let clip = clip(&*session(&app, &token)?)?;
    heavy(move || {
        let track = make_track(&clip, &steady).ok_or_else(|| bad("no motion data"))?;
        let step = video::frame_seconds(&clip.fps).map_err(bad)?;
        let readout = readout(&steady);
        let mut out = Vec::with_capacity(clip.frames as usize * 4 * (18 + 9 * ROWS));
        for i in 0..clip.frames {
            let (camera, view) = track.pose(i as f64 * step);
            let rows = track.rows(i as f64 * step, readout);
            for value in [camera, view].iter().chain(&rows).flat_map(|m| m.0.iter().flatten()) {
                out.extend((*value as f32).to_le_bytes());
            }
        }
        Ok(out)
    })
    .await
}

#[derive(Deserialize)]
pub struct Still {
    look: Look,
    width: usize,
    frame: u64,
}

/// One frame in export quality, as a JPEG image.
pub async fn still(
    State(app): State<Shared>,
    Path(token): Path<String>,
    Json(still): Json<Still>,
) -> Result<Response, Failure> {
    let clip = clip(&*session(&app, &token)?)?;
    let image = heavy(move || {
        let (mut job, calibration) = make_job(&clip, &still.look, still.width);
        job.first = still.frame.min(clip.frames.saturating_sub(1));
        video::still(&job, &calibration).map_err(bad)
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg")], image).into_response())
}

/// A finished set of choices, waiting for the browser to fetch the video.
pub struct Export {
    clip: Arc<Clip>,
    look: Look,
    width: usize,
    encoding: Encoding,
}

#[derive(Deserialize)]
pub struct ExportRequest {
    look: Look,
    width: usize,
    h265: bool,
    crf: u8,
    preset: String,
}

pub async fn prepare_export(
    State(app): State<Shared>,
    Path(token): Path<String>,
    Json(request): Json<ExportRequest>,
) -> Result<(), Failure> {
    let session = session(&app, &token)?;
    if app.exports.available_permits() == 0 {
        return Err((StatusCode::CONFLICT, "another export is still running".into()));
    }
    let presets = ["ultrafast", "veryfast", "fast", "medium", "slow"];
    if !presets.contains(&request.preset.as_str()) {
        return Err(bad("unknown preset"));
    }
    let export = Export {
        clip: clip(&session)?,
        look: request.look,
        width: request.width,
        encoding: Encoding {
            codec: if request.h265 { Codec::H265 } else { Codec::H264 },
            crf: request.crf.min(51),
            preset: request.preset,
        },
    };
    *session.export.lock().unwrap() = Some(export);
    Ok(())
}

/// Sends pieces of the video to the browser and stops when it goes away.
struct Sender {
    to: mpsc::Sender<io::Result<Bytes>>,
    session: Arc<Session>,
}

impl Write for Sender {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let stopped = || io::Error::other("the export was stopped");
        if self.session.cancel.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        if !data.is_empty() {
            self.to.blocking_send(Ok(Bytes::copy_from_slice(data))).map_err(|_| stopped())?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Makes the video while the browser downloads it.
pub async fn download(
    State(app): State<Shared>,
    Path((token, name)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let session = session(&app, &token)?;
    check_name(&name)?;
    let busy = (StatusCode::CONFLICT, "another export is still running".to_string());
    let permit = app.exports.clone().try_acquire_owned().map_err(|_| busy)?;
    let export = session.export.lock().unwrap().take().ok_or_else(|| bad("nothing to export"))?;
    session.cancel.store(false, Ordering::Relaxed);
    let (to, mut from) = mpsc::channel::<io::Result<Bytes>>(8);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (job, calibration) = make_job(&export.clip, &export.look, export.width);
        let sender = Sender { to: to.clone(), session: session.clone() };
        let (begin, mut last) = (Instant::now(), None::<Instant>);
        let result = video::stitch(
            &job,
            &export.encoding,
            &calibration,
            Output::Stream(Box::new(sender)),
            |done, total| {
                if last.is_none_or(|l| l.elapsed() > Duration::from_millis(400)) {
                    last = Some(Instant::now());
                    let seconds = begin.elapsed().as_secs_f64();
                    session.tell(json!({
                        "type": "progress", "done": done, "total": total, "seconds": seconds,
                    }));
                }
                !session.cancel.load(Ordering::Relaxed)
            },
        );
        match result {
            Ok(frames) => session.tell(json!({
                "type": "exported", "frames": frames, "seconds": begin.elapsed().as_secs_f64(),
            })),
            Err(e) => {
                // Breaks off the download, so it can't pass for a complete file.
                let _ = to.blocking_send(Err(io::Error::other("export failed")));
                let stopped = session.cancel.load(Ordering::Relaxed) || to.is_closed();
                let text = if stopped { "Export stopped".into() } else { e.to_string() };
                session.tell(json!({"type": "export_failed", "text": text}));
            }
        }
    });
    Ok(download_response(&name, Body::from_stream(stream::poll_fn(move |c| from.poll_recv(c)))))
}

/// The index of a recording's video or sound, so that the page can decode or copy
/// it. Files are read by the page itself.
pub async fn index(
    State(app): State<Shared>,
    Path((token, file, kind)): Path<(String, u32, String)>,
) -> Result<Json<Value>, Failure> {
    let session = session(&app, &token)?;
    let handler = match kind.as_str() {
        "video" => b"vide",
        "audio" => b"soun",
        _ => return Err(bad("unknown track")),
    };
    heavy(move || {
        let (moov, _) = mp4::read_moov(&mut session.open(file).map_err(bad)?).map_err(bad)?;
        let Some(media) = mp4::media(&moov, handler).map_err(bad)? else {
            return Ok(Json(Value::Null));
        };
        let setup = match handler {
            b"vide" => mp4::codec_setup(&media.entry, b"avcC")
                .map_err(bad)?
                .ok_or_else(|| bad("the recording is not H.264"))?
                .to_vec(),
            _ => media.entry,
        };
        let packets: Vec<_> = media
            .packets
            .iter()
            .map(|p| {
                json!([p.offset, p.size, p.ticks as i64 + p.shift as i64, p.duration, p.key as u8])
            })
            .collect();
        Ok(Json(json!({"scale": media.scale, "setup": setup, "packets": packets})))
    })
    .await
}

/// A piece of video or sound from the page.
pub struct Packet {
    is_audio: bool,
    key: bool,
    duration: u32,
    /// Empty at the end of the video.
    data: Bytes,
}

impl Packet {
    /// Layout: marker (4 bytes), sound?, key frame?, 2 unused, duration (4), data.
    pub fn parse(message: &Bytes) -> Option<Self> {
        let head = message.get(..12)?;
        let data = message.slice(12..);
        (!data.is_empty()).then(|| Self {
            is_audio: head[4] != 0,
            key: head[5] != 0,
            duration: u32::from_le_bytes(head[8..12].try_into().unwrap()),
            data,
        })
    }

    pub fn end() -> Self {
        Self { is_audio: false, key: false, duration: 0, data: Bytes::new() }
    }
}

/// Describes a video that the page is about to send.
#[derive(Deserialize)]
pub struct Assembly {
    width: u16,
    height: u16,
    h265: bool,
    codec: Vec<u8>,
    matrix: u16,
    full_range: bool,
    scale: u32,
    is_360: bool,
    audio: Option<(Vec<u8>, u32)>,
}

pub async fn prepare_assembly(
    State(app): State<Shared>,
    Path(token): Path<String>,
    Json(assembly): Json<Assembly>,
) -> Result<(), Failure> {
    let session = session(&app, &token)?;
    if app.exports.available_permits() == 0 {
        return Err((StatusCode::CONFLICT, "another export is still running".into()));
    }
    *session.assembly.lock().unwrap() = Some(assembly);
    Ok(())
}

/// Turns the page's packets into a download.
pub async fn assemble(
    State(app): State<Shared>,
    Path((token, name)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let session = session(&app, &token)?;
    check_name(&name)?;
    let busy = (StatusCode::CONFLICT, "another export is still running".to_string());
    let permit = app.exports.clone().try_acquire_owned().map_err(|_| busy)?;
    let a = session.assembly.lock().unwrap().take().ok_or_else(|| bad("nothing to export"))?;
    let video = VideoSetup {
        width: a.width,
        height: a.height,
        is_h265: a.h265,
        codec: a.codec,
        matrix: a.matrix,
        full_range: a.full_range,
        scale: a.scale,
    };
    let audio = a.audio.map(|(entry, scale)| AudioSetup { entry, scale });
    let mut muxer = PacketMuxer::new(video, audio, a.is_360);
    let (to_muxer, mut packets) = mpsc::channel::<Packet>(32);
    *session.packets.lock().unwrap() = Some(to_muxer);
    let (to, mut from) = mpsc::channel::<io::Result<Bytes>>(8);
    session.tell(json!({"type": "assembling"}));
    tokio::spawn(async move {
        let _permit = permit;
        while let Some(p) = packets.recv().await {
            if p.data.is_empty() {
                let end = muxer.finish().map(Bytes::from).map_err(io::Error::other);
                let ok = end.is_ok();
                if to.send(end).await.is_ok() && ok {
                    session.tell(json!({"type": "assembled"}));
                }
                return;
            }
            let data = muxer.add(p.is_audio, p.key, p.duration, &p.data);
            if !data.is_empty() && to.send(Ok(data.into())).await.is_err() {
                // The download was cancelled in the browser.
                session.tell(json!({"type": "export_failed", "text": "Export stopped"}));
                return;
            }
        }
        // Breaks off the download, so it can't pass for a complete file.
        let _ = to.send(Err(io::Error::other("export stopped"))).await;
    });
    Ok(download_response(&name, Body::from_stream(stream::poll_fn(move |c| from.poll_recv(c)))))
}

fn check_name(name: &str) -> Result<(), Failure> {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.len() > 100 || !name.chars().all(safe) {
        return Err(bad("unsuitable file name"));
    }
    Ok(())
}

fn download_response(name: &str, body: Body) -> Response {
    let disposition = format!("attachment; filename=\"{name}\"");
    let headers = [
        (header::CONTENT_TYPE, "video/mp4".to_string()),
        (header::CONTENT_DISPOSITION, disposition),
    ];
    (headers, body).into_response()
}

/// Start and end (exclusive) of a `bytes=a-b` range.
fn parse_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let (from, to) = value.strip_prefix("bytes=")?.split_once('-')?;
    let from = from.parse().ok()?;
    let to = if to.is_empty() { size } else { to.parse::<u64>().ok()?.checked_add(1)?.min(size) };
    (from < to).then_some((from, to))
}

/// Gives FFmpeg access to a recording on the browser's side.
pub async fn source(
    State(app): State<Shared>,
    Path((token, file)): Path<(String, u32)>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let session = session(&app, &token)?;
    let size = session.size(file).ok_or((StatusCode::NOT_FOUND, "unknown file".to_string()))?;
    let asked = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (from, to) = match asked {
        None => (0, size),
        Some(r) => parse_range(r, size)
            .ok_or((StatusCode::RANGE_NOT_SATISFIABLE, "bad range".to_string()))?,
    };
    let pieces = (from / PIECE..to.div_ceil(PIECE)).map(move |number| {
        let session = session.clone();
        async move {
            let data = session.piece(file, number).await?;
            let start = number * PIECE;
            let begin = from.saturating_sub(start) as usize;
            let end = data.len().min((to - start) as usize);
            Ok::<_, io::Error>(data.slice(begin..end))
        }
    });
    let body = Body::from_stream(stream::iter(pieces).buffered(AHEAD));
    let status = if asked.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let headers = [
        (header::CONTENT_TYPE, "video/mp4".to_string()),
        (header::ACCEPT_RANGES, "bytes".to_string()),
        (header::CONTENT_LENGTH, (to - from).to_string()),
        (header::CONTENT_RANGE, format!("bytes {from}-{}/{size}", to.max(1) - 1)),
    ];
    // Only partial answers may carry a range.
    let keep = if asked.is_some() { 4 } else { 3 };
    let mut response = (status, body).into_response();
    for (name, value) in headers.into_iter().take(keep) {
        response.headers_mut().insert(name, value.parse().expect("valid header"));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Some((0, 10)));
        assert_eq!(parse_range("bytes=3-5", 10), Some((3, 6)));
        assert_eq!(parse_range("bytes=3-99", 10), Some((3, 10)));
        for bad in ["bytes=10-", "bytes=5-3", "bytes=-5", "x=1-2", "bytes=0-18446744073709551615x"]
        {
            assert_eq!(parse_range(bad, 10), None, "{bad}");
        }
    }
}
