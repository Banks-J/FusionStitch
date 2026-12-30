// SPDX-License-Identifier: GPL-3.0-only

use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use fusionstitch_core::{
    calib::Calibration,
    clips,
    geom::{Mat3, Projection},
    motion::{self, Motion, Stabilization, Track},
    spherical,
    stitch::View,
    video::{self, Encoding, Input, Job, Output},
};
use std::{
    error::Error,
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
    time::Instant,
};

/// Stitcher for GoPro Fusion footage.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the web interface
    ///
    /// Only this computer can use it, unless the environment variable
    /// FUSIONSTITCH_PASSWORD is set. Then others can log in, over HTTPS.
    Serve {
        /// Address to listen on
        #[arg(long, default_value = "127.0.0.1:8080")]
        listen: std::net::SocketAddr,
    },
    /// List the clips in a folder and check that both lenses are there
    Scan { folder: PathBuf },
    /// Show the lens calibration stored in an original recording
    Calibration { file: PathBuf },
    /// Stitch a front and a back recording into one video
    Stitch(Box<StitchArgs>),
    /// Mark an equirectangular MP4 as 360 video, changing the file in place
    Tag360 { file: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum Codec {
    H264,
    H265,
}

#[derive(Clone, Copy, ValueEnum)]
enum Heading {
    Follow,
    Fixed,
}

#[derive(Clone, Copy, ValueEnum)]
enum Style {
    /// Light smoothing, keeps some of the camera's movement and tilt
    Natural,
    /// Smooth, with a level horizon
    Steady,
    /// Very smooth, with a level horizon
    Glide,
}

#[derive(ClapArgs)]
struct StitchArgs {
    front: PathBuf,
    back: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    /// Original recording from the same camera to take the lens calibration
    /// from, for clips that lost theirs when they were cut
    #[arg(long)]
    calibration: Option<PathBuf>,
    /// Make flat video with this horizontal field of view in degrees, not 360
    #[arg(long, value_parser = clap::value_parser!(u16).range(20..=150))]
    flat: Option<u16>,
    /// Output width; 3840 for 360 and 1920 for flat video by default
    #[arg(long)]
    width: Option<usize>,
    /// Look right (+) or left (-), in degrees; 180 faces backwards
    #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
    yaw: f64,
    /// Look up (+) or down (-)
    #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
    pitch: f64,
    #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
    roll: f64,
    /// Steady the view with the camera's motion data
    #[arg(short, long)]
    stabilize: bool,
    /// Direction of the steadied view: follow the camera, or stay as at the start
    #[arg(long, value_enum, default_value = "follow", requires = "stabilize")]
    heading: Heading,
    /// Ready-made stabilisation settings
    #[arg(long, value_enum, default_value = "natural", requires = "stabilize")]
    style: Style,
    /// Seconds of smoothing, from 0 (follow every movement) to about 5 (glide);
    /// replaces the style's value
    #[arg(long, requires = "stabilize")]
    smoothness: Option<f64>,
    /// How level to keep the horizon, from 0 (tilts with the camera) to 100;
    /// replaces the style's value
    #[arg(long, requires = "stabilize",
          value_parser = clap::value_parser!(u8).range(0..=100))]
    horizon_lock: Option<u8>,
    /// Shift the motion data if it is out of step with the picture, in ms
    #[arg(long, default_value_t = 0., allow_negative_numbers = true, requires = "stabilize")]
    sync_ms: f64,
    /// Time the sensor takes to read a frame, in ms; 0 turns the correction off
    #[arg(long, default_value_t = 30., requires = "stabilize")]
    readout_ms: f64,
    /// Width of the blend between the lenses, in degrees
    #[arg(long, default_value_t = 5.)]
    feather: f64,
    /// Direction correction for the back lens, as yaw,pitch,roll in degrees.
    /// Measured automatically if left out; 0,0,0 turns it off
    #[arg(long, allow_hyphen_values = true, value_parser = three_angles)]
    back_adjust: Option<[f64; 3]>,
    /// Keep the brightness of each lens as recorded
    #[arg(long)]
    no_exposure_match: bool,
    /// Don't align close objects at the seam
    #[arg(long)]
    no_close_align: bool,
    #[arg(long, value_enum, default_value = "h264")]
    codec: Codec,
    /// Quality; lower is better and larger
    #[arg(long, default_value_t = 18, value_parser = clap::value_parser!(u8).range(0..=51))]
    crf: u8,
    /// Encoder preset, from ultrafast to veryslow
    #[arg(long, default_value = "medium")]
    preset: String,
    /// Stop after this many frames
    #[arg(long)]
    frames: Option<u64>,
    /// Replace the output file if it exists
    #[arg(long)]
    overwrite: bool,
}

fn three_angles(text: &str) -> Result<[f64; 3], String> {
    text.split(',')
        .map(|v| v.trim().parse().ok().filter(|v: &f64| v.is_finite()))
        .collect::<Option<Vec<_>>>()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| "expected three numbers, like 0.5,0,-0.2".into())
}

