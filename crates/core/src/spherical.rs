// SPDX-License-Identifier: GPL-3.0-only
//! Marks an MP4 as a mono equirectangular 360 video, using both versions of
//! Google's open spherical video metadata:
//! <https://github.com/google/spatial-media/tree/master/docs>

use crate::{
    mp4::{self, boxes, BoxRef},
    Error, Result,
};
use std::io::{Read, Seek, SeekFrom, Write};

const V1_UUID: [u8; 16] = [
    0xff, 0xcc, 0x82, 0x63, 0xf8, 0x55, 0x4a, 0x93, 0x88, 0x14, 0x58, 0x7a, 0x02, 0x52, 0x1f, 0xdd,
];

const V1_XML: &str = concat!(
    r#"<?xml version="1.0"?><rdf:SphericalVideo "#,
    r#"xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" "#,
    r#"xmlns:GSpherical="http://ns.google.com/videos/1.0/spherical/">"#,
    "<GSpherical:Spherical>true</GSpherical:Spherical>",
    "<GSpherical:Stitched>true</GSpherical:Stitched>",
    "<GSpherical:StitchingSoftware>FusionStitch</GSpherical:StitchingSoftware>",
    "<GSpherical:ProjectionType>equirectangular</GSpherical:ProjectionType>",
    "</rdf:SphericalVideo>",
);

/// Length of the fixed fields in a video sample entry, before its child boxes.
const VISUAL_ENTRY: usize = 78;

