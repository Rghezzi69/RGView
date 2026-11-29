// SPDX-License-Identifier: GPL-3.0-or-later
//! TIFF reading and writing with the `tiff` crate: every page of a multi-page file, the common
//! colour types at 8 and 16 bits, and the ICC profile, XMP and EXIF tags.

use std::borrow::Cow;
use std::io::{Cursor, Read, Seek, Write};

use image::{DynamicImage, ImageBuffer, Limits};
use tiff::decoder::{Decoder, DecodingResult};
use tiff::encoder::{Rational, TiffEncoder, TiffValue, colortype};
use tiff::tags::{Predictor, ResolutionUnit, Tag, Type};
use tiff::{ColorType, TiffError};

use crate::{DecodeError, Format, Frame, FrameKind, MAX_FRAMES_BYTES, Picture, to_rgba};

/// ICC profile (InterColorProfile).
pub(crate) const TAG_ICC: u16 = 34675;
/// XMP packet.
pub(crate) const TAG_XMP: u16 = 700;
pub(crate) const TAG_EXIF_IFD: u16 = 34665;
pub(crate) const TAG_GPS_IFD: u16 = 34853;
const TAG_ORIENTATION: u16 = 274;
const TAG_NEW_SUBFILE_TYPE: u16 = 254;

fn tag(number: u16) -> Tag {
    Tag::from_u16_exhaustive(number)
}

pub(crate) fn map_error(e: TiffError) -> DecodeError {
    match e {
        TiffError::LimitsExceeded => DecodeError::TooLarge,
        TiffError::IoError(e) => DecodeError::Io(e),
        TiffError::UnsupportedError(e) => {
            log::info!("unsupported TIFF: {e}");
            DecodeError::Unsupported
        }
        other => DecodeError::Invalid(other.to_string()),
    }
}

pub(crate) fn open<R: Read + Seek>(reader: R) -> Result<Decoder<R>, DecodeError> {
    let mut limits = tiff::decoder::Limits::default();
    limits.decoding_buffer_size = usize::try_from(crate::MAX_ALLOC_BYTES).unwrap_or(usize::MAX);
    limits.intermediate_buffer_size = 512 * 1024 * 1024;
    limits.ifd_value_size = 32 * 1024 * 1024;
    Ok(Decoder::new(reader).map_err(map_error)?.with_limits(limits))
}

/// A tag's bytes (BYTE or UNDEFINED), if present and readable.
pub(crate) fn bytes_tag<R: Read + Seek>(decoder: &mut Decoder<R>, number: u16) -> Option<Vec<u8>> {
    let value = decoder.find_tag(tag(number)).ok().flatten()?;
    value.into_u8_vec().ok().filter(|v| !v.is_empty())
}

/// Whether the current directory is a reduced-size copy (a thumbnail) of another page.
fn is_reduced<R: Read + Seek>(decoder: &mut Decoder<R>) -> bool {
    decoder
        .find_tag_unsigned::<u32>(tag(TAG_NEW_SUBFILE_TYPE))
        .ok()
        .flatten()
        .is_some_and(|v| v & 1 == 1)
}

