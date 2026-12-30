// SPDX-License-Identifier: GPL-3.0-only
//! Stitching engine for GoPro Fusion footage.

pub mod aim;
pub mod calib;
pub mod clips;
pub mod exposure;
pub mod geom;
pub mod gpmf;
pub mod lens;
pub mod motion;
pub mod mp4;
pub mod mux;
pub mod parallax;
pub mod seam;
pub mod spherical;
pub mod stitch;
pub mod video;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid MP4: {0}")]
    Mp4(String),
    #[error("invalid GPMF metadata: {0}")]
    Gpmf(String),
    #[error("lens calibration: {0}")]
    Calibration(String),
    #[error("FFmpeg: {0}")]
    Ffmpeg(String),
    #[error("{0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;
