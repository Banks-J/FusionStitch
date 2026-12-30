// SPDX-License-Identifier: GPL-3.0-only
//! Camera orientation from the recorded gyroscope and accelerometer, and the
//! steadied view made from it.

use crate::{
    geom::{Mat3, Vec3},
    gpmf::{self, Item},
    mp4,
    stitch::ROWS,
    Error, Result,
};
use std::io::{Read, Seek, SeekFrom};

/// Orientation samples per second.
const RATE: f64 = 200.;
/// The picture shows what the gyroscope measured this much earlier. Measured
/// by comparing image motion with the gyroscope.
const PICTURE_DELAY: f64 = 0.027;
/// Gravity is averaged over about this many seconds, to see past movement.
const GRAVITY_SECONDS: f64 = 4.;

#[derive(Debug, Clone, Copy)]
pub struct Reading {
    /// Seconds from the start of the video.
    pub time: f64,
    /// In camera axes: x right, y up, z forward.
    pub value: Vec3,
}

#[derive(Debug, Clone, Default)]
pub struct Motion {
    /// Rotation rate in radians per second.
    pub gyro: Vec<Reading>,
    /// Acceleration including gravity, in m/s^2; points up at rest.
    pub accel: Vec<Reading>,
}

impl Motion {
    pub fn read<R: Read + Seek>(file: &mut R) -> Result<Self> {
        let (moov, _) = mp4::read_moov(file)?;
        let samples = mp4::samples(&moov, b"gpmd")?
            .ok_or_else(|| Error::Gpmf("the recording has no motion data".into()))?;
        let video_start = mp4::video_timing(&moov)?.0;
        let mut payloads = Vec::new();
        for s in samples {
            let mut data = vec![0; s.size as usize];
            file.seek(SeekFrom::Start(s.offset))?;
            file.read_exact(&mut data)?;
            payloads.push((s.time - video_start, data));
        }
        Self::from_payloads(&payloads)
    }

    /// Adds a later chapter, which starts at `start` seconds in the whole video.
    ///
    /// Every chapter is aligned with its own video first, so it doesn't matter
    /// whether the camera's clock runs on between them.
    pub fn append(&mut self, chapter: Self, start: f64) {
        for (all, new) in [(&mut self.gyro, chapter.gyro), (&mut self.accel, chapter.accel)] {
            let last = all.last().map_or(f64::MIN, |r| r.time);
            let shifted = new.into_iter().map(|r| Reading { time: r.time + start, ..r });
            all.extend(shifted.filter(|r| r.time > last));
        }
    }

    /// Takes (time in the video, GPMF data) pairs.
    pub fn from_payloads(payloads: &[(f64, Vec<u8>)]) -> Result<Self> {
        let (mut gyro, mut accel) = (Vec::new(), Vec::new());
        // Difference between the camera's clock and the video, once per block.
        let mut clocks = Vec::new();
        for (time, data) in payloads {
            let devices = gpmf::parse(data)?;
            let streams: Vec<&Item> =
                devices.iter().flat_map(|d| &d.children).filter(|s| &s.key == b"STRM").collect();
            let stamp = |s: &Item| Some(s.child(b"STMP")?.numbers().first()? * 1e-6);
            // Exposure times are stamped per frame, so they tie the clocks together.
            let shutter = streams.iter().find(|s| s.child(b"SHUT").is_some());
            clocks.extend(shutter.and_then(|s| stamp(s)).map(|t| t - time));
            for s in streams {
                for (key, out) in [(b"GYRO", &mut gyro), (b"ACCL", &mut accel)] {
                    if let (Some(item), Some(at)) = (s.child(key), stamp(s)) {
                        let scale = s.child(b"SCAL").and_then(|i| i.numbers().first().copied());
                        let scale = scale.filter(|v| *v != 0.).unwrap_or(1.);
                        let values = item.numbers().iter().map(|v| v / scale).collect();
                        out.push(Block { time: *time, stamp: at, values });
                    }
                }
            }
        }
        // The first block of a recording can include a frame from before the video
        // starts, so its stamp is a frame too early. The middle value is safe.
        clocks.sort_by(f64::total_cmp);
        let clock = *clocks
            .get(clocks.len() / 2)
            .ok_or_else(|| Error::Gpmf("the motion data has no timestamps".into()))?;
        // The sensors sit differently in the camera than the lenses.
        let motion = Self {
            gyro: spread(&gyro, clock, |[a, b, c]| [b, -c, -a]),
            accel: spread(&accel, clock, |[a, b, c]| [-b, c, a]),
        };
        if motion.gyro.len() < 2 || motion.accel.len() < 2 {
            return Err(Error::Gpmf("the recording has no usable motion data".into()));
        }
        Ok(motion)
    }
}

