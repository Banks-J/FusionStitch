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

/// Builds a box from its contents.
pub(crate) fn make_box(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = (len as u32).to_be_bytes().to_vec();
    out.extend(kind);
    parts.iter().for_each(|p| out.extend(*p));
    out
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

/// Largest metadata sample we are willing to read.
const MAX_SAMPLE: u32 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// Presentation time in seconds.
    pub time: f64,
}

/// Lists the samples of the first track whose format is `format` (e.g. `gpmd`).
pub fn samples(moov: &[u8], format: &[u8; 4]) -> Result<Option<Vec<Sample>>> {
    let root = find(moov, &[b"moov"])?.ok_or_else(|| Error::Mp4("no moov box".into()))?;
    for trak in boxes(moov, root.body, root.end)?.into_iter().filter(|b| &b.kind == b"trak") {
        let t = &moov[trak.start..trak.end];
        let table = |kind: &[u8; 4]| {
            find(t, &[b"trak", b"mdia", b"minf", b"stbl", kind])
                .map(|b| b.map(|b| &t[b.body..b.end]))
        };
        if table(b"stsd")?.and_then(|d| d.get(12..16)) == Some(format) {
            let get = |kind: &[u8; 4]| -> Result<&[u8]> {
                table(kind)?.ok_or_else(|| {
                    Error::Mp4(format!("no {} table", String::from_utf8_lossy(kind)))
                })
            };
            let wide = table(b"co64")?;
            let chunks = Fields(match wide {
                Some(d) => d,
                None => get(b"stco")?,
            });
            let (sizes, runs, times) =
                (Fields(get(b"stsz")?), Fields(get(b"stsc")?), Fields(get(b"stts")?));
            let start = track_start(moov, t)?;
            let mdhd = find(t, &[b"trak", b"mdia", b"mdhd"])?
                .ok_or_else(|| Error::Mp4("no mdhd box".into()))?;
            let scale = timescale(&t[mdhd.body..mdhd.end])?;
            return list(&sizes, &runs, &times, &chunks, wide.is_some(), scale, start).map(Some);
        }
    }
    Ok(None)
}

/// One frame or audio packet, in file order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Packet {
    pub offset: u64,
    pub size: u32,
    /// Decode time, duration and shift to the presentation time, in track units.
    pub ticks: u64,
    pub duration: u32,
    pub shift: i32,
    /// Can be decoded without earlier packets.
    pub key: bool,
}

/// A track with everything needed to decode or copy it.
#[derive(Debug, Clone)]
pub struct Media {
    /// The sample entry box, which describes the codec.
    pub entry: Vec<u8>,
    pub scale: u32,
    pub packets: Vec<Packet>,
}

