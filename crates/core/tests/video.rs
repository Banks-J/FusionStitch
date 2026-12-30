// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end test on synthetic recordings. Needs FFmpeg, so it only runs with
//! `cargo test -- --ignored`.

mod common;

use common::{calibration, photograph, scene};
use fusionstitch_core::{
    geom::Projection,
    lens::Lens,
    stitch::{Plane, View},
    video::{self, Codec, Job},
};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

const FRAMES: usize = 12;

fn record(path: &Path, image: &Plane, gain: f64) {
    let expose = |v: u8| {
        let x = v as f64 / 255.;
        (255. * gain * x / (1. + (gain - 1.) * x)).round() as u8
    };
    let mut frame: Vec<u8> = image.data.iter().map(|v| expose(*v)).collect();
    frame.resize(image.w * image.h * 3 / 2, 128);
    let mut ff = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuvj420p"])
        .args(["-video_size", &format!("{}x{}", image.w, image.h), "-framerate", "30", "-i", "-"])
        .args(["-c:v", "libx264", "-qp", "4", "-preset", "ultrafast"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = ff.stdin.take().unwrap();
    (0..FRAMES).for_each(|_| pipe.write_all(&frame).unwrap());
    drop(pipe);
    assert!(ff.wait().unwrap().success());
}

#[test]
#[ignore = "needs FFmpeg"]
fn stitches_and_matches_exposure() {
    let dir = std::env::temp_dir().join(format!("fusionstitch-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cal = calibration();
    let (w, h) = (736, 720);
    let paths = ["front.mp4", "back.mp4", "out.mp4"].map(|n| dir.join(n));
    // One lens is over- and the other underexposed by the same factor.
    record(&paths[0], &photograph(&Lens::front(&cal, w, h), w, h), 1.4);
    record(&paths[1], &photograph(&Lens::back(&cal, w, h), w, h), 1. / 1.4);
    let size = (800, 400);
    let job = Job {
        front: paths[0].clone(),
        back: paths[1].clone(),
        output: paths[2].clone(),
        view: View::default(),
        size,
        codec: Codec::H264,
        crf: 4,
        preset: "ultrafast".into(),
        match_exposure: true,
        track: None,
        limit: None,
    };
    assert_eq!(video::stitch(&job, &cal, |_, _| ()).unwrap(), FRAMES as u64);
    let info = video::probe(&paths[2]).unwrap();
    assert_eq!((info.width, info.height, info.frames), (size.0, size.1, Some(FRAMES as u64)));

    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&paths[2])
        .args(["-frames:v", "1", "-vf", "scale=out_range=full", "-pix_fmt", "yuvj420p"])
        .args(["-f", "rawvideo", "-"])
        .output()
        .unwrap()
        .stdout;
    std::fs::remove_dir_all(&dir).unwrap();
    let mut total = 0.;
    for y in 0..size.1 {
        for x in 0..size.0 {
            let (u, v) = ((x as f64 + 0.5) / size.0 as f64, (y as f64 + 0.5) / size.1 as f64);
            let want = scene(Projection::Equirectangular.direction(u, v, 2.));
            total += (out[y * size.0 + x] as f64 - want).abs();
        }
    }
    let mean = total / (size.0 * size.1) as f64;
    assert!(mean < 2., "mean error {mean}");
}
