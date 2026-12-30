// SPDX-License-Identifier: GPL-3.0-only
//! Renders a synthetic scene through the lens model, stitches it back and
//! compares it with the original. All calibration values here are made up.

mod common;

use common::{calibration, gpmf, photograph, scene};
use fusionstitch_core::{
    calib::Calibration,
    geom::{Mat3, Projection},
    lens::Lens,
    seam,
    stitch::{Brightness, Plane, PlaneKind, StitchMap, View},
};

#[test]
fn lens_model_round_trip() {
    let lens = Lens::back(&calibration(), 736, 720);
    for (x, y) in [(368., 360.), (100., 300.), (600.5, 500.25)] {
        let hit = lens.project(lens.unproject(x, y).unwrap());
        assert!((hit.x - x).abs() < 1e-6 && (hit.y - y).abs() < 1e-6, "{hit:?}");
    }
}

#[test]
fn back_lens_looks_backwards_and_is_not_mirrored() {
    let lens = Lens::back(&calibration(), 736, 720);
    assert!(lens.project([0., 0., -1.]).angle_deg < 2.);
    // Facing backwards, the camera's left is on the right of the picture.
    assert!(lens.project([-0.5, 0., -1.]).x > 400.);
    assert!(lens.project([0., 0.5, -1.]).y < 330.);
}

#[test]
fn stitches_synthetic_scene() {
    let cal = calibration();
    let src = (736, 720);
    let front = photograph(&Lens::front(&cal, src.0, src.1), src.0, src.1);
    let back = photograph(&Lens::back(&cal, src.0, src.1), src.0, src.1);
    let flat = Projection::Flat { hfov_deg: 100. };
    for (projection, rotation, size) in [
        (Projection::Equirectangular, Mat3::IDENTITY, (800, 400)),
        (Projection::Equirectangular, Mat3::from_view(30., 20., 10.), (800, 400)),
        // Large enough for the lookup to be interpolated.
        (Projection::Equirectangular, Mat3::from_view(-70., 35., 80.), (3840, 1920)),
        (flat, Mat3::from_view(90., -10., 5.), (640, 360)),
    ] {
        let view = View { projection, rotation, ..View::default() };
        // Full size, then half size as used for chroma.
        for div in [1, 2] {
            let plane = (size.0 / div, size.1 / div);
            let out = StitchMap::new(&cal, &view, size, src, plane, src).render(
                &front,
                &back,
                &Brightness::default(),
                PlaneKind::Luma,
            );
            let mut worst = 0f64;
            for (i, px) in out.data.iter().enumerate() {
                let u = ((i % plane.0) as f64 + 0.5) / plane.0 as f64;
                let v = ((i / plane.0) as f64 + 0.5) / plane.1 as f64;
                let d = rotation.apply(projection.direction(u, v, size.0 as f64 / size.1 as f64));
                worst = worst.max((*px as f64 - scene(d)).abs());
            }
            assert!(worst < 2.5, "{view:?} /{div}: worst error {worst}");
        }
    }
}

#[test]
fn rejects_unusable_calibration() {
    assert!(Calibration::from_gpmf(&gpmf([1100., -900., 0., 0.])).is_err());
    assert!(Calibration::from_gpmf(&gpmf([f64::NAN, 0., 0., 0.])).is_err());
    assert!(Calibration::from_gpmf(&[]).is_err());
}

#[test]
fn measures_seam_correction() {
    // The real lens is turned slightly from where the calibration says.
    let factory = calibration();
    let truth = Calibration { back_adjust_deg: [0.6, -0.3, 0.4], ..factory.clone() };
    let (w, h) = (1352, 1312);
    let shoot = |lens: &Lens| {
        let mut p = Plane::new(w, h, 0);
        for y in 0..h {
            for x in 0..w {
                if let Some(d) = lens.unproject(x as f64 + 0.5, y as f64 + 0.5) {
                    p.data[y * w + x] = busy_scene(d);
                }
            }
        }
        p
    };
    let pair = (shoot(&Lens::front(&truth, w, h)), shoot(&Lens::back(&truth, w, h)));
    let fit = seam::measure(&factory, &[pair]).unwrap();
    for (got, want) in fit.adjust_deg.iter().zip(truth.back_adjust_deg) {
        assert!((got - want).abs() < 0.05, "{fit:?}");
    }
    let flat = (Plane::new(w, h, 100), Plane::new(w, h, 100));
    assert_eq!(seam::measure(&factory, &[flat]), None);
}

/// Irregular detail at the scale of a few degrees.
fn busy_scene(d: [f64; 3]) -> u8 {
    let mut v = 128.;
    for i in 1..14 {
        let k = i as f64;
        let turn = Mat3::from_view(k * 77., k * 31., k * 53.);
        let p = turn.apply(d);
        v += 16. * (p[0] * (25. + 7. * k) + k).sin() * (p[1] * (18. + 5. * k)).cos();
    }
    v.clamp(0., 255.) as u8
}
