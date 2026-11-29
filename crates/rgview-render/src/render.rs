// SPDX-License-Identifier: GPL-3.0-or-later
//! Renders the visible part of an image at screen resolution (spec section 3.2).
//!
//! The output covers only the part of the viewport the image occupies. It is drawn in 512 px
//! tiles, spread over the CPU cores, each resampled with `fast_image_resize` from the pyramid
//! level closest to the screen size.

use std::sync::atomic::{AtomicUsize, Ordering};

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use crate::pyramid::Pyramid;
use crate::view::{PixelRect, View};

/// Tile size in screen pixels.
pub const TILE_SIZE: u32 = 512;

/// A rendered part of the viewport: 8-bit RGBA with straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub rect: PixelRect,
    pub pixels: Vec<u8>,
}

/// Renders the visible part of `view`. Returns `None` if nothing of the image is visible.
pub fn render(pyramid: &Pyramid, view: &View) -> Option<Rendered> {
    render_with_tile_size(pyramid, view, TILE_SIZE)
}

/// Same as [`render`] with a chosen tile size (used by tests).
pub fn render_with_tile_size(pyramid: &Pyramid, view: &View, tile: u32) -> Option<Rendered> {
    let rect = view.visible_rect()?;
    let level = pyramid.level_for_zoom(view.zoom);
    let src = &pyramid.levels()[level];
    let mut out = vec![0u8; rect.width as usize * rect.height as usize * 4];

    if level == 0 && is_one_to_one(view) {
        copy_one_to_one(src, view, rect, &mut out);
        return Some(Rendered { rect, pixels: out });
    }

    // Image pixels of this level per screen pixel, per axis.
    let sx = f64::from(src.width) / view.image_width / view.zoom;
    let sy = f64::from(src.height) / view.image_height / view.zoom;
    // From the chosen zoom up, pixels are sharp squares (nearest neighbour), which is what a
    // photographer checking focus wants; below it, smooth resampling (spec 4.2).
    let alg = if view.pixelated() {
        ResizeAlg::Nearest
    } else {
        ResizeAlg::Convolution(FilterType::Bilinear)
    };

    let opaque = pyramid.is_opaque();
    let tiles = tile_rects(rect, tile);
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(tiles.len());
    let src_ref = ImageRef::new(src.width, src.height, &src.pixels, PixelType::U8x4)
        .expect("pyramid level has a valid RGBA buffer");

    let results: Vec<Vec<(PixelRect, Vec<u8>)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut resizer = Resizer::new();
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&t) = tiles.get(i) else { break };
                        // The tile's area in this level's pixels.
                        let left = (f64::from(t.x) - view.pan_x) * sx;
                        let top = (f64::from(t.y) - view.pan_y) * sy;
                        let (left, width) = clamp_span(left, f64::from(t.width) * sx, src.width);
                        let (top, height) = clamp_span(top, f64::from(t.height) * sy, src.height);
                        let mut dst = Image::new(t.width, t.height, PixelType::U8x4);
                        let result = if opaque || matches!(alg, ResizeAlg::Nearest) {
                            // No alpha handling needed: resize straight from the level.
                            let options = ResizeOptions::new()
                                .resize_alg(alg)
                                .use_alpha(false)
                                .crop(left, top, width, height);
                            resizer.resize(&src_ref, &mut dst, &options)
                        } else {
                            // fast_image_resize premultiplies the alpha of its whole source
                            // image on every call, so give it only this tile's area.
                            let region = SourceRegion::copy(src, left, top, width, height);
                            let options = ResizeOptions::new().resize_alg(alg).crop(
                                left - f64::from(region.x),
                                top - f64::from(region.y),
                                width,
                                height,
                            );
                            let region_ref = ImageRef::new(
                                region.width,
                                region.height,
                                &region.pixels,
                                PixelType::U8x4,
                            )
                            .expect("region has a valid RGBA buffer");
                            resizer.resize(&region_ref, &mut dst, &options)
                        };
                        if let Err(e) = result {
                            // Leave the tile transparent rather than fail the frame.
                            debug_assert!(false, "resize failed: {e}");
                            continue;
                        }
                        done.push((t, dst.into_vec()));
                    }
                    done
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("render thread panicked")).collect()
    });

    let row_bytes = rect.width as usize * 4;
    for (t, pixels) in results.into_iter().flatten() {
        let tile_row = t.width as usize * 4;
        for row in 0..t.height as usize {
            let dst_y = (t.y - rect.y) as usize + row;
            let dst_x = (t.x - rect.x) as usize * 4;
            let start = dst_y * row_bytes + dst_x;
            out[start..start + tile_row]
                .copy_from_slice(&pixels[row * tile_row..(row + 1) * tile_row]);
        }
    }
    Some(Rendered { rect, pixels: out })
}