fn make_box(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = (len as u32).to_be_bytes().to_vec();
    out.extend(kind);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

fn v2_boxes() -> Vec<u8> {
    let version = [0u8; 4];
    let mut out = make_box(b"st3d", &[&version, &[0]]);
    let svhd = make_box(b"svhd", &[&version, b"FusionStitch\0"]);
    let prhd = make_box(b"prhd", &[&version, &[0; 12]]);
    let equi = make_box(b"equi", &[&version, &[0; 16]]);
    let proj = make_box(b"proj", &[&prhd, &equi]);
    out.extend(make_box(b"sv3d", &[&svhd, &proj]));
    out
}

/// Returns `moov` with 360 metadata added to its video track.
pub fn tag_moov(moov: &[u8]) -> Result<Vec<u8>> {
    let missing = |what: &str| Error::Mp4(format!("no {what}"));
    let child = |parent: BoxRef, kind: &[u8; 4]| -> Result<BoxRef> {
        boxes(moov, parent.body, parent.end)?
            .into_iter()
            .find(|b| &b.kind == kind)
            .ok_or_else(|| missing(&String::from_utf8_lossy(kind)))
    };
    let root = *boxes(moov, 0, moov.len())?.first().ok_or_else(|| missing("moov"))?;
    for trak in boxes(moov, root.body, root.end)?.into_iter().filter(|b| &b.kind == b"trak") {
        let mdia = child(trak, b"mdia")?;
        let hdlr = child(mdia, b"hdlr")?;
        if moov[hdlr.body..hdlr.end].get(8..12) != Some(b"vide") {
            continue;
        }
        let minf = child(mdia, b"minf")?;
        let stbl = child(minf, b"stbl")?;
        let stsd = child(stbl, b"stsd")?;
        // The entries follow a version field and a count.
        let entry = *boxes(moov, stsd.body + 8, stsd.end)?
            .first()
            .ok_or_else(|| missing("video sample entry"))?;
        let kids = boxes(moov, entry.body + VISUAL_ENTRY, entry.end)?;
        let v1_present = boxes(moov, trak.body, trak.end)?
            .iter()
            .any(|b| &b.kind == b"uuid" && moov[b.body..b.end].starts_with(&V1_UUID));
        if v1_present || kids.iter().any(|b| &b.kind == b"sv3d") {
            return Err(Error::Unsupported("the video already has 360 metadata".into()));
        }
        let v2 = v2_boxes();
        let v1 = make_box(b"uuid", &[&V1_UUID, V1_XML.as_bytes()]);
        let mut out = moov[..entry.end].to_vec();
        out.extend(&v2);
        out.extend(&moov[entry.end..trak.end]);
        out.extend(&v1);
        out.extend(&moov[trak.end..]);
        for b in [entry, stsd, stbl, minf, mdia] {
            grow(&mut out, b, v2.len())?;
        }
        for b in [trak, root] {
            grow(&mut out, b, v2.len() + v1.len())?;
        }
        return Ok(out);
    }
    Err(missing("video track"))
}

fn grow(data: &mut [u8], b: BoxRef, by: usize) -> Result<()> {
    if b.body - b.start != 8 || data[b.start..b.start + 4] == [0; 4] {
        return Err(Error::Unsupported("unusual box size encoding".into()));
    }
    let size =
        u32::try_from(b.end - b.start + by).map_err(|_| Error::Mp4("box too large".into()))?;
    data[b.start..b.start + 4].copy_from_slice(&size.to_be_bytes());
    Ok(())
}

/// Adds 360 metadata in place. Only the index at the end of the file is
/// rewritten, never the video data, so the index has to come last.
pub fn tag_file<F: Read + Write + Seek>(file: &mut F) -> Result<()> {
    let (moov, pos) = mp4::read_moov(file)?;
    if !pos.is_last {
        return Err(Error::Unsupported(
            "the index is not at the end of the file (exported with faststart?)".into(),
        ));
    }
    let tagged = tag_moov(&moov)?;
    file.seek(SeekFrom::Start(pos.start))?;
    file.write_all(&tagged)?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample() -> Vec<u8> {
        let avcc = make_box(b"avcC", &[&[1, 2, 3]]);
        let entry = make_box(b"avc1", &[&[0; VISUAL_ENTRY], &avcc]);
        let stsd = make_box(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &entry]);
        let stco = make_box(b"stco", &[&[0; 8]]);
        let stbl = make_box(b"stbl", &[&stsd, &stco]);
        let minf = make_box(b"minf", &[&stbl]);
        let hdlr = |k: &[u8; 4]| make_box(b"hdlr", &[&[0; 8], k, &[0; 13]]);
        let video = make_box(b"trak", &[&make_box(b"mdia", &[&hdlr(b"vide"), &minf])]);
        let audio = make_box(b"trak", &[&make_box(b"mdia", &[&hdlr(b"soun")])]);
        let mut f = make_box(b"mdat", &[&[9; 100]]);
        f.extend(make_box(b"moov", &[&audio, &video]));
        f
    }

    #[test]
    fn tags_video_track_and_keeps_the_rest() {
        let original = sample();
        let mut file = Cursor::new(original.clone());
        tag_file(&mut file).unwrap();
        let out = file.into_inner();
        assert_eq!(out[..108], original[..108]);
        let moov = mp4::find(&out, &[b"moov"]).unwrap().unwrap();
        assert_eq!(moov.end, out.len());
        let traks = boxes(&out, moov.body, moov.end).unwrap();
        let kinds =
            |a, b| -> Vec<_> { boxes(&out, a, b).unwrap().iter().map(|b| b.kind).collect() };
        assert_eq!(kinds(traks[0].body, traks[0].end), [*b"mdia"]);
        assert_eq!(kinds(traks[1].body, traks[1].end), [*b"mdia", *b"uuid"]);
        let video = &out[traks[1].start..traks[1].end];
        let stsd =
            mp4::find(video, &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"]).unwrap().unwrap();
        let entry = boxes(video, stsd.body + 8, stsd.end).unwrap()[0];
        let kids = boxes(video, entry.body + VISUAL_ENTRY, entry.end).unwrap();
        assert_eq!(kids.iter().map(|b| b.kind).collect::<Vec<_>>(), [*b"avcC", *b"st3d", *b"sv3d"]);
    }

    #[test]
    fn refuses_to_tag_twice_or_with_index_first() {
        let mut file = Cursor::new(sample());
        tag_file(&mut file).unwrap();
        assert!(tag_file(&mut file).is_err());
        let mut first = sample()[108..].to_vec();
        first.extend(make_box(b"mdat", &[&[9; 100]]));
        assert!(tag_file(&mut Cursor::new(first)).is_err());
    }
}
