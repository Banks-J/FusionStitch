// SPDX-License-Identifier: GPL-3.0-only
//! Aligns close objects at the seam. `Aligner` in view.js does the same.
//!
//! The lenses sit a few centimetres apart, so close things appear shifted along
//! the front-back direction, more the closer they are. For every place around the
//! seam, this measures the shift by comparing both images. Each image is then moved
//! by half of it near the seam.

use crate::{
    calib::Calibration,
    geom::Vec3,
    lens::Lens,
    stitch::{sample, Plane},
};
use rayon::prelude::*;

/// Places around the seam, one per degree.
pub const POINTS: usize = 360;
/// Distance between measured rows, and between the shifts tried, in degrees.
const STEP_DEG: f64 = 0.25;
/// Shifts tried, in steps. Real ones are positive; a few negative ones allow for a
/// seam that isn't perfectly calibrated.
const LEAST: i32 = -8;
const SHIFTS: usize = 41;
/// Half the size of the compared patches, in steps and in places.
const HALF_ROWS: usize = 8;
const HALF_PLACES: usize = 3;
/// Rows needed for the largest shift, half of which applies to each image.
const ROWS: usize = 2 * (HALF_ROWS + 16) + 1;
/// Weaker matches than this say nothing. That also keeps things that only one lens
/// can see from being bent.
const LEAST_MATCH: f32 = 0.35;
/// How much better a match has to be to count as close.
const EVIDENCE: f32 = 0.1;
/// Cost of a difference of one step between neighbours, and the most it can cost.
const UNEVEN: f32 = 0.06;
const MOST_UNEVEN: f32 = 0.48;
/// How quickly the matches and the result follow the footage, per frame.
const FOLLOW_MATCH: f32 = 0.15;
const FOLLOW_SHIFT: f32 = 0.3;
/// The full shift applies this close to the seam, and fades out over the rest.
const HOLD_DEG: f64 = 5.;
const FADE_DEG: f64 = 25.;

/// Shift between the lenses for every place around the seam, in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Parallax(pub [f32; POINTS]);

impl Parallax {
    pub const NONE: Self = Self([0.; POINTS]);

    /// Moves a direction to where each lens sees what belongs there.
    pub fn apply(&self, dir: Vec3) -> (Vec3, Vec3) {
        let side = dir[0].hypot(dir[1]);
        let off = dir[2].atan2(side);
        let far = ((off.abs().to_degrees() - HOLD_DEG) / FADE_DEG).clamp(0., 1.);
        if far >= 1. {
            return (dir, dir);
        }
        let place = (dir[1].atan2(dir[0]) / std::f64::consts::TAU).rem_euclid(1.) * POINTS as f64;
        let (i, t) = (place as usize % POINTS, place.fract());
        let shift = self.0[i] as f64 * (1. - t) + self.0[(i + 1) % POINTS] as f64 * t;
        let half = shift / 2. * (1. - far * far * (3. - 2. * far));
        let turned = |by: f64| {
            let (z, out) = (off + by).sin_cos();
            [dir[0] / side * out, dir[1] / side * out, z]
        };
        (turned(-half), turned(half))
    }
}

/// The surroundings of the seam as one lens sees them: a row per step.
type Band = Vec<[f32; POINTS]>;

pub struct Aligner {
    /// Pixel positions whose average gives each value of a band, for each lens.
    points: [Vec<[f32; 2]>; 2],
    /// Match for every shift and place, averaged over time.
    matches: Option<Vec<[f32; POINTS]>>,
    shown: Option<Parallax>,
}

/// Samples averaged for one value: across, and along the seam.
const TAPS: (usize, usize) = (3, 4);

impl Aligner {
    /// `src` is the size of one lens image.
    pub fn new(cal: &Calibration, src: (usize, usize)) -> Self {
        let lenses = [Lens::front(cal, src.0, src.1), Lens::back(cal, src.0, src.1)];
        let points = lenses.map(|lens| {
            let mut out = Vec::with_capacity(ROWS * POINTS * TAPS.0 * TAPS.1);
            for row in 0..ROWS {
                for place in 0..POINTS {
                    for j in 0..TAPS.0 {
                        for i in 0..TAPS.1 {
                            let step = row as f64 - (ROWS / 2) as f64 + j as f64 - 1.;
                            let (z, side) = (step * STEP_DEG).to_radians().sin_cos();
                            let around = place as f64 + (i as f64 + 0.5) / TAPS.1 as f64 - 0.5;
                            let (sin, cos) = around.to_radians().sin_cos();
                            let hit = lens.project([side * cos, side * sin, z]);
                            out.push([hit.x as f32 - 0.5, hit.y as f32 - 0.5]);
                        }
                    }
                }
            }
            out
        });
        Self { points, matches: None, shown: None }
    }

    /// Measures one pair of luma planes and returns the smoothed shifts.
    pub fn update(&mut self, front: &Plane, back: &Plane) -> Parallax {
        let band = |points: &[[f32; 2]], image: &Plane| -> Band {
            let taps = TAPS.0 * TAPS.1;
            points
                .par_chunks(POINTS * taps)
                .map(|row| {
                    std::array::from_fn(|i| {
                        let near = &row[i * taps..][..taps];
                        near.iter().map(|p| sample(image, *p)).sum::<f32>() / taps as f32
                    })
                })
                .collect()
        };
        let (f, b) = (band(&self.points[0], front), band(&self.points[1], back));
        let new: Vec<[f32; POINTS]> =
            (0..SHIFTS).into_par_iter().map(|i| compare(&f, &b, LEAST + i as i32)).collect();
        let matches = match self.matches.take() {
            None => new,
            Some(mut old) => {
                for (o, n) in old.iter_mut().flatten().zip(new.iter().flatten()) {
                    *o += FOLLOW_MATCH * (n - *o);
                }
                old
            }
        };
        let mut shift = smooth(&best_path(&matches));
        self.matches = Some(matches);
        if let Some(old) = self.shown {
            shift = std::array::from_fn(|i| old.0[i] + FOLLOW_SHIFT * (shift[i] - old.0[i]));
        }
        self.shown = Some(Parallax(shift));
        Parallax(shift)
    }
}