/// Moves to the next page, skipping thumbnails. Returns false when there are no more pages.
pub(crate) fn next_page<R: Read + Seek>(decoder: &mut Decoder<R>) -> Result<bool, DecodeError> {
    while decoder.more_images() {
        decoder.next_image().map_err(map_error)?;
        if !is_reduced(decoder) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Moves to page `index` (0-based, thumbnails not counted).
pub(crate) fn seek_page<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    index: usize,
) -> Result<(), DecodeError> {
    for _ in 0..index {
        if !next_page(decoder)? {
            return Err(DecodeError::Invalid("the page no longer exists".into()));
        }
    }
    Ok(())
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Picture, DecodeError> {
    let mut decoder = open(Cursor::new(bytes))?;
    let icc = bytes_tag(&mut decoder, TAG_ICC);
    let mut frames: Vec<Frame> = Vec::new();
    let mut total = 0usize;
    let mut note = None;
    loop {
        let (w, h) = decoder.dimensions().map_err(map_error)?;
        let size = w as usize * h as usize * 4;
        if !frames.is_empty() && total + size > MAX_FRAMES_BYTES {
            note = Some(format!(
                "Only the first {} pages are shown; the file is too large to hold in memory.",
                frames.len()
            ));
            break;
        }
        match page_image(&mut decoder, limits) {
            Ok(mut image) => {
                let orientation = decoder
                    .find_tag_unsigned::<u8>(tag(TAG_ORIENTATION))
                    .ok()
                    .flatten()
                    .and_then(image::metadata::Orientation::from_exif);
                if let Some(o) = orientation {
                    image.apply_orientation(o);
                }
                let rgba = to_rgba(image);
                total += rgba.byte_size();
                frames.push(Frame { image: rgba, delay_ms: 0 });
            }
            Err(e) if frames.is_empty() => return Err(e),
            Err(e) => {
                log::warn!("TIFF page {} could not be read: {e}", frames.len() + 1);
                note = Some(format!(
                    "Page {} could not be read, so it and later pages are not shown.",
                    frames.len() + 1
                ));
                break;
            }
        }
        match next_page(&mut decoder) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                log::warn!("TIFF directory chain ends early: {e}");
                break;
            }
        }
    }
    let kind = if frames.len() > 1 { FrameKind::Pages } else { FrameKind::Still };
    Ok(Picture { format: Format::Tiff, frames, kind, icc_profile: icc, vector: None, note })
}

fn buffer<P: image::Pixel>(
    w: u32,
    h: u32,
    data: Vec<P::Subpixel>,
) -> Result<ImageBuffer<P, Vec<P::Subpixel>>, DecodeError> {
    ImageBuffer::from_raw(w, h, data)
        .ok_or_else(|| DecodeError::Invalid("the pixel data is incomplete".into()))
}

/// The current page at its own bit depth, as stored (not turned upright).
pub(crate) fn page_image<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    limits: &Limits,
) -> Result<DynamicImage, DecodeError> {
    let (w, h) = decoder.dimensions().map_err(map_error)?;
    crate::check_size(w, h, limits)?;
    let colour = decoder.colortype().map_err(map_error)?;
    let data = decoder.read_image().map_err(map_error)?;
    use ColorType as C;
    use DecodingResult as D;
    Ok(match (colour, data) {
        (C::Gray(8), D::U8(v)) => DynamicImage::ImageLuma8(buffer(w, h, v)?),
        (C::Gray(16), D::U16(v)) => DynamicImage::ImageLuma16(buffer(w, h, v)?),
        (C::Gray(bits @ (1 | 2 | 4)), D::U8(v)) => {
            DynamicImage::ImageLuma8(buffer(w, h, unpack_gray(&v, w, h, bits))?)
        }
        (C::GrayA(8) | C::Multiband { bit_depth: 8, num_samples: 2 }, D::U8(v)) => {
            DynamicImage::ImageLumaA8(buffer(w, h, v)?)
        }
        (C::GrayA(16) | C::Multiband { bit_depth: 16, num_samples: 2 }, D::U16(v)) => {
            DynamicImage::ImageLumaA16(buffer(w, h, v)?)
        }
        (C::RGB(8) | C::YCbCr(8), D::U8(v)) => DynamicImage::ImageRgb8(buffer(w, h, v)?),
        (C::RGB(16), D::U16(v)) => DynamicImage::ImageRgb16(buffer(w, h, v)?),
        (C::RGB(32), D::F32(v)) => DynamicImage::ImageRgb32F(buffer(w, h, v)?),
        (C::RGBA(8), D::U8(v)) => DynamicImage::ImageRgba8(buffer(w, h, v)?),
        (C::RGBA(16), D::U16(v)) => DynamicImage::ImageRgba16(buffer(w, h, v)?),
        (C::RGBA(32), D::F32(v)) => DynamicImage::ImageRgba32F(buffer(w, h, v)?),
        (C::CMYK(8), D::U8(v)) => DynamicImage::ImageRgb8(buffer(w, h, cmyk_to_rgb(&v))?),
        (other, _) => {
            log::info!("unsupported TIFF colour type {other:?}");
            return Err(DecodeError::Unsupported);
        }
    })
}