/// A small copy of the image whose longer side is at most `max_side` pixels, for the gallery.
pub fn thumbnail(pyramid: &Pyramid, max_side: u32) -> rgview_codecs::DecodedImage {
    // Start from the smallest pyramid level that is still at least `max_side` on its long side.
    let src = pyramid
        .levels()
        .iter()
        .rev()
        .find(|l| l.width.max(l.height) >= max_side)
        .unwrap_or(pyramid.full());
    let scale = (f64::from(max_side) / f64::from(src.width.max(src.height))).min(1.0);
    let w = ((f64::from(src.width) * scale).round() as u32).max(1);
    let h = ((f64::from(src.height) * scale).round() as u32).max(1);
    if w == src.width && h == src.height {
        return (**src).clone();
    }
    let src_ref = ImageRef::new(src.width, src.height, &src.pixels, PixelType::U8x4)
        .expect("pyramid level has a valid RGBA buffer");
    let mut dst = Image::new(w, h, PixelType::U8x4);
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    Resizer::new().resize(&src_ref, &mut dst, &options).expect("valid resize");
    rgview_codecs::DecodedImage::new(w, h, dst.into_vec())
}

fn is_one_to_one(view: &View) -> bool {
    (view.zoom - 1.0).abs() < 1e-9
        && (view.pan_x - view.pan_x.round()).abs() < 1e-6
        && (view.pan_y - view.pan_y.round()).abs() < 1e-6
}