/// Reads the index of the first track of a kind: `vide` or `soun`.
pub fn media(moov: &[u8], handler: &[u8; 4]) -> Result<Option<Media>> {
    const LIMIT: usize = 5_000_000;
    let root = find(moov, &[b"moov"])?.ok_or_else(|| Error::Mp4("no moov box".into()))?;
    for trak in boxes(moov, root.body, root.end)?.into_iter().filter(|b| &b.kind == b"trak") {
        let t = &moov[trak.start..trak.end];
        let hdlr = find(t, &[b"trak", b"mdia", b"hdlr"])?;
        if hdlr.and_then(|h| t[h.body..h.end].get(8..12)) != Some(handler) {
            continue;
        }
        let mdhd = find(t, &[b"trak", b"mdia", b"mdhd"])?
            .ok_or_else(|| Error::Mp4("no mdhd box".into()))?;
        let table = |kind: &[u8; 4]| -> Result<Option<Fields>> {
            let b = find(t, &[b"trak", b"mdia", b"minf", b"stbl", kind])?;
            Ok(b.map(|b| Fields(&t[b.body..b.end])))
        };
        let get = |kind: &[u8; 4]| {
            let name = String::from_utf8_lossy(kind).into_owned();
            table(kind)?.ok_or_else(|| Error::Mp4(format!("no {name} table")))
        };
        let stsd = get(b"stsd")?.0;
        let entry = *boxes(stsd, 8, stsd.len())?
            .first()
            .ok_or_else(|| Error::Mp4("no sample entry".into()))?;
        let (sizes, runs) = (get(b"stsz")?, get(b"stsc")?);
        let wide = table(b"co64")?;
        let is_wide = wide.is_some();
        let chunks = wide.map_or_else(|| get(b"stco"), Ok)?;
        let (fixed, count) = (sizes.u32(4)?, sizes.u32(8)? as usize);
        if count > LIMIT {
            return Err(Error::Mp4("implausibly many frames".into()));
        }
        // Tables of (count, value) pairs, spread out to one value per packet.
        let spread = |table: Fields| -> Result<Vec<u32>> {
            let mut out = Vec::new();
            for i in 0..table.u32(4)? as usize {
                let n = table.u32(8 + 8 * i)? as usize;
                out.resize((out.len() + n).min(count), table.u32(12 + 8 * i)?);
            }
            out.resize(count, out.last().copied().unwrap_or(0));
            Ok(out)
        };
        let durations = spread(get(b"stts")?)?;
        let shifts = table(b"ctts")?.map(spread).transpose()?;
        let keys = table(b"stss")?;
        let mut is_key = vec![keys.is_none(); count];
        if let Some(keys) = keys {
            for i in 0..keys.u32(4)? as usize {
                let n = keys.u32(8 + 4 * i)? as usize;
                if let Some(k) = n.checked_sub(1).and_then(|n| is_key.get_mut(n)) {
                    *k = true;
                }
            }
        }
        let (mut packets, mut run, mut ticks) = (Vec::with_capacity(count), 0, 0);
        let run_count = runs.u32(4)? as usize;
        for chunk in 0..chunks.u32(4)? as usize {
            while run + 1 < run_count && runs.u32(8 + 12 * (run + 1))? as usize <= chunk + 1 {
                run += 1;
            }
            let mut offset = if is_wide {
                chunks.u64(8 + 8 * chunk)?
            } else {
                chunks.u32(8 + 4 * chunk)? as u64
            };
            for _ in 0..runs.u32(12 + 12 * run)? {
                let i = packets.len();
                if i == count {
                    break;
                }
                let size = if fixed != 0 { fixed } else { sizes.u32(12 + 4 * i)? };
                if size > MAX_SAMPLE {
                    return Err(Error::Mp4("a frame is implausibly large".into()));
                }
                packets.push(Packet {
                    offset,
                    size,
                    ticks,
                    duration: durations[i],
                    shift: shifts.as_ref().map_or(0, |s| s[i] as i32),
                    key: is_key[i],
                });
                offset += size as u64;
                ticks += durations[i] as u64;
            }
        }
        return Ok(Some(Media {
            entry: stsd[entry.start..entry.end].to_vec(),
            scale: timescale(&t[mdhd.body..mdhd.end])? as u32,
            packets,
        }));
    }
    Ok(None)
}

/// The codec setup inside a video sample entry, such as `avcC`.
pub fn codec_setup<'a>(entry: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    let kids = boxes(entry, 8 + 78, entry.len())?;
    Ok(kids.iter().find(|b| &b.kind == kind).map(|b| &entry[b.body..b.end]))
}

/// Start and length in seconds of the first video track. The start is on the
/// same clock as [`Sample::time`].
pub fn video_timing(moov: &[u8]) -> Result<(f64, f64)> {
    let root = find(moov, &[b"moov"])?.ok_or_else(|| Error::Mp4("no moov box".into()))?;
    for trak in boxes(moov, root.body, root.end)?.into_iter().filter(|b| &b.kind == b"trak") {
        let t = &moov[trak.start..trak.end];
        let hdlr = find(t, &[b"trak", b"mdia", b"hdlr"])?;
        if hdlr.and_then(|h| t[h.body..h.end].get(8..12)) == Some(b"vide") {
            let mdhd = find(t, &[b"trak", b"mdia", b"mdhd"])?
                .ok_or_else(|| Error::Mp4("no mdhd box".into()))?;
            let body = &t[mdhd.body..mdhd.end];
            let ticks = if body.first() == Some(&1) {
                Fields(body).u64(24)? as f64
            } else {
                Fields(body).u32(16)? as f64
            };
            return Ok((track_start(moov, t)?, ticks / timescale(body)?));
        }
    }
    Err(Error::Mp4("no video track".into()))
}