/// Expands 1, 2 or 4-bit grey (rows padded to whole bytes) to 8 bits.
fn unpack_gray(packed: &[u8], w: u32, h: u32, bits: u8) -> Vec<u8> {
    let (w, h, bits) = (w as usize, h as usize, usize::from(bits));
    let row_bytes = (w * bits).div_ceil(8);
    let max = (1u16 << bits) - 1;
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = packed.get(y * row_bytes..(y + 1) * row_bytes).unwrap_or(&[]);
        for x in 0..w {
            let bit = x * bits;
            let byte = row.get(bit / 8).copied().unwrap_or(0);
            let value = (u16::from(byte) >> (8 - bits - bit % 8)) & max;
            out.push((value * 255 / max) as u8);
        }
    }
    out
}

/// A simple CMYK to RGB conversion (no colour profile), as most viewers do.
fn cmyk_to_rgb(cmyk: &[u8]) -> Vec<u8> {
    cmyk.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let k = 255 - u16::from(p[3]);
            [0, 1, 2].map(|c| ((255 - u16::from(p[c])) * k / 255) as u8)
        })
        .collect()
}

// ----- Writing ---------------------------------------------------------------------------

/// How a saved TIFF is compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TiffCompression {
    #[default]
    Lzw,
    /// Deflate, called ZIP in most programs.
    Zip,
    None,
}

/// Raw bytes written with a chosen field type.
struct Typed<'a> {
    data: Cow<'a, [u8]>,
}

macro_rules! typed_value {
    ($name:ident, $ty:expr, $len:expr) => {
        struct $name<'a>(Typed<'a>);
        impl TiffValue for $name<'_> {
            const BYTE_LEN: u8 = $len;
            const FIELD_TYPE: Type = $ty;
            fn count(&self) -> usize {
                self.0.data.len() / usize::from(Self::BYTE_LEN)
            }
            fn data(&self) -> Cow<'_, [u8]> {
                Cow::Borrowed(&self.0.data)
            }
        }
    };
}

typed_value!(Undefined, Type::UNDEFINED, 1);
typed_value!(Ascii, Type::ASCII, 1);
typed_value!(Rationals, Type::RATIONAL, 8);
typed_value!(SRationals, Type::SRATIONAL, 8);

/// Tags that describe the pixel layout; never copied from EXIF into a new file.
const STRUCTURAL_TAGS: &[u16] = &[
    254, 255, 256, 257, 258, 259, 262, 263, 266, 273, 277, 278, 279, 280, 281, 282, 283, 284, 290,
    291, 296, 317, 318, 319, 320, 321, 322, 323, 324, 325, 330, 338, 339, 340, 341, 347, 513, 514,
    515, 529, 530, 531, 532, 700, 33723, 34665, 34675, 34853, 40965,
];

pub(crate) fn is_structural(tag: u16) -> bool {
    STRUCTURAL_TAGS.contains(&tag)
}

