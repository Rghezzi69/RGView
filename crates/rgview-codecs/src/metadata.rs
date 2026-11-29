// SPDX-License-Identifier: GPL-3.0-or-later
//! EXIF, ICC profile and XMP metadata: reading it from a file, the date a photo was taken, and
//! putting it into saved JPEG, PNG and WebP files (FMT-03). TIFF metadata is written by
//! `tiff_codec`.

use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use image::ImageDecoder;

use crate::{Format, tiff_codec};

/// Metadata kept when saving.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub icc: Option<Vec<u8>>,
    /// EXIF as a TIFF structure (byte order mark first), without JPEG's `Exif\0\0` prefix.
    pub exif: Option<Vec<u8>>,
    /// The XMP packet (XML).
    pub xmp: Option<Vec<u8>>,
}

impl Metadata {
    pub fn is_empty(&self) -> bool {
        self.icc.is_none() && self.exif.is_none() && self.xmp.is_none()
    }
}

/// Reads the metadata of a file's bytes. Missing or unreadable parts are left out.
pub(crate) fn read(bytes: &[u8], format: Format) -> Metadata {
    let non_empty = |v: Option<Vec<u8>>| v.filter(|v| !v.is_empty());
    match format {
        Format::Jpeg | Format::Png | Format::WebP => {
            let reader = image::ImageReader::with_format(
                Cursor::new(bytes),
                crate::raster::image_format(format),
            );
            let Ok(mut d) = reader.into_decoder() else { return Metadata::default() };
            Metadata {
                icc: non_empty(d.icc_profile().ok().flatten()),
                exif: non_empty(d.exif_metadata().ok().flatten()),
                xmp: non_empty(d.xmp_metadata().ok().flatten()),
            }
        }
        Format::Gif => {
            let Ok(mut d) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)) else {
                return Metadata::default();
            };
            Metadata {
                icc: non_empty(d.icc_profile().ok().flatten()),
                exif: None,
                xmp: non_empty(d.xmp_metadata().ok().flatten()),
            }
        }
        Format::Tiff => {
            let Ok(mut d) = tiff_codec::open(Cursor::new(bytes)) else {
                return Metadata::default();
            };
            Metadata {
                icc: tiff_codec::bytes_tag(&mut d, tiff_codec::TAG_ICC),
                exif: exif_from_tiff(bytes),
                xmp: tiff_codec::bytes_tag(&mut d, tiff_codec::TAG_XMP),
            }
        }
        Format::Svg => Metadata::default(),
    }
}

/// A TIFF file's EXIF fields (descriptive tags of the first image, plus its EXIF and GPS
/// directories) packed as a stand-alone EXIF block, as a JPEG would carry it.
fn exif_from_tiff(bytes: &[u8]) -> Option<Vec<u8>> {
    let exif = exif::Reader::new().read_raw(bytes.to_vec()).ok()?;
    let fields: Vec<&exif::Field> = exif
        .fields()
        .filter(|f| f.ifd_num == exif::In::PRIMARY)
        .filter(|f| {
            f.tag.context() != exif::Context::Tiff || !tiff_codec::is_structural(f.tag.number())
        })
        .filter(|f| {
            matches!(
                f.tag.context(),
                exif::Context::Tiff | exif::Context::Exif | exif::Context::Gps
            )
        })
        .collect();
    if fields.is_empty() {
        return None;
    }
    let mut writer = exif::experimental::Writer::new();
    for f in fields {
        writer.push_field(f);
    }
    let mut out = Cursor::new(Vec::new());
    match writer.write(&mut out, exif.little_endian()) {
        Ok(()) => Some(out.into_inner()),
        Err(e) => {
            log::warn!("could not repack TIFF EXIF: {e}");
            None
        }
    }
}

/// Parses an EXIF block.
pub(crate) fn parse_exif(block: &[u8]) -> Option<exif::Exif> {
    exif::Reader::new().read_raw(block.to_vec()).ok()
}

// ----- Date taken ------------------------------------------------------------------------

