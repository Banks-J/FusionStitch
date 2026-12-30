// SPDX-License-Identifier: GPL-3.0-only
//! Turns FFmpeg's fragmented MP4 into an ordinary one while it streams.
//!
//! An ordinary MP4 needs an index of every frame, which is only known at the
//! end. Fragments are therefore passed on as plain media boxes, their positions
//! are remembered, and the index follows last. Nothing already sent changes, so
//! the result can go straight to a download.

use crate::{
    mp4::{boxes, find, make_box, BoxRef, Fields},
    spherical, Error, Result,
};

/// Fragments are about a second long; anything near this is a broken stream.
const MAX_BOX: usize = 1 << 30;

#[derive(Default)]
struct Track {
    id: u32,
    /// Decode time of the first frame, in the track's units.
    start: Option<u64>,
    sizes: Vec<u32>,
    durations: Vec<u32>,
    shifts: Vec<i32>,
    /// One-based numbers of the frames that can be decoded on their own.
    keys: Vec<u32>,
    /// File position and number of frames of each run.
    chunks: Vec<(u64, u32)>,
    /// Default duration, size and flags.
    defaults: [u32; 3],
}

#[derive(Default)]
pub struct StreamMuxer {
    pending: Vec<u8>,
    header: Vec<u8>,
    tracks: Vec<Track>,
    /// Runs from the last fragment header: track, offset in the fragment, frames.
    runs: Vec<(usize, u64, u32)>,
    fragment_header: u64,
    written: u64,
    is_360: bool,
}

impl StreamMuxer {
    pub fn new(is_360: bool) -> Self {
        Self { is_360, ..Self::default() }
    }