/// Big-endian numbers in a table, with bounds checks.
pub(crate) struct Fields<'a>(pub &'a [u8]);

impl Fields<'_> {
    pub fn u32(&self, at: usize) -> Result<u32> {
        let b = self.0.get(at..at + 4).ok_or_else(|| Error::Mp4("table is cut short".into()))?;
        Ok(u32::from_be_bytes(b.try_into().unwrap()))
    }

    pub fn u64(&self, at: usize) -> Result<u64> {
        Ok((self.u32(at)? as u64) << 32 | self.u32(at + 4)? as u64)
    }
}

/// Reads the time scale from an `mdhd` or `mvhd` body.
fn timescale(body: &[u8]) -> Result<f64> {
    let at = if body.first() == Some(&1) { 20 } else { 12 };
    match Fields(body).u32(at)? {
        0 => Err(Error::Mp4("time scale is zero".into())),
        n => Ok(n as f64),
    }
}

/// Offset that the edit list applies to a track, in seconds.
fn track_start(moov: &[u8], trak: &[u8]) -> Result<f64> {
    let Some(elst) = find(trak, &[b"trak", b"edts", b"elst"])? else { return Ok(0.) };
    let need = |b: Option<BoxRef>| b.ok_or_else(|| Error::Mp4("no time scale".into()));
    let mvhd = need(find(moov, &[b"moov", b"mvhd"])?)?;
    let mdhd = need(find(trak, &[b"trak", b"mdia", b"mdhd"])?)?;
    let movie = timescale(&moov[mvhd.body..mvhd.end])?;
    let media = timescale(&trak[mdhd.body..mdhd.end])?;
    let body = &trak[elst.body..elst.end];
    let (f, wide) = (Fields(body), body.first() == Some(&1));
    let mut start = 0.;
    for i in 0..f.u32(4)? as usize {
        let (duration, media_time) = if wide {
            (f.u64(8 + 20 * i)? as f64, f.u64(16 + 20 * i)? as i64)
        } else {
            (f.u32(8 + 12 * i)? as f64, f.u32(12 + 12 * i)? as i32 as i64)
        };
        if media_time >= 0 {
            return Ok(start - media_time as f64 / media);
        }
        start += duration / movie;
    }
    Ok(start)
}

fn list(
    sizes: &Fields,
    runs: &Fields,
    times: &Fields,
    chunks: &Fields,
    wide: bool,
    scale: f64,
    start: f64,
) -> Result<Vec<Sample>> {
    let (fixed, count) = (sizes.u32(4)?, sizes.u32(8)? as usize);
    if count > 1_000_000 {
        return Err(Error::Mp4("implausibly many metadata samples".into()));
    }
    let (run_count, chunk_count) = (runs.u32(4)? as usize, chunks.u32(4)? as usize);
    let (mut out, mut run) = (Vec::new(), 0);
    let (mut entry, mut left, mut ticks) = (0, times.u32(8)?, 0u64);
    for chunk in 0..chunk_count {
        while run + 1 < run_count && runs.u32(8 + 12 * (run + 1))? as usize <= chunk + 1 {
            run += 1;
        }
        let mut offset =
            if wide { chunks.u64(8 + 8 * chunk)? } else { chunks.u32(8 + 4 * chunk)? as u64 };
        for _ in 0..runs.u32(12 + 12 * run)? {
            if out.len() == count {
                return Ok(out);
            }
            let size = if fixed != 0 { fixed } else { sizes.u32(12 + 4 * out.len())? };
            if size > MAX_SAMPLE {
                return Err(Error::Mp4("metadata sample is implausibly large".into()));
            }
            out.push(Sample { offset, size, time: start + ticks as f64 / scale });
            offset += size as u64;
            while left == 0 {
                entry += 1;
                left = times.u32(8 + 8 * entry)?;
            }
            left -= 1;
            ticks += times.u32(12 + 8 * entry)? as u64;
            if left == 0 && entry + 1 < times.u32(4)? as usize {
                entry += 1;
                left = times.u32(8 + 8 * entry)?;
            } else if left == 0 {
                left = u32::MAX; // tolerate a table that is one entry short
            }
        }
    }
    Ok(out)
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