/// How well both images match at each place with a certain shift, from 0 to 1.
fn compare(front: &Band, back: &Band, shift: i32) -> [f32; POINTS] {
    let less = shift.div_euclid(2);
    let start = |by: i32| (ROWS as i32 / 2 - HALF_ROWS as i32 + by) as usize;
    let (f, b) = (&front[start(-less)..], &back[start(shift - less)..]);
    let mut columns = [[0f32; 5]; POINTS];
    for (p, q) in f.iter().zip(b).take(2 * HALF_ROWS + 1) {
        for (c, (p, q)) in columns.iter_mut().zip(p.iter().zip(q)) {
            for (sum, v) in c.iter_mut().zip([*p, *q, p * p, q * q, p * q]) {
                *sum += v;
            }
        }
    }
    let count = ((2 * HALF_ROWS + 1) * (2 * HALF_PLACES + 1)) as f32;
    std::array::from_fn(|i| {
        let mut s = [0f32; 5];
        for k in 0..=2 * HALF_PLACES {
            let c = &columns[(i + POINTS + k - HALF_PLACES) % POINTS];
            (0..5).for_each(|n| s[n] += c[n]);
        }
        let [p, q, pp, qq, pq] = s.map(|v| v / count);
        // The constant keeps noise in dark, flat areas from looking like detail.
        let spread = ((pp - p * p).max(0.) + 6.) * ((qq - q * q).max(0.) + 6.);
        ((pq - p * q) / spread.sqrt() - LEAST_MATCH).max(0.)
    })
}

/// The shifts that match best without jumping between neighbours, in steps.
fn best_path(matches: &[[f32; POINTS]]) -> [f32; POINTS] {
    let cost = |s: usize, place: usize| {
        let size = (s as i32 + LEAST).abs().min(4) as f32 / 4.;
        EVIDENCE * size - matches[s][place]
    };
    // Three times around, of which the middle one has no loose ends.
    let mut total: [f32; SHIFTS] = std::array::from_fn(|s| cost(s, 0));
    let mut from = Vec::with_capacity(3 * POINTS);
    for place in 1..3 * POINTS {
        let mut came = [0u8; SHIFTS];
        let next = std::array::from_fn(|s| {
            let mut best = f32::MAX;
            for (o, t) in total.iter().enumerate() {
                let c = t + (UNEVEN * s.abs_diff(o) as f32).min(MOST_UNEVEN);
                if c < best {
                    (best, came[s]) = (c, o as u8);
                }
            }
            best + cost(s, place % POINTS)
        });
        total = next;
        from.push(came);
    }
    let mut s = (0..SHIFTS).min_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
    let mut out = [0.; POINTS];
    for place in (0..3 * POINTS).rev() {
        if place / POINTS == 1 {
            out[place - POINTS] = (s as i32 + LEAST) as f32;
        }
        if place > 0 {
            s = from[place - 1][s] as usize;
        }
    }
    out
}

/// Evens out the steps and converts them to radians.
fn smooth(steps: &[f32; POINTS]) -> [f32; POINTS] {
    let weights: [f32; 9] = std::array::from_fn(|k| (-((k as f32 - 4.).powi(2)) / 4.5).exp());
    let unit = STEP_DEG.to_radians() as f32 / weights.iter().sum::<f32>();
    std::array::from_fn(|i| {
        let near = weights.iter().enumerate();
        near.map(|(k, w)| w * steps[(i + POINTS + k - 4) % POINTS]).sum::<f32>() * unit
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_close_object() {
        // Detailed surroundings; between 100 and 140 degrees, both images are
        // moved apart by 12 steps (3 degrees).
        let scene = |row: f32, i: usize| {
            let x = i as f32;
            120. + 50. * (row * 0.7 + (x * 0.4).sin() * 2.).sin() + 30. * (row * 0.31 + x).cos()
        };
        let band = |sign: f32| -> Band {
            (0..ROWS)
                .map(|r| {
                    std::array::from_fn(|i| {
                        let by = if (100..140).contains(&i) { 6. } else { 0. };
                        scene(r as f32 + sign * by, i)
                    })
                })
                .collect()
        };
        let (f, b) = (band(1.), band(-1.));
        let all: Vec<_> = (0..SHIFTS).map(|i| compare(&f, &b, LEAST + i as i32)).collect();
        let path = best_path(&all);
        assert!(path[105..135].iter().all(|s| *s == 12.), "{:?}", &path[95..145]);
        assert!(path[..95].iter().chain(&path[145..]).all(|s| *s == 0.));
    }

    #[test]
    fn moves_both_images_only_near_the_seam() {
        let p = Parallax([0.1; POINTS]);
        let (f, b) = p.apply([0.6, 0.8, 0.]);
        assert!((f[2] + 0.05f64.sin()).abs() < 1e-6 && (b[2] - 0.05f64.sin()).abs() < 1e-6);
        let far = [0.1, 0.1, 0.99];
        assert_eq!(p.apply(far), (far, far));
    }
}
