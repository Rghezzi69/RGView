// SPDX-License-Identifier: GPL-3.0-or-later
//! The viewer's tools and edits (spec 4.3): rotate, flip, crop and resize as unsaved edits,
//! the crop selection, the colour picker, the checkerboard behind transparency, the Frames
//! panel, and the file list changes that Delete and the slideshow need.
//!
//! Edits run on a worker thread, one at a time, on every frame of the picture on screen. The
//! file's own pixels are edited again at full quality only when saving or copying.

use std::collections::VecDeque;

use rgview_core::colour_text;
use rgview_core::command::CheckerboardMode;
use rgview_core::loader::LoadedFrame;

use super::*;

/// What a press and drag on the image does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerMode {
    /// Move the image (normal viewing).
    #[default]
    Pan,
    /// Draw or move the crop selection.
    Crop,
    /// Read the colour under the pointer.
    Pick,
}

/// A rectangle in pixels of the picture on screen (with its edits).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
}

enum Drag {
    /// Drawing a new selection from this corner.
    New { ax: f64, ay: f64 },
    /// Moving the selection; the pointer's offset from its top-left corner.
    Move { dx: f64, dy: f64 },
}

enum EditJob {
    /// Apply one more edit to the picture on screen.
    Add(Edit),
    /// The picture was loaded again (colours changed): apply all edits to it.
    Rebuild,
}

#[derive(Default)]
pub(super) struct ToolsState {
    pub(super) pointer: PointerMode,
    selection: Option<Rect>,
    drag: Option<Drag>,
    /// Crop aspect ratio, width over height; `None` for free.
    aspect: Option<f64>,
    /// The picked colour as the file holds it (what Copy copies).
    picked: Option<[u8; 4]>,
    /// The picked colour stays until the next click.
    picked_fixed: bool,
    /// The picked point in picture pixels, shown again when the file's colours arrive.
    pick_point: Option<(u32, u32)>,
    /// The colour picker's copy of the file's own pixels.
    file_colours: Option<FileColours>,
    checkerboard: CheckerboardMode,
    edit_queue: VecDeque<EditJob>,
    edit_busy: bool,
    /// Changes when the image on screen is left, so edits still running are dropped.
    edit_token: u64,
}

/// The picture on screen in the file's own colours, before colour management, so the colour
/// picker shows the values stored in the file. Read only while the picker is open.
pub(super) struct FileColours {
    /// What the pixels were read for: the image (its edit token) and its edits.
    token: u64,
    edits: Vec<Edit>,
    /// Every frame, upright and with the edits; `None` while reading, empty if it failed.
    frames: Option<Arc<Vec<DecodedImage>>>,
}

/// Reads the file (or the pasted pixels) again in its own colours, for the colour picker.
/// Touches the disk: worker threads only.
fn read_file_colours(
    path: Option<PathBuf>,
    original: Option<Arc<DecodedImage>>,
    edits: &[Edit],
) -> Vec<DecodedImage> {
    let sources = match (path, original) {
        (Some(path), _) => rgview_codecs::load_all_for_saving(&path).unwrap_or_else(|e| {
            log::warn!("colour picker: could not read {}: {e}", path.display());
            Vec::new()
        }),
        (None, Some(original)) => {
            rgview_codecs::SaveSource::from_rgba(&original).into_iter().collect()
        }
        (None, None) => Vec::new(),
    };
    let to_pixels = || {
        sources
            .into_iter()
            .map(|s| {
                let p = s.shown_pixels(edits);
                DecodedImage { width: p.width(), height: p.height(), pixels: p.into_raw() }
            })
            .collect()
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(to_pixels)).unwrap_or_else(|_| {
        log::warn!("colour picker: reading the file's colours failed");
        Vec::new()
    })
}

/// The RGBA value at a pixel.
fn pixel_at(image: &DecodedImage, x: u32, y: u32) -> Option<[u8; 4]> {
    if x >= image.width || y >= image.height {
        return None;
    }
    let i = (y as usize * image.width as usize + x as usize) * 4;
    image.pixels.get(i..i + 4).map(|p| [p[0], p[1], p[2], p[3]])
}

