// SPDX-License-Identifier: GPL-3.0-or-later
//! Format tests on the real files in `tests/samples`: each opens as expected, and each saves to
//! every writable format and opens again, keeping the date taken where the format can hold it.

use std::path::{Path, PathBuf};

use crate::{
    DateTaken, Edit, Format, FrameKind, SaveFormat, SaveOptions, decode_file, load_all_for_saving,
    load_for_saving, read_date_taken, save,
};

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/samples").join(name)
}

const GIF: &str = "01 animated.gif";
const SVG: &str = "03 drawing.svg";
const ADOBE_JPEG: &str = "04 adobe rgb arrow up.jpg";
const PNG16: &str = "05 16-bit.png";
const JPEG_2001: &str = "06 taken 2001.jpg";
const WEBP: &str = "07 still.webp";
const SAVED_TIFF: &str = "08 saved arrow up.tif";
const ALL: [&str; 7] = [GIF, SVG, ADOBE_JPEG, PNG16, JPEG_2001, WEBP, SAVED_TIFF];

fn taken(year: u16, month: u8, day: u8) -> Option<(u16, u8, u8)> {
    Some((year, month, day))
}

fn date_of(path: &Path) -> Option<(u16, u8, u8)> {
    read_date_taken(path).map(|d: DateTaken| (d.year, d.month, d.day))
}

