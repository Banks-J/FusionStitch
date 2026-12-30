// SPDX-License-Identifier: GPL-3.0-only
//! Matches the brightness of the two lenses, which expose independently.
//!
//! Both lenses see a thin ring around the seam. Comparing the same directions
//! in both images gives the brightness difference for every frame.

use crate::{
    calib::Calibration,
    lens::{Hit, Lens},
    stitch::{sector, Brightness, Plane, SECTORS},
};

/// Half width of the ring that is compared, in degrees.
const RING_DEG: f64 = 4.;
/// The overall value uses mid-tones only: flare lifts dark areas, bright ones clip.
const MID_TONES: std::ops::RangeInclusive<f32> = 45.0..=225.0;
/// Limits of the overall and local corrections, as natural logs.
const MAX_OVERALL: f32 = 1.4;
const MAX_LOCAL: f32 = 1.2;
/// How quickly corrections follow the footage, per frame.
const FOLLOW: f32 = 0.25;

struct Point {
    front: [usize; 2],
    back: [usize; 2],
    sector: usize,
}

pub struct ExposureMatcher {
    points: Vec<Point>,
    state: Option<Brightness>,
}

impl ExposureMatcher {
    /// `src` is the size of one lens image.
    pub fn new(cal: &Calibration, src: (usize, usize)) -> Self {
        let (front, back) = (Lens::front(cal, src.0, src.1), Lens::back(cal, src.0, src.1));
        let pixel = |h: Hit| -> Option<[usize; 2]> {
            let inside =
                h.x >= 1. && h.y >= 1. && h.x < src.0 as f64 - 1. && h.y < src.1 as f64 - 1.;
            inside.then_some([h.x as usize, h.y as usize])
        };
        let (around, across) = (1440, 9);
        let mut points = Vec::new();
        for i in 0..around {
            let (sin_a, cos_a) = (i as f64 / around as f64 * std::f64::consts::TAU).sin_cos();
            for j in 0..across {
                let off = (j as f64 / (across - 1) as f64 * 2. - 1.) * RING_DEG;
                let (z, side) = off.to_radians().sin_cos();
                let dir = [side * cos_a, side * sin_a, z];
                if let (Some(f), Some(b)) = (pixel(front.project(dir)), pixel(back.project(dir))) {
                    let sector = sector(dir).round() as usize % SECTORS;
                    points.push(Point { front: f, back: b, sector });
                }
            }
        }
        Self { points, state: None }
    }

    /// Measures one pair of luma planes and returns the smoothed difference.
    pub fn update(&mut self, front: &Plane, back: &Plane) -> Brightness {
        // A small average keeps noise and slight misalignment from mattering.
        let at = |p: &Plane, [x, y]: [usize; 2]| -> f32 {
            let sum: u32 = (y - 1..=y + 1)
                .flat_map(|r| &p.data[r * p.w + x - 1..=r * p.w + x + 1])
                .map(|v| *v as u32)
                .sum();
            sum as f32 / 9.
        };
        let mut mid = Vec::new();
        let mut sectors: [Vec<f32>; SECTORS] = Default::default();
        for p in &self.points {
            let (f, b) = (at(front, p.front), at(back, p.back));
            let diff = log_odds(f) - log_odds(b);
            sectors[p.sector].push(diff);
            if MID_TONES.contains(&f) && MID_TONES.contains(&b) {
                mid.push(diff);
            }
        }
        let old = self.state;
        // Without enough mid-tones to go on, keep the last value.
        let measured = if mid.len() > self.points.len() / 20 { median(&mut mid) } else { None };
        let overall =
            measured.map_or(old.map_or(0., |o| o.overall), |m| m.clamp(-MAX_OVERALL, MAX_OVERALL));
        let raw = sectors
            .map(|mut s| median(&mut s).map_or(0., |m| (m - overall).clamp(-MAX_LOCAL, MAX_LOCAL)));
        let local = std::array::from_fn(|i| {
            let (prev, next) = (raw[(i + SECTORS - 1) % SECTORS], raw[(i + 1) % SECTORS]);
            (prev + 2. * raw[i] + next) / 4.
        });
        let mut new = Brightness { overall, local };
        if let Some(old) = old {
            let blend = |old: f32, new: f32| old + FOLLOW * (new - old);
            new.overall = blend(old.overall, new.overall);
            new.local = std::array::from_fn(|i| blend(old.local[i], new.local[i]));
        }
        self.state = Some(new);
        new
    }
}

fn median(v: &mut [f32]) -> Option<f32> {
    let mid = v.len() / 2;
    (!v.is_empty()).then(|| *v.select_nth_unstable_by(mid, f32::total_cmp).1)
}

/// Turns the correction described at [`Brightness`] into a plain addition.
fn log_odds(value: f32) -> f32 {
    let v = value.clamp(8., 247.);
    (v / (255. - v)).ln()
}