fn main() {
    if let Err(e) = run(Args::parse().command) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Serve { listen } => {
            let password = std::env::var("FUSIONSTITCH_PASSWORD").ok().filter(|p| !p.is_empty());
            fusionstitch_web::serve(fusionstitch_web::Options { listen, password })?
        }
        Command::Scan { folder } => {
            for clip in clips::scan(&folder)? {
                let state = if clip.is_complete() {
                    "ok"
                } else if clip.conflicts.is_empty() {
                    "INCOMPLETE"
                } else {
                    "DUPLICATE NAMES"
                };
                println!("{:04}  chapters: {}  {state}", clip.number, clip.chapters.len());
            }
        }
        Command::Calibration { file } => {
            println!("{:#?}", Calibration::read(&mut File::open(file)?)?);
        }
        Command::Stitch(args) => stitch(*args)?,
        Command::Tag360 { file } => {
            spherical::tag_file(&mut OpenOptions::new().read(true).write(true).open(file)?)?;
            println!("360 metadata added");
        }
    }
    Ok(())
}

fn stitch(a: StitchArgs) -> Result<(), Box<dyn Error>> {
    if a.output.exists() && !a.overwrite {
        return Err("the output file exists; add --overwrite to replace it".into());
    }
    let output = std::path::absolute(&a.output)?;
    for input in [&a.front, &a.back] {
        if output.canonicalize().is_ok_and(|o| input.canonicalize().is_ok_and(|i| i == o)) {
            return Err("the output would replace a recording".into());
        }
    }
    let source = a.calibration.as_ref().unwrap_or(&a.front);
    let mut cal = Calibration::read(&mut File::open(source)?).map_err(|e| {
        format!("{e}\nUse --calibration with an original recording from the same camera.")
    })?;
    let (front, back) = (vec![Input::file(&a.front)], vec![Input::file(&a.back)]);
    if let Some(angles) = a.back_adjust {
        cal.back_adjust_deg = angles;
    } else if let Some(fit) = video::measure_seam(&front, &back, &cal)? {
        cal.back_adjust_deg = fit.adjust_deg;
        let [yaw, pitch, roll] = fit.adjust_deg;
        eprintln!("seam: measured --back-adjust={yaw:.2},{pitch:.2},{roll:.2}");
    } else {
        eprintln!("seam: too little detail to measure, using the factory calibration");
    }
    let width = a.width.unwrap_or(if a.flat.is_some() { 1920 } else { 3840 });
    let (projection, height) = match a.flat {
        Some(fov) => (Projection::Flat { hfov_deg: fov.into() }, width * 9 / 16),
        None => (Projection::Equirectangular, width / 2),
    };
    let track = if a.stabilize {
        let (smoothness, horizon) = match a.style {
            Style::Natural => (0.3, 50),
            Style::Steady => (1., 100),
            Style::Glide => (4., 100),
        };
        let smoothness = a.smoothness.unwrap_or(smoothness);
        if !(0.0..=60.0).contains(&smoothness)
            || !(-1000.0..=1000.0).contains(&a.sync_ms)
            || !(0.0..=100.0).contains(&a.readout_ms)
        {
            return Err(
                "--smoothness must be 0 to 60, --sync-ms -1000 to 1000, --readout-ms 0 to 100"
                    .into(),
            );
        }
        let motion = Motion::read(&mut File::open(&a.front)?)?;
        let options = Stabilization {
            heading: match a.heading {
                Heading::Follow => motion::Heading::Follow,
                Heading::Fixed => motion::Heading::Fixed,
            },
            smoothness,
            horizon_lock: a.horizon_lock.unwrap_or(horizon) as f64 / 100.,
            sync_offset: a.sync_ms / 1000.,
        };
        Some(Track::new(&motion, &options))
    } else {
        None
    };
    let job = Job {
        front,
        back,
        view: View {
            projection,
            rotation: Mat3::from_view(a.yaw, a.pitch, a.roll),
            feather_deg: a.feather,
            ..Default::default()
        },
        size: (width, height),
        match_exposure: !a.no_exposure_match,
        align_close: !a.no_close_align,
        track,
        readout: a.readout_ms / 1000.,
        keys: Vec::new(),
        first: 0,
        limit: a.frames,
    };
    let encoding = Encoding {
        codec: match a.codec {
            Codec::H264 => video::Codec::H264,
            Codec::H265 => video::Codec::H265,
        },
        crf: a.crf,
        preset: a.preset,
    };
    let start = Instant::now();
    let done = video::stitch(&job, &encoding, &cal, Output::File(output), |n, total| {
        let of = total.map_or(String::new(), |t| format!("/{t}"));
        eprint!("\rframe {n}{of}");
        let _ = std::io::stderr().flush();
        true
    })?;
    let secs = start.elapsed().as_secs_f64();
    eprintln!("\r{done} frames in {secs:.1} s ({:.1} per second)", done as f64 / secs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_adjust_option() {
        let parse = |v: &str| {
            Args::try_parse_from([
                "fusionstitch",
                "stitch",
                "f",
                "b",
                "-o",
                "o",
                "--back-adjust",
                v,
            ])
        };
        let Command::Stitch(a) = parse("-0.5,0,1").unwrap().command else { panic!() };
        assert_eq!(a.back_adjust, Some([-0.5, 0., 1.]));
        assert!(parse("1,2").is_err());
    }
}
