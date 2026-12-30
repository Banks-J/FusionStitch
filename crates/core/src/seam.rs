// SPDX-License-Identifier: GPL-3.0-only
//! Measures how far the back lens is off from its calibrated direction.
//!
//! Small patches around the seam, where both lenses see the same scene, are
//! matched between the two images. A rotation shifts them in a pattern that
//! depends on where around the seam they are. Parallax instead moves all of
//! them forwards or backwards, so the two can be told apart.

use crate::{
    calib::Calibration,
    geom::Vec3,
    lens::Lens,
    stitch::{sample, Plane},
};
use rayon::prelude::*;

/// Patches around the seam per frame.
const PATCHES: usize = 180;
/// Half the patch size and search range, in steps of `STEP_DEG`.
const HALF: i32 = 20;
const SEARCH: i32 = 14;
const STEP_DEG: f64 = 0.1;
const MIN_MATCHES: usize = 40;
/// Larger results point to a mismatch, not to a lens.
const MAX_ANGLE_DEG: f64 = 3.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeamFit {
    /// Yaw, pitch and roll for [`Calibration::back_adjust_deg`].
    pub adjust_deg: [f64; 3],
    /// Typical distance left between matching details, in degrees.
    pub error_deg: f64,
    pub matches: usize,
}

struct Match {
    /// Angle around the seam.
    around: f64,
    /// Shift of the back image, in radians: along the seam and towards the front.
    along: f64,
    forward: f64,
}

/// Fits one correction to several pairs of luma images. Returns `None` if there
/// is too little detail near the seam. Any correction already in `cal` is ignored.
pub fn measure(cal: &Calibration, frames: &[(Plane, Plane)]) -> Option<SeamFit> {
    let mut cal = Calibration { back_adjust_deg: [0.; 3], ..cal.clone() };
    let mut result = None;
    // The second round starts closer, so more patches match and match better.
    for _ in 0..3 {
        let mut found = Vec::new();
        for (front, back) in frames {
            let lenses = (Lens::front(&cal, front.w, front.h), Lens::back(&cal, back.w, back.h));
            let new: Vec<Match> = (0..PATCHES)
                .into_par_iter()
                .filter_map(|i| {
                    let around = i as f64 / PATCHES as f64 * std::f64::consts::TAU;
                    match_patch(around, (&lenses.0, front), (&lenses.1, back))
                })
                .collect();
            found.extend(new);
        }
        let (turn, error, matches) = solve(&found)?;
        let [x, y, z] = turn.map(f64::to_degrees);
        let [yaw, pitch, roll] = &mut cal.back_adjust_deg;
        // The image shifted by this much, so the lens has to turn back.
        *yaw -= y;
        *pitch += x;
        *roll += z;
        if cal.back_adjust_deg.iter().any(|v| v.abs() > MAX_ANGLE_DEG) {
            return None;
        }
        result = Some(SeamFit {
            adjust_deg: cal.back_adjust_deg,
            error_deg: error.to_degrees(),
            matches,
        });
    }
    result
}

/// Samples a patch of the scene around a point on the seam, as seen by one lens.
/// Local contrast is evened out, because the lenses expose differently.
fn patch(around: f64, half: i32, (lens, image): (&Lens, &Plane)) -> Vec<f32> {
    let (sin, cos) = around.sin_cos();
    let (out, along): (Vec3, Vec3) = ([cos, sin, 0.], [-sin, cos, 0.]);
    let step = STEP_DEG.to_radians();
    let mut v = Vec::with_capacity(((2 * half + 1) * (2 * half + 1)) as usize);
    for j in -half..=half {
        for i in -half..=half {
            let (a, f) = (i as f64 * step, j as f64 * step);
            let dir = [out[0] + a * along[0], out[1] + a * along[1], f];
            let h = lens.project(dir);
            v.push(sample(image, [h.x as f32 - 0.5, h.y as f32 - 0.5]));
        }
    }
    v
}