/// Readings that were stored together, about a second's worth.
struct Block {
    /// Position in the video, in seconds.
    time: f64,
    /// Time of the first reading on the camera's clock, in seconds.
    stamp: f64,
    values: Vec<f64>,
}

/// Start of every block, in seconds from the start of the video.
///
/// The camera now and then writes a meaningless stamp. Such a block gets the
/// usual distance from its position in the video instead.
fn starts(blocks: &[Block], clock: f64) -> Vec<f64> {
    let offsets: Vec<f64> = blocks.iter().map(|b| b.stamp - clock - b.time).collect();
    let mut sorted = offsets.clone();
    sorted.sort_by(f64::total_cmp);
    let usual = sorted.get(sorted.len() / 2).copied().unwrap_or(0.);
    let sound = |o: f64| if (o - usual).abs() < 0.2 { o } else { usual };
    blocks.iter().zip(offsets).map(|(b, o)| b.time + sound(o)).collect()
}

/// Gives every reading its own time; blocks only carry the time of their first.
fn spread(blocks: &[Block], clock: f64, to_camera: impl Fn(Vec3) -> Vec3) -> Vec<Reading> {
    let mut out: Vec<Reading> = Vec::new();
    let mut step = 0.;
    let starts = starts(blocks, clock);
    for (i, block) in blocks.iter().enumerate() {
        let start = starts[i];
        let (rows, _) = block.values.as_chunks::<3>();
        if rows.is_empty() {
            continue;
        }
        if let Some(next) = starts.get(i + 1) {
            step = (next - start) / rows.len() as f64;
        }
        for (k, row) in rows.iter().enumerate() {
            let time = start + step * k as f64;
            // Skip anything out of order.
            if out.last().is_none_or(|l| time > l.time) && row.iter().all(|v| v.is_finite()) {
                out.push(Reading { time, value: to_camera(*row) });
            }
        }
    }
    out
}

/// Averages readings into even steps of 1 / RATE; gaps repeat the last value.
fn resample(readings: &[Reading], start: f64, count: usize) -> Vec<Vec3> {
    let (mut i, mut last) = (0, readings[0].value);
    (0..count)
        .map(|n| {
            let end = start + (n + 1) as f64 / RATE;
            let (mut sum, mut num) = ([0.; 3], 0.);
            while i < readings.len() && readings[i].time < end {
                (0..3).for_each(|k| sum[k] += readings[i].value[k]);
                num += 1.;
                i += 1;
            }
            if num > 0. {
                last = sum.map(|v| v / num);
            }
            last
        })
        .collect()
}

