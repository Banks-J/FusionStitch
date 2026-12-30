// SPDX-License-Identifier: GPL-3.0-only
//! Groups the files from the camera's two cards into clips.
//!
//! The first chapter of clip 0123 is `GPFR0123.MP4` / `GPBK0123.MP4`; later
//! chapters are `GF010123.MP4` / `GB010123.MP4`, then `GF02...` and so on.

use crate::Result;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Front,
    Back,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chapter {
    pub front: Option<PathBuf>,
    pub back: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Clip {
    pub number: u32,
    /// Keyed by chapter number, starting at 0.
    pub chapters: BTreeMap<u32, Chapter>,
    /// Two different files claimed the same place, e.g. from two trips.
    pub conflicts: Vec<PathBuf>,
}

impl Clip {
    /// Every chapter has both lenses and none is missing in between.
    pub fn is_complete(&self) -> bool {
        self.conflicts.is_empty()
            && !self.chapters.is_empty()
            && self.chapters.keys().copied().eq(0..self.chapters.len() as u32)
            && self.chapters.values().all(|c| c.front.is_some() && c.back.is_some())
    }
}

/// Splits a video file name into side, chapter and clip number. Text added by
/// cutting tools is allowed, as in `GPFR0123-00.01.05.MP4`.
pub fn parse_name(name: &str) -> Option<(Side, u32, u32)> {
    let name = name.to_ascii_uppercase();
    let stem = name.strip_suffix(".MP4")?;
    let (stem, extra) = stem.split_at_checked(8)?;
    if !stem.is_ascii() || extra.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok())?;
    let number = digits(&stem[4..])?;
    match (&stem[..2], &stem[2..4]) {
        ("GP", "FR") => Some((Side::Front, 0, number)),
        ("GP", "BK") => Some((Side::Back, 0, number)),
        ("GF", c) => Some((Side::Front, digits(c)?, number)),
        ("GB", c) => Some((Side::Back, digits(c)?, number)),
        _ => None,
    }
}

/// Groups files by clip number. Pass one recording session at a time: clip
/// numbers repeat once the camera's counter is reset.
pub fn group(files: impl IntoIterator<Item = PathBuf>) -> Vec<Clip> {
    let mut clips: BTreeMap<u32, Clip> = BTreeMap::new();
    let mut files: Vec<_> = files.into_iter().collect();
    files.sort();
    for path in files {
        let Some((side, chapter, number)) =
            path.file_name().and_then(|n| n.to_str()).and_then(parse_name)
        else {
            continue;
        };
        let clip = clips.entry(number).or_insert_with(|| Clip { number, ..Default::default() });
        let ch = clip.chapters.entry(chapter).or_default();
        let slot = match side {
            Side::Front => &mut ch.front,
            Side::Back => &mut ch.back,
        };
        if slot.is_none() {
            *slot = Some(path);
        } else {
            clip.conflicts.push(path);
        }
    }
    clips.into_values().collect()
}

/// Finds clips in `dir` and its subfolders. Symbolic links are not followed.
pub fn scan(dir: &Path) -> Result<Vec<Clip>> {
    let (mut todo, mut files) = (vec![dir.to_path_buf()], Vec::new());
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(d)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                todo.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    Ok(group(files))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(parse_name("GPFR0123.MP4"), Some((Side::Front, 0, 123)));
        assert_eq!(parse_name("gb020123.mp4"), Some((Side::Back, 2, 123)));
        assert_eq!(parse_name("GPFR0123-00.01.05.MP4"), Some((Side::Front, 0, 123)));
        for bad in [
            "GPFR01234.MP4",
            "GPFR0123.LRV",
            "GOPR0123.MP4",
            "GPFR12.MP4",
            "GF+10123.MP4",
            "GPFR0é3.MP4",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn grouping() {
        let clips = |names: &[&str]| group(names.iter().map(PathBuf::from));
        let full = clips(&["b/GPBK0001.MP4", "f/GPFR0001.MP4", "f/GF010001.MP4", "b/GB010001.MP4"]);
        assert_eq!(full.len(), 1);
        assert!(full[0].is_complete());
        assert!(!clips(&["GPFR0001.MP4"])[0].is_complete());
        // Missing first chapter.
        assert!(!clips(&["GF010001.MP4", "GB010001.MP4"])[0].is_complete());
        // The same name from two folders must not be mixed silently.
        let twice = clips(&["a/GPFR0001.MP4", "b/GPFR0001.MP4", "a/GPBK0001.MP4"]);
        assert_eq!(twice[0].conflicts, [PathBuf::from("b/GPFR0001.MP4")]);
    }
}