/// Writes one EXIF field into a directory. Fields of unknown type are skipped.
fn write_field<W: Write + Seek, K: tiff::encoder::TiffKind>(
    dir: &mut tiff::encoder::DirectoryEncoder<'_, W, K>,
    field: &exif::Field,
) -> tiff::TiffResult<()> {
    use exif::Value as V;
    let t = tag(field.tag.number());
    let ne_pairs =
        |pairs: &mut dyn Iterator<Item = [u8; 8]>| -> Vec<u8> { pairs.flatten().collect() };
    match &field.value {
        V::Byte(v) => dir.write_tag(t, &v[..]),
        V::Ascii(v) => {
            let mut bytes: Vec<u8> = Vec::new();
            for s in v {
                bytes.extend_from_slice(s);
                bytes.push(0);
            }
            dir.write_tag(t, Ascii(Typed { data: bytes.into() }))
        }
        V::Short(v) => dir.write_tag(t, &v[..]),
        V::Long(v) => dir.write_tag(t, &v[..]),
        V::Rational(v) => {
            let data = ne_pairs(&mut v.iter().map(|r| {
                let mut b = [0u8; 8];
                b[..4].copy_from_slice(&r.num.to_ne_bytes());
                b[4..].copy_from_slice(&r.denom.to_ne_bytes());
                b
            }));
            dir.write_tag(t, Rationals(Typed { data: data.into() }))
        }
        V::SRational(v) => {
            let data = ne_pairs(&mut v.iter().map(|r| {
                let mut b = [0u8; 8];
                b[..4].copy_from_slice(&r.num.to_ne_bytes());
                b[4..].copy_from_slice(&r.denom.to_ne_bytes());
                b
            }));
            dir.write_tag(t, SRationals(Typed { data: data.into() }))
        }
        V::SByte(v) => dir.write_tag(t, &v[..]),
        V::SShort(v) => dir.write_tag(t, &v[..]),
        V::SLong(v) => dir.write_tag(t, &v[..]),
        V::Float(v) => dir.write_tag(t, &v[..]),
        V::Double(v) => dir.write_tag(t, &v[..]),
        V::Undefined(v, _) => dir.write_tag(t, Undefined(Typed { data: Cow::Borrowed(v) })),
        V::Unknown(..) => Ok(()),
    }
}

/// The metadata to put in a saved TIFF.
pub(crate) struct TiffMetadata<'a> {
    pub icc: Option<&'a [u8]>,
    pub xmp: Option<&'a [u8]>,
    pub exif: Option<&'a exif::Exif>,
}

fn context_fields(exif: &exif::Exif, context: exif::Context) -> Vec<&exif::Field> {
    exif.fields()
        .filter(|f| f.ifd_num == exif::In::PRIMARY && f.tag.context() == context)
        .filter(|f| context != exif::Context::Tiff || !is_structural(f.tag.number()))
        .collect()
}

pub(crate) fn encode(
    image: &DynamicImage,
    meta: &TiffMetadata<'_>,
    compression: TiffCompression,
) -> tiff::TiffResult<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut cursor)?;
    encoder = match compression {
        TiffCompression::Lzw => encoder
            .with_compression(tiff::encoder::Compression::Lzw)
            .with_predictor(Predictor::Horizontal),
        TiffCompression::Zip => encoder
            .with_compression(tiff::encoder::Compression::Deflate(Default::default()))
            .with_predictor(Predictor::Horizontal),
        TiffCompression::None => encoder,
    };

    // The EXIF and GPS directories go first, so the image directory can point to them.
    let mut sub_ifds = Vec::new();
    if let Some(exif) = meta.exif {
        for (context, pointer) in
            [(exif::Context::Exif, TAG_EXIF_IFD), (exif::Context::Gps, TAG_GPS_IFD)]
        {
            let fields = context_fields(exif, context);
            if fields.is_empty() {
                continue;
            }
            let mut dir = encoder.extra_directory()?;
            for f in fields {
                write_field(&mut dir, f)?;
            }
            let offset = dir.finish_with_offsets()?;
            sub_ifds.push((pointer, offset.offset));
        }
    }
    let ifd0: Vec<&exif::Field> =
        meta.exif.map(|e| context_fields(e, exif::Context::Tiff)).unwrap_or_default();
    let resolution = meta.exif.and_then(resolution_of);

    let (w, h) = (image.width(), image.height());
    let extras = Extras { meta, ifd0: &ifd0, sub_ifds: &sub_ifds, resolution };
    match image {
        DynamicImage::ImageLuma8(b) => write::<colortype::Gray8, _>(&mut encoder, w, h, b, &extras),
        DynamicImage::ImageLuma16(b) => {
            write::<colortype::Gray16, _>(&mut encoder, w, h, b, &extras)
        }
        DynamicImage::ImageRgb8(b) => write::<colortype::RGB8, _>(&mut encoder, w, h, b, &extras),
        DynamicImage::ImageRgba8(b) => write::<colortype::RGBA8, _>(&mut encoder, w, h, b, &extras),
        DynamicImage::ImageRgb16(b) => write::<colortype::RGB16, _>(&mut encoder, w, h, b, &extras),
        DynamicImage::ImageRgba16(b) => {
            write::<colortype::RGBA16, _>(&mut encoder, w, h, b, &extras)
        }
        DynamicImage::ImageLumaA8(_) => {
            let b = image.to_rgba8();
            write::<colortype::RGBA8, _>(&mut encoder, w, h, &b, &extras)
        }
        other if other.color().has_alpha() => {
            let b = other.to_rgba16();
            write::<colortype::RGBA16, _>(&mut encoder, w, h, &b, &extras)
        }
        other => {
            let b = other.to_rgb16();
            write::<colortype::RGB16, _>(&mut encoder, w, h, &b, &extras)
        }
    }?;
    Ok(cursor.into_inner())
}

