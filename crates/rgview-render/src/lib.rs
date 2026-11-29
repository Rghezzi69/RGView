// SPDX-License-Identifier: GPL-3.0-or-later
//! Viewer canvas: zoom and pan geometry, the image pyramid, tiled rendering and colour
//! management.

#![forbid(unsafe_code)]

pub mod colour;
pub mod pyramid;
pub mod render;
pub mod view;

pub use pyramid::Pyramid;
pub use render::{Rendered, render};
pub use view::{PixelRect, View};