/// The edits applied to every frame of a picture on screen. Worker threads only.
fn edit_loaded(source: &LoadedImage, edits: &[Edit]) -> LoadedImage {
    let frames = source
        .frames
        .iter()
        .map(|f| LoadedFrame {
            pyramid: Arc::new(Pyramid::build(rgview_codecs::apply_edits_rgba(
                f.pyramid.full(),
                edits,
            ))),
            delay_ms: f.delay_ms,
        })
        .collect();
    LoadedImage {
        format: source.format,
        kind: source.kind,
        frames,
        // The drawing no longer matches the edited picture, so zoomed-in SVG is not redrawn.
        vector: None,
        note: None,
    }
}

impl Viewer {
    // ----- State for the app -----------------------------------------------------------

    /// What a press and drag on the image does now.
    pub fn pointer_mode(&self) -> PointerMode {
        self.tools.pointer
    }

    pub fn is_edited(&self) -> bool {
        self.shown.as_ref().is_some_and(Shown::is_edited)
    }

    /// The name of the image on screen.
    pub fn shown_name(&self) -> Option<String> {
        self.shown.as_ref().map(|s| s.name.clone())
    }

    /// The file on screen, if it has one.
    pub fn shown_path(&self) -> Option<PathBuf> {
        self.shown.as_ref().and_then(|s| s.path.clone())
    }

    /// Size of the picture on screen, with its edits.
    pub fn image_size(&self) -> Option<(u32, u32)> {
        self.shown.as_ref().map(|s| (s.pyramid().width(), s.pyramid().height()))
    }

    /// Whether `index` is the image on screen.
    pub fn is_current(&self, index: usize) -> bool {
        self.index == Some(index)
    }

    /// Updates the status bar, title and Frames panel.
    pub fn refresh_status(&self) {
        self.update_status();
    }

    /// Whether moving by `step` images would leave the one on screen.
    pub fn can_step(&self, step: isize) -> bool {
        self.index.is_some_and(|i| {
            let t = i as isize + step;
            t >= 0 && (t as usize) < self.files.len()
        })
    }

    // ----- Edits -----------------------------------------------------------------------

    /// Adds an edit to the picture on screen (unsaved until Save As).
    pub fn apply_edit(&mut self, edit: Edit) {
        let Some(shown) = &mut self.shown else { return };
        shown.edits.push(edit);
        self.tools.selection = None;
        self.tools.edit_queue.push_back(EditJob::Add(edit));
        self.set_status(&text!(invoke_working));
        self.process_edits();
    }

    /// The picture was loaded again with new colours: apply every edit to it.
    pub(super) fn rebuild_edits(&mut self) {
        self.tools.edit_queue.clear();
        self.tools.edit_queue.push_back(EditJob::Rebuild);
        // A job already running works on the old pixels; its result is replaced by this one.
        self.process_edits();
    }

    fn process_edits(&mut self) {
        if self.tools.edit_busy {
            return;
        }
        let Some(shown) = &self.shown else {
            self.tools.edit_queue.clear();
            return;
        };
        let Some(job) = self.tools.edit_queue.pop_front() else { return };
        let (source, edits) = match job {
            EditJob::Add(edit) => (shown.image.clone(), vec![edit]),
            EditJob::Rebuild => (shown.base.clone(), shown.edits.clone()),
        };
        self.tools.edit_busy = true;
        let token = self.tools.edit_token;
        std::thread::Builder::new()
            .name("edit".into())
            .spawn(move || {
                let started = Instant::now();
                let image = Arc::new(edit_loaded(&source, &edits));
                log::debug!("edit {edits:?} took {} ms", started.elapsed().as_millis());
                post(move |app| app.ui.viewer.edit_ready(token, image));
            })
            .expect("failed to start an edit");
    }

    fn edit_ready(&mut self, token: u64, image: Arc<LoadedImage>) {
        if token != self.tools.edit_token {
            return; // the user moved to another image meanwhile
        }
        self.tools.edit_busy = false;
        let Some(shown) = &mut self.shown else { return };
        shown.image = image;
        shown.frame = shown.frame.min(shown.image.frames.len() - 1);
        let (w, h) = (shown.pyramid().width(), shown.pyramid().height());
        let resized = self
            .view
            .is_none_or(|v| v.image_width != f64::from(w) || v.image_height != f64::from(h));
        if resized {
            self.place_view();
        }
        self.new_epoch();
        self.request_render();
        self.update_status();
        self.process_edits();
    }

