// SPDX-License-Identifier: GPL-3.0-or-later
//! Image decoders and encoders for the eight supported file types (spec section 4.1).
//!
//! Every decode runs with limits set (`image::Limits`, and the same sizes for TIFF and SVG) and
//! inside `catch_unwind`, so a malformed file returns an error instead of crashing the app
//! (RUST-05, NFR-SEC-01).
//!
//! Decoding for viewing ([`decode_file`]) gives 8-bit RGBA frames turned upright (EXIF
//! orientation), plus the embedded ICC profile for colour management. Saving ([`save`]) starts
//! again from the file on disk ([`load_for_saving`]) so it keeps the full bit depth, the
//! original orientation and the metadata.

#![forbid(unsafe_code)]

mod edit;
mod metadata;
mod raster;
#[cfg(test)]
mod sample_tests;
mod save;
mod svg;
mod tiff_codec;

use std::fmt;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::time::Instant;

use image::Limits;

pub use edit::{Edit, Resample, apply_edits, apply_edits_rgba, edited_size};
pub use metadata::{DateTaken, Metadata, read_date_taken};
pub use save::{
    SaveError, SaveFormat, SaveOptions, SaveSource, TiffCompression, load_all_for_saving,
    load_for_saving, save, write_replacing,
};
pub use svg::VectorImage;

/// File extensions RGView recognises, lower case, without the dot (FMT-01).
pub const SUPPORTED_EXTENSIONS: &[&str] =
    &["jpg", "jpeg", "png", "gif", "webp", "tiff", "tif", "svg"];

/// Largest width or height accepted. A 50,000 px PNG must open (spec section 8).
pub const MAX_DIMENSION: u32 = 100_000;
/// Largest memory a single decode may allocate.
pub const MAX_ALLOC_BYTES: u64 = 3 * 1024 * 1024 * 1024;
/// Most memory the frames of one animation or the pages of one TIFF may take. Frames past this
/// are left out and the user is told.
pub const MAX_FRAMES_BYTES: usize = 1024 * 1024 * 1024;

/// Whether a path has one of the supported extensions (case-insensitive).
pub fn is_supported(path: &Path) -> bool {
    Format::from_path(path).is_some()
}

/// The file formats RGView reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Jpeg,
    Png,
    Gif,
    WebP,
    Tiff,
    Svg,
}

impl Format {
    /// The format a file's extension names, if it is a supported one.
    pub fn from_path(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "jpg" | "jpeg" => Format::Jpeg,
            "png" => Format::Png,
            "gif" => Format::Gif,
            "webp" => Format::WebP,
            "tif" | "tiff" => Format::Tiff,
            "svg" => Format::Svg,
            _ => return None,
        })
    }

    /// The format of the content, from its first bytes. SVG is text and is not sniffed.
    fn sniff(bytes: &[u8]) -> Option<Format> {
        Some(match bytes {
            [0xFF, 0xD8, 0xFF, ..] => Format::Jpeg,
            [0x89, b'P', b'N', b'G', ..] => Format::Png,
            [b'G', b'I', b'F', b'8', ..] => Format::Gif,
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Format::WebP,
            [b'I', b'I', 42 | 43, 0, ..] | [b'M', b'M', 0, 42 | 43, ..] => Format::Tiff,
            _ => return None,
        })
    }

    /// A short name for the status bar.
    pub fn name(self) -> &'static str {
        match self {
            Format::Jpeg => "JPEG",
            Format::Png => "PNG",
            Format::Gif => "GIF",
            Format::WebP => "WebP",
            Format::Tiff => "TIFF",
            Format::Svg => "SVG",
        }
    }
}

/// A decoded image: 8-bit RGBA, straight (not premultiplied) alpha, rows top to bottom.
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl fmt::Debug for DecodedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DecodedImage({}x{})", self.width, self.height)
    }
}

impl DecodedImage {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        assert_eq!(pixels.len(), width as usize * height as usize * 4, "RGBA buffer size");
        Self { width, height, pixels }
    }

    /// Memory used by the pixels, in bytes.
    pub fn byte_size(&self) -> usize {
        self.pixels.len()
    }
}

