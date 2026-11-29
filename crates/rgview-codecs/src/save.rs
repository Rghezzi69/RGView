// SPDX-License-Identifier: GPL-3.0-or-later
//! Save As (FMT-02, FMT-03): JPEG, PNG, GIF, WebP and TIFF, keeping EXIF, ICC and XMP metadata
//! wherever the format can hold it.
//!
//! Saving starts again from the file on disk, not from what is on screen: the screen copy is
//! 8-bit, turned upright and converted to the display's colours. The saved file keeps the
//! original bit depth (16-bit PNG and TIFF stay 16-bit), the original pixel order with its
//! EXIF orientation tag, and its own colour profile.

use std::fmt;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{DynamicImage, ImageEncoder};

use crate::edit::{Edit, apply_edits};
use crate::metadata::{self, Metadata};
use crate::tiff_codec::{self, TiffMetadata};
use crate::{DecodeError, DecodedImage, Format, FrameKind, default_limits, guarded, raster};

pub use crate::tiff_codec::TiffCompression;

/// The formats Save As writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFormat {
    Jpeg,
    Png,
    Gif,
    WebP,
    Tiff,
}

impl SaveFormat {
    /// The format a file name's extension asks for.
    pub fn from_path(path: &Path) -> Option<SaveFormat> {
        Some(match Format::from_path(path)? {
            Format::Jpeg => SaveFormat::Jpeg,
            Format::Png => SaveFormat::Png,
            Format::Gif => SaveFormat::Gif,
            Format::WebP => SaveFormat::WebP,
            Format::Tiff => SaveFormat::Tiff,
            Format::Svg => return None,
        })
    }

    /// The extension Save As suggests for an image opened from `path` (FMT-02): `.jpeg` saves
    /// as `.jpg`, `.tif` keeps `.tif`, SVG and unsaved images default to `.png` (FMT-04).
    pub fn default_extension_for(path: Option<&Path>) -> &'static str {
        let ext =
            path.and_then(|p| p.extension()).and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("jpg" | "jpeg") => "jpg",
            Some("gif") => "gif",
            Some("webp") => "webp",
            Some("tif") => "tif",
            Some("tiff") => "tiff",
            _ => "png",
        }
    }

    /// Whether Save As asks for options before saving this format.
    pub fn has_options(self) -> bool {
        matches!(self, SaveFormat::Jpeg | SaveFormat::WebP | SaveFormat::Tiff)
    }
}

/// Choices made in the save options box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOptions {
    pub format: SaveFormat,
    /// 1–100.
    pub jpeg_quality: u8,
    pub webp_lossless: bool,
    /// 1–100, for lossy WebP.
    pub webp_quality: u8,
    pub tiff_compression: TiffCompression,
}

impl SaveOptions {
    pub fn new(format: SaveFormat) -> Self {
        SaveOptions {
            format,
            jpeg_quality: 90,
            webp_lossless: false,
            webp_quality: 90,
            tiff_compression: TiffCompression::Lzw,
        }
    }
}

/// What gets saved: the pixels at full depth and the metadata to keep.
#[derive(Debug, Clone)]
pub struct SaveSource {
    pub image: DynamicImage,
    pub metadata: Metadata,
}

impl SaveSource {
    /// An image with no file behind it, such as pixels pasted from the clipboard.
    pub fn from_rgba(image: &DecodedImage) -> Option<SaveSource> {
        let buffer = image::RgbaImage::from_raw(image.width, image.height, image.pixels.clone())?;
        Some(SaveSource { image: DynamicImage::ImageRgba8(buffer), metadata: Metadata::default() })
    }

    /// This picture with edits applied. Edits are made on the upright picture, so it is turned
    /// upright first and the EXIF orientation tag is set to "upright" to match.
    pub fn edited(mut self, edits: &[Edit]) -> SaveSource {
        if edits.is_empty() {
            return self;
        }
        if let Some(exif) = self.metadata.exif.as_mut()
            && let Some(o) = image::metadata::Orientation::remove_from_exif_chunk(exif)
        {
            self.image.apply_orientation(o);
        }
        self.image = apply_edits(self.image, edits);
        self
    }

