// SPDX-License-Identifier: GPL-3.0-or-later
//! Zoom and pan geometry for the viewer canvas.
//!
//! Units: image pixels for the image, physical screen pixels for the viewport. `zoom` is
//! screen pixels per image pixel. `pan` is where the image's top-left corner sits in the
//! viewport. With free panning off, panning is clamped (PRO-PAN-01): an image larger than the
//! viewport cannot be dragged past its edges, and a smaller one stays centred. With free panning
//! on (the default setting), the image can be dragged until its nearest edge reaches the
//! viewport centre, so any point of it can be brought to the centre (PRO-PAN-02).

/// Smallest and largest zoom (1% to 4,000%).
pub const MIN_ZOOM: f64 = 0.01;
pub const MAX_ZOOM: f64 = 40.0;

/// Zoom levels used by Zoom In / Zoom Out and the mouse wheel.
pub const ZOOM_STEPS: &[f64] = &[
    0.01, 0.02, 0.03, 0.05, 0.07, 0.10, 0.15, 0.20, 0.25, 0.33, 0.50, 0.67, 0.75, 1.0, 1.25, 1.5,
    2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 16.0, 20.0, 25.0, 32.0, 40.0,
];

/// The next zoom step above `zoom`.
pub fn zoom_in_step(zoom: f64) -> f64 {
    ZOOM_STEPS.iter().copied().find(|&z| z > zoom * 1.001).unwrap_or(MAX_ZOOM)
}

/// The next zoom step below `zoom`.
pub fn zoom_out_step(zoom: f64) -> f64 {
    ZOOM_STEPS.iter().rev().copied().find(|&z| z < zoom / 1.001).unwrap_or(MIN_ZOOM)
}

/// An axis-aligned rectangle of whole viewport pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub image_width: f64,
    pub image_height: f64,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    /// Free panning (section 5.1); off gives clamped panning.
    pub free_pan: bool,
    /// Screen pixels per image pixel that count as 100%: 1 for true 1:1 pixels (the
    /// default), or the display scaling when 100% follows it (NFR-DPI-01).
    pub unit: f64,
    /// Zoom, in 100% units, from which pixels are drawn sharp; `None` for never (spec 4.2).
    pub sharp_from: Option<f64>,
}

impl View {
    /// A view of an image at 100%, centred.
    pub fn new(
        image_width: u32,
        image_height: u32,
        viewport_width: f64,
        viewport_height: f64,
    ) -> Self {
        let mut v = View {
            image_width: f64::from(image_width.max(1)),
            image_height: f64::from(image_height.max(1)),
            viewport_width: viewport_width.max(1.0),
            viewport_height: viewport_height.max(1.0),
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            free_pan: false,
            unit: 1.0,
            sharp_from: Some(2.0),
        };
        v.centre();
        v
    }

    /// Sets what 100% means (screen pixels per image pixel), keeping the zoom on screen.
    pub fn set_unit(&mut self, unit: f64) {
        self.unit = unit.max(0.01);
    }

    /// The zoom as the user sees it: 1.0 is 100%.
    pub fn percent_zoom(&self) -> f64 {
        self.zoom / self.unit
    }

    /// Actual size (100%), keeping the point at the centre (PRO-PAN-05).
    pub fn actual_size(&mut self, anchor: Option<(f64, f64)>) {
        self.zoom_to(self.unit, anchor);
    }

    /// One zoom step in or out, in 100% units, keeping `anchor` (or the centre) fixed.
    pub fn zoom_step(&mut self, zoom_in: bool, anchor: Option<(f64, f64)>) {
        let now = self.percent_zoom();
        let next = if zoom_in { zoom_in_step(now) } else { zoom_out_step(now) };
        self.zoom_to(next * self.unit, anchor);
    }

    /// Pixels are drawn as sharp squares at this zoom (spec 4.2).
    pub fn pixelated(&self) -> bool {
        self.sharp_from.is_some_and(|s| self.percent_zoom() >= s * (1.0 - 1e-9))
    }

    /// Turns free panning on or off, then applies the matching limits.
    pub fn set_free_pan(&mut self, on: bool) {
        self.free_pan = on;
        self.clamp();
    }

    /// Pans to the limit in one direction (PRO-PAN-06): with free panning that brings the
    /// image's edge on that side to the viewport centre. `dx`, `dy` are -1, 0 or 1; -1 on x
    /// shows the left edge.
    pub fn pan_to_edge(&mut self, dx: i8, dy: i8) {
        if dx != 0 {
            self.pan_x = if dx < 0 { f64::INFINITY } else { f64::NEG_INFINITY };
        }
        if dy != 0 {
            self.pan_y = if dy < 0 { f64::INFINITY } else { f64::NEG_INFINITY };
        }
        self.clamp();
    }