/// One frame of an animation, one page of a TIFF, or the only image of a still file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub image: DecodedImage,
    /// How long an animation frame stays on screen, in milliseconds, as stored in the file.
    pub delay_ms: u32,
}

/// What the frames of a [`Picture`] are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// One image.
    Still,
    /// An animated GIF or WebP: the frames play in turn.
    Animation,
    /// A multi-page TIFF: the user steps through the pages.
    Pages,
}

/// A decoded file, ready to view.
#[derive(Debug, Clone)]
pub struct Picture {
    pub format: Format,
    /// At least one.
    pub frames: Vec<Frame>,
    pub kind: FrameKind,
    /// The embedded colour profile, if any; `None` means sRGB.
    pub icc_profile: Option<Vec<u8>>,
    /// SVG only: the drawing, so zoomed-in views can be drawn sharp from it.
    pub vector: Option<VectorImage>,
    /// Something the user should know, such as frames left out because the animation is too
    /// large to hold in memory.
    pub note: Option<String>,
}

impl Picture {
    fn still(format: Format, image: DecodedImage, icc_profile: Option<Vec<u8>>) -> Self {
        Picture {
            format,
            frames: vec![Frame { image, delay_ms: 0 }],
            kind: FrameKind::Still,
            icc_profile,
            vector: None,
            note: None,
        }
    }

    /// The first (or only) frame.
    pub fn first(&self) -> &DecodedImage {
        &self.frames[0].image
    }
}

/// Why an image could not be opened. `Display` gives a short message for the user.
#[derive(Debug)]
pub enum DecodeError {
    /// The extension or the content is not one of the supported formats.
    Unsupported,
    /// The file could not be read.
    Io(io::Error),
    /// The file is damaged or not really an image.
    Invalid(String),
    /// The image is bigger than the limits allow.
    TooLarge,
    /// The decoder crashed; caught by `catch_unwind`.
    Crashed,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Unsupported => write!(f, "This file type is not supported."),
            DecodeError::Io(e) if e.kind() == io::ErrorKind::NotFound => {
                write!(f, "The file no longer exists.")
            }
            DecodeError::Io(e) => write!(f, "The file could not be read ({e})."),
            DecodeError::Invalid(detail) => {
                write!(f, "The file is damaged or is not a valid image ({detail}).")
            }
            DecodeError::TooLarge => write!(f, "The image is too large to open."),
            DecodeError::Crashed => write!(f, "The image could not be decoded."),
        }
    }
}

impl std::error::Error for DecodeError {}

/// What went wrong, without the words: the app shows the message in the user's language
/// (NFR-I18N-01). `detail` texts come from the OS or the decoding library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeProblem {
    Unsupported,
    Gone,
    Unreadable(String),
    Damaged(String),
    TooLarge,
    Crashed,
}

impl DecodeError {
    pub fn problem(&self) -> DecodeProblem {
        match self {
            DecodeError::Unsupported => DecodeProblem::Unsupported,
            DecodeError::Io(e) if e.kind() == io::ErrorKind::NotFound => DecodeProblem::Gone,
            DecodeError::Io(e) => DecodeProblem::Unreadable(e.to_string()),
            DecodeError::Invalid(detail) => DecodeProblem::Damaged(detail.clone()),
            DecodeError::TooLarge => DecodeProblem::TooLarge,
            DecodeError::Crashed => DecodeProblem::Crashed,
        }
    }
}

/// The limits applied to every decode.
pub fn default_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    limits
}

/// Whether `width` × `height` RGBA fits within `limits`.
fn check_size(width: u32, height: u32, limits: &Limits) -> Result<(), DecodeError> {
    let too_wide = limits.max_image_width.is_some_and(|m| width > m);
    let too_tall = limits.max_image_height.is_some_and(|m| height > m);
    let bytes = u64::from(width) * u64::from(height) * 4;
    let too_big = limits.max_alloc.is_some_and(|m| bytes > m);
    if too_wide || too_tall || too_big || width == 0 || height == 0 {
        return Err(if width == 0 || height == 0 {
            DecodeError::Invalid("the image has no pixels".into())
        } else {
            DecodeError::TooLarge
        });
    }
    Ok(())
}