/// Gaussian average along time; needs no look-ahead limit as clips are complete.
/// Runs as three moving averages, which come very close to a Gaussian.
fn smooth<const N: usize>(data: &mut [[f64; N]], sigma_seconds: f64) {
    let half = (sigma_seconds * RATE).round() as usize;
    if half == 0 || data.is_empty() {
        return;
    }
    for _ in 0..3 {
        let mut sums = vec![[0.; N]; data.len() + 1];
        for (i, row) in data.iter().enumerate() {
            sums[i + 1] = std::array::from_fn(|k| sums[i][k] + row[k]);
        }
        for (i, row) in data.iter_mut().enumerate() {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(sums.len() - 1));
            *row = std::array::from_fn(|k| (sums[b][k] - sums[a][k]) / (b - a) as f64);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Heading {
    /// Look where the camera looks, smoothed.
    Follow,
    /// Keep the direction from the start of the clip.
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stabilization {
    pub heading: Heading,
    /// Seconds over which movement is smoothed; 0 follows the camera exactly.
    pub smoothness: f64,
    /// 1 keeps the horizon level, 0 lets the view tilt with the camera.
    pub horizon_lock: f64,
    /// Correction if the picture and the motion data are out of step, in seconds.
    pub sync_offset: f64,
}

impl Default for Stabilization {
    fn default() -> Self {
        Self { heading: Heading::Follow, smoothness: 0.3, horizon_lock: 0.5, sync_offset: 0. }
    }
}

/// The steadied view for every moment of a clip.
#[derive(Debug, Clone)]
pub struct Track {
    start: f64,
    /// Camera orientation, camera to world. World y points up.
    camera: Vec<Mat3>,
    /// Orientation of the steadied view, view to world.
    view: Vec<Mat3>,
    offset: f64,
}

impl Track {
    pub fn new(motion: &Motion, options: &Stabilization) -> Self {
        let start = motion.gyro[0].time;
        let length = motion.gyro[motion.gyro.len() - 1].time - start;
        let count = (length * RATE) as usize + 1;
        let camera = orientation(
            &resample(&motion.gyro, start, count),
            &resample(&motion.accel, start, count),
        );
        let level = match options.heading {
            Heading::Fixed => vec![level_view(camera[0].column(2)); count],
            Heading::Follow => {
                // Vectors average well where angles would jump. Moments when the
                // camera looks almost straight up or down count less.
                let mut flat: Vec<Vec3> = camera
                    .iter()
                    .map(|c| {
                        let f = c.column(2);
                        [f[0], 0., f[2]]
                    })
                    .collect();
                smooth(&mut flat, options.smoothness);
                flat.into_iter().map(level_view).collect()
            }
        };
        let lock = options.horizon_lock.clamp(0., 1.);
        let view = if lock >= 1. {
            level
        } else {
            let mut axes: Vec<[f64; 6]> = camera
                .iter()
                .map(|c| {
                    let (f, u) = (c.column(2), c.column(1));
                    [f[0], f[1], f[2], u[0], u[1], u[2]]
                })
                .collect();
            smooth(&mut axes, options.smoothness);
            axes.iter()
                .zip(level)
                .map(|(a, l)| {
                    let (lf, lu) = (l.column(2), l.column(1));
                    let mix = |i: usize, l: f64| a[i] * (1. - lock) + l * lock;
                    let forward = std::array::from_fn(|i| mix(i, lf[i]));
                    let up = std::array::from_fn(|i| mix(i + 3, lu[i]));
                    Mat3::looking(forward, up)
                })
                .collect()
        };
        Self { start, camera, view, offset: options.sync_offset - PICTURE_DELAY }
    }

    /// Orientation of the camera and of the steadied view, both relative to the
    /// world, at a time in the video.
    pub fn pose(&self, time: f64) -> (Mat3, Mat3) {
        let last = self.camera.len() - 1;
        let at = ((time + self.offset - self.start) * RATE).clamp(0., last as f64);
        let (i, t) = (at as usize, at.fract());
        let j = (i + 1).min(last);
        let mix = |list: &[Mat3]| {
            let blend = |c: usize| -> Vec3 {
                let (a, b) = (list[i].column(c), list[j].column(c));
                std::array::from_fn(|k| a[k] * (1. - t) + b[k] * t)
            };
            Mat3::looking(blend(2), blend(1))
        };
        (mix(&self.camera), mix(&self.view))
    }

    /// Movement while the frame at `time` is read out, for [`View::rows`].
    ///
    /// [`View::rows`]: crate::stitch::View::rows
    pub fn rows(&self, time: f64, readout: f64) -> [Mat3; ROWS] {
        let middle = self.pose(time).0;
        std::array::from_fn(|i| {
            let part = i as f64 / (ROWS - 1) as f64 - 0.5;
            self.pose(time + part * readout).0.transpose().mul(&middle)
        })
    }

    /// Rotation from the steadied view to the front lens at a time in the video.
    pub fn rotation(&self, time: f64) -> Mat3 {
        let (camera, view) = self.pose(time);
        camera.transpose().mul(&view)
    }
}

/// View along a horizontal direction with a level horizon.
fn level_view(forward: Vec3) -> Mat3 {
    Mat3::looking([forward[0], 0., forward[2]], [0., 1., 0.])
}

/// Adds up the gyroscope and corrects the slow tilt drift with gravity.
fn orientation(gyro: &[Vec3], accel: &[Vec3]) -> Vec<Mat3> {
    let mut turned = Vec::with_capacity(gyro.len());
    let mut now = Mat3::IDENTITY;
    for rate in gyro {
        turned.push(now);
        now = now.mul(&Mat3::from_rotation_vector(rate.map(|v| v / RATE))).tidy();
    }
    // Seen from outside the camera, movement averages out and gravity remains.
    let mut up: Vec<Vec3> = turned.iter().zip(accel).map(|(r, a)| r.apply(*a)).collect();
    smooth(&mut up, GRAVITY_SECONDS);
    turned.iter().zip(up).map(|(r, up)| Mat3::between(up, [0., 1., 0.]).mul(r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readings(f: impl Fn(f64) -> Vec3) -> Vec<Reading> {
        (0..4000).map(|i| i as f64 / 200.).map(|time| Reading { time, value: f(time) }).collect()
    }

    /// Angle between two directions, in degrees.
    fn angle(a: Vec3, b: Vec3) -> f64 {
        a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>().clamp(-1., 1.).acos().to_degrees()
    }

    fn wobble() -> Motion {
        // The camera is pitched up 20 degrees and shakes left and right.
        let tilt = Mat3::from_view(0., 20., 0.).transpose();
        let up = tilt.apply([0., 9.81, 0.]);
        Motion {
            gyro: readings(|t| tilt.apply([0., 0.5 * (t * 9.).cos(), 0.])),
            accel: readings(|_| up),
        }
    }

    /// Builds one second of motion data the way the camera stores it.
    fn block(shutter_stamp: u64, stamp: u64) -> Vec<u8> {
        let klv = |key: &[u8; 4], kind: u8, size: u8, count: u16, body: &[u8]| {
            let mut out = [&key[..], &[kind, size], &count.to_be_bytes(), body].concat();
            out.resize(out.len().next_multiple_of(4), 0);
            out
        };
        let stream = |key: &[u8; 4], stamp: u64, width: usize, rows: usize| {
            let body: Vec<u8> = (0..width * rows).flat_map(|_| 1f32.to_be_bytes()).collect();
            let inner = [
                klv(b"STMP", b'J', 8, 1, &stamp.to_be_bytes()),
                klv(key, b'f', 4 * width as u8, rows as u16, &body),
            ]
            .concat();
            klv(b"STRM", 0, 1, inner.len() as u16, &inner)
        };
        let all = [
            stream(b"SHUT", shutter_stamp, 1, 30),
            stream(b"GYRO", stamp, 3, 100),
            stream(b"ACCL", stamp, 3, 100),
        ]
        .concat();
        klv(b"DEVC", 0, 1, all.len() as u16, &all)
    }

    #[test]
    fn early_first_stamp_does_not_shift_the_clock() {
        let start = 7_000_000;
        let blocks: Vec<_> = (0..5u64)
            .map(|i| {
                let stamp = start + i * 1_000_000;
                // The first block begins one frame before the video.
                (i as f64, block(if i == 0 { stamp - 33_333 } else { stamp }, stamp))
            })
            .collect();
        let motion = Motion::from_payloads(&blocks).unwrap();
        assert!(motion.gyro[0].time.abs() < 1e-6, "{}", motion.gyro[0].time);
    }

    #[test]
    fn meaningless_stamp_does_not_end_the_data() {
        let start = 7_000_000;
        let good = |i: u64| start + i * 1_000_000;
        let blocks: Vec<_> = (0..6u64)
            .map(|i| (i as f64, block(good(i), if i == 2 { 1 << 63 } else { good(i) })))
            .collect();
        let motion = Motion::from_payloads(&blocks).unwrap();
        for list in [&motion.gyro, &motion.accel] {
            assert_eq!(list.len(), 600);
            assert!(list.windows(2).all(|w| (w[1].time - w[0].time - 0.01).abs() < 1e-6));
        }
    }

    #[test]
    fn level_and_steady() {
        let options = Stabilization { smoothness: 2., horizon_lock: 1., ..Default::default() };
        let track = Track::new(&wobble(), &options);
        let reference = track.view[2000].column(2);
        for i in (1000..3000).step_by(50) {
            let t = i as f64 / RATE + PICTURE_DELAY;
            // Up in the view is up in the world, whatever the camera does.
            let up = track.camera[i].apply(track.rotation(t).apply([0., 1., 0.]));
            assert!(angle(up, [0., 1., 0.]) < 0.5, "tilted by {}", angle(up, [0., 1., 0.]));
            assert!(angle(track.view[i].column(2), reference) < 0.3);
        }
    }

    #[test]
    fn follows_exactly_without_smoothing_or_lock() {
        let options = Stabilization { smoothness: 0., horizon_lock: 0., ..Default::default() };
        let track = Track::new(&wobble(), &options);
        let forward = track.rotation(8.).apply([0., 0., 1.]);
        assert!(angle(forward, [0., 0., 1.]) < 0.01);
    }

    #[test]
    fn slow_turn_is_followed() {
        let motion =
            Motion { gyro: readings(|_| [0., 0.2, 0.]), accel: readings(|_| [0., 9.81, 0.]) };
        let level = Stabilization { smoothness: 1., horizon_lock: 1., ..Default::default() };
        let track = Track::new(&motion, &level);
        let i = 2000;
        assert!(angle(track.view[i].column(2), track.camera[i].column(2)) < 0.5);
        // Positive rates about the up axis turn right, like positive yaw.
        assert!(track.camera[200].column(2)[0] > 0.1);
        let fixed = Stabilization { heading: Heading::Fixed, ..level };
        let track = Track::new(&motion, &fixed);
        assert_eq!(track.view[0], track.view[i]);
    }
}
