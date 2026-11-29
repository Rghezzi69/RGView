// SPDX-License-Identifier: GPL-3.0-or-later
//! Printing and Save as PDF (spec 4.3, AT-12; the maintainer's decisions, 2026-11-26): one photo on an
//! A4 page turned to match it (a landscape photo gets a landscape page), fitted inside 10 mm
//! margins and centred. The photo is converted to sRGB from its own profile first, so the page
//! shows the colours the file holds.
//!
//! Everything here decodes, converts or writes files: worker threads only.

use std::path::Path;

use rgview_codecs::{DecodedImage, Edit, Resample, SaveSource};
use rgview_render::colour::{self, ColourTarget};

/// A4 in millimetres (short side, long side).
pub const A4_MM: (f64, f64) = (210.0, 297.0);
/// Margin on every side, in millimetres.
pub const MARGIN_MM: f64 = 10.0;
/// Pixels per inch the PDF keeps at most: more is never visible in print.
pub const PDF_DPI: f64 = 300.0;
/// JPEG quality of the photo inside the PDF (0 to 1).
const PDF_JPEG_QUALITY: f32 = 0.92;

/// Where the photo goes on the page, all in millimetres from the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageLayout {
    pub page_width: f64,
    pub page_height: f64,
    pub landscape: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The A4 layout for a photo of `width` × `height` pixels: page turned to match, the photo as
/// large as fits inside the margins, centred. A square photo gets a portrait page.
pub fn page_layout(width: u32, height: u32) -> PageLayout {
    let landscape = width > height;
    let (page_width, page_height) = if landscape { (A4_MM.1, A4_MM.0) } else { A4_MM };
    let fit_layout =
        fit(width, height, page_width - 2.0 * MARGIN_MM, page_height - 2.0 * MARGIN_MM);
    PageLayout {
        page_width,
        page_height,
        landscape,
        x: (page_width - fit_layout.0) / 2.0,
        y: (page_height - fit_layout.1) / 2.0,
        width: fit_layout.0,
        height: fit_layout.1,
    }
}

/// `width` × `height` scaled to fit inside `box_w` × `box_h`, keeping its shape. Used for the
/// PDF page and for the printer's printable area.
pub fn fit(width: u32, height: u32, box_w: f64, box_h: f64) -> (f64, f64) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (box_w / w).min(box_h / h);
    (w * scale, h * scale)
}

/// The picture to put on paper: upright, with any edits, converted to sRGB 8-bit, transparency
/// laid over white (paper).
pub fn prepare(source: SaveSource) -> DecodedImage {
    let icc = source.metadata.icc.clone();
    let rgba = source.shown_pixels(&[]);
    let (w, h) = rgba.dimensions();
    let mut image = DecodedImage::new(w, h, rgba.into_raw());
    colour::convert(&mut image, icc.as_deref(), &ColourTarget::Srgb);
    for p in image.pixels.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 255 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
    image
}

/// `image` with no more pixels than 300 dpi gives at its size on A4 (more never shows in
/// print), scaled down with Lanczos; a smaller image is returned as it is.
pub fn fit_for_paper(image: &DecodedImage) -> DecodedImage {
    let layout = page_layout(image.width, image.height);
    let max_w = (layout.width / 25.4 * PDF_DPI).round() as u32;
    let max_h = (layout.height / 25.4 * PDF_DPI).round() as u32;
    if image.width <= max_w && image.height <= max_h {
        return image.clone();
    }
    let (w, h) = fit(image.width, image.height, f64::from(max_w), f64::from(max_h));
    let edit = Edit::Resize {
        width: (w.round() as u32).max(1),
        height: (h.round() as u32).max(1),
        resample: Resample::Lanczos,
    };
    rgview_codecs::apply_edits_rgba(image, &[edit])
}

/// Writes `image` (from [`prepare`]) as a one-page A4 PDF at `path`.
pub fn save_pdf(image: &DecodedImage, path: &Path, title: &str) -> std::io::Result<()> {
    let bytes = pdf_bytes(image, title);
    rgview_codecs::write_replacing(path, &bytes)
}

