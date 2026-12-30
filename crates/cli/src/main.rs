// SPDX-License-Identifier: GPL-3.0-only

use clap::{Parser, Subcommand};
use fusionstitch_core::{calib::Calibration, clips, spherical};
use std::{
    error::Error,
    fs::{File, OpenOptions},
    path::PathBuf,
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
    /// List the clips in a folder and check that both lenses are there
    Scan { folder: PathBuf },
    /// Show the lens calibration stored in an original recording
    Calibration { file: PathBuf },
    /// Mark an equirectangular MP4 as 360 video, changing the file in place
    Tag360 { file: PathBuf },
}

fn main() {
    if let Err(e) = run(Args::parse().command) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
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
        Command::Tag360 { file } => {
            spherical::tag_file(&mut OpenOptions::new().read(true).write(true).open(file)?)?;
            println!("360 metadata added");
        }
    }
    Ok(())
}