/// When a photo was taken (EXIF `DateTimeOriginal`), in the camera's local time. Sorts in
/// time order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTaken {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTaken {
    /// Parses EXIF's `YYYY:MM:DD HH:MM:SS`.
    fn parse(text: &[u8]) -> Option<DateTaken> {
        let dt = exif::DateTime::from_ascii(text).ok()?;
        (dt.year > 0 && dt.month > 0).then_some(DateTaken {
            year: dt.year,
            month: dt.month,
            day: dt.day,
            hour: dt.hour,
            minute: dt.minute,
            second: dt.second,
        })
    }
}

fn date_from_exif(exif: &exif::Exif) -> Option<DateTaken> {
    [exif::Tag::DateTimeOriginal, exif::Tag::DateTimeDigitized].into_iter().find_map(
        |t| match &exif.get_field(t, exif::In::PRIMARY)?.value {
            exif::Value::Ascii(v) => v.first().and_then(|s| DateTaken::parse(s)),
            _ => None,
        },
    )
}

/// The date a photo was taken, read from as little of the file as possible. `None` if the
/// file has none or cannot be read. Touches the disk: call from a worker thread.
pub fn read_date_taken(path: &Path) -> Option<DateTaken> {
    let format = Format::from_path(path)?;
    let mut file = BufReader::new(File::open(path).ok()?);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match format {
        Format::Jpeg | Format::WebP => {
            date_from_exif(&exif::Reader::new().read_from_container(&mut file).ok()?)
        }
        Format::Png => date_from_exif(&parse_exif(&png_exif(&mut file)?)?),
        Format::Tiff => tiff_date(file),
        Format::Gif | Format::Svg => None,
    }));
    result.ok().flatten()
}

/// The `eXIf` chunk of a PNG, which must come before the image data; stops there.
fn png_exif<R: BufRead + Seek>(r: &mut R) -> Option<Vec<u8>> {
    let mut sig = [0u8; 8];
    r.read_exact(&mut sig).ok()?;
    loop {
        let mut head = [0u8; 8];
        r.read_exact(&mut head).ok()?;
        let len = u32::from_be_bytes(head[..4].try_into().ok()?);
        match &head[4..] {
            b"eXIf" if len < 16 * 1024 * 1024 => {
                let mut data = vec![0u8; len as usize];
                r.read_exact(&mut data).ok()?;
                return Some(data);
            }
            b"IDAT" | b"IEND" => return None,
            _ => {
                r.seek(SeekFrom::Current(i64::from(len) + 4)).ok()?;
            }
        }
    }
}

/// `DateTimeOriginal` from a TIFF's EXIF directory, reading only the directories.
fn tiff_date<R: Read + Seek>(reader: R) -> Option<DateTaken> {
    use tiff::tags::{IfdPointer, Tag};
    let mut d = tiff_codec::open(reader).ok()?;
    let pointer =
        d.find_tag_unsigned::<u64>(Tag::from_u16_exhaustive(tiff_codec::TAG_EXIF_IFD)).ok()??;
    let dir = d.read_directory(IfdPointer(pointer)).ok()?;
    let mut tags = d.read_directory_tags(&dir);
    [36867u16, 36868].into_iter().find_map(|t| {
        let value = tags.find_tag(Tag::from_u16_exhaustive(t)).ok()??;
        DateTaken::parse(value.into_string().ok()?.as_bytes())
    })
}

// ----- JPEG ------------------------------------------------------------------------------

const XMP_JPEG_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
/// Largest JPEG segment payload (the 16-bit length counts itself).
const MAX_SEGMENT: usize = 65533;

#[cfg(test)]
pub(crate) fn exif_app1(exif: &[u8]) -> Vec<u8> {
    [b"Exif\0\0".as_slice(), exif].concat()
}

pub(crate) fn xmp_app1(xmp: &[u8]) -> Vec<u8> {
    [XMP_JPEG_PREFIX, xmp].concat()
}

