// SPDX-License-Identifier: GPL-3.0-only
//! Per-camera factory calibration, stored by the camera in `moov/udta/GPMF`.
//! See docs/FILE_FORMAT.md for the fields.

use crate::{
    gpmf::{self, Item},
    mp4, Error, Result,
};
use std::io::{Read, Seek};

#[derive(Debug, Clone, PartialEq)]
pub struct LensCalibration {
    /// Coefficients of angle, angle^2, angle^3 and angle^4 (radians to capture pixels).
    pub poly: [f64; 4],
    pub center: [f64; 2],
    /// Largest angle from the optical axis covered by the calibration, in degrees.
    pub max_angle_deg: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    pub front: LensCalibration,
    pub back: LensCalibration,
    /// Back lens orientation relative to the front lens, in degrees.
    pub angles_deg: [f64; 3],
    /// Extra yaw, pitch and roll for the back lens, to fine-tune the seam.
    pub back_adjust_deg: [f64; 3],
    /// Back lens position relative to the front lens, in millimetres (not used yet).
    pub shift_mm: [f64; 3],
    /// Sensor area the lens model refers to.
    pub capture: [f64; 2],
    /// Pairs of (encoded width, captured width).
    pub widths: Vec<[f64; 2]>,
}

impl Calibration {
    pub fn read<R: Read + Seek>(file: &mut R) -> Result<Self> {
        let (moov, _) = mp4::read_moov(file)?;
        let b = mp4::find(&moov, &[b"moov", b"udta", b"GPMF"])?.ok_or_else(|| {
            Error::Calibration("none in this file (is it an original Fusion recording?)".into())
        })?;
        Self::from_gpmf(&moov[b.body..b.end])
    }

    pub fn from_gpmf(data: &[u8]) -> Result<Self> {
        let devices = gpmf::parse(data)?;
        let stream = |name: &str| -> Result<&Item> {
            devices
                .iter()
                .find(|d| d.child(b"DVNM").is_some_and(|n| n.text() == name))
                .and_then(|d| d.child(b"STRM"))
                .ok_or_else(|| Error::Calibration(format!("\"{name}\" block is missing")))
        };
        let geo = stream("Geometry Calibrations")?;
        let lens = |name| -> Result<LensCalibration> {
            let s = stream(name)?;
            let poly = values::<4>(s, b"POLY")?;
            let max = one(s, b"MFOV")?;
            let cal = LensCalibration {
                poly,
                center: [one(s, b"CTRX")?, one(s, b"CTRY")?],
                max_angle_deg: max,
            };
            // The model is only usable while the radius keeps growing with the angle.
            let steps = 200;
            let r = |i: i32| cal.radius((max * i as f64 / steps as f64).to_radians());
            if !(90.0..=120.0).contains(&max) || (0..steps).any(|i| r(i + 1) <= r(i)) {
                return Err(Error::Calibration(format!("{name} has unusable values")));
            }
            Ok(cal)
        };
        let capture = [one(geo, b"CAPW")?, one(geo, b"CAPH")?];
        if capture.iter().any(|v| *v < 1.) {
            return Err(Error::Calibration("capture size is zero".into()));
        }
        Ok(Self {
            front: lens("Front Lens")?,
            back: lens("Back Lens")?,
            angles_deg: [one(geo, b"ANGX")?, one(geo, b"ANGY")?, one(geo, b"ANGZ")?],
            back_adjust_deg: [0.; 3],
            shift_mm: [one(geo, b"SHFX")?, one(geo, b"SHFY")?, one(geo, b"SHFZ")?],
            capture,
            widths: geo
                .child(b"WEWC")
                .map_or(Vec::new(), |i| i.numbers().as_chunks::<2>().0.to_vec()),
        })
    }

    /// Captured width behind a video of the given encoded width.
    pub fn capture_width(&self, encoded: usize) -> f64 {
        let hit = self.widths.iter().find(|w| w[0] == encoded as f64 && w[1] > 0.);
        hit.map_or(self.capture[0], |w| w[1])
    }
}

impl LensCalibration {
    /// Distance from the optical centre, in capture pixels.
    pub fn radius(&self, angle: f64) -> f64 {
        self.poly.iter().rev().fold(0., |acc, p| (acc + p) * angle)
    }
}

fn values<const N: usize>(s: &Item, key: &[u8; 4]) -> Result<[f64; N]> {
    s.child(key)
        .map(Item::numbers)
        .filter(|v| v.iter().all(|x| x.is_finite()))
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| {
            Error::Calibration(format!("{} is missing or malformed", String::from_utf8_lossy(key)))
        })
}

fn one(s: &Item, key: &[u8; 4]) -> Result<f64> {
    Ok(values::<1>(s, key)?[0])
}