    /// Leaving the image on screen: its edits, selection and picked colour go with it.
    pub(super) fn leave_image(&mut self) {
        self.tools.edit_token += 1;
        self.tools.edit_queue.clear();
        self.tools.edit_busy = false;
        self.tools.selection = None;
        self.tools.drag = None;
        self.tools.picked = None;
        self.tools.picked_fixed = false;
        self.tools.pick_point = None;
        self.tools.file_colours = None;
        if let Some(shown) = &mut self.shown {
            shown.edits.clear();
            shown.saved_edits = 0;
        }
        if let Some(w) = self.window() {
            w.set_picker_has_colour(false);
        }
        self.update_overlays();
    }

    // ----- Tools -----------------------------------------------------------------------

    /// What pressing and dragging on the image does (set when a tool opens or closes).
    pub fn set_pointer_mode(&mut self, mode: PointerMode) {
        self.tools.pointer = mode;
        self.tools.selection = None;
        self.tools.drag = None;
        self.tools.picked = None;
        self.tools.picked_fixed = false;
        self.tools.pick_point = None;
        if mode == PointerMode::Pick {
            self.want_file_colours();
        } else {
            self.tools.file_colours = None; // the memory is only needed while picking
        }
        if let Some(w) = self.window() {
            w.set_canvas_cursor(i32::from(mode != PointerMode::Pan));
            w.set_picker_has_colour(false);
        }
        self.update_overlays();
    }

    pub fn set_checkerboard(&mut self, mode: CheckerboardMode) {
        self.tools.checkerboard = mode;
        self.update_overlays();
    }

    /// The crop selection as an edit, if there is one.
    pub fn crop_edit(&self) -> Option<Edit> {
        let r = self.tools.selection?;
        Some(Edit::Crop {
            x: r.x.round() as u32,
            y: r.y.round() as u32,
            width: (r.w.round() as u32).max(1),
            height: (r.h.round() as u32).max(1),
        })
    }

    /// The colour the picker shows.
    pub fn picked_colour(&self) -> Option<[u8; 4]> {
        self.tools.picked
    }

    /// Sets the crop aspect ratio (width over height; `None` for free). A selection is
    /// reshaped to it, keeping its centre and its landscape or portrait shape.
    pub fn set_crop_aspect(&mut self, aspect: Option<f64>) {
        self.tools.aspect = aspect;
        let (Some(ratio), Some(r), Some((iw, ih))) =
            (aspect, self.tools.selection, self.image_size())
        else {
            return;
        };
        let (iw, ih) = (f64::from(iw), f64::from(ih));
        let ratio = if r.w >= r.h { ratio } else { 1.0 / ratio };
        let (mut w, mut h) = (r.w, r.w / ratio);
        if h > ih {
            h = ih;
            w = h * ratio;
        }
        if w > iw {
            w = iw;
            h = w / ratio;
        }
        let cx = r.x + r.w / 2.0;
        let cy = r.y + r.h / 2.0;
        let x = (cx - w / 2.0).clamp(0.0, iw - w);
        let y = (cy - h / 2.0).clamp(0.0, ih - h);
        self.tools.selection = Some(Rect { x, y, w, h });
        self.update_overlays();
    }

    /// A point in the window's logical pixels as a picture pixel position, kept inside the
    /// picture.
    fn picture_point(&self, x: f32, y: f32) -> Option<(f64, f64, bool)> {
        let view = self.view?;
        let scale = f64::from(self.scale);
        let px = (f64::from(x) * scale - view.pan_x) / view.zoom;
        let py = (f64::from(y) * scale - view.pan_y) / view.zoom;
        let inside = px >= 0.0 && py >= 0.0 && px < view.image_width && py < view.image_height;
        Some((px.clamp(0.0, view.image_width), py.clamp(0.0, view.image_height), inside))
    }

