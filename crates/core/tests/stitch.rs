// SPDX-License-Identifier: GPL-3.0-only
//! Renders a synthetic scene through the lens model, stitches it back and
//! compares it with the original. All calibration values here are made up.

use fusionstitch_core::{
    calib::Calibration,
    geom::{Mat3, Projection, Vec3},
    lens::Lens,
    stitch::{Plane, StitchMap, View},
};

fn klv(key: &str, kind: u8, size: usize, body: &[u8]) -> Vec<u8> {
    let mut out = key.as_bytes().to_vec();
    out.extend([kind, size as u8]);
    out.extend(((body.len() / size) as u16).to_be_bytes());
    out.extend(body);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

fn double(key: &str, v: &[f64]) -> Vec<u8> {
    klv(key, b'd', 8 * v.len(), &v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<_>>())
}

fn long(key: &str, v: u32) -> Vec<u8> {
    klv(key, b'L', 4, &v.to_be_bytes())
}

fn device(name: &str, fields: &[Vec<u8>]) -> Vec<u8> {
    let stream = klv("STRM", 0, 1, &fields.concat());
    klv("DEVC", 0, 1, &[klv("DVNM", b'c', 1, name.as_bytes()), stream].concat())
}

fn gpmf(poly: [f64; 4]) -> Vec<u8> {
    let lens = |name, ctry| {
        device(
            name,
            &[
                double("POLY", &poly),
                double("CTRX", &[-300.]),
                double("CTRY", &[ctry]),
                double("MFOV", &[100.]),
            ],
        )
    };
    let widths: Vec<u8> =
        [2704i16, 3104, 1568, 3136].iter().flat_map(|v| v.to_be_bytes()).collect();
    [
        device(
            "Geometry Calibrations",
            &[
                double("SHFX", &[15.]),
                double("SHFY", &[0.]),
                double("SHFZ", &[34.]),
                double("ANGX", &[-0.8]),
                double("ANGY", &[180.6]),
                double("ANGZ", &[0.7]),
                long("CAPW", 3104),
                long("CAPH", 3000),
                klv("WEWC", b's', 8, &widths),
            ],
        ),
        lens("Back Lens", 12.),
        lens("Front Lens", -9.),
    ]
    .concat()
}

fn calibration() -> Calibration {
    Calibration::from_gpmf(&gpmf([1100., -70., 27., -35.])).unwrap()
}

fn scene(d: Vec3) -> f64 {
    128. + 50. * (5. * d[0]).sin() + 40. * (4. * d[1] + 1.).sin() + 30. * (6. * d[2]).cos()
}

fn photograph(lens: &Lens, w: usize, h: usize) -> Plane {
    let mut p = Plane::new(w, h, 0);
    for y in 0..h {
        for x in 0..w {
            if let Some(d) = lens.unproject(x as f64 + 0.5, y as f64 + 0.5) {
                p.data[y * w + x] = scene(d).round() as u8;
            }
        }
    }
    p
}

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
        (flat, Mat3::from_view(90., -10., 5.), (640, 360)),
    ] {
        let view = View { projection, rotation, ..View::default() };
        // Full size, then half size as used for chroma.
        for div in [1, 2] {
            let plane = (size.0 / div, size.1 / div);
            let out = StitchMap::new(&cal, &view, size, src, plane, src).render(&front, &back);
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
