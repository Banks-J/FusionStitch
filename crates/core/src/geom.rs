// SPDX-License-Identifier: GPL-3.0-only
//! Rotations and output projections.
//!
//! Axes everywhere: x right, y up, z forward (out of the front lens).

pub type Vec3 = [f64; 3];

/// Row-major rotation matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat3(pub [[f64; 3]; 3]);

impl Mat3 {
    pub const IDENTITY: Self = Self([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);

    pub fn rot_x(deg: f64) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        Self([[1., 0., 0.], [0., c, -s], [0., s, c]])
    }

    pub fn rot_y(deg: f64) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        Self([[c, 0., s], [0., 1., 0.], [-s, 0., c]])
    }

    pub fn rot_z(deg: f64) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        Self([[c, -s, 0.], [s, c, 0.], [0., 0., 1.]])
    }

    /// Camera orientation: positive yaw looks right, pitch looks up, roll
    /// turns the camera clockwise.
    pub fn from_view(yaw: f64, pitch: f64, roll: f64) -> Self {
        Self::rot_y(yaw).mul(&Self::rot_x(-pitch)).mul(&Self::rot_z(-roll))
    }

    pub fn mul(&self, o: &Self) -> Self {
        let mut r = [[0.; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.0[i][k] * o.0[k][j]).sum();
            }
        }
        Self(r)
    }

    pub fn transpose(&self) -> Self {
        let m = &self.0;
        Self(std::array::from_fn(|i| std::array::from_fn(|j| m[j][i])))
    }

    pub fn apply(&self, v: Vec3) -> Vec3 {
        std::array::from_fn(|i| self.0[i][0] * v[0] + self.0[i][1] * v[1] + self.0[i][2] * v[2])
    }
}

/// What the output image shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Projection {
    /// Full 360 x 180 degrees.
    Equirectangular,
    /// Ordinary flat video with the given horizontal field of view.
    Flat { hfov_deg: f64 },
}

impl Projection {
    /// Unit direction seen at normalised image position (0..1, y down).
    pub fn direction(&self, u: f64, v: f64, aspect: f64) -> Vec3 {
        use std::f64::consts::PI;
        match *self {
            Self::Equirectangular => {
                let (sin_lon, cos_lon) = ((u - 0.5) * 2. * PI).sin_cos();
                let (sin_lat, cos_lat) = ((0.5 - v) * PI).sin_cos();
                [cos_lat * sin_lon, sin_lat, cos_lat * cos_lon]
            }
            Self::Flat { hfov_deg } => {
                let t = (hfov_deg.to_radians() / 2.).tan();
                let (x, y) = ((2. * u - 1.) * t, (1. - 2. * v) * t / aspect);
                let n = (x * x + y * y + 1.).sqrt();
                [x / n, y / n, 1. / n]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) {
        assert!(a.iter().zip(b).all(|(p, q)| (p - q).abs() < 1e-9), "{a:?} != {b:?}");
    }

    #[test]
    fn view_directions() {
        let fwd = [0., 0., 1.];
        close(Mat3::from_view(90., 0., 0.).apply(fwd), [1., 0., 0.]);
        close(Mat3::from_view(0., 90., 0.).apply(fwd), [0., 1., 0.]);
    }

    #[test]
    fn equirect_layout() {
        let e = Projection::Equirectangular;
        close(e.direction(0.5, 0.5, 2.), [0., 0., 1.]);
        close(e.direction(0.75, 0.5, 2.), [1., 0., 0.]);
        close(e.direction(0.3, 0.0, 2.), [0., 1., 0.]);
    }

    #[test]
    fn flat_edge_matches_fov() {
        let d = Projection::Flat { hfov_deg: 90. }.direction(1., 0.5, 16. / 9.);
        assert!((d[0].atan2(d[2]).to_degrees() - 45.).abs() < 1e-9);
    }
}