    pub(super) fn crop_pressed(&mut self, x: f32, y: f32) {
        let Some((px, py, _)) = self.picture_point(x, y) else { return };
        self.tools.drag = match self.tools.selection {
            Some(r) if r.contains(px, py) => Some(Drag::Move { dx: px - r.x, dy: py - r.y }),
            _ => {
                self.tools.selection = None;
                Some(Drag::New { ax: px, ay: py })
            }
        };
        self.update_overlays();
    }

    pub(super) fn crop_dragged(&mut self, x: f32, y: f32) {
        let (Some((px, py, _)), Some(view)) = (self.picture_point(x, y), self.view) else {
            return;
        };
        let (iw, ih) = (view.image_width, view.image_height);
        match self.tools.drag {
            Some(Drag::New { ax, ay }) => {
                self.tools.selection =
                    Some(selection_from(ax, ay, px, py, self.tools.aspect, iw, ih));
            }
            Some(Drag::Move { dx, dy }) => {
                if let Some(r) = &mut self.tools.selection {
                    r.x = (px - dx).clamp(0.0, iw - r.w);
                    r.y = (py - dy).clamp(0.0, ih - r.h);
                }
            }
            None => return,
        }
        self.update_overlays();
    }

    pub(super) fn crop_released(&mut self) {
        self.tools.drag = None;
        if self.tools.selection.is_some_and(|r| r.w < 2.0 || r.h < 2.0) {
            self.tools.selection = None;
        }
        self.update_overlays();
    }

    /// Colour picker: reads the pixel under the pointer. A click keeps the colour until the
    /// next click; moving only updates it while none is kept.
    pub(super) fn pick_at(&mut self, x: f32, y: f32, click: bool) {
        if self.tools.picked_fixed && !click {
            return;
        }
        let Some((px, py, inside)) = self.picture_point(x, y) else { return };
        let Some(shown) = &self.shown else { return };
        if !inside {
            return;
        }
        let full = shown.pyramid().full();
        self.tools.pick_point =
            Some(((px as u32).min(full.width - 1), (py as u32).min(full.height - 1)));
        self.tools.picked_fixed = click;
        self.want_file_colours();
        self.show_picked();
    }

    /// Starts reading the file's own colours for the picker, unless they are read already for
    /// the picture on screen with its current edits.
    fn want_file_colours(&mut self) {
        let Some(shown) = &self.shown else { return };
        let token = self.tools.edit_token;
        if self
            .tools
            .file_colours
            .as_ref()
            .is_some_and(|f| f.token == token && f.edits == shown.edits)
        {
            return;
        }
        let edits = shown.edits.clone();
        let (path, original) = (shown.path.clone(), shown.original.clone());
        self.tools.file_colours = Some(FileColours { token, edits: edits.clone(), frames: None });
        std::thread::Builder::new()
            .name("picker".into())
            .spawn(move || {
                let frames = Arc::new(read_file_colours(path, original, &edits));
                post(move |app| app.ui.viewer.file_colours_ready(token, &edits, frames));
            })
            .expect("failed to start reading colours");
    }

    fn file_colours_ready(&mut self, token: u64, edits: &[Edit], frames: Arc<Vec<DecodedImage>>) {
        let Some(f) = &mut self.tools.file_colours else { return };
        if f.token != token || f.edits != edits {
            return; // read for another picture, or before the latest edit
        }
        f.frames = Some(frames);
        self.show_picked();
    }