/// 100% with whole-pixel panning: copy pixels straight across, no resampling.
fn copy_one_to_one(
    src: &rgview_codecs::DecodedImage,
    view: &View,
    rect: PixelRect,
    out: &mut [u8],
) {
    let src_x = (f64::from(rect.x) - view.pan_x).round() as usize;
    let src_y = (f64::from(rect.y) - view.pan_y).round() as usize;
    let row_bytes = rect.width as usize * 4;
    let src_stride = src.width as usize * 4;
    for row in 0..rect.height as usize {
        let s = (src_y + row) * src_stride + src_x * 4;
        out[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(&src.pixels[s..s + row_bytes]);
    }
}

/// A copy of part of a pyramid level: the area a tile needs plus a margin for the filter.
struct SourceRegion {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl SourceRegion {
    /// Margin in source pixels. Bilinear filtering reads up to 2 pixels around each sample
    /// when shrinking by up to half, which is all a pyramid level is ever shrunk by.
    const MARGIN: f64 = 4.0;

    fn copy(
        src: &rgview_codecs::DecodedImage,
        left: f64,
        top: f64,
        width: f64,
        height: f64,
    ) -> Self {
        let x0 = (left - Self::MARGIN).floor().max(0.0) as u32;
        let y0 = (top - Self::MARGIN).floor().max(0.0) as u32;
        let x1 = ((left + width + Self::MARGIN).ceil() as u32).min(src.width);
        let y1 = ((top + height + Self::MARGIN).ceil() as u32).min(src.height);
        let (w, h) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
        let stride = src.width as usize * 4;
        let row = w as usize * 4;
        let mut pixels = Vec::with_capacity(row * h as usize);
        for y in y0..y0 + h {
            let start = y as usize * stride + x0 as usize * 4;
            pixels.extend_from_slice(&src.pixels[start..start + row]);
        }
        Self { x: x0, y: y0, width: w, height: h, pixels }
    }
}

/// Keeps a crop span inside the source image; rounding at the edges can overshoot slightly.
fn clamp_span(start: f64, len: f64, limit: u32) -> (f64, f64) {
    let limit = f64::from(limit);
    let start = start.clamp(0.0, limit);
    let end = (start + len).min(limit);
    (start, (end - start).max(1e-3))
}

fn tile_rects(rect: PixelRect, tile: u32) -> Vec<PixelRect> {
    let mut tiles = Vec::new();
    let mut y = rect.y;
    while y < rect.y + rect.height {
        let h = tile.min(rect.y + rect.height - y);
        let mut x = rect.x;
        while x < rect.x + rect.width {
            let w = tile.min(rect.x + rect.width - x);
            tiles.push(PixelRect { x, y, width: w, height: h });
            x += w;
        }
        y += h;
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgview_codecs::DecodedImage;

    fn gradient(w: u32, h: u32) -> DecodedImage {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[
                    (x % 256) as u8,
                    (y % 256) as u8,
                    ((x + y) % 256) as u8,
                    255,
                ]);
            }
        }
        DecodedImage::new(w, h, v)
    }

    #[test]
    fn tiles_cover_the_rect_exactly() {
        let rect = PixelRect { x: 10, y: 20, width: 1100, height: 600 };
        let tiles = tile_rects(rect, 512);
        assert_eq!(tiles.len(), 3 * 2);
        let area: u32 = tiles.iter().map(|t| t.width * t.height).sum();
        assert_eq!(area, 1100 * 600);
    }

    #[test]
    fn one_to_one_copies_pixels_exactly() {
        let img = gradient(300, 200);
        let p = Pyramid::build(img.clone());
        let mut v = View::new(300, 200, 100.0, 50.0);
        v.zoom_to(1.0, None);
        v.pan_x = -40.0;
        v.pan_y = -30.0;
        v.clamp();
        let r = render(&p, &v).unwrap();
        assert_eq!(r.rect, PixelRect { x: 0, y: 0, width: 100, height: 50 });
        // Top-left output pixel is image pixel (40, 30).
        let i = (30 * 300 + 40) * 4;
        assert_eq!(&r.pixels[..4], &img.pixels[i..i + 4]);
    }

    #[test]
    fn tiled_and_untiled_renders_match() {
        let p = Pyramid::build(gradient(3000, 2000));
        for zoom in [0.17, 0.5, 1.3, 3.0] {
            let mut v = View::new(3000, 2000, 1400.0, 900.0);
            v.zoom_to(zoom, None);
            let tiled = render_with_tile_size(&p, &v, 512).unwrap();
            let whole = render_with_tile_size(&p, &v, 100_000).unwrap();
            assert_eq!(tiled.rect, whole.rect);
            let worst =
                tiled.pixels.iter().zip(&whole.pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            // Bilinear tiles may differ by a rounding step at tile seams; nearest is exact.
            assert!(worst <= 3, "zoom {zoom}: difference {worst}");
        }
    }

    #[test]
    fn transparent_images_render_the_same_tiled_and_untiled() {
        let mut img = gradient(2500, 1800);
        for (i, px) in img.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[3] = (i % 251) as u8;
        }
        let p = Pyramid::build(img);
        assert!(!p.is_opaque());
        for zoom in [0.3, 0.8, 1.4] {
            let mut v = View::new(2500, 1800, 1300.0, 900.0);
            v.zoom_to(zoom, None);
            let tiled = render_with_tile_size(&p, &v, 512).unwrap();
            let whole = render_with_tile_size(&p, &v, 100_000).unwrap();
            let worst =
                tiled.pixels.iter().zip(&whole.pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 3, "zoom {zoom}: difference {worst}");
        }
    }

    #[test]
    fn opaque_flag() {
        assert!(Pyramid::build(gradient(10, 10)).is_opaque());
    }

    #[test]
    fn fit_view_of_a_large_image_has_screen_size_output() {
        let p = Pyramid::build(gradient(6000, 4000));
        let mut v = View::new(6000, 4000, 1500.0, 1000.0);
        v.fit();
        let r = render(&p, &v).unwrap();
        assert_eq!((r.rect.width, r.rect.height), (1500, 1000));
        assert_eq!(r.pixels.len(), 1500 * 1000 * 4);
    }

    #[test]
    fn thumbnails_fit_the_requested_size() {
        let p = Pyramid::build(gradient(4000, 1000));
        let t = thumbnail(&p, 192);
        assert_eq!((t.width, t.height), (192, 48));
        let small = Pyramid::build(gradient(100, 50));
        let t = thumbnail(&small, 192);
        assert_eq!((t.width, t.height), (100, 50));
    }

    #[test]
    fn nothing_visible_gives_none() {
        let p = Pyramid::build(gradient(10, 10));
        let mut v = View::new(10, 10, 100.0, 100.0);
        v.pan_x = 500.0; // off-screen, bypassing clamp
        assert!(render(&p, &v).is_none());
    }
}