    /// Takes the next piece of the fragmented file and returns what to send on.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.pending.extend(data);
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(head) = self.pending.get(at..at + 8) {
            let size = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
            if !(8..=MAX_BOX).contains(&size) {
                return Err(Error::Mp4("unexpected box from the encoder".into()));
            }
            if self.pending.len() < at + size {
                break;
            }
            let data = self.pending[at..at + size].to_vec();
            self.take(&data, &mut out)?;
            at += size;
        }
        self.pending.drain(..at);
        Ok(out)
    }

    fn take(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<()> {
        match &data[4..8] {
            b"ftyp" => {
                // The plain variant of the file, without the fragment brands.
                let ftyp = make_box(b"ftyp", &[b"isom\0\0\x02\0isomiso2mp41"]);
                self.written += ftyp.len() as u64;
                out.extend(ftyp);
            }
            b"moov" => self.read_header(data)?,
            b"moof" => self.read_fragment(data)?,
            b"mdat" => {
                for (track, offset, frames) in self.runs.drain(..) {
                    let inside = offset
                        .checked_sub(self.fragment_header)
                        .filter(|o| *o < data.len() as u64)
                        .ok_or_else(|| Error::Mp4("fragment points outside itself".into()))?;
                    self.tracks[track].chunks.push((self.written + inside, frames));
                }
                self.written += data.len() as u64;
                out.extend(data);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_header(&mut self, data: &[u8]) -> Result<()> {
        self.header = data.to_vec();
        for trak in children(data, &[b"moov"], b"trak")? {
            let tkhd = need(data, trak, b"tkhd")?;
            let body = &data[tkhd.body..tkhd.end];
            let id = Fields(body).u32(if body.first() == Some(&1) { 20 } else { 12 })?;
            self.tracks.push(Track { id, ..Default::default() });
        }
        for trex in children(data, &[b"moov", b"mvex"], b"trex")? {
            let f = Fields(&data[trex.body..trex.end]);
            let id = f.u32(4)?;
            if let Some(t) = self.tracks.iter_mut().find(|t| t.id == id) {
                t.defaults = [f.u32(12)?, f.u32(16)?, f.u32(20)?];
            }
        }
        Ok(())
    }

    fn read_fragment(&mut self, data: &[u8]) -> Result<()> {
        self.fragment_header = data.len() as u64;
        self.runs.clear();
        for traf in children(data, &[b"moof"], b"traf")? {
            let tfhd = need(data, traf, b"tfhd")?;
            let f = Fields(&data[tfhd.body..tfhd.end]);
            let (flags, id) = (f.u32(0)?, f.u32(4)?);
            let index = self
                .tracks
                .iter()
                .position(|t| t.id == id)
                .ok_or_else(|| Error::Mp4("fragment for an unknown track".into()))?;
            let track = &mut self.tracks[index];
            let mut defaults = track.defaults;
            let mut at =
                8 + if flags & 1 != 0 { 8 } else { 0 } + if flags & 2 != 0 { 4 } else { 0 };
            for (value, bit) in defaults.iter_mut().zip([0x8, 0x10, 0x20]) {
                if flags & bit != 0 {
                    *value = f.u32(at)?;
                    at += 4;
                }
            }
            let kids = boxes(data, traf.body, traf.end)?;
            if let (None, Some(b)) = (track.start, kids.iter().find(|b| &b.kind == b"tfdt")) {
                let f = Fields(&data[b.body..b.end]);
                let wide = data[b.body] == 1;
                track.start = Some(if wide { f.u64(4)? } else { f.u32(4)? as u64 });
            }
            for trun in kids.iter().filter(|b| &b.kind == b"trun") {
                let f = Fields(&data[trun.body..trun.end]);
                let (flags, count) = (f.u32(0)?, f.u32(4)?);
                if flags & 1 == 0 {
                    return Err(Error::Mp4("fragment without an offset".into()));
                }
                self.runs.push((index, f.u32(8)? as u64, count));
                let mut at = 12;
                let mut first = None;
                if flags & 4 != 0 {
                    first = Some(f.u32(at)?);
                    at += 4;
                }
                for n in 0..count {
                    let mut values = [defaults[0], defaults[1], defaults[2], 0];
                    for (value, bit) in values.iter_mut().zip([0x100, 0x200, 0x400, 0x800]) {
                        if flags & bit != 0 {
                            *value = f.u32(at)?;
                            at += 4;
                        }
                    }
                    if let (0, Some(v)) = (n, first) {
                        values[2] = v;
                    }
                    track.durations.push(values[0]);
                    track.sizes.push(values[1]);
                    track.shifts.push(values[3] as i32);
                    if values[2] & 0x1_0000 == 0 {
                        track.keys.push(track.sizes.len() as u32);
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns the index that completes the file.
    pub fn finish(self) -> Result<Vec<u8>> {
        if self.header.is_empty() || !self.pending.is_empty() {
            return Err(Error::Mp4("the encoder's output was cut short".into()));
        }
        let data = &self.header;
        let root = find(data, &[b"moov"])?.ok_or_else(|| Error::Mp4("no moov box".into()))?;
        let mvhd = need(data, root, b"mvhd")?;
        let movie_scale = scale(&data[mvhd.body..mvhd.end])?;
        let (mut body, mut longest) = (Vec::new(), 0);
        let mut tracks = self.tracks.iter();
        for b in boxes(data, root.body, root.end)? {
            match &b.kind {
                b"mvhd" | b"mvex" => {}
                b"trak" => {
                    let track = tracks.next().expect("one entry per trak");
                    let (trak, duration) = build_trak(data, b, track, movie_scale)?;
                    longest = longest.max(duration);
                    body.extend(trak);
                }
                _ => body.extend(&data[b.start..b.end]),
            }
        }
        let mvhd = with_duration(&data[mvhd.start..mvhd.end], 16, longest)?;
        let moov = make_box(b"moov", &[&mvhd, &body]);
        if self.is_360 {
            spherical::tag_moov(&moov)
        } else {
            Ok(moov)
        }
    }
}

fn children(data: &[u8], path: &[&[u8; 4]], kind: &[u8; 4]) -> Result<Vec<BoxRef>> {
    let Some(parent) = find(data, path)? else { return Ok(Vec::new()) };
    Ok(boxes(data, parent.body, parent.end)?.into_iter().filter(|b| &b.kind == kind).collect())
}

fn need(data: &[u8], parent: BoxRef, kind: &[u8; 4]) -> Result<BoxRef> {
    boxes(data, parent.body, parent.end)?
        .into_iter()
        .find(|b| &b.kind == kind)
        .ok_or_else(|| Error::Mp4(format!("no {} box", String::from_utf8_lossy(kind))))
}

fn scale(body: &[u8]) -> Result<u64> {
    if body.first() != Some(&0) {
        return Err(Error::Mp4("unexpected header version".into()));
    }
    Ok(Fields(body).u32(12)?.max(1) as u64)
}

/// Copies a version 0 header box with a new duration at an offset in its body.
fn with_duration(data: &[u8], at: usize, duration: u64) -> Result<Vec<u8>> {
    let value = u32::try_from(duration).map_err(|_| Error::Mp4("the video is too long".into()))?;
    let mut out = data.to_vec();
    match out.get_mut(8 + at..12 + at) {
        Some(slot) if data[8] == 0 => slot.copy_from_slice(&value.to_be_bytes()),
        _ => return Err(Error::Mp4("unexpected header version".into())),
    }
    Ok(out)
}

/// Collapses equal neighbours into (count, value) pairs.
fn runs<T: PartialEq + Copy>(values: &[T]) -> Vec<(u32, T)> {
    let mut out: Vec<(u32, T)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if last == v => *n += 1,
            _ => out.push((1, *v)),
        }
    }
    out
}

/// A box holding a version, a count and that many entries.
fn table(kind: &[u8; 4], version: u8, count: usize, entries: Vec<u8>) -> Vec<u8> {
    make_box(kind, &[&[version, 0, 0, 0], &(count as u32).to_be_bytes(), &entries])
}

fn build_trak(data: &[u8], trak: BoxRef, t: &Track, movie_scale: u64) -> Result<(Vec<u8>, u64)> {
    let mdia = need(data, trak, b"mdia")?;
    let minf = need(data, mdia, b"minf")?;
    let stbl = need(data, minf, b"stbl")?;
    let stsd = need(data, stbl, b"stsd")?;
    let mdhd = need(data, mdia, b"mdhd")?;
    let media_scale = scale(&data[mdhd.body..mdhd.end])?;
    let length: u64 = t.durations.iter().map(|d| *d as u64).sum();
    let to_movie = |v: u64| (v * movie_scale).div_ceil(media_scale);
    let start = to_movie(t.start.unwrap_or(0));
    let total = start + to_movie(length);

    let tables = index_tables(t, &data[stsd.start..stsd.end]);

    // Rebuild the nested boxes from the inside out.
    let rest = |parent: BoxRef, skip: &[&[u8; 4]]| -> Result<Vec<u8>> {
        let kept = boxes(data, parent.body, parent.end)?;
        let kept = kept.iter().filter(|b| !skip.contains(&&b.kind));
        Ok(kept.flat_map(|b| data[b.start..b.end].to_vec()).collect())
    };
    let new_minf = make_box(b"minf", &[&rest(minf, &[b"stbl"])?, &make_box(b"stbl", &[&tables])]);
    let new_mdhd = with_duration(&data[mdhd.start..mdhd.end], 16, length)?;
    let new_mdia = make_box(b"mdia", &[&new_mdhd, &rest(mdia, &[b"mdhd", b"minf"])?, &new_minf]);
    let tkhd = need(data, trak, b"tkhd")?;
    let mut parts = with_duration(&data[tkhd.start..tkhd.end], 20, total)?;
    if start > 0 {
        // An empty stretch first, then the whole track.
        let mut entries = Vec::new();
        for (duration, from) in [(start, -1i32), (to_movie(length), 0)] {
            entries.extend((duration as u32).to_be_bytes());
            entries.extend(from.to_be_bytes());
            entries.extend([0, 1, 0, 0]);
        }
        parts.extend(make_box(b"edts", &[&table(b"elst", 0, 2, entries)]));
    }
    parts.extend(rest(trak, &[b"tkhd", b"edts", b"mdia"])?);
    parts.extend(new_mdia);
    Ok((make_box(b"trak", &[&parts]), total))
}

/// Contents of the `stbl` box.
fn index_tables(t: &Track, stsd: &[u8]) -> Vec<u8> {
    let pair = |(n, v): (u32, u32)| [n.to_be_bytes(), v.to_be_bytes()].concat();
    let mut tables = stsd.to_vec();
    let times = runs(&t.durations);
    tables.extend(table(b"stts", 0, times.len(), times.iter().flat_map(|r| pair(*r)).collect()));
    if t.shifts.iter().any(|s| *s != 0) {
        let shifts = runs(&t.shifts);
        let entries = shifts.iter().flat_map(|(n, v)| pair((*n, *v as u32))).collect();
        tables.extend(table(b"ctts", 1, shifts.len(), entries));
    }
    if t.keys.len() != t.sizes.len() {
        let entries = t.keys.iter().flat_map(|k| k.to_be_bytes()).collect();
        tables.extend(table(b"stss", 0, t.keys.len(), entries));
    }
    let (mut groups, mut last) = (Vec::new(), None);
    for (i, (_, frames)) in t.chunks.iter().enumerate() {
        if last != Some(*frames) {
            groups.push([i as u32 + 1, *frames, 1]);
            last = Some(*frames);
        }
    }
    let entries = groups.iter().flatten().flat_map(|v| v.to_be_bytes()).collect();
    tables.extend(table(b"stsc", 0, groups.len(), entries));
    let mut sizes = vec![0; 8]; // version, and "sizes differ"
    sizes.extend((t.sizes.len() as u32).to_be_bytes());
    sizes.extend(t.sizes.iter().flat_map(|s| s.to_be_bytes()));
    tables.extend(make_box(b"stsz", &[&sizes]));
    let entries = t.chunks.iter().flat_map(|(at, _)| at.to_be_bytes()).collect();
    tables.extend(table(b"co64", 0, t.chunks.len(), entries));
    tables
}

/// What the encoder says about the video it produces.
#[derive(Debug, Clone)]
pub struct VideoSetup {
    pub width: u16,
    pub height: u16,
    pub is_h265: bool,
    /// Contents of the `avcC` or `hvcC` box.
    pub codec: Vec<u8>,
    /// Colour matrix, as numbered in the MP4 standard.
    pub matrix: u16,
    pub full_range: bool,
    /// Units per second for frame durations.
    pub scale: u32,
}

/// Sound copied from a recording: its sample entry box and units per second.
#[derive(Debug, Clone)]
pub struct AudioSetup {
    pub entry: Vec<u8>,
    pub scale: u32,
}

/// Writes an ordinary MP4 from finished packets, strictly from start to end.
pub struct PacketMuxer {
    video: VideoSetup,
    audio: Option<AudioSetup>,
    is_360: bool,
    tracks: [Track; 2],
    waiting: [Vec<u8>; 2],
    counts: [u32; 2],
    written: u64,
}

/// Packets are written out in groups of about this size.
const GROUP: usize = 4 << 20;

impl PacketMuxer {
    pub fn new(video: VideoSetup, audio: Option<AudioSetup>, is_360: bool) -> Self {
        Self {
            video,
            audio,
            is_360,
            tracks: Default::default(),
            waiting: Default::default(),
            counts: [0; 2],
            written: 0,
        }
    }

    /// Adds a packet and returns what to send on, which is often nothing yet.
    pub fn add(&mut self, is_audio: bool, key: bool, duration: u32, data: &[u8]) -> Vec<u8> {
        let i = is_audio as usize;
        if is_audio && self.audio.is_none() {
            return Vec::new();
        }
        let track = &mut self.tracks[i];
        track.sizes.push(data.len() as u32);
        track.durations.push(duration);
        track.shifts.push(0);
        if key {
            track.keys.push(track.sizes.len() as u32);
        }
        self.waiting[i].extend(data);
        self.counts[i] += 1;
        if self.waiting.iter().map(Vec::len).sum::<usize>() < GROUP {
            return Vec::new();
        }
        self.write_group()
    }

    fn write_group(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.written == 0 {
            out = make_box(b"ftyp", &[b"isom\0\0\x02\0isomiso2mp41"]);
        }
        let start = self.written + out.len() as u64 + 8;
        let mut at = start;
        for i in 0..2 {
            if self.counts[i] > 0 {
                self.tracks[i].chunks.push((at, self.counts[i]));
                at += self.waiting[i].len() as u64;
            }
        }
        if at > start {
            out.extend(make_box(b"mdat", &[&self.waiting[0], &self.waiting[1]]));
        }
        self.waiting.iter_mut().for_each(Vec::clear);
        self.counts = [0; 2];
        self.written += out.len() as u64;
        out
    }

    /// Returns the last packets and the index.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        if self.tracks[0].sizes.is_empty() {
            return Err(Error::Mp4("there is no video to write".into()));
        }
        let mut out = self.write_group();
        const MOVIE_SCALE: u64 = 1000;
        let mut traks = Vec::new();
        let mut longest = 0;
        let video_entry = self.video_entry();
        let audio = self.audio.as_ref().map(|a| (a.entry.clone(), a.scale));
        for (i, setup) in [Some((video_entry, self.video.scale)), audio].into_iter().enumerate() {
            let Some((entry, scale)) = setup else { continue };
            let track = &self.tracks[i];
            if track.sizes.is_empty() {
                continue;
            }
            let length: u64 = track.durations.iter().map(|d| *d as u64).sum();
            let shown = (length * MOVIE_SCALE).div_ceil(scale.max(1) as u64);
            longest = longest.max(shown);
            traks.extend(self.trak(i, &entry, scale, length, shown)?);
        }
        let mut mvhd = vec![0; 100];
        put(&mut mvhd, 12, MOVIE_SCALE)?;
        put(&mut mvhd, 16, longest)?;
        put(&mut mvhd, 20, 0x1_0000)?;
        mvhd[24] = 1;
        identity(&mut mvhd[36..72]);
        put(&mut mvhd, 96, 3)?;
        let moov = make_box(b"moov", &[&make_box(b"mvhd", &[&mvhd]), &traks]);
        out.extend(if self.is_360 { spherical::tag_moov(&moov)? } else { moov });
        Ok(out)
    }

    fn video_entry(&self) -> Vec<u8> {
        let v = &self.video;
        let mut fixed = vec![0; 78];
        fixed[7] = 1;
        fixed[24..26].copy_from_slice(&v.width.to_be_bytes());
        fixed[26..28].copy_from_slice(&v.height.to_be_bytes());
        fixed[28..36].copy_from_slice(&[0, 0x48, 0, 0, 0, 0x48, 0, 0]);
        fixed[41] = 1;
        fixed[75] = 24;
        fixed[76..78].copy_from_slice(&[0xff, 0xff]);
        let (name, setup) = if v.is_h265 { (b"hvc1", b"hvcC") } else { (b"avc1", b"avcC") };
        let mut colour = b"nclx\0\x01\0\x01".to_vec();
        colour.extend(v.matrix.to_be_bytes());
        colour.push(if v.full_range { 0x80 } else { 0 });
        make_box(name, &[&fixed, &make_box(setup, &[&v.codec]), &make_box(b"colr", &[&colour])])
    }

    fn trak(&self, i: usize, entry: &[u8], scale: u32, length: u64, shown: u64) -> Result<Vec<u8>> {
        let is_audio = i == 1;
        let mut tkhd = vec![0; 84];
        tkhd[3] = 3; // enabled, part of the movie
        put(&mut tkhd, 12, i as u64 + 1)?;
        put(&mut tkhd, 20, shown)?;
        identity(&mut tkhd[40..76]);
        if is_audio {
            tkhd[36] = 1;
        } else {
            tkhd[76..78].copy_from_slice(&self.video.width.to_be_bytes());
            tkhd[80..82].copy_from_slice(&self.video.height.to_be_bytes());
        }
        let mut mdhd = vec![0; 24];
        put(&mut mdhd, 12, scale as u64)?;
        put(&mut mdhd, 16, length)?;
        mdhd[20..22].copy_from_slice(&[0x55, 0xc4]); // no language
        let mut hdlr = vec![0; 25];
        hdlr[8..12].copy_from_slice(if is_audio { b"soun" } else { b"vide" });
        let head = if is_audio {
            make_box(b"smhd", &[&[0; 8]])
        } else {
            make_box(b"vmhd", &[&[0, 0, 0, 1], &[0; 8]])
        };
        // The media is in this same file.
        let dref = table(b"dref", 0, 1, make_box(b"url ", &[&[0, 0, 0, 1]]));
        let stbl = index_tables(&self.tracks[i], &table(b"stsd", 0, 1, entry.to_vec()));
        let minf =
            make_box(b"minf", &[&head, &make_box(b"dinf", &[&dref]), &make_box(b"stbl", &[&stbl])]);
        let mdia =
            make_box(b"mdia", &[&make_box(b"mdhd", &[&mdhd]), &make_box(b"hdlr", &[&hdlr]), &minf]);
        Ok(make_box(b"trak", &[&make_box(b"tkhd", &[&tkhd]), &mdia]))
    }
}

fn put(data: &mut [u8], at: usize, value: u64) -> Result<()> {
    let value = u32::try_from(value).map_err(|_| Error::Mp4("the video is too long".into()))?;
    data[at..at + 4].copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// The matrix that leaves the picture as it is.
fn identity(data: &mut [u8]) {
    data[1] = 1;
    data[17] = 1;
    data[32] = 0x40;
}