#[test]
fn every_sample_opens_as_expected() {
    // (file, format, kind, frames, width, height) as shown, upright.
    let expected = [
        (GIF, Format::Gif, FrameKind::Animation, 12, 240, 160),
        (SVG, Format::Svg, FrameKind::Still, 1, 400, 300),
        (ADOBE_JPEG, Format::Jpeg, FrameKind::Still, 1, 400, 600),
        (PNG16, Format::Png, FrameKind::Still, 1, 512, 256),
        (JPEG_2001, Format::Jpeg, FrameKind::Still, 1, 300, 200),
        (WEBP, Format::WebP, FrameKind::Still, 1, 320, 240),
        (SAVED_TIFF, Format::Tiff, FrameKind::Still, 1, 400, 600),
    ];
    for (name, format, kind, frames, w, h) in expected {
        let p = decode_file(&sample(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(p.format, format, "{name}");
        assert_eq!(p.kind, kind, "{name}");
        assert_eq!(p.frames.len(), frames, "{name}");
        assert_eq!((p.first().width, p.first().height), (w, h), "{name}");
    }
}

#[test]
fn animation_delays_and_vector_are_kept() {
    let gif = decode_file(&sample(GIF)).unwrap();
    assert!(gif.frames.iter().all(|f| f.delay_ms == 80));
    assert_ne!(gif.frames[0].image, gif.frames[6].image);
    let svg = decode_file(&sample(SVG)).unwrap();
    assert!(svg.vector.is_some());
}

#[test]
fn colour_profile_and_dates_are_read() {
    let jpeg = decode_file(&sample(ADOBE_JPEG)).unwrap();
    assert!(jpeg.icc_profile.is_some(), "Adobe RGB profile");
    let tiff = decode_file(&sample(SAVED_TIFF)).unwrap();
    assert_eq!(tiff.icc_profile, jpeg.icc_profile, "profile kept by RGView's own save");
    assert_eq!(date_of(&sample(ADOBE_JPEG)), taken(2019, 6, 1));
    assert_eq!(date_of(&sample(SAVED_TIFF)), taken(2019, 6, 1));
    assert_eq!(date_of(&sample(JPEG_2001)), taken(2001, 1, 1));
    for name in [GIF, SVG, PNG16, WEBP] {
        assert_eq!(date_of(&sample(name)), None, "{name}");
    }
}

#[test]
fn sixteen_bit_png_is_saved_at_sixteen_bits() {
    let source = load_for_saving(&sample(PNG16), 0).unwrap();
    assert_eq!(source.image.color(), image::ColorType::Rgba16);
}

/// Spec 9.2: every sample saved to every writable format opens again, and the date taken
/// survives in the formats that hold EXIF.
#[test]
fn every_sample_saves_to_every_format() {
    let dir = std::env::temp_dir().join(format!("rgview-test-samples-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ALL {
        let src = sample(name);
        for (ext, format) in [
            ("jpg", SaveFormat::Jpeg),
            ("png", SaveFormat::Png),
            ("gif", SaveFormat::Gif),
            ("webp", SaveFormat::WebP),
            ("tif", SaveFormat::Tiff),
        ] {
            // Animations save the frame on screen; use one in the middle.
            let frame = if name == GIF { 5 } else { 0 };
            let source = load_for_saving(&src, frame).unwrap_or_else(|e| panic!("{name}: {e}"));
            let target = dir.join(format!("out.{ext}"));
            save(&source, &target, &SaveOptions::new(format))
                .unwrap_or_else(|e| panic!("{name} as {ext}: {e}"));
            let back =
                decode_file(&target).unwrap_or_else(|e| panic!("{name} as {ext} reopened: {e}"));
            assert_eq!(back.frames.len(), 1, "{name} as {ext}");
            let original = decode_file(&src).unwrap();
            let shown = &original.frames[frame].image;
            assert_eq!(
                (back.first().width, back.first().height),
                (shown.width, shown.height),
                "{name} as {ext}: size, upright"
            );
            if format != SaveFormat::Gif {
                assert_eq!(date_of(&target), date_of(&src), "{name} as {ext}: date taken");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shown_pixels_match_the_picture_on_screen() {
    // The colour picker reads the file's own colours from these; they must line up pixel for
    // pixel with what the viewer decodes (upright, same frame), before colour conversion.
    for name in [ADOBE_JPEG, GIF, PNG16, WEBP, SAVED_TIFF, JPEG_2001, SVG] {
        let src = sample(name);
        let shown = decode_file(&src).unwrap();
        let all = load_all_for_saving(&src).unwrap();
        assert_eq!(all.len(), shown.frames.len(), "{name}: frames");
        for (i, source) in all.into_iter().enumerate() {
            let pixels = source.shown_pixels(&[]);
            let frame = &shown.frames[i].image;
            assert_eq!((pixels.width(), pixels.height()), (frame.width, frame.height), "{name}");
            assert_eq!(pixels.as_raw(), &frame.pixels, "{name} frame {i}");
        }
    }
    // With edits: turned and cropped like the picture on screen.
    let source = load_for_saving(&sample(ADOBE_JPEG), 0).unwrap();
    let pixels = source
        .shown_pixels(&[Edit::RotateLeft, Edit::Crop { x: 10, y: 20, width: 30, height: 40 }]);
    assert_eq!((pixels.width(), pixels.height()), (30, 40));
}

#[test]
fn edits_apply_to_the_upright_picture_when_saving() {
    use crate::metadata;
    // The Adobe RGB JPEG is stored 600 × 400 and shown 400 × 600 (arrow up).
    let source = load_for_saving(&sample(ADOBE_JPEG), 0).unwrap();
    let edits = [Edit::RotateRight, Edit::Crop { x: 0, y: 0, width: 300, height: 100 }];
    let edited = source.edited(&edits);
    assert_eq!((edited.image.width(), edited.image.height()), (300, 100));
    // The orientation tag now says upright, so viewers do not turn it again.
    let exif = metadata::parse_exif(edited.metadata.exif.as_deref().unwrap()).unwrap();
    let o = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY).unwrap();
    assert_eq!(o.value.get_uint(0), Some(1));
    assert!(edited.metadata.icc.is_some(), "profile kept");
    // On screen the same edits give the same size.
    let shown = decode_file(&sample(ADOBE_JPEG)).unwrap();
    let on_screen = crate::apply_edits_rgba(shown.first(), &edits);
    assert_eq!((on_screen.width, on_screen.height), (300, 100));
}

#[test]
fn every_frame_can_be_exported() {
    let frames = crate::load_all_for_saving(&sample(GIF)).unwrap();
    assert_eq!(frames.len(), 12);
    assert_eq!(crate::load_all_for_saving(&sample(JPEG_2001)).unwrap().len(), 1);
}
