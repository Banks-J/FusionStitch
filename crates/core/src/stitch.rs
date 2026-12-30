// SPDX-License-Identifier: GPL-3.0-only
//! CPU stitcher. Lens correction, rotation and output projection are combined
//! into one lookup, so every source image is resampled only once.

use crate::{
    calib::Calibration,
    geom::{Mat3, Projection, Vec3},
    lens::{Hit, Lens},
    parallax::Parallax,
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
    /// Movement while the picture is read out: rotation from the middle of the
    /// frame to evenly spaced rows, from the top to the bottom.
    pub rows: [Mat3; ROWS],
    /// Alignment of close objects at the seam.
    pub parallax: Parallax,
}

/// Number of rows with a known orientation; those in between are interpolated.
pub const ROWS: usize = 5;

impl Default for View {
    fn default() -> Self {
        Self {
            projection: Projection::Equirectangular,
            rotation: Mat3::IDENTITY,
            feather_deg: 5.,
            rows: [Mat3::IDENTITY; ROWS],
            parallax: Parallax::NONE,
        }
    }
}

/// Number of places around the seam that get their own correction.
pub const SECTORS: usize = 32;
/// Images at least twice this wide get an interpolated lookup.
const GRID_COLUMNS: usize = 480;
/// How far from the seam the local corrections reach, in degrees.
const LOCAL_REACH_DEG: f64 = 40.;

/// Brightness difference between the lenses, as the natural log of front / back.
/// Zero means no difference. Each lens is corrected by half of it.
///
/// Shadows are multiplied by the resulting factor and the effect fades towards
/// white, so black stays black and blown-out areas stay white in both images.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Brightness {
    /// Applies to the whole image.
    pub overall: f32,
    /// Added near the seam. Flare and haze differ from place to place.
    pub local: [f32; SECTORS],
}

/// Position of a direction around the seam, from 0 to [`SECTORS`].
pub fn sector(dir: Vec3) -> f32 {
    let turn = dir[1].atan2(dir[0]) / std::f64::consts::TAU;
    (turn.rem_euclid(1.) * SECTORS as f64) as f32 % SECTORS as f32
}