/// Inserts segments after the JPEG's existing APPn segments (so after JFIF, EXIF and ICC).
/// Segments too large for one JPEG segment are left out. `None` if this is not a JPEG.
pub(crate) fn jpeg_insert_segments(jpeg: &[u8], segments: &[(u8, Vec<u8>)]) -> Option<Vec<u8>> {
    if jpeg.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut pos = 2;
    while pos + 4 <= jpeg.len() && jpeg[pos] == 0xFF && (0xE0..=0xEF).contains(&jpeg[pos + 1]) {
        pos += 2 + usize::from(u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]));
    }
    let pos = pos.min(jpeg.len());
    let mut out =
        Vec::with_capacity(jpeg.len() + segments.iter().map(|s| s.1.len() + 4).sum::<usize>());
    out.extend_from_slice(&jpeg[..pos]);
    for (marker, payload) in segments {
        if payload.len() > MAX_SEGMENT {
            log::warn!(
                "metadata segment of {} bytes is too large for JPEG; left out",
                payload.len()
            );
            continue;
        }
        out.extend_from_slice(&[0xFF, *marker]);
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(&jpeg[pos..]);
    Some(out)
}

// ----- PNG -------------------------------------------------------------------------------

/// The XMP packet as a PNG `iTXt` chunk's data.
pub(crate) fn xmp_itxt(xmp: &[u8]) -> Vec<u8> {
    // Keyword, no compression, no language tag, no translated keyword.
    [b"XML:com.adobe.xmp\0\0\0\0\0".as_slice(), xmp].concat()
}

