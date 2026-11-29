// SPDX-License-Identifier: GPL-3.0-or-later
//! Edits to a picture: rotate, flip, crop and resize (spec 4.3). The same list of edits is applied
//! to the copy on screen and, when saving, to the full-quality copy read again from the file.
//! Edits are described in the picture as shown, that is, turned upright.

use image::DynamicImage;
use image::imageops::FilterType;

use crate::DecodedImage;

/// How Resize computes the new pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Resample {
    /// Lanczos: the sharpest result, best for photos.
    #[default]
    Lanczos,
    Bicubic,
    Bilinear,
    /// Nearest neighbour: keeps hard pixel edges, for pixel art.
    Nearest,
}

impl Resample {
    fn filter(self) -> FilterType {
        match self {
            Resample::Lanczos => FilterType::Lanczos3,
            Resample::Bicubic => FilterType::CatmullRom,
            Resample::Bilinear => FilterType::Triangle,
            Resample::Nearest => FilterType::Nearest,
        }
    }
}

/// One change to the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    RotateLeft,
    RotateRight,
    FlipHorizontal,
    FlipVertical,
    /// Keep this rectangle, in pixels of the picture as it is before this edit.
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Resize {
        width: u32,
        height: u32,
        resample: Resample,
    },
}

impl Edit {
    /// The size after this edit of a picture `width` × `height`.
    pub fn size_after(&self, width: u32, height: u32) -> (u32, u32) {
        match *self {
            Edit::RotateLeft | Edit::RotateRight => (height, width),
            Edit::FlipHorizontal | Edit::FlipVertical => (width, height),
            Edit::Crop { x, y, width: cw, height: ch } => {
                let (_, _, cw, ch) = clamp_rect(x, y, cw, ch, width, height);
                (cw, ch)
            }
            Edit::Resize { width: rw, height: rh, .. } => (rw.max(1), rh.max(1)),
        }
    }
}

/// The size after all the edits.
pub fn edited_size(width: u32, height: u32, edits: &[Edit]) -> (u32, u32) {
    edits.iter().fold((width, height), |(w, h), e| e.size_after(w, h))
}

/// A crop rectangle kept inside the picture and at least one pixel.
fn clamp_rect(x: u32, y: u32, w: u32, h: u32, iw: u32, ih: u32) -> (u32, u32, u32, u32) {
    let x = x.min(iw.saturating_sub(1));
    let y = y.min(ih.saturating_sub(1));
    let w = w.clamp(1, iw - x);
    let h = h.clamp(1, ih - y);
    (x, y, w, h)
}

fn apply_one(image: DynamicImage, edit: &Edit) -> DynamicImage {
    match *edit {
        Edit::RotateLeft => image.rotate270(),
        Edit::RotateRight => image.rotate90(),
        Edit::FlipHorizontal => image.fliph(),
        Edit::FlipVertical => image.flipv(),
        Edit::Crop { x, y, width, height } => {
            let (x, y, w, h) = clamp_rect(x, y, width, height, image.width(), image.height());
            image.crop_imm(x, y, w, h)
        }
        Edit::Resize { width, height, resample } => {
            image.resize_exact(width.max(1), height.max(1), resample.filter())
        }
    }
}

/// Applies the edits in order.
pub fn apply_edits(image: DynamicImage, edits: &[Edit]) -> DynamicImage {
    edits.iter().fold(image, apply_one)
}

/// Applies the edits to an 8-bit RGBA picture.
pub fn apply_edits_rgba(image: &DecodedImage, edits: &[Edit]) -> DecodedImage {
    if edits.is_empty() {
        return image.clone();
    }
    let buffer = image::RgbaImage::from_raw(image.width, image.height, image.pixels.clone())
        .expect("DecodedImage holds a full RGBA buffer");
    let out = apply_edits(DynamicImage::ImageRgba8(buffer), edits).into_rgba8();
    DecodedImage::new(out.width(), out.height(), out.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3 × 2, each pixel's red value is its index.
    fn numbered() -> DecodedImage {
        let pixels = (0..6u8).flat_map(|i| [i, 0, 0, 255]).collect();
        DecodedImage::new(3, 2, pixels)
    }

    fn reds(img: &DecodedImage) -> Vec<u8> {
        img.pixels.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn rotations_and_flips() {
        let img = numbered();
        // 0 1 2
        // 3 4 5
        let right = apply_edits_rgba(&img, &[Edit::RotateRight]);
        assert_eq!((right.width, right.height), (2, 3));
        assert_eq!(reds(&right), [3, 0, 4, 1, 5, 2]);
        let left = apply_edits_rgba(&img, &[Edit::RotateLeft]);
        assert_eq!(reds(&left), [2, 5, 1, 4, 0, 3]);
        assert_eq!(reds(&apply_edits_rgba(&img, &[Edit::FlipHorizontal])), [2, 1, 0, 5, 4, 3]);
        assert_eq!(reds(&apply_edits_rgba(&img, &[Edit::FlipVertical])), [3, 4, 5, 0, 1, 2]);
        let back = apply_edits_rgba(&img, &[Edit::RotateLeft, Edit::RotateRight]);
        assert_eq!(back, img);
    }

    #[test]
    fn crop_keeps_the_rectangle_and_stays_inside() {
        let img = numbered();
        let c = apply_edits_rgba(&img, &[Edit::Crop { x: 1, y: 0, width: 2, height: 2 }]);
        assert_eq!(reds(&c), [1, 2, 4, 5]);
        let over = Edit::Crop { x: 2, y: 1, width: 50, height: 50 };
        assert_eq!(over.size_after(3, 2), (1, 1));
        assert_eq!(reds(&apply_edits_rgba(&img, &[over])), [5]);
    }

    #[test]
    fn sizes_follow_the_edits() {
        let edits = [
            Edit::RotateRight,
            Edit::Crop { x: 0, y: 0, width: 100, height: 50 },
            Edit::Resize { width: 40, height: 20, resample: Resample::Lanczos },
        ];
        assert_eq!(edited_size(600, 400, &edits), (40, 20));
        let img = DecodedImage::new(600, 400, vec![9; 600 * 400 * 4]);
        let out = apply_edits_rgba(&img, &edits);
        assert_eq!((out.width, out.height), (40, 20));
    }

    #[test]
    fn every_resample_method_resizes() {
        let img = DecodedImage::new(8, 8, vec![200; 8 * 8 * 4]);
        for r in [Resample::Lanczos, Resample::Bicubic, Resample::Bilinear, Resample::Nearest] {
            let out = apply_edits_rgba(&img, &[Edit::Resize { width: 4, height: 2, resample: r }]);
            assert_eq!((out.width, out.height), (4, 2));
            assert!(out.pixels.iter().all(|&v| v.abs_diff(200) <= 1), "{r:?}");
        }
    }
}