impl Brightness {
    fn at(&self, sector: f32, reach: f32) -> f32 {
        if reach <= 0. {
            return self.overall;
        }
        let i = sector as usize % SECTORS;
        let t = sector - i as f32;
        let local = self.local[i] * (1. - t) + self.local[(i + 1) % SECTORS] * t;
        self.overall + reach * local
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneKind {
    Luma,
    Chroma,
}

fn adjust(value: f32, gain: f32, kind: PlaneKind) -> f32 {
    // Factor applied at brightness x (0..=1).
    let factor = |x: f32| gain / (1. + (gain - 1.) * x);
    match kind {
        PlaneKind::Luma => value * factor((value / 255.).clamp(0., 1.)),
        // Colour follows the change of a typical mid-tone.
        PlaneKind::Chroma => 128. + (value - 128.) * factor(0.4),
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    front: [f32; 2],
    back: [f32; 2],
    /// Share of the front image, 0..=1.
    front_weight: f32,
    sector: f32,
    /// Strength of the local brightness correction, 0..=1.
    reach: f32,
}

/// Lookup from an output plane to the lens images, for one view.
///
/// It changes smoothly across the image, so it is worked out in full only on a
/// grid. Everything in between is interpolated row by row while rendering.
pub struct StitchMap {
    size: (usize, usize),
    step: usize,
    nodes_x: usize,
    /// Front x and y, back x and y, difference between the angles to the two
    /// lens axes, and position around the seam.
    nodes: Vec<[f32; 6]>,
    view: View,
    aspect: f64,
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
        let k = [src_plane.0 as f64 / src.0 as f64, src_plane.1 as f64 / src.1 as f64];
        let to_plane = |h: Hit| [(h.x * k[0] - 0.5) as f32, (h.y * k[1] - 0.5) as f32];
        // Where a direction lands decides when it was recorded, and that decides
        // where it lands. Two rounds are plenty for such small movements.
        let still = view.rows.iter().all(|r| *r == Mat3::IDENTITY);
        let project = |lens: &Lens, dir: Vec3| {
            let mut hit = lens.project(dir);
            if !still {
                for _ in 0..2 {
                    let at = (hit.y / src.1 as f64).clamp(0., 1.) * (ROWS - 1) as f64;
                    let i = (at as usize).min(ROWS - 2);
                    let (a, b) = (view.rows[i].apply(dir), view.rows[i + 1].apply(dir));
                    let t = at - i as f64;
                    hit = lens.project(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t));
                }
            }
            hit
        };
        let level = view.parallax == Parallax::NONE;
        let step = (plane.0 / GRID_COLUMNS).clamp(1, 8);
        let nodes_x = plane.0.div_ceil(step) + 1;
        let mut map = Self {
            size: plane,
            step,
            nodes_x,
            nodes: Vec::new(),
            view: *view,
            aspect: size.0 as f64 / size.1 as f64,
        };
        let mut nodes = vec![[0f32; 6]; nodes_x * (plane.1.div_ceil(step) + 1)];
        nodes.par_chunks_mut(nodes_x).enumerate().for_each(|(j, row)| {
            for (i, node) in row.iter_mut().enumerate() {
                let dir = map.direction(i * step, j * step);
                let (to_front, to_back) = if level { (dir, dir) } else { view.parallax.apply(dir) };
                let (f, b) = (project(&front, to_front), project(&back, to_back));
                let ([fx, fy], [bx, by]) = (to_plane(f), to_plane(b));
                *node = [fx, fy, bx, by, (b.angle_deg - f.angle_deg) as f32, sector(dir)];
            }
        });
        map.nodes = nodes;
        map
    }

    fn direction(&self, x: usize, y: usize) -> Vec3 {
        let u = (x as f64 + 0.5) / self.size.0 as f64;
        let v = (y as f64 + 0.5) / self.size.1 as f64;
        self.view.rotation.apply(self.view.projection.direction(u, v, self.aspect))
    }

    /// Calls `each` with the lookup for every pixel of a row, in order.
    fn row(&self, y: usize, mut each: impl FnMut(usize, Entry)) {
        let (w, step) = (self.size.0, self.step);
        let (j, ty) = (y / step, (y % step) as f32 / step as f32);
        let above = &self.nodes[j * self.nodes_x..][..self.nodes_x];
        let below = &self.nodes[(j + 1) * self.nodes_x..][..self.nodes_x];
        let side = |i: usize| -> [f32; 6] {
            std::array::from_fn(|k| above[i][k] + (below[i][k] - above[i][k]) * ty)
        };
        let mut left = side(0);
        for i in 0..w.div_ceil(step) {
            let right = side(i + 1);
            // The seam position jumps from its end back to 0 somewhere.
            let around = [above[i][5], above[i + 1][5], below[i][5], below[i + 1][5]];
            let low = around.iter().copied().fold(f32::MAX, f32::min);
            let high = around.iter().copied().fold(f32::MIN, f32::max);
            let jump = high - low > SECTORS as f32 / 4.;
            for x in i * step..((i + 1) * step).min(w) {
                let tx = (x - i * step) as f32 / step as f32;
                let v: [f32; 6] = std::array::from_fn(|k| left[k] + (right[k] - left[k]) * tx);
                let diff = v[4] as f64;
                let entry = Entry {
                    front: [v[0], v[1]],
                    back: [v[2], v[3]],
                    front_weight: weight(diff, self.view.feather_deg),
                    sector: if jump { sector(self.direction(x, y)) } else { v[5] },
                    reach: 1. - smoothstep(diff.abs() / 2. / LOCAL_REACH_DEG),
                };
                each(x, entry);
            }
            left = right;
        }
    }

    pub fn render(
        &self,
        front: &Plane,
        back: &Plane,
        light: &Brightness,
        kind: PlaneKind,
    ) -> Plane {
        let mut out = Plane::new(self.size.0, self.size.1, 0);
        // Away from the seam the correction is the same everywhere.
        let far = (light.overall / 2.).exp();
        out.data.par_chunks_mut(self.size.0.max(1)).enumerate().for_each(|(y, row)| {
            self.row(y, |x, e| {
                let w = e.front_weight;
                let gain =
                    if e.reach > 0. { (light.at(e.sector, e.reach) / 2.).exp() } else { far };
                let mut v = 0.;
                if w > 0. {
                    v += w * adjust(sample(front, e.front), gain.recip(), kind);
                }
                if w < 1. {
                    v += (1. - w) * adjust(sample(back, e.back), gain, kind);
                }
                row[x] = v.round().clamp(0., 255.) as u8;
            });
        });
        out
    }
}

/// Smooth share of the front lens. `diff` is how much further the direction is
/// from the back axis than from the front one; moving 1 degree changes it by 2.
fn weight(diff: f64, feather_deg: f64) -> f32 {
    smoothstep(diff / (2. * feather_deg.max(1e-6)) + 0.5)
}

fn smoothstep(t: f64) -> f32 {
    let t = t.clamp(0., 1.);
    (t * t * (3. - 2. * t)) as f32
}

/// Catmull-Rom sampling; pixels past the edge repeat the edge.
pub fn sample(p: &Plane, [x, y]: [f32; 2]) -> f32 {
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