fn match_patch(around: f64, front: (&Lens, &Plane), back: (&Lens, &Plane)) -> Option<Match> {
    let wide = HALF + SEARCH;
    let (a, b) = (patch(around, HALF, front), patch(around, wide, back));
    let (n, m) = ((2 * HALF + 1) as usize, (2 * wide + 1) as usize);
    let count = (n * n) as f32;
    let mean = a.iter().sum::<f32>() / count;
    let spread = a.iter().map(|v| (v - mean).powi(2)).sum::<f32>();
    // Flat, clipped or nearly black patches carry no position.
    if spread / count < 30. || !(15.0..=240.).contains(&mean) {
        return None;
    }
    let range = (2 * SEARCH + 1) as usize;
    let mut scores = vec![0f32; range * range];
    for dy in 0..range {
        for dx in 0..range {
            let (mut sum, mut squares, mut cross) = (0., 0., 0.);
            for y in 0..n {
                let row = &b[(y + dy) * m + dx..][..n];
                for (p, q) in a[y * n..][..n].iter().zip(row) {
                    sum += q;
                    squares += q * q;
                    cross += (p - mean) * q;
                }
            }
            let other = squares - sum * sum / count;
            scores[dy * range + dx] = cross / (spread * other.max(1.)).sqrt();
        }
    }
    let best = (0..scores.len()).max_by(|i, j| scores[*i].total_cmp(&scores[*j]))?;
    let (x, y) = (best % range, best / range);
    if scores[best] < 0.75 || x == 0 || y == 0 || x == range - 1 || y == range - 1 {
        return None;
    }
    // A repeating or line-like pattern scores almost as well elsewhere.
    let rival = (0..scores.len())
        .filter(|i| (i % range).abs_diff(x) > 4 || (i / range).abs_diff(y) > 4)
        .map(|i| scores[i])
        .fold(-1., f32::max);
    if scores[best] - rival < 0.08 {
        return None;
    }
    let peak = |before: f32, after: f32| -> f64 {
        let curve = before - 2. * scores[best] + after;
        if curve < 0. {
            (0.5 * (before - after) / curve) as f64
        } else {
            0.
        }
    };
    let step = STEP_DEG.to_radians();
    let dx = x as f64 - SEARCH as f64 + peak(scores[best - 1], scores[best + 1]);
    let dy = y as f64 - SEARCH as f64 + peak(scores[best - range], scores[best + range]);
    Some(Match { around, along: dx * step, forward: dy * step })
}

/// Finds the rotation (as a vector) and the common forward shift that explain
/// the matches best, giving less weight to those that don't fit.
fn solve(matches: &[Match]) -> Option<(Vec3, f64, usize)> {
    if matches.len() < MIN_MATCHES {
        return None;
    }
    let mut weights = vec![1.; matches.len()];
    let mut answer = [0.; 4];
    let mut middle = 0.;
    for _ in 0..12 {
        // Normal equations for [x, y, z, parallax].
        let (mut m, mut r) = ([[0.; 4]; 4], [0.; 4]);
        for (p, w) in matches.iter().zip(&weights) {
            let (sin, cos) = p.around.sin_cos();
            for (row, value) in [([0., 0., 1., 0.], p.along), ([sin, -cos, 0., 1.], p.forward)] {
                for i in 0..4 {
                    (0..4).for_each(|j| m[i][j] += w * row[i] * row[j]);
                    r[i] += w * row[i] * value;
                }
            }
        }
        // A trace of damping keeps directions without evidence at zero.
        (0..4).for_each(|i| m[i][i] += 0.5);
        answer = solve_4(m, r)?;
        let errors: Vec<f64> = matches
            .iter()
            .map(|p| {
                let (sin, cos) = p.around.sin_cos();
                let forward = answer[0] * sin - answer[1] * cos + answer[3];
                (p.along - answer[2]).hypot(p.forward - forward)
            })
            .collect();
        let mut sorted = errors.clone();
        sorted.sort_by(f64::total_cmp);
        middle = sorted[sorted.len() / 2];
        let scale = (2. * middle).max(1e-5);
        weights = errors.iter().map(|e| 1. / (1. + (e / scale).powi(4))).collect();
    }
    let used = weights.iter().filter(|w| **w > 0.5).count();
    (used >= MIN_MATCHES / 2).then_some(([answer[0], answer[1], answer[2]], middle, used))
}

/// Gaussian elimination for a small, positive definite system.
fn solve_4(mut m: [[f64; 4]; 4], mut r: [f64; 4]) -> Option<[f64; 4]> {
    for i in 0..4 {
        if m[i][i].abs() < 1e-12 {
            return None;
        }
        for j in i + 1..4 {
            let k = m[j][i] / m[i][i];
            for c in i..4 {
                m[j][c] -= k * m[i][c];
            }
            r[j] -= k * r[i];
        }
    }
    let mut x = [0.; 4];
    for i in (0..4).rev() {
        let known: f64 = (i + 1..4).map(|c| m[i][c] * x[c]).sum();
        x[i] = (r[i] - known) / m[i][i];
    }
    Some(x)
}