    /// Zoom that fits the whole image in the viewport. Images smaller than the viewport stay
    /// at 100% rather than being enlarged.
    pub fn fit_zoom(&self) -> f64 {
        let z =
            (self.viewport_width / self.image_width).min(self.viewport_height / self.image_height);
        z.clamp(MIN_ZOOM, self.unit.max(MIN_ZOOM))
    }

    pub fn scaled_width(&self) -> f64 {
        self.image_width * self.zoom
    }

    pub fn scaled_height(&self) -> f64 {
        self.image_height * self.zoom
    }

    /// Fit to window, centred.
    pub fn fit(&mut self) {
        self.zoom = self.fit_zoom();
        self.centre();
    }

    /// Centres the image in the viewport.
    pub fn centre(&mut self) {
        self.pan_x = (self.viewport_width - self.scaled_width()) / 2.0;
        self.pan_y = (self.viewport_height - self.scaled_height()) / 2.0;
        self.clamp();
    }

    /// The image point (in image pixels) under a viewport point.
    pub fn image_point_at(&self, vx: f64, vy: f64) -> (f64, f64) {
        ((vx - self.pan_x) / self.zoom, (vy - self.pan_y) / self.zoom)
    }

    /// Changes the zoom keeping the image point under `anchor` fixed (cursor-anchored zoom,
    /// PRO-PAN-04), or the point at the viewport centre if there is no anchor (PRO-PAN-05).
    /// Clamping then applies, so near an edge the point may move (AT-01).
    pub fn zoom_to(&mut self, zoom: f64, anchor: Option<(f64, f64)>) {
        let (ax, ay) = anchor.unwrap_or((self.viewport_width / 2.0, self.viewport_height / 2.0));
        let (ix, iy) = self.image_point_at(ax, ay);
        self.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan_x = ax - ix * self.zoom;
        self.pan_y = ay - iy * self.zoom;
        self.clamp();
    }

    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        self.pan_x += dx;
        self.pan_y += dy;
        self.clamp();
    }

    /// Keeps the pan within its limits: clamped (PRO-PAN-01) or free (PRO-PAN-02).
    pub fn clamp(&mut self) {
        let axis = if self.free_pan { free_axis } else { clamp_axis };
        self.pan_x = axis(self.pan_x, self.scaled_width(), self.viewport_width);
        self.pan_y = axis(self.pan_y, self.scaled_height(), self.viewport_height);
    }

    /// Resizes the viewport, keeping the image point at the centre where it was.
    pub fn set_viewport(&mut self, width: f64, height: f64) {
        let (cx, cy) = self.relative_centre();
        self.viewport_width = width.max(1.0);
        self.viewport_height = height.max(1.0);
        self.set_relative_centre(cx, cy);
    }

    /// The image point at the viewport centre, as a fraction of the image size (0 to 1).
    pub fn relative_centre(&self) -> (f64, f64) {
        let (ix, iy) = self.image_point_at(self.viewport_width / 2.0, self.viewport_height / 2.0);
        (ix / self.image_width, iy / self.image_height)
    }

    /// Pans so the given fraction of the image is at the viewport centre (then clamps).
    pub fn set_relative_centre(&mut self, rx: f64, ry: f64) {
        self.pan_x = self.viewport_width / 2.0 - rx * self.image_width * self.zoom;
        self.pan_y = self.viewport_height / 2.0 - ry * self.image_height * self.zoom;
        self.clamp();
    }

    /// The part of the viewport the image covers, in whole pixels. `None` if nothing shows.
    pub fn visible_rect(&self) -> Option<PixelRect> {
        let x0 = self.pan_x.max(0.0).round();
        let y0 = self.pan_y.max(0.0).round();
        let x1 = (self.pan_x + self.scaled_width()).min(self.viewport_width).round();
        let y1 = (self.pan_y + self.scaled_height()).min(self.viewport_height).round();
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(PixelRect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }
}

fn clamp_axis(pan: f64, scaled: f64, viewport: f64) -> f64 {
    if scaled <= viewport { (viewport - scaled) / 2.0 } else { pan.clamp(viewport - scaled, 0.0) }
}