    /// Shows the colour at the picked point: the file's own value, and the value on screen as a
    /// second line when colour management changed it. While the file is still being read,
    /// nothing is shown yet.
    fn show_picked(&mut self) {
        let (Some((x, y)), Some(shown)) = (self.tools.pick_point, &self.shown) else { return };
        let Some(screen) = pixel_at(shown.pyramid().full(), x, y) else { return };
        let Some(w) = self.window() else { return };
        let file = match self.tools.file_colours.as_ref().and_then(|f| f.frames.as_ref()) {
            None => {
                // Not read yet: show nothing rather than the screen's values as the file's.
                w.set_picker_has_colour(false);
                return;
            }
            // If reading failed (or the frames do not line up), the screen values are all we have.
            Some(frames) => frames.get(shown.frame).and_then(|f| {
                let size_matches =
                    (f.width, f.height) == (shown.pyramid().width(), shown.pyramid().height());
                if size_matches { pixel_at(f, x, y) } else { None }
            }),
        }
        .unwrap_or(screen);
        self.tools.picked = Some(file);
        let [r, g, b, a] = screen;
        w.set_picker_has_colour(true);
        // The swatch is painted as it looks in the picture on screen.
        w.set_picker_colour(slint::Color::from_argb_u8(a, r, g, b));
        w.set_picker_hex(colour_text::hex(file).into());
        w.set_picker_rgb(colour_text::rgb(file).into());
        w.set_picker_hsl(colour_text::hsl(file).into());
        let differs = screen != file;
        let shown_as = |s: String| if differs { s } else { String::new() };
        w.set_picker_screen_hex(shown_as(colour_text::hex(screen)).into());
        w.set_picker_screen_rgb(shown_as(colour_text::rgb(screen)).into());
        w.set_picker_screen_hsl(shown_as(colour_text::hsl(screen)).into());
    }

    // ----- Overlays --------------------------------------------------------------------

    /// Places the checkerboard and the crop selection for the current view.
    pub(super) fn update_overlays(&self) {
        let Some(w) = self.window() else { return };
        let s = f64::from(self.scale);
        let (vw, vh) = (f64::from(self.viewport_logical.0), f64::from(self.viewport_logical.1));
        let (Some(shown), Some(view)) = (&self.shown, self.view) else {
            w.set_show_checker(false);
            w.set_show_selection(false);
            w.set_crop_has_selection(false);
            w.set_crop_size_text("".into());
            return;
        };

        // Checkerboard, only for images with transparency.
        let mode = self.tools.checkerboard;
        let transparent = !shown.pyramid().is_opaque();
        w.set_show_checker(transparent && mode != CheckerboardMode::None);
        let (x0, y0, x1, y1) = match mode {
            CheckerboardMode::Client => (0.0, 0.0, vw, vh),
            _ => {
                let x = view.pan_x / s;
                let y = view.pan_y / s;
                let (iw, ih) = (view.scaled_width() / s, view.scaled_height() / s);
                (x.max(0.0), y.max(0.0), (x + iw).min(vw), (y + ih).min(vh))
            }
        };
        w.set_checker_x(x0 as f32);
        w.set_checker_y(y0 as f32);
        w.set_checker_width((x1 - x0).max(0.0) as f32);
        w.set_checker_height((y1 - y0).max(0.0) as f32);

        // Crop selection.
        match self.tools.selection {
            Some(r) if self.tools.pointer == PointerMode::Crop => {
                w.set_selection_x(((view.pan_x + r.x * view.zoom) / s) as f32);
                w.set_selection_y(((view.pan_y + r.y * view.zoom) / s) as f32);
                w.set_selection_width((r.w * view.zoom / s) as f32);
                w.set_selection_height((r.h * view.zoom / s) as f32);
                w.set_show_selection(true);
                w.set_crop_has_selection(true);
                w.set_crop_size_text(
                    text!(invoke_selection_size, r.w.round().to_string(), r.h.round().to_string())
                        .into(),
                );
            }
            _ => {
                w.set_show_selection(false);
                w.set_crop_has_selection(false);
                let note = if self.tools.pointer == PointerMode::Crop {
                    text!(invoke_no_selection)
                } else {
                    String::new()
                };
                w.set_crop_size_text(note.into());
            }
        }
    }

    /// The Frames panel's text and buttons.
    pub(super) fn update_frames_panel(&self, w: &MainWindow) {
        let Some(shown) = &self.shown else {
            w.set_frames_text("".into());
            return;
        };
        let count = shown.image.frames.len() as i32;
        let n = shown.frame as i32 + 1;
        let line = match shown.image.kind {
            FrameKind::Still => text!(invoke_only_one_frame),
            FrameKind::Pages => text!(invoke_page_of, n, count),
            FrameKind::Animation => text!(invoke_frame_of, n, count),
        };
        w.set_frames_text(line.into());
        w.set_frames_animated(shown.image.kind == FrameKind::Animation);
        w.set_frames_playing(self.playing);
    }