    /// This picture turned upright, with the EXIF orientation tag set to "upright" to match,
    /// for places that ignore the tag (the desktop wallpaper).
    pub fn upright(mut self) -> SaveSource {
        if let Some(exif) = self.metadata.exif.as_mut()
            && let Some(o) = image::metadata::Orientation::remove_from_exif_chunk(exif)
        {
            self.image.apply_orientation(o);
        }
        self
    }

    /// The picture as the viewer shows it but in the file's own colours: upright, with the
    /// edits, as 8-bit RGBA. Used by the colour picker.
    pub fn shown_pixels(mut self, edits: &[Edit]) -> image::RgbaImage {
        if let Some(exif) = self.metadata.exif.as_mut()
            && let Some(o) = image::metadata::Orientation::remove_from_exif_chunk(exif)
        {
            self.image.apply_orientation(o);
        }
        apply_edits(self.image, edits).into_rgba8()
    }
}

/// Reads every frame of an animation or every page of a TIFF for saving (Frames tool, "Export
/// all"); a still file gives one. Touches the disk: call from a worker thread.
pub fn load_all_for_saving(path: &Path) -> Result<Vec<SaveSource>, DecodeError> {
    let by_extension = Format::from_path(path);
    let bytes = std::fs::read(path).map_err(DecodeError::Io)?;
    let format = Format::sniff(&bytes).or(by_extension).ok_or(DecodeError::Unsupported)?;
    let limits = default_limits();
    let metadata = metadata::read(&bytes, format);
    let images = guarded(|| match format {
        Format::Gif | Format::WebP => {
            let picture = raster::decode(&bytes, format, &limits)?;
            if picture.kind != FrameKind::Animation && format == Format::WebP {
                return Ok(vec![raster::decode_dynamic(&bytes, format, &limits, false)?.0]);
            }
            picture
                .frames
                .into_iter()
                .map(|f| {
                    image::RgbaImage::from_raw(f.image.width, f.image.height, f.image.pixels)
                        .map(DynamicImage::ImageRgba8)
                        .ok_or(DecodeError::Crashed)
                })
                .collect()
        }
        Format::Tiff => {
            let mut decoder = tiff_codec::open(Cursor::new(&bytes))?;
            let mut pages = vec![tiff_codec::page_image(&mut decoder, &limits)?];
            while tiff_codec::next_page(&mut decoder)? {
                pages.push(tiff_codec::page_image(&mut decoder, &limits)?);
            }
            Ok(pages)
        }
        _ => Ok(Vec::new()),
    })?;
    if images.is_empty() {
        return Ok(vec![load_for_saving(path, 0)?]);
    }
    Ok(images.into_iter().map(|image| SaveSource { image, metadata: metadata.clone() }).collect())
}

/// Reads `path` again for saving: frame or page `frame` at its full bit depth, as stored
/// (not turned upright; the EXIF orientation tag is kept instead), with its metadata.
/// Touches the disk: call from a worker thread.
pub fn load_for_saving(path: &Path, frame: usize) -> Result<SaveSource, DecodeError> {
    let by_extension = Format::from_path(path);
    let bytes = std::fs::read(path).map_err(DecodeError::Io)?;
    let format = Format::sniff(&bytes).or(by_extension).ok_or(DecodeError::Unsupported)?;
    let limits = default_limits();
    let image = guarded(|| match format {
        Format::Jpeg | Format::Png => Ok(raster::decode_dynamic(&bytes, format, &limits, false)?.0),
        Format::Gif | Format::WebP => {
            let picture = raster::decode(&bytes, format, &limits)?;
            if picture.kind == FrameKind::Animation || format == Format::Gif {
                let f = picture
                    .frames
                    .into_iter()
                    .nth(frame)
                    .ok_or_else(|| DecodeError::Invalid("the frame no longer exists".into()))?;
                let buffer =
                    image::RgbaImage::from_raw(f.image.width, f.image.height, f.image.pixels)
                        .ok_or(DecodeError::Crashed)?;
                Ok(DynamicImage::ImageRgba8(buffer))
            } else {
                Ok(raster::decode_dynamic(&bytes, format, &limits, false)?.0)
            }
        }
        Format::Tiff => {
            let mut decoder = tiff_codec::open(Cursor::new(&bytes))?;
            tiff_codec::seek_page(&mut decoder, frame)?;
            tiff_codec::page_image(&mut decoder, &limits)
        }
        Format::Svg => {
            let picture = crate::svg::decode(&bytes, &limits)?;
            let f = picture.first();
            let buffer = image::RgbaImage::from_raw(f.width, f.height, f.pixels.clone())
                .ok_or(DecodeError::Crashed)?;
            Ok(DynamicImage::ImageRgba8(buffer))
        }
    })?;
    let metadata = metadata::read(&bytes, format);
    Ok(SaveSource { image, metadata })
}

