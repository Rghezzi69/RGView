// SPDX-License-Identifier: GPL-3.0-or-later
//! Half-size copies of an image (a mipmap pyramid), built on a worker thread after decoding.
//! Zoomed-out views then resample from a copy close to screen size instead of the full image,
//! which keeps very large images fast to view (spec section 8: 100 MP first view within 2 s).
//!
//! A pyramid can start with the full image only ([`Pyramid::single`]), so the first view can be
//! shown straight after decoding, and gain its smaller levels afterwards
//! ([`Pyramid::with_levels`]).

use std::sync::Arc;

use rgview_codecs::DecodedImage;

/// Stop halving once both sides are at most this many pixels.
const SMALLEST_SIDE: u32 = 1024;

/// Rows per parallel chunk when halving; keeps small levels on one thread.
const ROWS_PER_CHUNK: usize = 64;

/// Level 0 is the full image; each further level is half the size of the one before.
#[derive(Debug, Clone)]
pub struct Pyramid {
    levels: Vec<Arc<DecodedImage>>,
    opaque: bool,
}

impl Pyramid {
    /// The full pyramid, all levels built.
    pub fn build(image: DecodedImage) -> Self {
        Self::single(image).with_levels()
    }

    /// Just the full image, without the smaller levels.
    pub fn single(image: DecodedImage) -> Self {
        let opaque = is_opaque(&image.pixels);
        Self { levels: vec![Arc::new(image)], opaque }
    }

    /// This pyramid with all smaller levels built. Level 0 is shared, not copied.
    pub fn with_levels(&self) -> Self {
        let mut levels = vec![self.levels[0].clone()];
        loop {
            let last = levels.last().expect("at least one level");
            if last.width <= SMALLEST_SIDE && last.height <= SMALLEST_SIDE {
                break;
            }
            if last.width < 2 || last.height < 2 {
                break;
            }
            let half = halve(last, self.opaque);
            levels.push(Arc::new(half));
        }
        Self { levels, opaque: self.opaque }
    }

    /// True once every level this image needs has been built.
    pub fn is_complete(&self) -> bool {
        let last = self.levels.last().expect("at least one level");
        (last.width <= SMALLEST_SIDE && last.height <= SMALLEST_SIDE)
            || last.width < 2
            || last.height < 2
    }

    /// True if every pixel is fully opaque (all JPEGs, most PNGs). Rendering can then skip
    /// alpha handling.
    pub fn is_opaque(&self) -> bool {
        self.opaque
    }

    pub fn full(&self) -> &Arc<DecodedImage> {
        &self.levels[0]
    }

    pub fn width(&self) -> u32 {
        self.levels[0].width
    }

    pub fn height(&self) -> u32 {
        self.levels[0].height
    }

    pub fn levels(&self) -> &[Arc<DecodedImage>] {
        &self.levels
    }

    /// Total memory used by all levels, in bytes.
    pub fn byte_size(&self) -> usize {
        self.levels.iter().map(|l| l.byte_size()).sum()
    }

    /// The level to resample from for a zoom: the smallest one that is still at least as
    /// large as the screen image, so it is only ever scaled down by at most half.
    pub fn level_for_zoom(&self, zoom: f64) -> usize {
        if zoom >= 1.0 {
            return 0;
        }
        let ideal = (1.0 / zoom).log2().floor().max(0.0) as usize;
        ideal.min(self.levels.len() - 1)
    }
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

fn is_opaque(pixels: &[u8]) -> bool {
    let check = |chunk: &[u8]| chunk.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let threads = threads();
    if threads == 1 || pixels.len() < 4 * 1024 * 1024 {
        return check(pixels);
    }
    let chunk = pixels.len().div_ceil(threads).next_multiple_of(4);
    std::thread::scope(|scope| {
        let handles: Vec<_> = pixels.chunks(chunk).map(|c| scope.spawn(move || check(c))).collect();
        handles.into_iter().all(|h| h.join().expect("opacity check panicked"))
    })
}

/// Halves an image with a 2×2 box filter, spreading the rows over the CPU cores. In images
/// with transparency, colour is weighted by alpha so transparent pixels do not darken the
/// edges of opaque ones. An odd last row or column is folded into the previous one.
fn halve(src: &DecodedImage, opaque: bool) -> DecodedImage {
    let w = (src.width / 2).max(1) as usize;
    let h = (src.height / 2).max(1) as usize;
    let mut out = vec![0u8; w * h * 4];
    let row_bytes = w * 4;
    let rows_per_chunk = h.div_ceil(threads()).max(ROWS_PER_CHUNK);
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in out.chunks_mut(rows_per_chunk * row_bytes).enumerate() {
            scope.spawn(move || {
                let first_row = chunk_index * rows_per_chunk;
                for (i, row) in chunk.chunks_mut(row_bytes).enumerate() {
                    if opaque {
                        halve_row_opaque(src, first_row + i, row);
                    } else {
                        halve_row(src, first_row + i, row);
                    }
                }
            });
        }
    });
    DecodedImage::new(w as u32, h as u32, out)
}

/// Source rows and columns for output position `i`: `2i` and `2i + 1`, clamped to the edge.
fn pair(i: usize, len: u32) -> (usize, usize) {
    let a = i * 2;
    (a, (a + 1).min(len as usize - 1))
}

