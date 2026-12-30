// SPDX-License-Identifier: GPL-3.0-only
//! A made-up camera and scene shared by the tests.
#![allow(dead_code)]

use fusionstitch_core::{calib::Calibration, geom::Vec3, lens::Lens, stitch::Plane};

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

pub fn gpmf(poly: [f64; 4]) -> Vec<u8> {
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

pub fn calibration() -> Calibration {
    Calibration::from_gpmf(&gpmf([1100., -70., 27., -35.])).unwrap()
}

pub fn scene(d: Vec3) -> f64 {
    128. + 50. * (5. * d[0]).sin() + 40. * (4. * d[1] + 1.).sin() + 30. * (6. * d[2]).cos()
}

pub fn photograph(lens: &Lens, w: usize, h: usize) -> Plane {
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