/// Reads and decodes a file. Call from a worker thread, never the UI thread (RUST-03).
pub fn decode_file(path: &Path) -> Result<Picture, DecodeError> {
    let by_extension = Format::from_path(path).ok_or(DecodeError::Unsupported)?;
    let start = Instant::now();
    let bytes = std::fs::read(path).map_err(DecodeError::Io)?;
    let read_ms = start.elapsed().as_secs_f64() * 1000.0;
    let result = decode_bytes(&bytes, Some(by_extension), default_limits());
    log::debug!(
        "decode timing {}: read {read_ms:.1} ms, decode+convert {:.1} ms ({} KB)",
        path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
        start.elapsed().as_secs_f64() * 1000.0 - read_ms,
        bytes.len() / 1024
    );
    result
}

/// Decodes bytes. The format is sniffed from the content; `hint` (from the extension) is used
/// if sniffing fails, so a PNG saved with a `.jpg` name still opens.
pub fn decode_bytes(
    bytes: &[u8],
    hint: Option<Format>,
    limits: Limits,
) -> Result<Picture, DecodeError> {
    guarded(|| decode_inner(bytes, hint, &limits))
}

/// Runs a decoder, turning a panic into [`DecodeError::Crashed`].
fn guarded<T>(f: impl FnOnce() -> Result<T, DecodeError>) -> Result<T, DecodeError> {
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            log::error!("image decoder panicked");
            Err(DecodeError::Crashed)
        }
    }
}

fn decode_inner(
    bytes: &[u8],
    hint: Option<Format>,
    limits: &Limits,
) -> Result<Picture, DecodeError> {
    let format = Format::sniff(bytes).or(hint).ok_or(DecodeError::Unsupported)?;
    match format {
        Format::Jpeg | Format::Png | Format::Gif | Format::WebP => {
            raster::decode(bytes, format, limits)
        }
        Format::Tiff => tiff_codec::decode(bytes, limits),
        Format::Svg => svg::decode(bytes, limits),
    }
}

/// Converts any decoded image to 8-bit RGBA.
fn to_rgba(image: image::DynamicImage) -> DecodedImage {
    let (width, height) = (image.width(), image.height());
    let pixels = match image {
        // JPEGs and RGB PNGs: expand on all cores, which is several times faster than
        // `into_rgba8` on one (45 ms for 24 MP on the test PC).
        image::DynamicImage::ImageRgb8(rgb) => rgb_to_rgba(rgb.as_raw()),
        other => other.into_rgba8().into_raw(),
    };
    DecodedImage { width, height, pixels }
}

/// Pixels per parallel chunk when expanding RGB to RGBA.
const CONVERT_CHUNK_PIXELS: usize = 256 * 1024;

/// Expands packed RGB to RGBA with opaque alpha, using every core for large images.
pub fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let pixels = rgb.len() / 3;
    let mut out = vec![0u8; pixels * 4];
    let expand = |src: &[u8], dst: &mut [u8]| {
        for (s, d) in src.as_chunks::<3>().0.iter().zip(dst.as_chunks_mut::<4>().0) {
            *d = [s[0], s[1], s[2], 255];
        }
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if threads == 1 || pixels <= CONVERT_CHUNK_PIXELS {
        expand(rgb, &mut out);
        return out;
    }
    let chunk = pixels.div_ceil(threads).max(CONVERT_CHUNK_PIXELS);
    std::thread::scope(|scope| {
        for (src, dst) in rgb.chunks(chunk * 3).zip(out.chunks_mut(chunk * 4)) {
            scope.spawn(move || expand(src, dst));
        }
    });
    out
}

#[cfg(test)]
pub(crate) mod test_images {
    //! Small images in every format, for the tests here and in the save module.

    use image::{ImageEncoder, codecs::jpeg::JpegEncoder, codecs::png::PngEncoder};

