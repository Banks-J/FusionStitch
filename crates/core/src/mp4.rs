// SPDX-License-Identifier: GPL-3.0-only
//! Minimal MP4 box walking. Sizes come from untrusted files, so all are checked.

use crate::{Error, Result};
use std::io::{Read, Seek, SeekFrom};

/// Largest `moov` box we are willing to hold in memory.
const MAX_MOOV: u64 = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxRef {
    pub kind: [u8; 4],
    /// Offset of the box header.
    pub start: usize,
    /// Offset of the payload.
    pub body: usize,
    /// Offset just past the box.
    pub end: usize,
}

/// Lists the boxes in `data[start..end]`.
pub fn boxes(data: &[u8], start: usize, end: usize) -> Result<Vec<BoxRef>> {
    let mut out = Vec::new();
    let mut at = start;
    let end = end.min(data.len());
    while at + 8 <= end {
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap();
        let short = u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        let (header, size) = match short {
            0 => (8, end - at),
            1 if at + 16 <= end => {
                let long = u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap());
                (16, usize::try_from(long).unwrap_or(usize::MAX))
            }
            n => (8, n as usize),
        };
        if size < header || size > end - at {
            return Err(Error::Mp4(format!("bad box size at offset {at}")));
        }
        out.push(BoxRef { kind, start: at, body: at + header, end: at + size });
        at += size;
    }
    Ok(out)
}

/// Finds the first box at `path`, e.g. `[b"moov", b"udta"]`.
pub fn find(data: &[u8], path: &[&[u8; 4]]) -> Result<Option<BoxRef>> {
    let (mut start, mut end, mut found) = (0, data.len(), None);
    for kind in path {
        match boxes(data, start, end)?.into_iter().find(|b| &b.kind == *kind) {
            Some(b) => {
                (start, end) = (b.body, b.end);
                found = Some(b);
            }
            None => return Ok(None),
        }
    }
    Ok(found)
}

/// Where the `moov` box sits in a file.
#[derive(Debug, Clone, Copy)]
pub struct MoovPos {
    pub start: u64,
    pub is_last: bool,
}

/// Reads the whole `moov` box (header included) without touching the video data.
pub fn read_moov<R: Read + Seek>(file: &mut R) -> Result<(Vec<u8>, MoovPos)> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut at = 0u64;
    while at + 8 <= len {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head)?;
        let mut size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let mut min = 8;
        if size == 1 {
            let mut long = [0u8; 8];
            file.read_exact(&mut long)?;
            size = u64::from_be_bytes(long);
            min = 16;
        } else if size == 0 {
            size = len - at;
        }
        if size < min || size > len - at {
            return Err(Error::Mp4(format!("bad box size at offset {at}")));
        }
        if &head[4..] == b"moov" {
            if size > MAX_MOOV {
                return Err(Error::Mp4("moov box is implausibly large".into()));
            }
            file.seek(SeekFrom::Start(at))?;
            let mut data = vec![0; size as usize];
            file.read_exact(&mut data)?;
            return Ok((data, MoovPos { start: at, is_last: at + size == len }));
        }
        at += size;
    }
    Err(Error::Mp4("no moov box (recording cut short?)".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_box_larger_than_parent() {
        let mut d = 100u32.to_be_bytes().to_vec();
        d.extend(b"free");
        assert!(boxes(&d, 0, d.len()).is_err());
    }

    #[test]
    fn rejects_zero_progress_sizes() {
        let mut d = 4u32.to_be_bytes().to_vec();
        d.extend(b"free");
        assert!(boxes(&d, 0, d.len()).is_err());
    }
}