struct Extras<'a> {
    meta: &'a TiffMetadata<'a>,
    ifd0: &'a [&'a exif::Field],
    sub_ifds: &'a [(u16, u32)],
    resolution: Option<(Rational, Rational, ResolutionUnit)>,
}

/// X and Y resolution and unit from EXIF, so the print size survives.
fn resolution_of(exif: &exif::Exif) -> Option<(Rational, Rational, ResolutionUnit)> {
    let rational = |t: exif::Tag| match exif.get_field(t, exif::In::PRIMARY).map(|f| &f.value) {
        Some(exif::Value::Rational(v)) if !v.is_empty() && v[0].denom != 0 => {
            Some(Rational { n: v[0].num, d: v[0].denom })
        }
        _ => None,
    };
    let unit = match exif.get_field(exif::Tag::ResolutionUnit, exif::In::PRIMARY)?.value.get_uint(0)
    {
        Some(3) => ResolutionUnit::Centimeter,
        Some(1) => ResolutionUnit::None,
        _ => ResolutionUnit::Inch,
    };
    Some((rational(exif::Tag::XResolution)?, rational(exif::Tag::YResolution)?, unit))
}

fn write<C, W>(
    encoder: &mut TiffEncoder<W>,
    w: u32,
    h: u32,
    data: &[C::Inner],
    extras: &Extras<'_>,
) -> tiff::TiffResult<()>
where
    C: colortype::ColorType,
    W: Write + Seek,
    [C::Inner]: TiffValue,
{
    let mut image = encoder.new_image::<C>(w, h)?;
    if let Some((x, y, unit)) = extras.resolution.clone() {
        image.x_resolution(x);
        image.y_resolution(y);
        image.resolution_unit(unit);
    }
    let dir = image.encoder();
    for f in extras.ifd0 {
        write_field(dir, f)?;
    }
    if let Some(icc) = extras.meta.icc {
        dir.write_tag(tag(TAG_ICC), Undefined(Typed { data: Cow::Borrowed(icc) }))?;
    }
    if let Some(xmp) = extras.meta.xmp {
        dir.write_tag(tag(TAG_XMP), xmp)?;
    }
    for &(pointer, offset) in extras.sub_ifds {
        dir.write_tag(tag(pointer), offset)?;
    }
    image.write_data(data)
}