    // ----- Delete and slideshow --------------------------------------------------------

    /// A file was moved to the Recycle Bin (AT-08): the next image is shown, or the previous
    /// one if it was the last.
    pub fn file_deleted(&mut self, path: &Path) {
        self.loader.invalidate(path);
        self.thumbs.remove(path);
        let Some(pos) = self.files.iter().position(|f| f.path == path) else { return };
        self.files.remove(pos);
        if self.files.is_empty() {
            self.index = None;
            self.requested = None;
            self.leave_image();
            self.clear_image();
            self.show_empty_folder();
        } else {
            self.show_index(pos.min(self.files.len() - 1));
        }
        self.refresh_gallery();
        self.update_status();
    }

    /// Slideshow: the next image, or the first after the last (AT-03). False if there is no
    /// folder list.
    pub fn advance_slideshow(&mut self) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let next = self.index.map_or(0, |i| (i + 1) % self.files.len());
        self.show_index(next);
        true
    }
}

/// A selection from corner (`ax`, `ay`) to the pointer, kept inside the picture and, with an
/// aspect ratio, in that shape (landscape or portrait following the drag).
fn selection_from(
    ax: f64,
    ay: f64,
    px: f64,
    py: f64,
    aspect: Option<f64>,
    iw: f64,
    ih: f64,
) -> Rect {
    let (dx, dy) = (px - ax, py - ay);
    let max_w = if dx >= 0.0 { iw - ax } else { ax };
    let max_h = if dy >= 0.0 { ih - ay } else { ay };
    let (w, h) = match aspect {
        None => (dx.abs().min(max_w), dy.abs().min(max_h)),
        Some(r) => {
            let ratio = if dx.abs() >= dy.abs() { r } else { 1.0 / r };
            let mut w = dx.abs().max(dy.abs() * ratio);
            let mut h = w / ratio;
            if w > max_w {
                w = max_w;
                h = w / ratio;
            }
            if h > max_h {
                h = max_h;
                w = h * ratio;
            }
            (w, h)
        }
    };
    let x = if dx >= 0.0 { ax } else { ax - w };
    let y = if dy >= 0.0 { ay } else { ay - h };
    Rect { x, y, w, h }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_selection_follows_the_drag_either_way() {
        let r = selection_from(100.0, 100.0, 40.0, 160.0, None, 400.0, 300.0);
        assert_eq!(r, Rect { x: 40.0, y: 100.0, w: 60.0, h: 60.0 });
    }

    #[test]
    fn aspect_selection_keeps_its_shape_and_stays_inside() {
        // 3:2 dragged mostly sideways: landscape.
        let r = selection_from(0.0, 0.0, 300.0, 50.0, Some(1.5), 1000.0, 1000.0);
        assert_eq!((r.w, r.h), (300.0, 200.0));
        // Mostly downwards: portrait 2:3.
        let r = selection_from(0.0, 0.0, 50.0, 300.0, Some(1.5), 1000.0, 1000.0);
        assert_eq!((r.w, r.h), (200.0, 300.0));
        // Near the bottom edge the height limits it, and the shape is kept.
        let r = selection_from(0.0, 900.0, 600.0, 950.0, Some(1.5), 1000.0, 1000.0);
        assert_eq!((r.w, r.h), (150.0, 100.0));
        assert!(r.y + r.h <= 1000.0);
    }

    #[test]
    fn edits_apply_to_every_frame() {
        let frame = |v: u8| LoadedFrame {
            pyramid: Arc::new(Pyramid::build(DecodedImage::new(4, 2, vec![v; 32]))),
            delay_ms: 50,
        };
        let source = LoadedImage {
            format: rgview_codecs::Format::Gif,
            kind: FrameKind::Animation,
            frames: vec![frame(1), frame(2)],
            vector: None,
            note: None,
        };
        let out = edit_loaded(&source, &[Edit::RotateRight]);
        assert_eq!(out.frames.len(), 2);
        assert!(out.frames.iter().all(|f| (f.pyramid.width(), f.pyramid.height()) == (2, 4)));
        assert_eq!(out.frames[1].delay_ms, 50);
    }
}
