// SPDX-License-Identifier: GPL-3.0-only
//! CPU stitcher. Lens correction, rotation and output projection are combined
//! into one lookup, so every source image is resampled only once.

use crate::{
    calib::Calibration,
    geom::{Mat3, Projection},
    lens::{Hit, Lens},
};
use rayon::prelude::*;

/// One 8-bit image plane (Y, U or V).
#[derive(Debug, Clone, PartialEq)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Plane {
    pub fn new(w: usize, h: usize, fill: u8) -> Self {
        Self { w, h, data: vec![fill; w * h] }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct View {
    pub projection: Projection,
    /// Output orientation relative to the front lens.
    pub rotation: Mat3,
    /// Width of the blend between the lenses, in degrees.
    pub feather_deg: f64,
}

impl Default for View {
    fn default() -> Self {
        Self { projection: Projection::Equirectangular, rotation: Mat3::IDENTITY, feather_deg: 5. }
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    front: [f32; 2],
    back: [f32; 2],
    /// Share of the front image, 0..=1.
    front_weight: f32,
}

/// Precomputed lookup for one plane size. Reusable while the view stays the same.
pub struct StitchMap {
    w: usize,
    entries: Vec<Entry>,
}

impl StitchMap {
    /// `size` is the size of the full output image and `src` that of one full
    /// lens image. For subsampled chroma planes pass the plane sizes as
    /// `plane` and `src_plane`.
    pub fn new(
        cal: &Calibration,
        view: &View,
        size: (usize, usize),
        src: (usize, usize),
        plane: (usize, usize),
        src_plane: (usize, usize),
    ) -> Self {
        let front = Lens::front(cal, src.0, src.1);
        let back = Lens::back(cal, src.0, src.1);
        let aspect = size.0 as f64 / size.1 as f64;
        let k = [src_plane.0 as f64 / src.0 as f64, src_plane.1 as f64 / src.1 as f64];
        let to_plane = |h: Hit| [(h.x * k[0] - 0.5) as f32, (h.y * k[1] - 0.5) as f32];
        let (w, h) = plane;
        let blank = Entry { front: [0.; 2], back: [0.; 2], front_weight: 0. };
        let mut entries = vec![blank; w * h];
        entries.par_chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| {
            for (x, e) in row.iter_mut().enumerate() {
                let (u, v) = ((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
                let dir = view.rotation.apply(view.projection.direction(u, v, aspect));
                let (f, b) = (front.project(dir), back.project(dir));
                *e = Entry {
                    front: to_plane(f),
                    back: to_plane(b),
                    front_weight: weight(b.angle_deg - f.angle_deg, view.feather_deg),
                };
            }
        });
        Self { w, entries }
    }

    pub fn render(&self, front: &Plane, back: &Plane) -> Plane {
        let mut out = Plane::new(self.w, self.entries.len() / self.w.max(1), 0);
        out.data.par_chunks_mut(self.w.max(1)).enumerate().for_each(|(y, row)| {
            let entries = &self.entries[y * self.w..];
            for (px, e) in row.iter_mut().zip(entries) {
                let w = e.front_weight;
                let mut v = 0.;
                if w > 0. {
                    v += w * bicubic(front, e.front);
                }
                if w < 1. {
                    v += (1. - w) * bicubic(back, e.back);
                }
                *px = v.round().clamp(0., 255.) as u8;
            }
        });
        out
    }
}

/// Smooth share of the front lens. `diff` is how much further the direction is
/// from the back axis than from the front one; moving 1 degree changes it by 2.
fn weight(diff: f64, feather_deg: f64) -> f32 {
    let t = (diff / (2. * feather_deg.max(1e-6)) + 0.5).clamp(0., 1.);
    (t * t * (3. - 2. * t)) as f32
}

/// Catmull-Rom sampling; pixels past the edge repeat the edge.
fn bicubic(p: &Plane, [x, y]: [f32; 2]) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (wx, wy) = (cubic(x - fx), cubic(y - fy));
    let (ix, iy) = (fx as isize, fy as isize);
    let col = |i: usize| (ix + i as isize - 1).clamp(0, p.w as isize - 1) as usize;
    let cols = [col(0), col(1), col(2), col(3)];
    let mut sum = 0.;
    for (j, wy) in wy.iter().enumerate() {
        let row = (iy + j as isize - 1).clamp(0, p.h as isize - 1) as usize * p.w;
        let line = &p.data[row..row + p.w];
        let s: f32 = cols.iter().zip(wx).map(|(&c, w)| line[c] as f32 * w).sum();
        sum += s * wy;
    }
    sum
}

fn cubic(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [
        -0.5 * t3 + t2 - 0.5 * t,
        1.5 * t3 - 2.5 * t2 + 1.,
        -1.5 * t3 + 2. * t2 + 0.5 * t,
        0.5 * t3 - 0.5 * t2,
    ]
}
