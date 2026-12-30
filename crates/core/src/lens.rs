// SPDX-License-Identifier: GPL-3.0-only
//! Maps directions around the camera to pixels in the two fisheye images.

use crate::{
    calib::{Calibration, LensCalibration},
    geom::{Mat3, Vec3},
};

/// One lens, set up for images of a particular size.
#[derive(Debug, Clone)]
pub struct Lens {
    cal: LensCalibration,
    body_to_lens: Mat3,
    center: [f64; 2],
    scale: [f64; 2],
}

/// Where a direction lands: pixel position and angle from the optical axis.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub x: f64,
    pub y: f64,
    pub angle_deg: f64,
}

/// A lens in terms of an image that is one unit wide and one unit high.
pub struct Shape {
    pub poly: [f64; 4],
    pub center: [f64; 2],
    pub scale: [f64; 2],
    pub body_to_lens: Mat3,
}

impl Lens {
    pub fn shape(&self, w: usize, h: usize) -> Shape {
        let relative = |v: [f64; 2]| [v[0] / w as f64, v[1] / h as f64];
        Shape {
            poly: self.cal.poly,
            center: relative(self.center),
            scale: relative(self.scale),
            body_to_lens: self.body_to_lens,
        }
    }

    pub fn front(cal: &Calibration, w: usize, h: usize) -> Self {
        Self::new(cal, &cal.front, Mat3::IDENTITY, w, h)
    }

    pub fn back(cal: &Calibration, w: usize, h: usize) -> Self {
        let [x, y, z] = cal.angles_deg;
        let [yaw, pitch, roll] = cal.back_adjust_deg;
        let factory = Mat3::rot_x(x).mul(&Mat3::rot_y(y)).mul(&Mat3::rot_z(z));
        let lens_to_body = Mat3::from_view(yaw, pitch, roll).mul(&factory);
        Self::new(cal, &cal.back, lens_to_body.transpose(), w, h)
    }

    fn new(cal: &Calibration, lens: &LensCalibration, rot: Mat3, w: usize, h: usize) -> Self {
        let (w_px, h_px) = (w as f64, h as f64);
        Self {
            // The recorded crop already follows CTRX, so only CTRY is applied.
            center: [w_px / 2., h_px * (0.5 - lens.center[1] / cal.capture[1])],
            scale: [w_px / cal.capture_width(w), h_px / cal.capture[1]],
            cal: lens.clone(),
            body_to_lens: rot,
        }
    }

    pub fn max_angle_deg(&self) -> f64 {
        self.cal.max_angle_deg
    }

    /// `x` and `y` are continuous coordinates: pixel centres sit at .5.
    pub fn project(&self, dir: Vec3) -> Hit {
        let [x, y, z] = self.body_to_lens.apply(dir);
        let side = x.hypot(y);
        let angle = side.atan2(z);
        let k = if side > 1e-12 { self.cal.radius(angle) / side } else { 0. };
        Hit {
            x: self.center[0] + k * x * self.scale[0],
            y: self.center[1] - k * y * self.scale[1],
            angle_deg: angle.to_degrees(),
        }
    }

    /// Inverse of [`Lens::project`]; `None` outside the calibrated area.
    pub fn unproject(&self, x: f64, y: f64) -> Option<Vec3> {
        let dx = (x - self.center[0]) / self.scale[0];
        let dy = (self.center[1] - y) / self.scale[1];
        let r = dx.hypot(dy);
        let (mut lo, mut hi) = (0., self.cal.max_angle_deg.to_radians());
        if r > self.cal.radius(hi) {
            return None;
        }
        for _ in 0..50 {
            let mid = (lo + hi) / 2.;
            if self.cal.radius(mid) < r {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let (s, c) = lo.sin_cos();
        let k = if r > 1e-12 { s / r } else { 0. };
        Some(self.body_to_lens.transpose().apply([dx * k, dy * k, c]))
    }
}
