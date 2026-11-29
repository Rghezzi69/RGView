// SPDX-License-Identifier: GPL-3.0-or-later
//! Writes the icon files from the SVGs in `assets/icon`:
//! - `png/rgview-<size>.png` for the installers, the Mac app and Linux, plus
//!   `png/rgview-512@2x.png` (1024 px) for the Mac icon;
//! - `rgview.ico` for `rgview.exe` (16, 20, 24, 32, 40, 48, 64 and 256 px).
//!
//! 16 px and 32 px come from the hand-tuned `rgview-16.svg` and `rgview-32.svg`; every other size
//! comes from `rgview.svg`.

use std::path::{Path, PathBuf};

use resvg::{tiny_skia, usvg};

const PNG_SIZES: [u32; 9] = [16, 24, 32, 48, 64, 128, 256, 512, 1024];
const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

fn source_for(dir: &Path, size: u32) -> PathBuf {
    match size {
        16 => dir.join("rgview-16.svg"),
        32 => dir.join("rgview-32.svg"),
        _ => dir.join("rgview.svg"),
    }
}

fn render(svg: &Path, size: u32) -> Vec<u8> {
    let data = std::fs::read(svg).unwrap_or_else(|e| panic!("{}: {e}", svg.display()));
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default())
        .unwrap_or_else(|e| panic!("{}: {e}", svg.display()));
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("icon size");
    let scale = size as f32 / tree.size().width();
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().expect("PNG encoding")
}

/// An `.ico` holding PNG images (supported by Windows Vista and later at every size).
fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        // 256 is written as 0.
        let side = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon");
    let png_dir = root.join("png");
    std::fs::create_dir_all(&png_dir).expect("create assets/icon/png");
    for size in PNG_SIZES {
        let path = png_dir.join(format!("rgview-{size}.png"));
        std::fs::write(&path, render(&source_for(&root, size), size)).expect("write PNG");
        println!("wrote {}", path.display());
    }
    // The Mac icon (.icns) has no 1024 px standard image, only 512 px at Retina density, which
    // cargo-packager recognises by an "@2x" name.
    let retina = png_dir.join("rgview-512@2x.png");
    std::fs::write(&retina, render(&source_for(&root, 1024), 1024)).expect("write PNG");
    println!("wrote {}", retina.display());
    let images: Vec<(u32, Vec<u8>)> =
        ICO_SIZES.iter().map(|&s| (s, render(&source_for(&root, s), s))).collect();
    let path = root.join("rgview.ico");
    std::fs::write(&path, ico(&images)).expect("write ICO");
    println!("wrote {}", path.display());
}
