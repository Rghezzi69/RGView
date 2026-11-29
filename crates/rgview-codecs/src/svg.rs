// SPDX-License-Identifier: GPL-3.0-or-later
//! SVG with `resvg` and `usvg`. The drawing is kept after decoding, so zoomed-in views can be
//! drawn again from it and stay sharp at every zoom (spec 4.1).
//!
//! Scripts are never run (resvg has no script engine). External resources are blocked: images
//! may only be embedded as `data:` URLs, and no other file is read. System fonts are used for
//! text.

use std::fmt;
use std::sync::{Arc, OnceLock};

use image::Limits;
use resvg::{tiny_skia, usvg};

use crate::{DecodeError, DecodedImage, Format, Frame, FrameKind, Picture};

/// The longest side the stored picture is drawn at. Larger drawings are scaled down for it;
/// zooming in still draws from the vector data.
const MAX_RASTER_SIDE: f32 = 8192.0;
/// Largest area drawn in one call, in pixels (a little over a 8K screen).
const MAX_RENDER_PIXELS: u64 = 64 * 1024 * 1024;

fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            log::debug!("SVG: {} system font faces loaded", db.len());
            Arc::new(db)
        })
        .clone()
}

/// A parsed SVG drawing.
#[derive(Clone)]
pub struct VectorImage {
    tree: Arc<usvg::Tree>,
    /// Picture pixels per SVG unit.
    scale: f32,
    width: u32,
    height: u32,
}

impl fmt::Debug for VectorImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VectorImage({}x{})", self.width, self.height)
    }
}

impl VectorImage {
    /// Width of the picture this drawing was decoded to, in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Draws part of the picture magnified: output pixel (i, j) shows picture point
    /// (x + i / zoom, y + j / zoom). `None` if the area is empty or too large.
    pub fn render_region(
        &self,
        x: f64,
        y: f64,
        zoom: f64,
        width: u32,
        height: u32,
    ) -> Option<DecodedImage> {
        if u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS {
            return None;
        }
        let s = self.scale * zoom as f32;
        let transform =
            tiny_skia::Transform::from_row(s, 0.0, 0.0, s, (-x * zoom) as f32, (-y * zoom) as f32);
        let tree = &self.tree;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            draw(tree, transform, width, height)
        }))
        .ok()
        .flatten()
    }
}

fn draw(
    tree: &usvg::Tree,
    transform: tiny_skia::Transform,
    width: u32,
    height: u32,
) -> Option<DecodedImage> {
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(tree, transform, &mut pixmap.as_mut());
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        pixels.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    Some(DecodedImage::new(width, height, pixels))
}

pub(crate) fn options() -> usvg::Options<'static> {
    usvg::Options {
        resources_dir: None,
        fontdb: fonts(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            // Anything that is not a data: URL would be a file or a web address.
            resolve_string: Box::new(|href, _| {
                log::info!("SVG: blocked external image {href:?}");
                None
            }),
        },
        ..usvg::Options::default()
    }
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Picture, DecodeError> {
    let tree = usvg::Tree::from_data(bytes, &options()).map_err(|e| match e {
        usvg::Error::ElementsLimitReached => DecodeError::TooLarge,
        other => DecodeError::Invalid(other.to_string()),
    })?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    let scale = if longest > MAX_RASTER_SIDE { MAX_RASTER_SIDE / longest } else { 1.0 };
    let width = (size.width() * scale).round().max(1.0) as u32;
    let height = (size.height() * scale).round().max(1.0) as u32;
    crate::check_size(width, height, limits)?;
    let vector = VectorImage { tree: Arc::new(tree), scale, width, height };
    let image = vector.render_region(0.0, 0.0, 1.0, width, height).ok_or(DecodeError::TooLarge)?;
    Ok(Picture {
        format: Format::Svg,
        frames: vec![Frame { image, delay_ms: 0 }],
        kind: FrameKind::Still,
        icc_profile: None,
        vector: Some(vector),
        note: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_bytes, default_limits};

    const SQUARE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
        <rect x="0" y="0" width="20" height="20" fill="#ff0000"/></svg>"##;

    #[test]
    fn svg_decodes_at_its_own_size() {
        let p = decode_bytes(SQUARE, Some(Format::Svg), default_limits()).unwrap();
        assert_eq!(p.format, Format::Svg);
        let img = p.first();
        assert_eq!((img.width, img.height), (40, 20));
        assert_eq!(&img.pixels[..4], &[255, 0, 0, 255]);
        // The right half is empty: transparent.
        assert_eq!(img.pixels[(30 * 4) + 3], 0);
    }

    #[test]
    fn zoomed_region_is_drawn_from_the_vector() {
        let p = decode_bytes(SQUARE, Some(Format::Svg), default_limits()).unwrap();
        let v = p.vector.unwrap();
        // At 10x, the area from picture x=19 shows the rectangle's edge at output x=10.
        let r = v.render_region(19.0, 0.0, 10.0, 20, 4).unwrap();
        assert_eq!(r.pixels[(5 * 4) + 3], 255);
        assert_eq!(r.pixels[(15 * 4) + 3], 0);
    }

    #[test]
    fn external_images_are_not_loaded() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">
            <image href="C:/Windows/win.ini" width="10" height="10"/>
            <image xlink:href="https://example.com/a.png" width="10" height="10"/></svg>"#;
        let p = decode_bytes(svg, Some(Format::Svg), default_limits()).unwrap();
        assert!(p.first().pixels.chunks(4).all(|px| px[3] == 0));
    }

    #[test]
    fn huge_drawings_are_scaled_down_for_the_stored_picture() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="20"/>"#;
        let p = decode_bytes(svg, Some(Format::Svg), default_limits()).unwrap();
        assert_eq!((p.first().width, p.first().height), (8192, 8));
    }
}
