// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end test on synthetic recordings. Needs FFmpeg, so it only runs with
//! `cargo test -- --ignored`.

mod common;

use common::{calibration, photograph, scene};
use fusionstitch_core::{
    geom::Projection,
    lens::Lens,
    mp4,
    mux::{PacketMuxer, VideoSetup},
    stitch::{Plane, View},
    video::{self, Codec, Encoding, Input, Job, Output},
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

fn encoding() -> Encoding {
    Encoding { codec: Codec::H264, crf: 4, preset: "ultrafast".into() }
}

fn job(paths: &[std::path::PathBuf; 3], size: (usize, usize)) -> Job {
    Job {
        front: vec![Input::file(&paths[0])],
        back: vec![Input::file(&paths[1])],
        view: View::default(),
        size,
        match_exposure: true,
        align_close: false,
        track: None,
        readout: 0.,
        keys: Vec::new(),
        first: 0,
        limit: None,
    }
}

fn decoded(path: &Path) -> Vec<u8> {
    let args = ["-vf", "scale=out_range=full", "-pix_fmt", "yuvj420p", "-f", "rawvideo", "-"];
    let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(path).args(args).output();
    out.unwrap().stdout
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
    let job = job(&paths, size);
    let to_file = Output::File(paths[2].clone());
    let done = video::stitch(&job, &encoding(), &cal, to_file, |_, _| true).unwrap();
    assert_eq!(done, FRAMES as u64);
    let info = video::probe(&Input::file(&paths[2])).unwrap();
    assert_eq!((info.width, info.height, info.frames), (size.0, size.1, Some(FRAMES as u64)));

    let out = decoded(&paths[2]);
    assert_eq!(out.len(), size.0 * size.1 * 3 / 2 * FRAMES);

    // The same video as a stream, starting later.
    let streamed = dir.join("stream.mp4");
    let sink = Output::Stream(Box::new(std::fs::File::create(&streamed).unwrap()));
    let late = Job { first: 4, ..job.clone() };
    assert_eq!(video::stitch(&late, &encoding(), &cal, sink, |_, _| true).unwrap(), 8);
    let info = video::probe(&Input::file(&streamed)).unwrap();
    assert_eq!((info.width, info.height, info.frames), (size.0, size.1, Some(8)));
    let again = decoded(&streamed);
    assert_eq!(again.len(), size.0 * size.1 * 3 / 2 * 8);
    let apart = out.iter().zip(&again).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>();
    assert!(apart / (again.len() as f64) < 0.5);
    assert!(video::still(&late, &cal).unwrap().starts_with(&[0xff, 0xd8]));

    // Each lens in chapters that are split at different points.
    let cal_again = &cal;
    let split = |path: &Path, name: &str, at: usize| -> Vec<Input> {
        let piece = |range: &str, end: &str| {
            let out = dir.join(format!("{name}-{range}.mp4"));
            let filter = format!("select='{end}',setpts=N/30/TB");
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-i"])
                .arg(path)
                .args(["-vf", &filter, "-c:v", "libx264", "-qp", "4", "-preset", "ultrafast"])
                .args(["-pix_fmt", "yuvj420p", "-r", "30"])
                .arg(&out)
                .status();
            assert!(status.unwrap().success());
            Input::file(&out)
        };
        vec![piece("a", &format!("lt(n,{at})")), piece("b", &format!("gte(n,{at})"))]
    };
    let chapters = Job {
        front: split(&paths[0], "front", 5),
        back: split(&paths[1], "back", 7),
        first: 2,
        limit: Some(9),
        ..job.clone()
    };
    let joined = dir.join("joined.mp4");
    let to_file = Output::File(joined.clone());
    let done = video::stitch(&chapters, &encoding(), cal_again, to_file, |_, _| true).unwrap();
    assert_eq!(done, 9);
    let info = video::probe_recording(&chapters.front, &chapters.back).unwrap();
    assert_eq!((info.0.frames, info.1), (Some(12), [12, 12]));

    // The same packets once more, as when the browser encodes the video.
    let (moov, _) = mp4::read_moov(&mut std::fs::File::open(&streamed).unwrap()).unwrap();
    let media = mp4::media(&moov, b"vide").unwrap().unwrap();
    assert!(media.packets[0].key && media.packets.len() == 8);
    let setup = VideoSetup {
        width: size.0 as u16,
        height: size.1 as u16,
        is_h265: false,
        codec: mp4::codec_setup(&media.entry, b"avcC").unwrap().unwrap().to_vec(),
        matrix: 1,
        full_range: false,
        scale: media.scale,
    };
    let source = std::fs::read(&streamed).unwrap();
    let mut muxer = PacketMuxer::new(setup, None, true);
    let mut file = Vec::new();
    for p in &media.packets {
        let data = &source[p.offset as usize..][..p.size as usize];
        file.extend(muxer.add(false, p.key, p.duration, data));
    }
    file.extend(muxer.finish().unwrap());
    let packed = dir.join("packed.mp4");
    std::fs::write(&packed, file).unwrap();
    let info = video::probe(&Input::file(&packed)).unwrap();
    assert_eq!((info.width, info.height, info.frames), (size.0, size.1, Some(8)));
    assert_eq!(decoded(&packed), again);
    let (moov, _) = mp4::read_moov(&mut std::fs::File::open(&packed).unwrap()).unwrap();
    let entry = mp4::media(&moov, b"vide").unwrap().unwrap().entry;
    assert!(mp4::codec_setup(&entry, b"sv3d").unwrap().is_some());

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