    pub fn gradient(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 200]);
            }
        }
        v
    }

    pub fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&gradient(w, h), w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    pub fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let rgb: Vec<u8> = gradient(w, h).chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .write_image(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_images::*;
    use super::*;

    #[test]
    fn rgb_expands_to_opaque_rgba() {
        // Large enough to be split over threads, with a size that does not divide evenly.
        let n = CONVERT_CHUNK_PIXELS * 3 + 7;
        let rgb: Vec<u8> = (0..n * 3).map(|i| (i % 251) as u8).collect();
        let rgba = rgb_to_rgba(&rgb);
        assert_eq!(rgba.len(), n * 4);
        for (i, p) in rgba.chunks(4).enumerate() {
            assert_eq!(&p[..3], &rgb[i * 3..i * 3 + 3]);
            assert_eq!(p[3], 255);
        }
        assert_eq!(rgb_to_rgba(&[1, 2, 3]), vec![1, 2, 3, 255]);
    }

    #[test]
    fn supported_extensions_are_case_insensitive() {
        for name in
            ["a/B.JPG", "photo.jpeg", "x.Png", "a.gif", "b.WebP", "c.TIF", "d.tiff", "e.svg"]
        {
            assert!(is_supported(Path::new(name)), "{name}");
        }
        assert!(!is_supported(Path::new("x.gifx")));
        assert!(!is_supported(Path::new("x.bmp")));
        assert!(!is_supported(Path::new("x.svgz")));
        assert!(!is_supported(Path::new("noext")));
    }

    #[test]
    fn decodes_png_with_alpha() {
        let p = decode_bytes(&png_bytes(40, 30), None, default_limits()).unwrap();
        let img = p.first();
        assert_eq!((img.width, img.height), (40, 30));
        assert_eq!(img.pixels.len(), 40 * 30 * 4);
        assert_eq!(img.pixels[3], 200);
        assert_eq!(p.kind, FrameKind::Still);
        assert_eq!(p.format, Format::Png);
    }

    #[test]
    fn decodes_jpeg_as_opaque_rgba() {
        let p = decode_bytes(&jpeg_bytes(64, 48), None, default_limits()).unwrap();
        let img = p.first();
        assert_eq!((img.width, img.height), (64, 48));
        assert!(img.pixels.chunks(4).all(|p| p[3] == 255));
    }

    #[test]
    fn png_named_jpg_still_opens() {
        let p = decode_bytes(&png_bytes(8, 8), Some(Format::Jpeg), default_limits());
        assert!(p.is_ok());
    }

    #[test]
    fn truncated_file_is_an_error_not_a_crash() {
        let bytes = jpeg_bytes(64, 64);
        for len in [0, 10, 100] {
            let r = decode_bytes(&bytes[..len], Some(Format::Jpeg), default_limits());
            assert!(r.is_err(), "length {len} decoded");
        }
        // Like a web browser, the JPEG decoder shows what it has of a half-written file.
        // It must just not crash.
        let _ = decode_bytes(&bytes[..bytes.len() / 2], Some(Format::Jpeg), default_limits());
        let png = png_bytes(64, 64);
        assert!(decode_bytes(&png[..png.len() / 2], None, default_limits()).is_err());
    }

    #[test]
    fn garbage_is_an_error_in_every_format() {
        let junk: Vec<u8> = (0..5000u32).map(|i| (i * 7919 % 251) as u8).collect();
        for f in [Format::Jpeg, Format::Png, Format::Gif, Format::WebP, Format::Tiff, Format::Svg] {
            assert!(decode_bytes(&junk, Some(f), default_limits()).is_err(), "{f:?}");
        }
        // Valid headers followed by junk.
        for header in [&b"GIF89a"[..], b"II*\0", b"MM\0*", b"RIFF\0\0\0\0WEBPVP8 "] {
            let mut bytes = header.to_vec();
            bytes.extend_from_slice(&junk);
            assert!(decode_bytes(&bytes, None, default_limits()).is_err());
        }
    }

    #[test]
    fn limits_are_enforced() {
        let mut small = default_limits();
        small.max_image_width = Some(16);
        let r = decode_bytes(&png_bytes(40, 10), None, small);
        assert!(matches!(r, Err(DecodeError::TooLarge)), "{r:?}");
    }

    #[test]
    fn decode_file_checks_extension_and_existence() {
        assert!(matches!(decode_file(Path::new("x.bmp")), Err(DecodeError::Unsupported)));
        let missing = std::env::temp_dir().join("rgview-definitely-missing.png");
        assert!(matches!(decode_file(&missing), Err(DecodeError::Io(_))));
    }
}