fn halve_row_opaque(src: &DecodedImage, y: usize, out: &mut [u8]) {
    let sw = src.width as usize;
    let (y0, y1) = pair(y, src.height);
    let r0 = &src.pixels[y0 * sw * 4..(y0 + 1) * sw * 4];
    let r1 = &src.pixels[y1 * sw * 4..(y1 + 1) * sw * 4];
    for (x, o) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x0, x1) = pair(x, src.width);
        let (a, b) = (x0 * 4, x1 * 4);
        for c in 0..3 {
            let sum = u16::from(r0[a + c])
                + u16::from(r0[b + c])
                + u16::from(r1[a + c])
                + u16::from(r1[b + c]);
            o[c] = ((sum + 2) / 4) as u8;
        }
        o[3] = 255;
    }
}

fn halve_row(src: &DecodedImage, y: usize, out: &mut [u8]) {
    let sw = src.width as usize;
    let (y0, y1) = pair(y, src.height);
    for (x, o) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x0, x1) = pair(x, src.width);
        let mut sum = [0u32; 3];
        let mut alpha = 0u32;
        for (px, py) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let i = (py * sw + px) * 4;
            let a = u32::from(src.pixels[i + 3]);
            for c in 0..3 {
                sum[c] += u32::from(src.pixels[i + c]) * a;
            }
            alpha += a;
        }
        for c in 0..3 {
            // Fully transparent pixels keep colour 0.
            if let Some(v) = (sum[c] + alpha / 2).checked_div(alpha) {
                o[c] = v as u8;
            }
        }
        o[3] = ((alpha + 2) / 4) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> DecodedImage {
        DecodedImage::new(w, h, px.repeat((w * h) as usize))
    }

    fn noise(w: u32, h: u32, alpha: bool) -> DecodedImage {
        let mut seed = 12345u32;
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            for c in 0..4 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let byte = (seed >> 16) as u8;
                v.push(if c == 3 && !alpha { 255 } else { byte });
            }
        }
        DecodedImage::new(w, h, v)
    }

    #[test]
    fn small_image_has_one_level() {
        let p = Pyramid::build(solid(800, 600, [1, 2, 3, 255]));
        assert_eq!(p.levels().len(), 1);
        assert!(p.is_complete());
    }

    #[test]
    fn large_image_halves_down_to_screen_size() {
        let p = Pyramid::build(solid(5000, 3001, [9, 9, 9, 255]));
        let sizes: Vec<(u32, u32)> = p.levels().iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(sizes, vec![(5000, 3001), (2500, 1500), (1250, 750), (625, 375)]);
    }

    #[test]
    fn levels_can_be_added_later() {
        let single = Pyramid::single(solid(3000, 2000, [9, 9, 9, 255]));
        assert_eq!(single.levels().len(), 1);
        assert!(!single.is_complete());
        let full = single.with_levels();
        assert!(full.is_complete());
        assert_eq!(full.levels().len(), 3);
        assert!(Arc::ptr_eq(single.full(), full.full()), "level 0 is shared");
    }

    #[test]
    fn halving_keeps_solid_colour() {
        let half = halve(&solid(6, 6, [10, 200, 30, 255]), true);
        assert!(half.pixels.chunks(4).all(|p| p == [10, 200, 30, 255]));
        let half = halve(&solid(6, 6, [10, 200, 30, 255]), false);
        assert!(half.pixels.chunks(4).all(|p| p == [10, 200, 30, 255]));
    }

    #[test]
    fn opaque_fast_path_matches_the_alpha_weighted_one() {
        // Odd sizes and more rows than one chunk, so edges and chunk joins are covered.
        let img = noise(301, 517, false);
        assert_eq!(halve(&img, true), halve(&img, false));
    }

    #[test]
    fn transparent_pixels_do_not_darken_colour() {
        // One opaque red pixel and three fully transparent black ones.
        let src = DecodedImage::new(2, 2, vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let half = halve(&src, false);
        assert_eq!(&half.pixels[..3], &[255, 0, 0]);
        assert_eq!(half.pixels[3], 64);
    }

    #[test]
    fn opacity_is_detected() {
        assert!(Pyramid::single(noise(64, 64, false)).is_opaque());
        assert!(!Pyramid::single(noise(64, 64, true)).is_opaque());
        // Large enough to be checked in parallel; one transparent pixel at the very end.
        let mut big = solid(1200, 1000, [1, 2, 3, 255]);
        let n = big.pixels.len();
        big.pixels[n - 1] = 254;
        assert!(!Pyramid::single(big).is_opaque());
    }

    #[test]
    fn level_choice() {
        let p = Pyramid::build(solid(8000, 4000, [0, 0, 0, 255]));
        assert_eq!(p.level_for_zoom(2.0), 0);
        assert_eq!(p.level_for_zoom(1.0), 0);
        assert_eq!(p.level_for_zoom(0.6), 0);
        assert_eq!(p.level_for_zoom(0.5), 1);
        assert_eq!(p.level_for_zoom(0.3), 1);
        assert_eq!(p.level_for_zoom(0.2), 2);
        assert_eq!(p.level_for_zoom(0.01), p.levels().len() - 1);
    }
}