/// Free panning: the nearest edge may reach, but not pass, the viewport centre.
fn free_axis(pan: f64, scaled: f64, viewport: f64) -> f64 {
    let centre = viewport / 2.0;
    pan.clamp(centre - scaled, centre)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn fit_shrinks_large_images_and_centres() {
        let mut v = View::new(4000, 3000, 1000.0, 1000.0);
        v.fit();
        assert!(close(v.zoom, 0.25));
        assert!(close(v.pan_x, 0.0));
        assert!(close(v.pan_y, 125.0));
    }

    #[test]
    fn fit_does_not_enlarge_small_images() {
        let mut v = View::new(200, 100, 1000.0, 800.0);
        v.fit();
        assert!(close(v.zoom, 1.0));
        assert!(close(v.pan_x, 400.0));
        assert!(close(v.pan_y, 350.0));
    }

    #[test]
    fn small_image_stays_centred_when_dragged() {
        let mut v = View::new(200, 100, 1000.0, 800.0);
        v.pan_by(300.0, -200.0);
        assert!(close(v.pan_x, 400.0));
        assert!(close(v.pan_y, 350.0));
    }

    #[test]
    fn large_image_cannot_be_dragged_past_its_edges() {
        let mut v = View::new(4000, 3000, 1000.0, 800.0);
        v.pan_by(10_000.0, 10_000.0);
        assert!(close(v.pan_x, 0.0) && close(v.pan_y, 0.0));
        v.pan_by(-100_000.0, -100_000.0);
        assert!(close(v.pan_x, 1000.0 - 4000.0));
        assert!(close(v.pan_y, 800.0 - 3000.0));
    }

    #[test]
    fn cursor_anchored_zoom_keeps_the_point_under_the_cursor() {
        // PRO-PAN-04, away from the edges so clamping does not interfere.
        let mut v = View::new(4000, 3000, 1000.0, 800.0);
        v.fit();
        let cursor = (600.0, 300.0);
        let before = v.image_point_at(cursor.0, cursor.1);
        v.zoom_to(2.0, Some(cursor));
        let after = v.image_point_at(cursor.0, cursor.1);
        assert!(close(before.0, after.0) && close(before.1, after.1), "{before:?} {after:?}");
    }

    #[test]
    fn at01_clamped_zoom_on_the_top_left_corner() {
        // AT-01: free pan off, zoom to 800% with the cursor on the top-left pixel.
        let mut v = View::new(2000, 1500, 1000.0, 800.0);
        v.fit();
        let cursor = (v.pan_x + 0.5 * v.zoom, v.pan_y + 0.5 * v.zoom);
        v.zoom_to(8.0, Some(cursor));
        // The image is clamped: its top-left corner stays within one zoomed pixel of the
        // viewport's top-left corner, never inside the viewport...
        assert!(v.pan_x <= 0.0 && v.pan_x > -8.0, "{}", v.pan_x);
        assert!(v.pan_y <= 0.0 && v.pan_y > -8.0, "{}", v.pan_y);
        // ...and dragging cannot bring the corner to the centre.
        v.pan_by(500.0, 400.0);
        assert!(close(v.pan_x, 0.0) && close(v.pan_y, 0.0));
        let (ix, iy) = v.image_point_at(500.0, 400.0);
        assert!(ix > 1.0 && iy > 1.0);
    }

    fn free(image_width: u32, image_height: u32) -> View {
        let mut v = View::new(image_width, image_height, 1000.0, 800.0);
        v.set_free_pan(true);
        v.fit();
        v
    }

    #[test]
    fn at02_free_pan_zoom_on_the_top_left_corner() {
        // AT-02: free panning on, zoom to 800% with the cursor on the top-left pixel.
        let mut v = free(2000, 1500);
        let cursor = (v.pan_x + 0.5 * v.zoom, v.pan_y + 0.5 * v.zoom);
        let before = v.image_point_at(cursor.0, cursor.1);
        v.zoom_to(8.0, Some(cursor));
        // The corner pixel stays under the cursor (PRO-PAN-04)...
        let after = v.image_point_at(cursor.0, cursor.1);
        assert!(close(before.0, after.0) && close(before.1, after.1), "{before:?} {after:?}");
        // ...and can be dragged to the viewport centre, but no further (PRO-PAN-02).
        v.pan_by(10_000.0, 10_000.0);
        assert!(close(v.pan_x, 500.0) && close(v.pan_y, 400.0));
        let (ix, iy) = v.image_point_at(500.0, 400.0);
        assert!(close(ix, 0.0) && close(iy, 0.0));
    }

    #[test]
    fn free_pan_brings_every_corner_to_the_centre() {
        let mut v = free(2000, 1500);
        v.zoom_to(3.0, None);
        for (dx, dy, corner) in
            [(-1, -1, (0.0, 0.0)), (1, 1, (2000.0, 1500.0)), (1, -1, (2000.0, 0.0))]
        {
            v.pan_to_edge(dx, dy);
            let (ix, iy) = v.image_point_at(500.0, 400.0);
            assert!(close(ix, corner.0) && close(iy, corner.1), "{dx},{dy}: {ix},{iy}");
        }
    }

    #[test]
    fn pan_to_edge_with_clamping_shows_the_edge() {
        // PRO-PAN-06 with free panning off: the edge reaches the viewport edge.
        let mut v = View::new(4000, 3000, 1000.0, 800.0);
        v.pan_to_edge(1, 0);
        assert!(close(v.pan_x, 1000.0 - 4000.0));
        v.pan_to_edge(0, -1);
        assert!(close(v.pan_y, 0.0));
    }

    #[test]
    fn free_pan_moves_small_images_too_and_fit_still_centres() {
        let mut v = free(200, 100);
        assert!(close(v.pan_x, 400.0) && close(v.pan_y, 350.0), "fit centres");
        v.pan_by(10_000.0, 0.0);
        assert!(close(v.pan_x, 500.0), "left edge at the centre");
        // Turning free panning off brings it back to the middle.
        v.set_free_pan(false);
        assert!(close(v.pan_x, 400.0));
    }

    #[test]
    fn hundred_percent_can_follow_display_scaling() {
        // NFR-DPI-01 at 200% display scaling: by default 100% is one image pixel per screen
        // pixel; following the scaling, 100% is two.
        let mut v = View::new(4000, 3000, 2000.0, 1500.0);
        v.actual_size(None);
        assert!(close(v.zoom, 1.0) && close(v.percent_zoom(), 1.0));
        assert!(!v.pixelated());
        v.set_unit(2.0);
        v.actual_size(None);
        assert!(close(v.zoom, 2.0) && close(v.percent_zoom(), 1.0));
        // Pixel-sharp from 200% means 200% as shown, in either meaning.
        assert!(!v.pixelated());
        v.zoom_step(true, None);
        assert!(close(v.percent_zoom(), 1.25));
        v.zoom_to(4.0, None);
        assert!(close(v.percent_zoom(), 2.0) && v.pixelated());
        v.sharp_from = None;
        assert!(!v.pixelated());
        // Small images are not enlarged past 100% when fitted, in either meaning.
        let mut small = View::new(200, 100, 2000.0, 1500.0);
        small.set_unit(2.0);
        small.fit();
        assert!(close(small.percent_zoom(), 1.0));
    }

    #[test]
    fn keyboard_zoom_keeps_the_centre_point() {
        // PRO-PAN-05.
        let mut v = View::new(4000, 3000, 1000.0, 800.0);
        v.zoom_to(1.0, None);
        v.set_relative_centre(0.4, 0.6);
        let before = v.relative_centre();
        v.zoom_to(2.0, None);
        let after = v.relative_centre();
        assert!(close(before.0, after.0) && close(before.1, after.1));
    }

    #[test]
    fn resizing_the_window_keeps_the_centre_point() {
        let mut v = View::new(4000, 3000, 1000.0, 800.0);
        v.zoom_to(1.0, None);
        v.set_relative_centre(0.3, 0.7);
        v.set_viewport(1200.0, 900.0);
        let (cx, cy) = v.relative_centre();
        assert!(close(cx, 0.3) && close(cy, 0.7));
    }

    #[test]
    fn zoom_steps_go_up_and_down() {
        assert!(close(zoom_in_step(1.0), 1.25));
        assert!(close(zoom_out_step(1.0), 0.75));
        assert!(close(zoom_in_step(0.26), 0.33));
        assert!(close(zoom_out_step(0.26), 0.25));
        assert!(close(zoom_in_step(MAX_ZOOM), MAX_ZOOM));
        assert!(close(zoom_out_step(MIN_ZOOM), MIN_ZOOM));
        assert!(ZOOM_STEPS.windows(2).all(|w| w[0] < w[1] - EPS));
    }

    #[test]
    fn visible_rect_is_the_image_inside_the_viewport() {
        let v = View::new(200, 100, 1000.0, 800.0);
        assert_eq!(v.visible_rect(), Some(PixelRect { x: 400, y: 350, width: 200, height: 100 }));
        let mut big = View::new(4000, 3000, 1000.0, 800.0);
        big.zoom_to(1.0, None);
        assert_eq!(big.visible_rect(), Some(PixelRect { x: 0, y: 0, width: 1000, height: 800 }));
    }
}
