// SPDX-License-Identifier: GPL-3.0-or-later
//! JPEG, PNG, GIF and WebP decoding through the `image` crate. Animated GIF and WebP files are
//! decoded frame by frame; each frame comes out as the whole picture at that moment.

use std::io::Cursor;
use std::time::Instant;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::{DecodeError, Format, Frame, FrameKind, MAX_FRAMES_BYTES, Picture, to_rgba};

pub(crate) fn image_format(format: Format) -> ImageFormat {
    match format {
        Format::Jpeg => ImageFormat::Jpeg,
        Format::Png => ImageFormat::Png,
        Format::Gif => ImageFormat::Gif,
        Format::WebP => ImageFormat::WebP,
        Format::Tiff => ImageFormat::Tiff,
        Format::Svg => unreachable!("SVG is not decoded by the image crate"),
    }
}

pub(crate) fn map_error(e: image::ImageError) -> DecodeError {
    match e {
        image::ImageError::Limits(_) => DecodeError::TooLarge,
        image::ImageError::IoError(e) => DecodeError::Io(e),
        image::ImageError::Unsupported(_) => DecodeError::Unsupported,
        other => DecodeError::Invalid(other.to_string().trim().to_owned()),
    }
}

pub(crate) fn decode(
    bytes: &[u8],
    format: Format,
    limits: &Limits,
) -> Result<Picture, DecodeError> {
    match format {
        Format::Gif => decode_gif(bytes, limits),
        Format::WebP => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(map_error)?;
            if decoder.has_animation() {
                decode_animation(decoder, Format::WebP, limits)
            } else {
                decode_still(bytes, format, limits)
            }
        }
        _ => decode_still(bytes, format, limits),
    }
}

/// The full-depth image, upright or as stored, and its colour profile.
pub(crate) fn decode_dynamic(
    bytes: &[u8],
    format: Format,
    limits: &Limits,
    upright: bool,
) -> Result<(DynamicImage, Option<Vec<u8>>), DecodeError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), image_format(format));
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(map_error)?;
    let icc = decoder.icc_profile().ok().flatten();
    let orientation = if upright {
        decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms)
    } else {
        image::metadata::Orientation::NoTransforms
    };
    let mut image = DynamicImage::from_decoder(decoder).map_err(map_error)?;
    image.apply_orientation(orientation);
    Ok((image, icc))
}

fn decode_still(bytes: &[u8], format: Format, limits: &Limits) -> Result<Picture, DecodeError> {
    let start = Instant::now();
    let (image, icc) = decode_dynamic(bytes, format, limits, true)?;
    let decoded_ms = start.elapsed().as_secs_f64() * 1000.0;
    let rgba = to_rgba(image);
    log::debug!(
        "decode timing: {format:?} decode {decoded_ms:.1} ms, convert to RGBA {:.1} ms",
        start.elapsed().as_secs_f64() * 1000.0 - decoded_ms
    );
    Ok(Picture::still(format, rgba, icc))
}

fn decode_gif(bytes: &[u8], limits: &Limits) -> Result<Picture, DecodeError> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(map_error)?;
    decode_animation(decoder, Format::Gif, limits)
}

/// Decodes every frame of an animation. A file with one frame is a still image.
fn decode_animation<'a, D>(
    mut decoder: D,
    format: Format,
    limits: &Limits,
) -> Result<Picture, DecodeError>
where
    D: ImageDecoder + AnimationDecoder<'a>,
{
    decoder.set_limits(limits.clone()).map_err(map_error)?;
    let (width, height) = decoder.dimensions();
    crate::check_size(width, height, limits)?;
    let icc = decoder.icc_profile().ok().flatten();
    let frame_bytes = width as usize * height as usize * 4;
    let max_frames = (MAX_FRAMES_BYTES / frame_bytes.max(1)).max(1);

    let mut frames = Vec::new();
    let mut note = None;
    for frame in decoder.into_frames() {
        let frame = match frame {
            Ok(f) => f,
            // A damaged frame part-way through: keep the frames before it.
            Err(e) if !frames.is_empty() => {
                log::warn!("animation stopped at frame {}: {e}", frames.len() + 1);
                break;
            }
            Err(e) => return Err(map_error(e)),
        };
        if frames.len() == max_frames {
            note = Some(format!(
                "Only the first {max_frames} frames are shown; the animation is too large to \
                 hold in memory."
            ));
            break;
        }
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay_ms = numer.checked_div(denom).unwrap_or(0);
        let buffer = frame.into_buffer();
        let image = crate::DecodedImage::new(buffer.width(), buffer.height(), buffer.into_raw());
        frames.push(Frame { image, delay_ms });
    }
    if frames.is_empty() {
        return Err(DecodeError::Invalid("the file has no frames".into()));
    }
    let kind = if frames.len() > 1 { FrameKind::Animation } else { FrameKind::Still };
    Ok(Picture { format, frames, kind, icc_profile: icc, vector: None, note })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_bytes, default_limits};
    use image::codecs::gif::GifEncoder;
    use image::{Delay, RgbaImage};

    pub(crate) fn animated_gif(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            for i in 0..frames {
                let img = RgbaImage::from_pixel(8, 6, image::Rgba([(i * 60) as u8, 0, 0, 255]));
                let frame = image::Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(70, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn animated_gif_has_every_frame_with_its_delay() {
        let p = decode_bytes(&animated_gif(3), None, default_limits()).unwrap();
        assert_eq!(p.kind, FrameKind::Animation);
        assert_eq!(p.frames.len(), 3);
        assert_eq!(p.frames[1].delay_ms, 70);
        assert_eq!((p.frames[2].image.width, p.frames[2].image.height), (8, 6));
        // Frame colours differ, so the frames are really different pictures.
        assert_ne!(p.frames[0].image.pixels[0], p.frames[2].image.pixels[0]);
    }

    #[test]
    fn one_frame_gif_is_a_still() {
        let p = decode_bytes(&animated_gif(1), None, default_limits()).unwrap();
        assert_eq!(p.kind, FrameKind::Still);
    }

    #[test]
    fn exif_orientation_turns_the_image_upright() {
        // A 4x2 JPEG tagged "rotate 90° clockwise" must come out 2x4.
        let jpeg = crate::test_images::jpeg_bytes(4, 2);
        let exif = crate::metadata::tests::exif_with_orientation(6);
        let tagged = crate::metadata::jpeg_insert_segments(
            &jpeg,
            &[(0xE1, crate::metadata::exif_app1(&exif))],
        )
        .unwrap();
        let p = decode_bytes(&tagged, None, default_limits()).unwrap();
        assert_eq!((p.first().width, p.first().height), (2, 4));
    }
}