/// The compression method a TIFF option writes, for tests.
#[cfg(test)]
pub(crate) fn compression_method(c: TiffCompression) -> tiff::tags::CompressionMethod {
    match c {
        TiffCompression::Lzw => tiff::tags::CompressionMethod::LZW,
        TiffCompression::Zip => tiff::tags::CompressionMethod::Deflate,
        TiffCompression::None => tiff::tags::CompressionMethod::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_bytes, default_limits};

    pub(crate) fn rgb_page(w: u32, h: u32, value: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb([value, 10, 20])))
    }

    fn multi_page(pages: &[DynamicImage]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut enc = TiffEncoder::new(&mut cursor).unwrap();
            for p in pages {
                let b = p.to_rgb8();
                enc.write_image::<colortype::RGB8>(p.width(), p.height(), &b).unwrap();
            }
        }
        cursor.into_inner()
    }

    #[test]
    fn every_page_is_decoded() {
        let bytes = multi_page(&[rgb_page(4, 3, 1), rgb_page(5, 2, 200), rgb_page(2, 2, 90)]);
        let p = decode_bytes(&bytes, None, default_limits()).unwrap();
        assert_eq!(p.kind, FrameKind::Pages);
        assert_eq!(p.frames.len(), 3);
        assert_eq!((p.frames[1].image.width, p.frames[1].image.height), (5, 2));
        assert_eq!(p.frames[1].image.pixels[..4], [200, 10, 20, 255]);
    }

    #[test]
    fn sixteen_bit_and_grey_pages_decode() {
        for image in [
            DynamicImage::ImageRgb16(image::ImageBuffer::from_pixel(
                3,
                3,
                image::Rgb([65535u16, 0, 32768]),
            )),
            DynamicImage::ImageLuma8(image::GrayImage::from_pixel(3, 3, image::Luma([77]))),
            DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(3, 3, image::Rgba([1, 2, 3, 4]))),
        ] {
            let meta = TiffMetadata { icc: None, xmp: None, exif: None };
            let bytes = encode(&image, &meta, TiffCompression::Lzw).unwrap();
            let p = decode_bytes(&bytes, None, default_limits()).unwrap();
            assert_eq!(p.first().pixels, image.to_rgba8().into_raw());
        }
    }

    #[test]
    fn one_bit_rows_are_unpacked() {
        // 10 pixels wide: two bytes per row, the last six bits padding.
        let packed = [0b1010_0000, 0b0100_0000, 0xFF, 0xC0];
        let out = unpack_gray(&packed, 10, 2, 1);
        assert_eq!(&out[..10], &[255, 0, 255, 0, 0, 0, 0, 0, 0, 255]);
        assert!(out[10..].iter().all(|&v| v == 255));
    }

    #[test]
    fn compression_options_are_written() {
        let image = rgb_page(16, 16, 5);
        for c in [TiffCompression::Lzw, TiffCompression::Zip, TiffCompression::None] {
            let meta = TiffMetadata { icc: None, xmp: None, exif: None };
            let bytes = encode(&image, &meta, c).unwrap();
            let mut dec = open(Cursor::new(&bytes)).unwrap();
            let method = dec.get_tag_unsigned::<u16>(Tag::Compression).unwrap();
            assert_eq!(method, compression_method(c).to_u16(), "{c:?}");
        }
    }

    #[test]
    fn icc_and_xmp_tags_round_trip() {
        let icc = vec![7u8; 300];
        let xmp = b"<x:xmpmeta>hello</x:xmpmeta>".to_vec();
        let meta = TiffMetadata { icc: Some(&icc), xmp: Some(&xmp), exif: None };
        let bytes = encode(&rgb_page(4, 4, 1), &meta, TiffCompression::None).unwrap();
        let mut dec = open(Cursor::new(&bytes)).unwrap();
        assert_eq!(bytes_tag(&mut dec, TAG_ICC), Some(icc));
        assert_eq!(bytes_tag(&mut dec, TAG_XMP), Some(xmp));
    }
}