/// Why saving failed. `Display` gives a short message for the user.
#[derive(Debug)]
pub enum SaveError {
    /// The original file could not be read again.
    Read(DecodeError),
    /// The new file could not be written.
    Io(io::Error),
    /// The image does not fit the format: it allows at most `max` pixels a side.
    TooLarge { format: &'static str, max: u32 },
    /// The encoder failed.
    Encode(String),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::Read(e) => write!(f, "The image could not be read again: {e}"),
            SaveError::Io(e) => write!(f, "The file could not be written ({e})."),
            SaveError::TooLarge { format, max } => {
                write!(f, "{format} images can be at most {max} pixels wide or high.")
            }
            SaveError::Encode(e) => write!(f, "The image could not be saved ({e})."),
        }
    }
}

impl std::error::Error for SaveError {}

/// Encodes the image and writes it to `path`. The file is written next to its destination
/// under a temporary name and then renamed, so a failed save never leaves a half-written file
/// or destroys the file being replaced. Call from a worker thread.
pub fn save(source: &SaveSource, path: &Path, options: &SaveOptions) -> Result<(), SaveError> {
    let bytes = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| encode(source, options)))
        .unwrap_or_else(|_| Err(SaveError::Encode("the encoder crashed".into())))?;
    write_replacing(path, &bytes).map_err(SaveError::Io)
}

fn temp_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.rgview-saving"))
}

/// Writes `bytes` to `path` through a temporary file and a rename, so a failed write never
/// leaves a half-written file. Touches the disk: worker threads only.
pub fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = temp_path(path);
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn encode_error(e: impl fmt::Display) -> SaveError {
    SaveError::Encode(e.to_string())
}