/// Inserts a chunk before the first `IDAT`. `None` if this is not a PNG.
pub(crate) fn png_insert_chunk(png: &[u8], kind: &[u8; 4], data: &[u8]) -> Option<Vec<u8>> {
    if png.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8;
    loop {
        let len = u32::from_be_bytes(png.get(pos..pos + 4)?.try_into().ok()?) as usize;
        if png.get(pos + 4..pos + 8)? == b"IDAT" {
            break;
        }
        pos += 12 + len;
    }
    let mut chunk = Vec::with_capacity(data.len() + 12);
    chunk.extend_from_slice(&(u32::try_from(data.len()).ok()?).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    chunk.extend_from_slice(&crc.finalize().to_be_bytes());
    Some([&png[..pos], &chunk, &png[pos..]].concat())
}

// ----- WebP ------------------------------------------------------------------------------

fn riff_chunks(webp: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    if webp.get(..4)? != b"RIFF" || webp.get(8..12)? != b"WEBP" {
        return None;
    }
    let mut chunks = Vec::new();
    let mut pos = 12;
    while pos + 8 <= webp.len() {
        let kind: [u8; 4] = webp[pos..pos + 4].try_into().ok()?;
        let len = u32::from_le_bytes(webp[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data = webp.get(pos + 8..pos + 8 + len)?;
        chunks.push((kind, data));
        pos += 8 + len + (len & 1);
    }
    Some(chunks)
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// Rebuilds a still WebP file as an extended (VP8X) file carrying the metadata. Returns the
/// file unchanged if there is no metadata, `None` if it is not a still WebP.
pub(crate) fn webp_with_metadata(
    webp: &[u8],
    width: u32,
    height: u32,
    meta: &Metadata,
) -> Option<Vec<u8>> {
    if meta.is_empty() {
        return Some(webp.to_vec());
    }
    let chunks = riff_chunks(webp)?;
    let mut alpha = false;
    let mut image_chunks = Vec::new();
    for (kind, data) in &chunks {
        match kind {
            b"VP8X" => alpha |= data.first().is_some_and(|f| f & 0x10 != 0),
            b"ALPH" | b"VP8 " => image_chunks.push((*kind, *data)),
            b"VP8L" => {
                // The lossless header says whether the alpha channel is used.
                let header = u32::from_le_bytes(data.get(1..5)?.try_into().ok()?);
                alpha |= header >> 28 & 1 == 1;
                image_chunks.push((*kind, *data));
            }
            b"ANIM" | b"ANMF" => return None,
            _ => {}
        }
    }
    if image_chunks.is_empty() || width == 0 || height == 0 {
        return None;
    }
    let mut flags = 0u8;
    if meta.icc.is_some() {
        flags |= 0x20;
    }
    if alpha {
        flags |= 0x10;
    }
    if meta.exif.is_some() {
        flags |= 0x08;
    }
    if meta.xmp.is_some() {
        flags |= 0x04;
    }
    let mut vp8x = vec![flags, 0, 0, 0];
    vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);

    let mut body = b"WEBP".to_vec();
    push_chunk(&mut body, b"VP8X", &vp8x);
    if let Some(icc) = &meta.icc {
        push_chunk(&mut body, b"ICCP", icc);
    }
    for (kind, data) in image_chunks {
        push_chunk(&mut body, &kind, data);
    }
    if let Some(exif) = &meta.exif {
        push_chunk(&mut body, b"EXIF", exif);
    }
    if let Some(xmp) = &meta.xmp {
        push_chunk(&mut body, b"XMP ", xmp);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).ok()?.to_le_bytes());
    out.extend_from_slice(&body);
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal little-endian EXIF block with an orientation and a date taken.
    pub(crate) fn exif_with_orientation(orientation: u16) -> Vec<u8> {
        exif_block(orientation, b"2024:03:15 10:20:30\0")
    }

    pub(crate) fn exif_block(orientation: u16, date: &[u8; 20]) -> Vec<u8> {
        let orientation_field = exif::Field {
            tag: exif::Tag::Orientation,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Short(vec![orientation]),
        };
        let date_field = exif::Field {
            tag: exif::Tag::DateTimeOriginal,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Ascii(vec![date[..19].to_vec()]),
        };
        let make = exif::Field {
            tag: exif::Tag::Make,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Ascii(vec![b"RGView Test Camera".to_vec()]),
        };
        let mut w = exif::experimental::Writer::new();
        w.push_field(&orientation_field);
        w.push_field(&date_field);
        w.push_field(&make);
        let mut out = Cursor::new(Vec::new());
        w.write(&mut out, true).unwrap();
        out.into_inner()
    }

    #[test]
    fn dates_parse_and_sort() {
        let a = DateTaken::parse(b"2023:12:31 23:59:59").unwrap();
        let b = DateTaken::parse(b"2024:01:01 00:00:00").unwrap();
        assert!(a < b);
        assert_eq!(DateTaken::parse(b"0000:00:00 00:00:00"), None);
        assert_eq!(DateTaken::parse(b"rubbish"), None);
    }

    #[test]
    fn exif_date_is_found() {
        let exif = parse_exif(&exif_with_orientation(1)).unwrap();
        assert_eq!(
            date_from_exif(&exif),
            Some(DateTaken { year: 2024, month: 3, day: 15, hour: 10, minute: 20, second: 30 })
        );
    }

    #[test]
    fn jpeg_segments_go_after_existing_app_segments() {
        let jpeg = crate::test_images::jpeg_bytes(8, 8);
        let out = jpeg_insert_segments(&jpeg, &[(0xE1, xmp_app1(b"<xmp/>"))]).unwrap();
        assert_eq!(out.len(), jpeg.len() + 4 + XMP_JPEG_PREFIX.len() + 6);
        // Still a valid JPEG with the XMP readable.
        let meta = read(&out, Format::Jpeg);
        assert_eq!(meta.xmp.as_deref(), Some(&b"<xmp/>"[..]));
        assert!(crate::decode_bytes(&out, None, crate::default_limits()).is_ok());
        assert!(jpeg_insert_segments(b"nope", &[]).is_none());
    }

    #[test]
    fn png_chunk_is_inserted_before_image_data() {
        let png = crate::test_images::png_bytes(8, 8);
        let out = png_insert_chunk(&png, b"iTXt", &xmp_itxt(b"<xmp/>")).unwrap();
        let meta = read(&out, Format::Png);
        assert_eq!(meta.xmp.as_deref(), Some(&b"<xmp/>"[..]));
        assert!(crate::decode_bytes(&out, None, crate::default_limits()).is_ok());
    }
}