/// The PDF file for `image`.
pub fn pdf_bytes(image: &DecodedImage, title: &str) -> Vec<u8> {
    use printpdf::{
        ImageCompression, ImageOptimizationOptions, Mm, Op, PdfDocument, PdfPage, PdfSaveOptions,
        Pt, RawImage, RawImageData, RawImageFormat, XObjectTransform,
    };

    let layout = page_layout(image.width, image.height);
    // Scaled down here with Lanczos, so the PDF library never has to (it would use nearest
    // neighbour).
    let image = &fit_for_paper(image);
    let rgb: Vec<u8> =
        image.pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();

    let mut doc = PdfDocument::new(title);
    let id = doc.add_image(&RawImage {
        pixels: RawImageData::U8(rgb),
        width: image.width as usize,
        height: image.height as usize,
        data_format: RawImageFormat::RGB8,
        tag: Vec::new(),
    });
    // PDF measures from the bottom-left corner, in points.
    let dpi = f64::from(image.width) / (layout.width / 25.4);
    let bottom = layout.page_height - layout.y - layout.height;
    let place = Op::UseXobject {
        id,
        transform: XObjectTransform {
            translate_x: Some(Pt::from(Mm(layout.x as f32))),
            translate_y: Some(Pt::from(Mm(bottom as f32))),
            dpi: Some(dpi as f32),
            ..Default::default()
        },
    };
    let page =
        PdfPage::new(Mm(layout.page_width as f32), Mm(layout.page_height as f32), vec![place]);
    let options = PdfSaveOptions {
        image_optimization: Some(ImageOptimizationOptions {
            quality: Some(PDF_JPEG_QUALITY),
            // Text that is not a size turns the library's own (nearest-neighbour) shrinking off.
            max_image_size: Some("none".into()),
            format: Some(ImageCompression::Jpeg),
            auto_optimize: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut warnings = Vec::new();
    let bytes = doc.with_pages(vec![page]).save(&options, &mut warnings);
    for w in warnings {
        log::debug!("pdf: {w:?}");
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn landscape_photos_get_landscape_pages_and_fit_the_margins() {
        // AT-12: a 3:2 landscape photo on landscape A4 (297 × 210 mm), 10 mm margins.
        let l = page_layout(6000, 4000);
        assert!(l.landscape);
        assert!(close(l.page_width, 297.0) && close(l.page_height, 210.0));
        // Width-limited: 277 mm wide (297 less two margins), 184.7 mm high, centred.
        assert!(close(l.width, 277.0) && close(l.height, 277.0 / 1.5));
        assert!(close(l.x, 10.0) && close(l.y, (210.0 - 277.0 / 1.5) / 2.0));
        // Nothing is cut off: the photo is inside the margins.
        assert!(l.x >= MARGIN_MM - 1e-9 || l.y >= MARGIN_MM - 1e-9);
        assert!(l.x + l.width <= l.page_width && l.y + l.height <= l.page_height);
    }

    #[test]
    fn portrait_and_square_photos_get_portrait_pages() {
        let p = page_layout(3000, 4500);
        assert!(!p.landscape);
        assert!(close(p.page_width, 210.0) && close(p.page_height, 297.0));
        // Height-limited: 277 mm high, 184.7 mm wide.
        assert!(close(p.height, 277.0) && close(p.width, 277.0 / 1.5));
        let s = page_layout(1000, 1000);
        assert!(!s.landscape && close(s.width, 190.0) && close(s.height, 190.0));
        assert!(close(s.y, (297.0 - 190.0) / 2.0));
    }

    #[test]
    fn the_pdf_is_one_a4_page_with_the_photo() {
        let image = DecodedImage::new(600, 400, vec![128; 600 * 400 * 4]);
        let bytes = pdf_bytes(&image, "test");
        assert!(bytes.starts_with(b"%PDF-"), "not a PDF");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/DCTDecode"), "the photo is JPEG-compressed");
        // Landscape A4 in points: 841.89 × 595.28 (printpdf writes the media box in points).
        assert!(text.contains("841.8") && text.contains("595.2"), "page size");
    }

    #[test]
    fn big_photos_are_stored_at_300_dpi() {
        // 4,000 px across 277 mm is 367 dpi: stored at 300 dpi, 3,272 px wide.
        let image = DecodedImage::new(4000, 2000, vec![200; 4000 * 2000 * 4]);
        let bytes = pdf_bytes(&image, "big");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Width 3272"), "stored width");
        // A small photo is stored as it is.
        let small = DecodedImage::new(600, 400, vec![200; 600 * 400 * 4]);
        assert!(String::from_utf8_lossy(&pdf_bytes(&small, "small")).contains("/Width 600"));
    }
}