/// The image as 8-bit RGB with any transparency laid over white, for formats without alpha.
fn flatten_on_white(image: &DynamicImage) -> image::RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = u16::from(p[3]);
        for c in 0..3 {
            o[c] = ((u16::from(p[c]) * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    out
}

/// Largest EXIF block a JPEG APP1 segment can carry (after the `Exif\0\0` prefix).
const MAX_JPEG_EXIF: usize = 65533 - 6;

/// When the EXIF block (and with it the orientation tag) cannot go into the new file, the
/// pixels are turned upright instead, so the picture does not come out sideways.
fn upright_if_exif_dropped(source: &SaveSource, format: SaveFormat) -> Option<SaveSource> {
    let exif = source.metadata.exif.as_ref()?;
    let dropped = match format {
        SaveFormat::Gif => true,
        SaveFormat::Jpeg => exif.len() > MAX_JPEG_EXIF,
        SaveFormat::Png | SaveFormat::WebP | SaveFormat::Tiff => false,
    };
    if !dropped {
        return None;
    }
    let orientation = image::metadata::Orientation::from_exif_chunk(exif)?;
    let mut image = source.image.clone();
    image.apply_orientation(orientation);
    let metadata = Metadata { exif: None, ..source.metadata.clone() };
    Some(SaveSource { image, metadata })
}

pub(crate) fn encode(source: &SaveSource, options: &SaveOptions) -> Result<Vec<u8>, SaveError> {
    let upright = upright_if_exif_dropped(source, options.format);
    let source = upright.as_ref().unwrap_or(source);
    let image = &source.image;
    let meta = &source.metadata;
    let (w, h) = (image.width(), image.height());
    let mut out = Vec::new();
    match options.format {
        SaveFormat::Jpeg => {
            if w > 65535 || h > 65535 {
                return Err(SaveError::TooLarge { format: "JPEG", max: 65535 });
            }
            let mut enc =
                JpegEncoder::new_with_quality(&mut out, options.jpeg_quality.clamp(1, 100));
            if let Some(icc) = &meta.icc {
                let _ = enc.set_icc_profile(icc.clone());
            }
            if let Some(exif) = &meta.exif {
                let _ = enc.set_exif_metadata(exif.clone());
            }
            match image {
                DynamicImage::ImageLuma8(_) | DynamicImage::ImageLuma16(_) => {
                    let l = image.to_luma8();
                    enc.write_image(&l, w, h, image::ExtendedColorType::L8)
                }
                _ => {
                    let rgb = flatten_on_white(image);
                    enc.write_image(&rgb, w, h, image::ExtendedColorType::Rgb8)
                }
            }
            .map_err(encode_error)?;
            if let Some(xmp) = &meta.xmp {
                out = metadata::jpeg_insert_segments(&out, &[(0xE1, metadata::xmp_app1(xmp))])
                    .ok_or_else(|| encode_error("JPEG output was not valid"))?;
            }
        }
        SaveFormat::Png => {
            let mut enc = PngEncoder::new(&mut out);
            if let Some(icc) = &meta.icc {
                let _ = enc.set_icc_profile(icc.clone());
            }
            if let Some(exif) = &meta.exif {
                let _ = enc.set_exif_metadata(exif.clone());
            }
            image.write_with_encoder(enc).map_err(encode_error)?;
            if let Some(xmp) = &meta.xmp {
                out = metadata::png_insert_chunk(&out, b"iTXt", &metadata::xmp_itxt(xmp))
                    .ok_or_else(|| encode_error("PNG output was not valid"))?;
            }
        }
        SaveFormat::Gif => {
            if w > 65535 || h > 65535 {
                return Err(SaveError::TooLarge { format: "GIF", max: 65535 });
            }
            let rgba = image.to_rgba8();
            GifEncoder::new(&mut out)
                .encode(&rgba, w, h, image::ExtendedColorType::Rgba8)
                .map_err(encode_error)?;
        }
        SaveFormat::WebP => {
            if w > 16383 || h > 16383 {
                return Err(SaveError::TooLarge { format: "WebP", max: 16383 });
            }
            let alpha = image.color().has_alpha();
            let bare = if options.webp_lossless {
                let mut bytes = Vec::new();
                if alpha {
                    let rgba = image.to_rgba8();
                    WebPEncoder::new_lossless(&mut bytes).write_image(
                        &rgba,
                        w,
                        h,
                        image::ExtendedColorType::Rgba8,
                    )
                } else {
                    let rgb = image.to_rgb8();
                    WebPEncoder::new_lossless(&mut bytes).write_image(
                        &rgb,
                        w,
                        h,
                        image::ExtendedColorType::Rgb8,
                    )
                }
                .map_err(encode_error)?;
                bytes
            } else {
                let quality = f32::from(options.webp_quality.clamp(1, 100));
                if alpha {
                    let rgba = image.to_rgba8();
                    webp::Encoder::from_rgba(&rgba, w, h).encode(quality).to_vec()
                } else {
                    let rgb = image.to_rgb8();
                    webp::Encoder::from_rgb(&rgb, w, h).encode(quality).to_vec()
                }
            };
            if bare.is_empty() {
                return Err(encode_error("the WebP encoder returned nothing"));
            }
            out = metadata::webp_with_metadata(&bare, w, h, meta)
                .ok_or_else(|| encode_error("WebP output was not valid"))?;
        }
        SaveFormat::Tiff => {
            let exif = meta.exif.as_deref().and_then(metadata::parse_exif);
            let tiff_meta = TiffMetadata {
                icc: meta.icc.as_deref(),
                xmp: meta.xmp.as_deref(),
                exif: exif.as_ref(),
            };
            out = tiff_codec::encode(image, &tiff_meta, options.tiff_compression)
                .map_err(encode_error)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::tests::exif_with_orientation;
    use crate::{decode_bytes, test_images};

    fn gradient_source(alpha: bool) -> SaveSource {
        let mut rgba = test_images::gradient(48, 32);
        if !alpha {
            rgba.chunks_mut(4).for_each(|p| p[3] = 255);
        }
        SaveSource::from_rgba(&DecodedImage::new(48, 32, rgba)).unwrap()
    }

    fn all_options() -> Vec<SaveOptions> {
        let mut list = Vec::new();
        for format in
            [SaveFormat::Jpeg, SaveFormat::Png, SaveFormat::Gif, SaveFormat::WebP, SaveFormat::Tiff]
        {
            list.push(SaveOptions::new(format));
        }
        list.push(SaveOptions { webp_lossless: true, ..SaveOptions::new(SaveFormat::WebP) });
        for c in [TiffCompression::Zip, TiffCompression::None] {
            list.push(SaveOptions { tiff_compression: c, ..SaveOptions::new(SaveFormat::Tiff) });
        }
        list
    }

    fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
        let total: u64 = a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
        total as f64 / a.len() as f64
    }

    /// Spec 9.2: one decode/encode round trip per supported extension.
    #[test]
    fn round_trip_every_save_format() {
        for alpha in [false, true] {
            let source = gradient_source(alpha);
            let original = source.image.to_rgba8().into_raw();
            for options in all_options() {
                let bytes = encode(&source, &options).unwrap();
                let back = decode_bytes(&bytes, None, crate::default_limits())
                    .unwrap_or_else(|e| panic!("{options:?}: {e}"));
                let img = back.first();
                assert_eq!((img.width, img.height), (48, 32), "{options:?}");
                let exact = matches!(options.format, SaveFormat::Png | SaveFormat::Tiff)
                    || (options.format == SaveFormat::WebP && options.webp_lossless);
                let lossy_alpha = matches!(options.format, SaveFormat::Jpeg | SaveFormat::Gif);
                if exact {
                    assert_eq!(img.pixels, original, "{options:?} alpha {alpha}");
                } else if !(alpha && lossy_alpha) {
                    let d = mean_difference(&img.pixels, &original);
                    assert!(d < 6.0, "{options:?} alpha {alpha}: mean difference {d}");
                }
            }
        }
    }

    #[test]
    fn jpeg_quality_changes_the_file_size() {
        let source = gradient_source(false);
        let low = encode(
            &source,
            &SaveOptions { jpeg_quality: 10, ..SaveOptions::new(SaveFormat::Jpeg) },
        );
        let high = encode(
            &source,
            &SaveOptions { jpeg_quality: 100, ..SaveOptions::new(SaveFormat::Jpeg) },
        );
        assert!(low.unwrap().len() < high.unwrap().len());
    }

    #[test]
    fn transparency_is_laid_over_white_for_jpeg() {
        let clear = DecodedImage::new(2, 2, vec![0; 16]);
        let source = SaveSource::from_rgba(&clear).unwrap();
        let bytes = encode(&source, &SaveOptions::new(SaveFormat::Jpeg)).unwrap();
        let back = decode_bytes(&bytes, None, crate::default_limits()).unwrap();
        assert!(back.first().pixels.iter().all(|&v| v > 250));
    }

    #[test]
    fn metadata_is_kept_in_every_format_that_can_hold_it() {
        let mut source = gradient_source(false);
        source.metadata = Metadata {
            icc: Some(lcms_free_srgb_profile()),
            exif: Some(exif_with_orientation(1)),
            xmp: Some(b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">rgview</x:xmpmeta>".to_vec()),
        };
        for format in [SaveFormat::Jpeg, SaveFormat::Png, SaveFormat::WebP, SaveFormat::Tiff] {
            for lossless in [false, true] {
                if lossless && format != SaveFormat::WebP {
                    continue;
                }
                let options = SaveOptions { webp_lossless: lossless, ..SaveOptions::new(format) };
                let bytes = encode(&source, &options).unwrap();
                let f = Format::sniff(&bytes).unwrap();
                let meta = metadata::read(&bytes, f);
                assert_eq!(meta.icc, source.metadata.icc, "{options:?} ICC");
                assert_eq!(meta.xmp, source.metadata.xmp, "{options:?} XMP");
                let exif = metadata::parse_exif(meta.exif.as_deref().expect("EXIF kept"))
                    .unwrap_or_else(|| panic!("{options:?}: EXIF unreadable"));
                let date = exif.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY);
                assert!(date.is_some(), "{options:?}: date taken lost");
                let make = exif.get_field(exif::Tag::Make, exif::In::PRIMARY);
                assert!(make.is_some(), "{options:?}: camera make lost");
            }
        }
    }

    #[test]
    fn date_taken_survives_a_save_to_disk() {
        let dir = std::env::temp_dir().join(format!("rgview-test-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut source = gradient_source(false);
        source.metadata.exif = Some(exif_with_orientation(1));
        for name in ["a.jpg", "a.png", "a.webp", "a.tif"] {
            let path = dir.join(name);
            let format = SaveFormat::from_path(&path).unwrap();
            save(&source, &path, &SaveOptions::new(format)).unwrap();
            let date = crate::read_date_taken(&path);
            assert_eq!(date.map(|d| d.year), Some(2024), "{name}");
            // And Save As from that file keeps it again.
            let again = load_for_saving(&path, 0).unwrap();
            assert!(again.metadata.exif.is_some(), "{name}");
        }
        assert!(!temp_path(&dir.join("a.jpg")).exists(), "temporary file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sixteen_bit_png_stays_sixteen_bit() {
        let img = image::ImageBuffer::from_pixel(4, 4, image::Rgb([1000u16, 40000, 65535]));
        let source =
            SaveSource { image: DynamicImage::ImageRgb16(img), metadata: Metadata::default() };
        let bytes = encode(&source, &SaveOptions::new(SaveFormat::Png)).unwrap();
        let (back, _) =
            raster::decode_dynamic(&bytes, Format::Png, &crate::default_limits(), false).unwrap();
        assert_eq!(back.color(), image::ColorType::Rgb16);
        assert_eq!(back.to_rgb16().get_pixel(0, 0).0, [1000, 40000, 65535]);
    }

    #[test]
    fn suggested_extensions_follow_the_spec() {
        let ext = |p: &str| SaveFormat::default_extension_for(Some(Path::new(p)));
        assert_eq!(ext("a.JPEG"), "jpg");
        assert_eq!(ext("a.tif"), "tif");
        assert_eq!(ext("a.tiff"), "tiff");
        assert_eq!(ext("a.svg"), "png");
        assert_eq!(SaveFormat::default_extension_for(None), "png");
        assert_eq!(SaveFormat::from_path(Path::new("x.svg")), None);
        assert_eq!(SaveFormat::from_path(Path::new("x.TIF")), Some(SaveFormat::Tiff));
    }

    #[test]
    fn sizes_beyond_a_format_are_refused_with_a_message() {
        let source = SaveSource {
            image: DynamicImage::ImageLuma8(image::GrayImage::new(16384, 1)),
            metadata: Metadata::default(),
        };
        let r = encode(&source, &SaveOptions::new(SaveFormat::WebP));
        assert!(matches!(r, Err(SaveError::TooLarge { .. })));
    }

    /// Any bytes do as a profile for these tests; they are copied, not interpreted.
    fn lcms_free_srgb_profile() -> Vec<u8> {
        (0..=255u8).cycle().take(3000).collect()
    }
}
