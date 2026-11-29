// SPDX-License-Identifier: GPL-3.0-or-later
//! The viewer on the UI thread: which files are being browsed, which one is shown, how it is
//! zoomed and panned, animation and page stepping, and the gallery strip.
//!
//! Anything slow runs elsewhere: folder scans on short-lived threads, decoding in the
//! [`Loader`], drawing in the render thread. Results come back through [`crate::app::post`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rgview_codecs::{DecodedImage, FrameKind, VectorImage};
use rgview_core::command::{SortBy, SortOrder, ZoomMode};
use rgview_core::folder::{self, FileEntry};
use rgview_core::loader::{LoadEvent, LoadedImage, Loader};
use rgview_core::settings::WheelAction;
use rgview_render::{Pyramid, View, render};
use slint::{ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::app::{post, show_window, with_app};
use crate::{GalleryItem, MainWindow, ViewTile};

#[path = "viewer_tools.rs"]
mod tools;
#[path = "viewer_watch.rs"]
mod watch;
pub use rgview_codecs::Edit;
pub use tools::PointerMode;

/// Gallery geometry in logical pixels; matches `GalleryMetrics` in main.slint.
const GALLERY_PITCH: f32 = 84.0;
const GALLERY_TILE: f32 = 76.0;
const GALLERY_PADDING: f32 = 10.0;
/// Extra tiles kept loaded either side of the visible ones.
const GALLERY_MARGIN: usize = 3;
/// Thumbnails kept as Slint images; beyond this, those far from view are dropped.
const MAX_GALLERY_IMAGES: usize = 400;
/// Mouse-wheel distance (logical pixels) for one zoom step. One notch of a normal wheel.
const WHEEL_STEP: f32 = 50.0;
/// Images either side of the current one to preload (spec 4.2).
const PRELOAD_EACH_SIDE: usize = 2;
/// At start-up, the longest the window stays hidden waiting for the first image once the folder
/// has been listed (the maintainer's decision, 2026-11-25).
const SHOW_WINDOW_WAIT: Duration = Duration::from_millis(300);
/// Pyramid levels with a side longer than this are uploaded to the graphics card in tiles.
/// 8192 is within every GPU and OpenGL driver RGView supports (the test PC's Intel
/// integrated graphics allow 16384).
const MAX_TEXTURE_SIDE: u32 = 8192;
/// Tile size for levels that need tiling.
const TEXTURE_TILE: u32 = 4096;
/// Each tile also covers this many pixels of the next one, so the softened (anti-aliased)
/// edge of a tile always lies over solid image and no seam shows.
const TEXTURE_OVERLAP: u32 = 2;
/// Animation frames prepared for the graphics card that are kept; beyond this only the
/// current frame's are kept.
const MAX_GPU_FRAMES: usize = 64;

/// How long an animation frame stays on screen. Like web browsers, very short delays (often
/// stored as 0) play at 10 frames a second.
fn frame_delay(delay_ms: u32) -> Duration {
    Duration::from_millis(if delay_ms <= 10 { 100 } else { u64::from(delay_ms) })
}

/// What is on screen.
struct Shown {
    /// `None` for an image pasted from the clipboard (not saved yet).
    path: Option<PathBuf>,
    name: String,
    image: Arc<LoadedImage>,
    /// The frame or page on screen.
    frame: usize,
    file_size: Option<u64>,
    /// Unsaved images: the pixels as pasted, before colour management, for saving.
    original: Option<Arc<DecodedImage>>,
    /// The picture as loaded, before any edits; `image` is with the edits.
    base: Arc<LoadedImage>,
    /// Rotate, flip, crop and resize, in order (spec 4.3).
    edits: Vec<Edit>,
    /// How many of `edits` are in a saved file; more than that means unsaved changes.
    saved_edits: usize,
}

impl Shown {
    fn new(
        path: Option<PathBuf>,
        name: String,
        image: Arc<LoadedImage>,
        file_size: Option<u64>,
        original: Option<Arc<DecodedImage>>,
    ) -> Self {
        Shown {
            path,
            name,
            base: image.clone(),
            image,
            frame: 0,
            file_size,
            original,
            edits: Vec::new(),
            saved_edits: 0,
        }
    }

    fn pyramid(&self) -> &Arc<Pyramid> {
        &self.image.frames[self.frame].pyramid
    }

    fn is_edited(&self) -> bool {
        self.edits.len() != self.saved_edits
    }
}

/// What Save As (and copying) uses (see `app.rs`).
#[derive(Clone)]
pub enum SaveFrom {
    /// The file on disk, read again at full quality; `frame` is the frame or page shown.
    File { path: PathBuf, frame: usize, edits: Vec<Edit> },
    /// An unsaved image's pixels.
    Pixels(Arc<DecodedImage>, Vec<Edit>),
}

impl SaveFrom {
    /// The same picture with one more edit (for example a crop selection).
    pub fn with_edit(mut self, edit: Edit) -> SaveFrom {
        match &mut self {
            SaveFrom::File { edits, .. } | SaveFrom::Pixels(_, edits) => edits.push(edit),
        }
        self
    }

    /// Reads the picture at full quality with its edits. Touches the disk: worker threads only.
    pub fn load(&self) -> Result<rgview_codecs::SaveSource, rgview_codecs::SaveError> {
        let (source, edits) = match self {
            SaveFrom::File { path, frame, edits } => (
                rgview_codecs::load_for_saving(path, *frame)
                    .map_err(rgview_codecs::SaveError::Read)?,
                edits,
            ),
            SaveFrom::Pixels(image, edits) => (
                rgview_codecs::SaveSource::from_rgba(image).ok_or_else(|| {
                    rgview_codecs::SaveError::Encode("the image is damaged".into())
                })?,
                edits,
            ),
        };
        Ok(source.edited(edits))
    }
}

enum Thumb {
    Ready(slint::Image),
    Failed,
}

/// SVG zoomed in on the GPU and OpenGL renderers: the visible part drawn sharp, placed in
/// picture pixels so it moves and scales with the image.
struct Overlay {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

pub struct Viewer {
    window: slint::Weak<MainWindow>,
    loader: Arc<Loader>,
    renderer: RenderThread,
    /// The graphics card scales and moves the image (GPU and OpenGL renderers). Otherwise
    /// (Software), each view is drawn on the CPU by the render thread.
    gpu: bool,
    start: Instant,
    first_image_logged: bool,
    last_decode_ms: u128,

    pub zoom_mode: ZoomMode,
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    pub lock_zoom: bool,
    /// Free panning (section 5.1).
    free_pan: bool,
    /// 100% follows the display scaling (NFR-DPI-01).
    actual_size_follows_scaling: bool,
    /// Zoom (in 100% units) from which pixels are sharp; `None` for never.
    sharp_from: Option<f64>,
    /// The wheel action being accumulated, so a change of modifier starts afresh.
    wheel_action: WheelAction,

    files: Vec<FileEntry>,
    /// The files' dates taken have been read (needed to sort by them).
    dates_read: bool,
    dir: Option<PathBuf>,
    index: Option<usize>,
    list_generation: u64,
    /// A folder list (or an error instead of one) has arrived at least once.
    pub listed: bool,
    requested: Option<PathBuf>,
    shown: Option<Shown>,
    /// Status text when the requested image could not be opened.
    failed: Option<String>,

    /// Animation is playing (animated GIF or WebP).
    playing: bool,
    /// Changes whenever playback restarts or stops, so stale frame timers do nothing.
    animation_token: u64,

    view: Option<View>,
    /// The view is in "fit to window" and should refit when the window size changes.
    fitted: bool,
    viewport_logical: (f32, f32),
    scale: f32,
    drag_last: Option<(f32, f32)>,
    wheel_accumulated: f32,
    render_generation: u64,
    /// Newest render shown so far.
    displayed_generation: u64,
    /// Changes whenever a different image (or none) is shown, or its pixels change.
    image_epoch: u64,
    /// When the user last moved to another image, for the timing log.
    navigation_started: Option<Instant>,
    /// When another image was last shown, for trimming the cache when idle.
    last_navigation: Instant,
    /// When the navigated-to image arrived from the loader, for the timing log.
    image_event_at: Option<Instant>,
    stats: RenderStats,

    /// GPU mode: tiles of each (frame, pyramid level) of the current image that have been
    /// prepared.
    gpu_levels: HashMap<(usize, usize), ModelRc<ViewTile>>,
    /// GPU mode: the (frame, level) being prepared, with its image epoch.
    gpu_requested: Option<(u64, usize, usize)>,
    /// GPU mode: the (frame, level) on screen, with its image epoch.
    gpu_displayed: Option<(u64, usize, usize)>,
    /// GPU mode, SVG: the sharp overlay on screen.
    overlay: Option<Overlay>,
    vector_generation: u64,
    vector_displayed: u64,

    thumbs: HashMap<PathBuf, Thumb>,
    gallery_offset: f32,
    gallery_width: f32,
    gallery_model: Rc<VecModel<GalleryItem>>,

    /// Tools, edits and overlays (see `viewer_tools.rs`).
    tools: tools::ToolsState,
    /// The File Watcher (see `viewer_watch.rs`).
    watch: watch::WatchState,
}

impl Viewer {
    pub fn new(window: &MainWindow, loader: Arc<Loader>, gpu: bool, start: Instant) -> Self {
        let gallery_model = Rc::new(VecModel::default());
        window.set_gallery_items(gallery_model.clone().into());
        window.set_gpu_canvas(gpu);
        Self {
            window: window.as_weak(),
            loader,
            renderer: RenderThread::spawn(),
            gpu,
            start,
            first_image_logged: false,
            last_decode_ms: 0,
            zoom_mode: ZoomMode::Fit,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Ascending,
            lock_zoom: false,
            free_pan: true,
            actual_size_follows_scaling: false,
            sharp_from: Some(2.0),
            wheel_action: WheelAction::Zoom,
            files: Vec::new(),
            dates_read: false,
            dir: None,
            index: None,
            list_generation: 0,
            listed: false,
            requested: None,
            shown: None,
            failed: None,
            playing: false,
            animation_token: 0,
            view: None,
            fitted: true,
            viewport_logical: (1.0, 1.0),
            scale: 1.0,
            drag_last: None,
            wheel_accumulated: 0.0,
            render_generation: 0,
            displayed_generation: 0,
            image_epoch: 0,
            navigation_started: None,
            last_navigation: Instant::now(),
            image_event_at: None,
            stats: RenderStats::new(),
            gpu_levels: HashMap::new(),
            gpu_requested: None,
            gpu_displayed: None,
            overlay: None,
            vector_generation: 0,
            vector_displayed: 0,
            thumbs: HashMap::new(),
            gallery_offset: 0.0,
            gallery_width: 0.0,
            gallery_model,
            tools: tools::ToolsState::default(),
            watch: watch::WatchState::default(),
        }
    }

    /// Switches free panning on or off for the image on screen and the ones after it.
    pub fn set_free_pan(&mut self, on: bool) {
        self.free_pan = on;
        if let Some(view) = &mut self.view {
            view.set_free_pan(on);
            self.request_render();
        }
    }

    fn window(&self) -> Option<MainWindow> {
        self.window.upgrade()
    }

    pub fn loader(&self) -> &Arc<Loader> {
        &self.loader
    }

    pub fn has_list(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn has_image(&self) -> bool {
        self.shown.is_some() && self.view.is_some()
    }

    /// The frame kind and frame count of the image on screen.
    pub fn frames(&self) -> Option<(FrameKind, usize)> {
        self.shown.as_ref().map(|s| (s.image.kind, s.image.frames.len()))
    }

    /// The first frame has been drawn: preloads and thumbnails, held back so they do not slow
    /// the renderer's set-up, may now decode.
    pub fn startup_finished(&self) {
        self.loader.pause_background(false);
    }

    pub fn current_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    // ----- Opening ---------------------------------------------------------------------

    /// Opens files or a folder (command line, drag-and-drop, File → Open, pasted file list).
    /// One folder opens its images; one file opens its folder at that file; several files
    /// are browsed on their own.
    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.list_generation += 1;
        let generation = self.list_generation;
        let (sort_by, sort_order) = (self.sort_by, self.sort_order);
        log::info!("opening {paths:?}");
        self.set_status(&text!(invoke_opening));
        let loader = self.loader.clone();
        std::thread::Builder::new()
            .name("folder-scan".into())
            .spawn(move || {
                let started = Instant::now();
                let listing = list_for(&paths, sort_by, sort_order);
                log::debug!("listed in {} ms", started.elapsed().as_millis());
                // Start decoding the image that will be shown straight away, without waiting
                // for the UI thread, which may still be busy starting the renderer.
                let first = match &listing.select {
                    Some(select) => listing.files.iter().find(|f| &f.path == select),
                    None if listing.error.is_none() => listing.files.first(),
                    None => None,
                };
                if let Some(first) = first {
                    loader.load(&first.path);
                }
                post(move |app| app.ui.viewer.list_ready(generation, listing));
            })
            .expect("failed to start a folder scan");
    }

    fn list_ready(&mut self, generation: u64, listing: Listing) {
        if generation != self.list_generation {
            return;
        }
        self.loader.cancel_all();
        self.thumbs.clear();
        self.files = listing.files;
        self.dates_read = listing.dates_read;
        // At start-up the window waits for the first image, but not for long.
        self.listed = true;
        slint::Timer::single_shot(SHOW_WINDOW_WAIT, show_window);
        self.dir = listing.dir;
        self.index = None;
        log::info!("{} images in the list", self.files.len());
        self.restart_watcher();

        if let Some((name, reason)) = listing.error {
            self.clear_image();
            let reason = reason.unwrap_or_else(|| text!(invoke_file_missing));
            self.show_placeholder(&text!(invoke_cannot_open, name), &reason, true);
        } else if let Some(select) = listing.select {
            match self.files.iter().position(|f| f.path == select) {
                Some(i) => self.show_index(i),
                None => {
                    let name = display_name(&select);
                    self.clear_image();
                    self.show_placeholder(
                        &text!(invoke_cannot_open, name),
                        &text!(invoke_error_unsupported),
                        true,
                    );
                }
            }
        } else if self.files.is_empty() {
            self.clear_image();
            self.show_empty_folder();
        } else {
            self.show_index(0);
        }
        self.scroll_gallery_to_current();
        self.refresh_gallery();
        self.update_status();
    }

    /// Shows an image that has no file, such as one pasted from the clipboard (FMT-04).
    /// `original` is kept for saving; `image` is in display colours.
    pub fn show_unsaved(
        &mut self,
        original: Arc<DecodedImage>,
        image: Arc<LoadedImage>,
        name: &str,
    ) {
        self.list_generation += 1;
        self.loader.cancel_all();
        self.files.clear();
        self.dir = None;
        self.restart_watcher();
        self.index = None;
        self.requested = None;
        self.failed = None;
        self.thumbs.clear();
        self.leave_image();
        self.shown = Some(Shown::new(None, name.into(), image, None, Some(original)));
        self.start_view();
        self.refresh_gallery();
        self.update_status();
    }

    // ----- Navigation ------------------------------------------------------------------

    fn show_index(&mut self, i: usize) {
        let Some(entry) = self.files.get(i) else { return };
        let path = entry.path.clone();
        self.leave_image();
        self.watch.keep_view = false;
        self.index = Some(i);
        self.requested = Some(path.clone());
        self.failed = None;
        self.navigation_started = Some(Instant::now());
        self.last_navigation = Instant::now();
        self.loader.load(&path);
        self.preload_neighbours(i);

        if let Some(w) = self.window() {
            w.set_gallery_current(i as i32);
        }
        self.scroll_gallery_to_current();
        self.update_status();
    }

    /// How long since another image was shown.
    pub fn idle_for(&self) -> Duration {
        self.last_navigation.elapsed()
    }

    /// The photo on screen and the two either side (the preload range, spec 4.2): what the
    /// cache keeps when it is trimmed.
    pub fn neighbour_paths(&self) -> Vec<PathBuf> {
        let Some(i) = self.index.filter(|&i| i < self.files.len()) else { return Vec::new() };
        let first = i.saturating_sub(PRELOAD_EACH_SIDE);
        let last = (i + PRELOAD_EACH_SIDE).min(self.files.len() - 1);
        self.files[first..=last].iter().map(|f| f.path.clone()).collect()
    }

    fn preload_neighbours(&self, i: usize) {
        if self.files.is_empty() {
            return;
        }
        let first = i.saturating_sub(PRELOAD_EACH_SIDE);
        let last = (i + PRELOAD_EACH_SIDE).min(self.files.len() - 1);
        // Nearest first: next, previous, then the second ones.
        let mut order: Vec<usize> = (first..=last).filter(|&j| j != i).collect();
        order.sort_by_key(|&j| (j.abs_diff(i), j < i));
        let neighbours: Vec<PathBuf> = order.iter().map(|&j| self.files[j].path.clone()).collect();
        self.loader.preload(&neighbours);
    }

    /// Moves by `step` images. Stops at the ends of the list (the maintainer's decision, 2026-11-25) and
    /// returns a message to show when it cannot move.
    pub fn step(&mut self, step: isize) -> Option<String> {
        let i = self.index?;
        let target = i as isize + step;
        if target < 0 {
            return Some(text!(invoke_first_image));
        }
        if target as usize >= self.files.len() {
            return Some(text!(invoke_last_image));
        }
        self.show_index(target as usize);
        None
    }

    pub fn first(&mut self) {
        if self.has_list() {
            self.show_index(0);
        }
    }

    pub fn last(&mut self) {
        if self.has_list() {
            self.show_index(self.files.len() - 1);
        }
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Goes to image `number` (1-based). Returns false if out of range.
    pub fn go_to(&mut self, number: usize) -> bool {
        if number == 0 || number > self.files.len() {
            return false;
        }
        self.show_index(number - 1);
        true
    }

    pub fn adjacent_folder(&mut self, forward: bool) {
        let Some(dir) = self.dir.clone() else { return };
        std::thread::spawn(move || {
            let next = folder::adjacent_folder(&dir, forward);
            post(move |app| match next {
                Ok(Some(next)) => app.ui.viewer.open_paths(vec![next]),
                Ok(None) => app.ui.viewer.set_status(&if forward {
                    text!(invoke_no_next_folder)
                } else {
                    text!(invoke_no_previous_folder)
                }),
                Err(e) => {
                    app.ui.viewer.set_status(&text!(invoke_could_not_read_folders, e.to_string()));
                }
            });
        });
    }

    pub fn set_sort(&mut self, by: SortBy, order: SortOrder) {
        self.sort_by = by;
        self.sort_order = order;
        if by == SortBy::DateTaken && !self.dates_read && !self.files.is_empty() {
            // The dates come from each file's EXIF: read them off the UI thread, then sort.
            self.set_status(&text!(invoke_reading_dates));
            let generation = self.list_generation;
            let mut files = self.files.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                folder::read_dates_taken(&mut files);
                log::debug!(
                    "read {} dates taken in {} ms",
                    files.len(),
                    started.elapsed().as_millis()
                );
                post(move |app| app.ui.viewer.dates_ready(generation, files));
            });
            return;
        }
        self.apply_sort();
    }

    fn dates_ready(&mut self, generation: u64, files: Vec<FileEntry>) {
        if generation != self.list_generation || files.len() != self.files.len() {
            return;
        }
        self.files = files;
        self.dates_read = true;
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let current = self.index.map(|i| self.files[i].path.clone());
        folder::sort_files(&mut self.files, self.sort_by, self.sort_order);
        self.index = current.and_then(|p| self.files.iter().position(|f| f.path == p));
        if let (Some(w), Some(i)) = (self.window(), self.index) {
            w.set_gallery_current(i as i32);
        }
        self.scroll_gallery_to_current();
        self.refresh_gallery();
        self.update_status();
    }

    // ----- Frames and pages ------------------------------------------------------------

    /// Moves to the next or previous frame (animations wrap round and pause) or page (stops at
    /// the first and last page). Returns a message to show when it cannot move.
    pub fn step_frame(&mut self, step: isize) -> Option<String> {
        let shown = self.shown.as_ref()?;
        let count = shown.image.frames.len() as isize;
        let current = shown.frame as isize;
        let target = match shown.image.kind {
            FrameKind::Still => return Some(text!(invoke_only_one_frame)),
            FrameKind::Pages => {
                let t = current + step;
                if t < 0 {
                    return Some(text!(invoke_first_page));
                }
                if t >= count {
                    return Some(text!(invoke_last_page));
                }
                t
            }
            FrameKind::Animation => {
                // Stepping pauses the animation, so the frame stays to be looked at.
                self.playing = false;
                self.animation_token += 1;
                (current + step).rem_euclid(count)
            }
        };
        self.show_frame(target as usize);
        None
    }

    /// Pauses or resumes an animation.
    pub fn toggle_animation(&mut self) {
        self.playing = !self.playing;
        self.animation_token += 1;
        if self.playing {
            self.schedule_frame();
        }
        self.update_status();
    }

    /// Starts playing if the image on screen is an animation.
    fn restart_animation(&mut self) {
        self.animation_token += 1;
        self.playing = self
            .shown
            .as_ref()
            .is_some_and(|s| s.image.kind == FrameKind::Animation && s.image.frames.len() > 1);
        if self.playing {
            self.schedule_frame();
        }
    }

    fn schedule_frame(&self) {
        let Some(shown) = &self.shown else { return };
        let delay = frame_delay(shown.image.frames[shown.frame].delay_ms);
        let token = self.animation_token;
        slint::Timer::single_shot(delay, move || {
            with_app(move |app| app.ui.viewer.animation_tick(token));
        });
    }

    fn animation_tick(&mut self, token: u64) {
        if token != self.animation_token || !self.playing {
            return;
        }
        let Some(shown) = &self.shown else { return };
        let next = (shown.frame + 1) % shown.image.frames.len();
        self.show_frame(next);
        self.schedule_frame();
    }

    fn show_frame(&mut self, frame: usize) {
        let Some(shown) = &mut self.shown else { return };
        if frame >= shown.image.frames.len() || frame == shown.frame {
            return;
        }
        shown.frame = frame;
        let (w, h) = (shown.pyramid().width(), shown.pyramid().height());
        let same_size = self
            .view
            .is_some_and(|v| v.image_width == f64::from(w) && v.image_height == f64::from(h));
        if same_size {
            self.request_render();
        } else {
            // TIFF pages can differ in size: set the view up again for this one.
            self.view = None;
            self.place_view();
            self.request_render();
        }
        self.update_status();
    }

    // ----- Loading results -------------------------------------------------------------

    pub fn on_load_event(&mut self, event: LoadEvent) {
        match event {
            LoadEvent::Image { path, result, millis } => self.on_image(path, result, millis),
            LoadEvent::Thumbnail { path, thumbnail } => self.on_thumbnail(path, thumbnail),
        }
    }

    fn on_image(
        &mut self,
        path: PathBuf,
        result: Result<Arc<LoadedImage>, rgview_codecs::DecodeProblem>,
        millis: u128,
    ) {
        if self.requested.as_ref() != Some(&path) {
            return; // the user has moved on
        }
        if let (Ok(image), Some(shown)) = (&result, &mut self.shown)
            && shown.path.as_ref() == Some(&path)
        {
            // The same image can be reported twice: once from the early decode started by the
            // folder scan, and again from the cache when the list arrives.
            if Arc::ptr_eq(image, &shown.base) {
                return;
            }
            let same_shape = image.width() == shown.base.width()
                && image.height() == shown.base.height()
                && image.frames.len() == shown.base.frames.len();
            if same_shape {
                // Either the image on screen with its smaller levels now built, or the same file
                // decoded again (colours changed): keep the view, frame, playback and edits, and
                // draw from the new pixels.
                let same_pixels = Arc::ptr_eq(image.first().full(), shown.base.first().full());
                shown.base = image.clone();
                self.watch.keep_view = false; // the view is kept anyway
                if shown.edits.is_empty() {
                    shown.image = image.clone();
                    if !same_pixels {
                        self.new_epoch();
                    }
                    self.request_render();
                } else if !same_pixels {
                    self.rebuild_edits();
                }
                return;
            }
        }
        if self.navigation_started.is_some() {
            self.image_event_at = Some(Instant::now());
        }
        self.last_decode_ms = millis;
        let entry = self.index.and_then(|i| self.files.get(i));
        let file_size = entry.map(|e| e.size);
        let name = display_name(&path);
        match result {
            Ok(image) => {
                if let Some(note) = image.note.clone() {
                    post(move |app| app.notify(note));
                }
                self.shown = Some(Shown::new(Some(path), name, image, file_size, None));
                self.start_view();
            }
            Err(problem) => {
                self.clear_image();
                let message = crate::app::decode_problem_text(&problem);
                self.show_placeholder(&text!(invoke_cannot_open, name), &message, true);
                self.update_status();
            }
        }
    }

    /// Colour management was switched, or the display profile changed: the loader has dropped
    /// its images, so load the one on screen again (keeping the view) and the gallery.
    pub fn colour_changed(&mut self) {
        self.thumbs.clear();
        let Some(shown) = &self.shown else {
            self.refresh_gallery();
            return;
        };
        match (&shown.path, &shown.original) {
            (Some(path), _) => {
                let path = path.clone();
                self.requested = Some(path.clone());
                self.loader.load(&path);
                if let Some(i) = self.index {
                    self.preload_neighbours(i);
                }
            }
            (None, Some(original)) => {
                let original = original.clone();
                let loader = self.loader.clone();
                std::thread::spawn(move || {
                    let image = Arc::new(unsaved_image(&loader, &original));
                    post(move |app| app.ui.viewer.unsaved_recoloured(image));
                });
            }
            (None, None) => {}
        }
        self.refresh_gallery();
    }

    fn unsaved_recoloured(&mut self, image: Arc<LoadedImage>) {
        if let Some(shown) = &mut self.shown
            && shown.path.is_none()
        {
            shown.base = image.clone();
            if shown.edits.is_empty() {
                shown.image = image;
                self.new_epoch();
                self.request_render();
            } else {
                self.rebuild_edits();
            }
        }
    }

    /// What Save As should save (with the edits), with the file it came from (if any), or
    /// `None` with no image.
    pub fn save_source(&self) -> Option<(SaveFrom, Option<PathBuf>, String)> {
        let shown = self.shown.as_ref()?;
        let edits = shown.edits.clone();
        let from = match (&shown.path, &shown.original) {
            (Some(path), _) => SaveFrom::File { path: path.clone(), frame: shown.frame, edits },
            (None, Some(original)) => SaveFrom::Pixels(original.clone(), edits),
            (None, None) => return None,
        };
        Some((from, shown.path.clone(), shown.name.clone()))
    }

    /// A file was saved: if it is one of the browsed files, forget its old pixels, and show it
    /// again if it is on screen. `with_edits` is the number of edits the saved picture holds.
    pub fn file_saved(&mut self, path: &Path, with_edits: Option<usize>) {
        self.loader.invalidate(path);
        self.thumbs.remove(path);
        if let (Some(n), Some(shown)) = (with_edits, &mut self.shown) {
            shown.saved_edits = shown.saved_edits.max(n.min(shown.edits.len()));
        }
        let on_screen = self.shown.as_ref().and_then(|s| s.path.as_deref()) == Some(path);
        if on_screen {
            // The file now holds the edits: show it as it is, with nothing left to save.
            if let Some(shown) = &mut self.shown {
                shown.edits.clear();
                shown.saved_edits = 0;
            }
            self.requested = Some(path.to_path_buf());
            self.loader.load(path);
        }
        self.refresh_gallery();
    }

    /// The pixels on screen changed or a different image is shown: renders of the old ones
    /// must not appear.
    fn new_epoch(&mut self) {
        self.image_epoch += 1;
        self.gpu_levels.clear();
        self.gpu_requested = None;
        self.overlay = None;
        if let Some(w) = self.window() {
            w.set_has_overlay(false);
        }
    }

    fn clear_image(&mut self) {
        self.shown = None;
        self.view = None;
        self.playing = false;
        self.animation_token += 1;
        self.new_epoch();
        self.gpu_displayed = None;
        if let Some(w) = self.window() {
            w.set_has_image(false);
            w.set_can_pan(false);
            w.set_view_tiles(ModelRc::default());
        }
        // An error or empty folder is a finished first view too.
        show_window();
    }

    /// "No images here" in place of an image.
    pub(super) fn show_empty_folder(&mut self) {
        self.show_placeholder(&text!(invoke_no_images_title), &text!(invoke_no_images_text), false);
    }

    fn show_placeholder(&mut self, title: &str, text: &str, is_error: bool) {
        self.failed = is_error.then(|| title.to_owned());
        if let Some(w) = self.window() {
            w.set_placeholder_title(title.into());
            w.set_placeholder_text(text.into());
            w.set_placeholder_is_error(is_error);
        }
    }

    /// Sets up the view for a newly shown image and starts any animation.
    fn start_view(&mut self) {
        self.place_view();
        // Renders of the previous image must not appear over this one. In GPU mode the
        // previous image stays on screen, unmoved, until this one's tiles are ready.
        self.new_epoch();
        self.restart_animation();
        self.request_render();
        self.update_status();
    }

    /// Lock zoom keeps the zoom and the relative pan position (PRO-PAN-07); otherwise the zoom
    /// mode decides.
    fn place_view(&mut self) {
        let Some(shown) = &self.shown else { return };
        let (vw, vh) = self.viewport_physical();
        let pyramid = shown.pyramid();
        let mut view = View::new(pyramid.width(), pyramid.height(), vw, vh);
        view.set_free_pan(self.free_pan);
        view.set_unit(self.zoom_unit());
        view.sharp_from = self.sharp_from;
        // The file on screen changed on disk (spec 5.2): keep zoom and pan like Lock zoom.
        let keep = self.lock_zoom || std::mem::take(&mut self.watch.keep_view);
        match (&self.view, keep) {
            (Some(old), true) => {
                let (rx, ry) = old.relative_centre();
                view.zoom_to(old.zoom, None);
                view.set_relative_centre(rx, ry);
                self.fitted = false;
            }
            _ => match self.zoom_mode {
                ZoomMode::Fit => {
                    view.fit();
                    self.fitted = true;
                }
                ZoomMode::ActualSize => {
                    view.actual_size(None);
                    view.centre();
                    self.fitted = false;
                }
            },
        }
        self.view = Some(view);
    }

    // ----- Rendering -------------------------------------------------------------------

    fn viewport_physical(&self) -> (f64, f64) {
        (
            f64::from(self.viewport_logical.0 * self.scale),
            f64::from(self.viewport_logical.1 * self.scale),
        )
    }

    fn request_render(&mut self) {
        let (Some(shown), Some(view)) = (&self.shown, self.view) else { return };
        if self.gpu {
            self.update_gpu_view();
            self.request_vector_overlay();
        } else {
            self.render_generation += 1;
            self.renderer.request(RenderJob {
                pyramid: shown.pyramid().clone(),
                vector: shown.image.vector.clone(),
                frame: shown.frame,
                work: Work::Render(view),
                generation: self.render_generation,
                epoch: self.image_epoch,
                scale: self.scale,
                requested: Instant::now(),
            });
        }
        if let Some(w) = self.window() {
            // With free panning every image can be moved (section 5.1).
            let pannable = view.free_pan
                || view.scaled_width() > view.viewport_width + 0.5
                || view.scaled_height() > view.viewport_height + 0.5;
            w.set_can_pan(pannable);
            w.set_status_zoom(format!("{:.0}%", view.percent_zoom() * 100.0).into());
        }
        self.update_overlays();
    }

    /// GPU mode: shows the current view by moving and scaling the uploaded tiles. Uses the
    /// pyramid level that suits the zoom; until that level is ready, the nearest prepared level
    /// of this frame is shown in its place (or, for a new frame, the previous frame stays).
    fn update_gpu_view(&mut self) {
        let (Some(shown), Some(view)) = (&self.shown, self.view) else { return };
        let epoch = self.image_epoch;
        let frame = shown.frame;
        let want = shown.pyramid().level_for_zoom(view.zoom);
        if !self.gpu_levels.contains_key(&(frame, want))
            && self.gpu_requested != Some((epoch, frame, want))
        {
            self.gpu_requested = Some((epoch, frame, want));
            self.renderer.request(RenderJob {
                pyramid: shown.pyramid().clone(),
                vector: None,
                frame,
                work: Work::Level(want),
                generation: 0,
                epoch,
                scale: self.scale,
                requested: Instant::now(),
            });
        }
        // Nearest prepared level of this frame; the sharper one if two are equally near.
        let Some(level) = self
            .gpu_levels
            .keys()
            .filter(|(f, _)| *f == frame)
            .map(|&(_, l)| l)
            .min_by_key(|&l| (l.abs_diff(want), l))
        else {
            return; // nothing of this frame ready yet; what is on screen stays as it was
        };
        let Some(w) = self.window() else { return };
        if self.gpu_displayed != Some((epoch, frame, level)) {
            self.gpu_displayed = Some((epoch, frame, level));
            w.set_view_tiles(self.gpu_levels[&(frame, level)].clone());
        }
        let src = &shown.pyramid().levels()[level];
        let scale = f64::from(self.scale);
        w.set_view_x((view.pan_x / scale) as f32);
        w.set_view_y((view.pan_y / scale) as f32);
        w.set_view_scale_x((view.zoom * view.image_width / f64::from(src.width) / scale) as f32);
        w.set_view_scale_y((view.zoom * view.image_height / f64::from(src.height) / scale) as f32);
        w.set_view_pixelated(view.pixelated());
        w.set_has_image(true);
        self.place_overlay(&w, &view);
        self.stats.add(0.0, 0.0, (view.viewport_width as u32, view.viewport_height as u32));
    }

    /// GPU mode, SVG zoomed in: asks the render thread to draw the visible part from the
    /// vector data.
    fn request_vector_overlay(&mut self) {
        let (Some(shown), Some(view)) = (&self.shown, self.view) else { return };
        let Some(vector) = &shown.image.vector else { return };
        if view.zoom <= 1.0 {
            return;
        }
        self.vector_generation += 1;
        self.renderer.request(RenderJob {
            pyramid: shown.pyramid().clone(),
            vector: Some(vector.clone()),
            frame: shown.frame,
            work: Work::Vector(view),
            generation: self.vector_generation,
            epoch: self.image_epoch,
            scale: self.scale,
            requested: Instant::now(),
        });
    }

    fn place_overlay(&self, w: &MainWindow, view: &View) {
        match &self.overlay {
            Some(o) if view.zoom > 1.0 => {
                let s = f64::from(self.scale);
                w.set_overlay_x(((view.pan_x + o.x * view.zoom) / s) as f32);
                w.set_overlay_y(((view.pan_y + o.y * view.zoom) / s) as f32);
                w.set_overlay_width((o.width * view.zoom / s) as f32);
                w.set_overlay_height((o.height * view.zoom / s) as f32);
                w.set_has_overlay(true);
            }
            _ => w.set_has_overlay(false),
        }
    }

    fn vector_ready(&mut self, epoch: u64, generation: u64, result: Option<VectorResult>) {
        if epoch != self.image_epoch || generation <= self.vector_displayed {
            return;
        }
        self.vector_displayed = generation;
        let (Some(r), Some(w), Some(view)) = (result, self.window(), self.view) else { return };
        w.set_overlay_image(slint::Image::from_rgba8(r.buffer));
        self.overlay = Some(Overlay { x: r.x, y: r.y, width: r.width, height: r.height });
        self.place_overlay(&w, &view);
    }

    /// GPU mode: a pyramid level has been copied into Slint image buffers.
    fn level_ready(&mut self, epoch: u64, result: LevelResult) {
        if epoch != self.image_epoch {
            return;
        }
        if self.gpu_requested == Some((epoch, result.frame, result.level)) {
            self.gpu_requested = None;
        }
        let arrived = Instant::now();
        let tiles: Vec<ViewTile> = result
            .tiles
            .into_iter()
            .map(|t| ViewTile {
                image: slint::Image::from_rgba8(t.buffer),
                x: t.rect.x as f32,
                y: t.rect.y as f32,
                width: t.rect.width as f32,
                height: t.rect.height as f32,
            })
            .collect();
        let current_frame = self.shown.as_ref().map_or(0, |s| s.frame);
        if self.gpu_levels.len() >= MAX_GPU_FRAMES {
            self.gpu_levels.retain(|(f, _), _| *f == current_frame);
        }
        self.gpu_levels.insert((result.frame, result.level), ModelRc::new(VecModel::from(tiles)));
        let was_displayed = self.gpu_displayed.is_some_and(|(e, _, _)| e == epoch);
        self.update_gpu_view();
        let applied = Instant::now();
        if !was_displayed && self.gpu_displayed.is_some_and(|(e, _, _)| e == epoch) {
            self.image_displayed();
            if let (Some(started), Some(event)) = (self.navigation_started, self.image_event_at) {
                log::info!(
                    "navigation breakdown (graphics card scaling): loader to UI {:.1} ms, waiting for prepare \
                     thread {:.1} ms, copy level {} ({}x{}) to Slint buffer {:.1} ms, back to UI \
                     thread {:.1} ms, set tiles {:.1} ms",
                    ms(started, event),
                    result.queued_ms,
                    result.level,
                    result.size.0,
                    result.size.1,
                    result.copy_ms,
                    ms(result.posted, arrived),
                    ms(arrived, applied)
                );
            }
            self.log_navigation(applied);
        }
    }

    /// A finished render. Any render newer than the one on screen is shown, even if more have
    /// been requested since; otherwise continuous dragging or zooming, which requests renders
    /// faster than they finish, would never show anything until the mouse stops.
    fn rendered(&mut self, generation: u64, epoch: u64, result: Option<RenderResult>) {
        if epoch != self.image_epoch || generation <= self.displayed_generation {
            return;
        }
        self.displayed_generation = generation;
        let Some(w) = self.window() else { return };
        let arrived = Instant::now();
        let mut timing = None;
        match result {
            Some(r) => {
                timing = Some((r.queued_ms, r.render_ms, r.copy_ms, ms(r.posted, arrived), r.size));
                w.set_view_image(slint::Image::from_rgba8(r.buffer));
                w.set_view_x(r.x);
                w.set_view_y(r.y);
                w.set_view_width(r.width);
                w.set_view_height(r.height);
                w.set_has_image(true);
            }
            None => w.set_has_image(false),
        }
        let applied = Instant::now();
        let Some((queued, render_ms, copy_ms, handoff, size)) = timing else { return };
        self.stats.add(render_ms, copy_ms, size);
        self.image_displayed();
        if let (Some(started), Some(event)) = (self.navigation_started, self.image_event_at) {
            log::info!(
                "navigation breakdown: loader to UI {:.1} ms, waiting for render thread \
                 {queued:.1} ms, render {render_ms:.1} ms ({}x{}), copy to Slint buffer \
                 {copy_ms:.1} ms, back to UI thread {handoff:.1} ms, set image {:.1} ms",
                ms(started, event),
                size.0,
                size.1,
                ms(arrived, applied)
            );
        }
        self.log_navigation(applied);
    }

    /// Called whenever an image has been handed to Slint. The first time, logs the start-up
    /// time and shows the window, whose first frame then already has the photo.
    fn image_displayed(&mut self) {
        if self.first_image_logged {
            return;
        }
        self.first_image_logged = true;
        self.navigation_started = None;
        self.image_event_at = None;
        if self.gpu {
            // Logged once the frame with the image has been drawn; see `frame_presented`.
            FIRST_IMAGE_PENDING.with(|p| p.set(Some((self.start, self.last_decode_ms))));
        } else {
            // The Software renderer has no notification of drawn frames.
            log::info!(
                "first image on screen {} ms after start (decode {} ms)",
                self.start.elapsed().as_millis(),
                self.last_decode_ms
            );
        }
        show_window();
    }

    /// After a navigation, logs when the new image was handed to Slint; `frame_presented`
    /// then logs when it reached the screen.
    fn log_navigation(&mut self, applied: Instant) {
        let Some(started) = self.navigation_started.take() else { return };
        self.image_event_at = None;
        let cached = if self.last_decode_ms == 0 { ", preloaded" } else { "" };
        log::info!("image handed to Slint {:.1} ms after navigation{cached}", ms(started, applied));
        PRESENT_PENDING.with(|p| p.set(Some((started, applied))));
    }

    // ----- Pointer and zoom ------------------------------------------------------------

    pub fn canvas_resized(&mut self, width: f32, height: f32) {
        self.viewport_logical = (width.max(1.0), height.max(1.0));
        if let Some(w) = self.window() {
            self.scale = w.window().scale_factor();
        }
        let (vw, vh) = self.viewport_physical();
        log::debug!("image area {vw:.0}x{vh:.0} physical pixels (scale {})", self.scale);
        if self.actual_size_follows_scaling {
            // On a monitor with other scaling, 100% follows it (NFR-DPI-01).
            self.set_zoom_meaning(true, self.sharp_from);
        }
        if let Some(view) = &mut self.view {
            view.set_viewport(vw, vh);
            if self.fitted {
                view.fit();
            }
            self.request_render();
        }
    }

    pub fn pointer_pressed(&mut self, x: f32, y: f32) {
        self.drag_last = Some((x, y));
        match self.tools.pointer {
            PointerMode::Crop => self.crop_pressed(x, y),
            PointerMode::Pick => self.pick_at(x, y, true),
            PointerMode::Pan => {}
        }
    }

    pub fn pointer_dragged(&mut self, x: f32, y: f32) {
        if self.tools.pointer == PointerMode::Crop {
            self.crop_dragged(x, y);
            return;
        }
        let Some((lx, ly)) = self.drag_last else { return };
        self.drag_last = Some((x, y));
        let scale = f64::from(self.scale);
        if let Some(view) = &mut self.view {
            view.pan_by(f64::from(x - lx) * scale, f64::from(y - ly) * scale);
            self.request_render();
        }
    }

    pub fn pointer_released(&mut self) {
        self.drag_last = None;
        if self.tools.pointer == PointerMode::Crop {
            self.crop_released();
        }
    }

    /// The pointer moved over the image without a button pressed (colour picker).
    pub fn pointer_hover(&mut self, x: f32, y: f32) {
        if self.tools.pointer == PointerMode::Pick {
            self.pick_at(x, y, false);
        }
    }

    /// The wheel turned (or a touchpad scrolled) over the image: does `action` (spec 4.4;
    /// chosen by the app from the modifier keys). `delta` is in logical pixels, positive for
    /// up or left. Returns the image step to take for Next/previous image (+1 next), which the
    /// app runs as a command so unsaved edits are asked about.
    pub fn wheel(&mut self, x: f32, y: f32, delta: f32, action: WheelAction) -> Option<isize> {
        if action != self.wheel_action {
            self.wheel_action = action;
            self.wheel_accumulated = 0.0;
        }
        match action {
            WheelAction::None => None,
            WheelAction::PanUpDown | WheelAction::PanLeftRight => {
                let view = self.view.as_mut()?;
                let d = f64::from(delta * self.scale);
                if action == WheelAction::PanUpDown {
                    view.pan_by(0.0, d);
                } else {
                    view.pan_by(d, 0.0);
                }
                self.fitted = false;
                self.request_render();
                None
            }
            WheelAction::Zoom | WheelAction::NextPrevious => {
                self.wheel_accumulated += delta;
                let steps = (self.wheel_accumulated / WHEEL_STEP).trunc();
                if steps == 0.0 {
                    return None;
                }
                self.wheel_accumulated -= steps * WHEEL_STEP;
                if action == WheelAction::NextPrevious {
                    // Turning down (towards you) goes to the next image.
                    return Some(-(steps as isize).signum());
                }
                let anchor = (f64::from(x * self.scale), f64::from(y * self.scale));
                let view = self.view.as_mut()?;
                for _ in 0..steps.abs() as usize {
                    view.zoom_step(steps > 0.0, Some(anchor));
                }
                self.fitted = false;
                self.request_render();
                None
            }
        }
    }

    pub fn zoom_in(&mut self) {
        self.zoom_by_step(true);
    }

    pub fn zoom_out(&mut self) {
        self.zoom_by_step(false);
    }

    fn zoom_by_step(&mut self, zoom_in: bool) {
        if let Some(view) = &mut self.view {
            view.zoom_step(zoom_in, None);
            self.fitted = false;
            self.request_render();
        }
    }

    /// What 100% means and from which zoom pixels are sharp (spec 4.2, NFR-DPI-01).
    pub fn set_zoom_meaning(&mut self, follows_scaling: bool, sharp_from: Option<f64>) {
        self.actual_size_follows_scaling = follows_scaling;
        self.sharp_from = sharp_from;
        let unit = self.zoom_unit();
        let Some(view) = &mut self.view else { return };
        view.sharp_from = sharp_from;
        if (view.unit - unit).abs() > f64::EPSILON {
            // Keep the zoom as shown: 100% stays 100%.
            let shown = view.percent_zoom();
            view.set_unit(unit);
            if self.fitted {
                view.fit();
            } else {
                view.zoom_to(shown * unit, None);
            }
        }
        self.request_render();
    }

    /// Screen pixels per image pixel at 100%.
    fn zoom_unit(&self) -> f64 {
        if self.actual_size_follows_scaling { f64::from(self.scale) } else { 1.0 }
    }

    /// `SetZoomForMouseClick` (the maintainer's decision, 2026-11-26): when fitted, 100% with the clicked
    /// point (logical pixels) kept under the pointer; otherwise back to Fit to window.
    pub fn zoom_for_click(&mut self, at: Option<(f32, f32)>) {
        let Some(view) = &mut self.view else { return };
        if self.fitted {
            let anchor = at.map(|(x, y)| (f64::from(x * self.scale), f64::from(y * self.scale)));
            view.actual_size(anchor);
            self.fitted = false;
        } else {
            view.fit();
            self.fitted = true;
        }
        self.request_render();
    }

    /// `PanToLeft` and the others (PRO-PAN-06): to the pan limit on that side.
    pub fn pan_to_edge(&mut self, dx: i8, dy: i8) {
        if let Some(view) = &mut self.view {
            view.pan_to_edge(dx, dy);
            self.fitted = false;
            self.request_render();
        }
    }

    /// `PanLeft` and the others: a tenth of the window, to see more of that side. `dx`, `dy`
    /// are -1, 0 or 1; -1 on x shows more of the left.
    pub fn pan_step(&mut self, dx: i8, dy: i8) {
        if let Some(view) = &mut self.view {
            let (sx, sy) = (view.viewport_width / 10.0, view.viewport_height / 10.0);
            view.pan_by(-f64::from(dx) * sx, -f64::from(dy) * sy);
            self.fitted = false;
            self.request_render();
        }
    }

    /// The middle of the image area, in logical pixels.
    pub fn canvas_centre(&self) -> (f32, f32) {
        (self.viewport_logical.0 / 2.0, self.viewport_logical.1 / 2.0)
    }

    pub fn set_zoom_mode(&mut self, mode: ZoomMode) {
        self.zoom_mode = mode;
        if let Some(view) = &mut self.view {
            match mode {
                ZoomMode::Fit => {
                    view.fit();
                    self.fitted = true;
                }
                ZoomMode::ActualSize => {
                    view.actual_size(None);
                    self.fitted = false;
                }
            }
            self.request_render();
        }
    }

    // ----- Gallery ---------------------------------------------------------------------

    pub fn gallery_scrolled(&mut self, offset: f32, width: f32) {
        self.gallery_offset = offset.max(0.0);
        self.gallery_width = width;
        self.refresh_gallery();
    }

    pub fn gallery_clicked(&mut self, index: usize) {
        if index < self.files.len() && Some(index) != self.index {
            self.show_index(index);
        }
    }

    fn visible_gallery_range(&self) -> std::ops::Range<usize> {
        if self.files.is_empty() || self.gallery_width <= 0.0 {
            return 0..0;
        }
        let first =
            ((self.gallery_offset - GALLERY_PADDING) / GALLERY_PITCH).floor().max(0.0) as usize;
        let last = ((self.gallery_offset + self.gallery_width) / GALLERY_PITCH).ceil() as usize;
        let first = first.saturating_sub(GALLERY_MARGIN);
        let last = (last + GALLERY_MARGIN).min(self.files.len());
        first..last.max(first)
    }

    fn refresh_gallery(&mut self) {
        let range = self.visible_gallery_range();
        let mut items = Vec::with_capacity(range.len());
        let mut visible = HashSet::new();
        for i in range.clone() {
            let path = &self.files[i].path;
            visible.insert(path.clone());
            let (thumb, has_thumb, failed) = match self.thumbs.get(path) {
                Some(Thumb::Ready(img)) => (img.clone(), true, false),
                Some(Thumb::Failed) => (slint::Image::default(), false, true),
                None => {
                    self.loader.thumbnail(path);
                    (slint::Image::default(), false, false)
                }
            };
            items.push(GalleryItem { index: i as i32, thumb, has_thumb, failed });
        }
        self.loader.keep_thumbnails(&visible);
        if self.thumbs.len() > MAX_GALLERY_IMAGES {
            self.thumbs.retain(|p, _| visible.contains(p));
        }
        self.gallery_model.set_vec(items);
        if let Some(w) = self.window() {
            w.set_gallery_count(self.files.len() as i32);
            w.set_gallery_current(self.index.map_or(-1, |i| i as i32));
        }
    }

    fn on_thumbnail(&mut self, path: PathBuf, thumbnail: Option<Arc<DecodedImage>>) {
        let Some(pos) = self.files.iter().position(|f| f.path == path) else { return };
        let thumb = match thumbnail {
            Some(t) => Thumb::Ready(to_slint_image(&t)),
            None => Thumb::Failed,
        };
        self.thumbs.insert(path, thumb);
        if self.visible_gallery_range().contains(&pos) {
            // Update just this tile.
            let row = (0..self.gallery_model.row_count())
                .find(|&r| self.gallery_model.row_data(r).is_some_and(|it| it.index == pos as i32));
            if let Some(row) = row {
                let (thumb, has_thumb, failed) = match &self.thumbs[&self.files[pos].path] {
                    Thumb::Ready(img) => (img.clone(), true, false),
                    Thumb::Failed => (slint::Image::default(), false, true),
                };
                self.gallery_model
                    .set_row_data(row, GalleryItem { index: pos as i32, thumb, has_thumb, failed });
            }
        }
    }

    fn scroll_gallery_to_current(&mut self) {
        let (Some(i), Some(w)) = (self.index, self.window()) else { return };
        let x = GALLERY_PADDING + i as f32 * GALLERY_PITCH;
        let width = self.gallery_width.max(GALLERY_PITCH);
        let mut offset = self.gallery_offset;
        if x < offset {
            offset = x - GALLERY_PADDING;
        } else if x + GALLERY_TILE > offset + width {
            offset = x + GALLERY_TILE + GALLERY_PADDING - width;
        }
        if (offset - self.gallery_offset).abs() > 0.5 {
            self.gallery_offset = offset.max(0.0);
            w.set_gallery_scroll(-self.gallery_offset);
        }
    }

    // ----- Status ----------------------------------------------------------------------

    pub fn set_status(&self, text: &str) {
        if let Some(w) = self.window() {
            w.set_status_text(text.into());
        }
    }

    fn update_status(&self) {
        let Some(w) = self.window() else { return };
        let position = match self.index {
            Some(i) => format!("{} / {}", i + 1, self.files.len()),
            None if !self.files.is_empty() => text!(invoke_image_count, self.files.len() as i32),
            None => String::new(),
        };
        let position = match self.watch_note() {
            Some(note) if !position.is_empty() => format!("{position}   ({note})"),
            Some(note) => format!("({note})"),
            None => position,
        };
        w.set_status_position(position.into());

        let loading_name = self.requested.as_deref().map(display_name);
        if let Some(failed) = &self.failed {
            w.set_status_text(failed.as_str().into());
            w.set_status_zoom("".into());
            let title =
                loading_name.map_or_else(|| "RGView".into(), |n| text!(invoke_title_with, n));
            w.set_window_title(title.into());
            return;
        }
        match &self.shown {
            Some(s) if s.path.as_ref() == self.requested.as_ref() || s.path.is_none() => {
                let p = s.pyramid();
                let mut line = format!("{}   {} × {}", s.name, p.width(), p.height());
                if let Some(size) = s.file_size {
                    line.push_str(&format!("   {}", format_size(size)));
                }
                let count = s.image.frames.len() as i32;
                let n = s.frame as i32 + 1;
                match s.image.kind {
                    FrameKind::Pages => {
                        line.push_str(&format!("   {}", text!(invoke_page_of, n, count)));
                    }
                    FrameKind::Animation => {
                        line.push_str(&format!("   {}", text!(invoke_frame_of, n, count)));
                        if !self.playing {
                            line.push_str(&format!(" {}", text!(invoke_paused)));
                        }
                    }
                    FrameKind::Still => {}
                }
                if s.path.is_none() {
                    line.push_str(&format!("   {}", text!(invoke_not_saved_tag)));
                }
                if s.is_edited() {
                    line.push_str(&format!("   {}", text!(invoke_edited_tag)));
                }
                w.set_status_text(line.into());
                let title = if s.is_edited() {
                    text!(invoke_title_edited, s.name.as_str())
                } else {
                    text!(invoke_title_with, s.name.as_str())
                };
                w.set_window_title(title.into());
            }
            _ => match loading_name {
                Some(name) => {
                    w.set_status_text(text!(invoke_loading, name.as_str()).into());
                    w.set_window_title(text!(invoke_title_with, name).into());
                }
                None => {
                    w.set_status_text(text!(invoke_no_image_open).into());
                    w.set_window_title("RGView".into());
                    w.set_status_zoom("".into());
                }
            },
        }
        if self.view.is_none() {
            w.set_status_zoom("".into());
        }
        self.update_frames_panel(&w);
    }
}

/// An unsaved image (pasted pixels, sRGB) converted to the display's colours.
pub fn unsaved_image(loader: &Loader, original: &DecodedImage) -> LoadedImage {
    let mut shown = original.clone();
    loader.colour_manage(&mut shown);
    LoadedImage::still(rgview_codecs::Format::Png, Arc::new(Pyramid::build(shown)))
}

// ----- Folder listing (worker thread) ----------------------------------------------------

struct Listing {
    dir: Option<PathBuf>,
    files: Vec<FileEntry>,
    dates_read: bool,
    select: Option<PathBuf>,
    /// What could not be opened, and why (put into words on the UI thread): the OS's reason,
    /// or `None` if it does not exist.
    error: Option<(String, Option<String>)>,
}

/// Sorts a new list; reads the dates taken first if they are the sort key.
fn sort_new_list(files: &mut [FileEntry], by: SortBy, order: SortOrder) -> bool {
    let dates = by == SortBy::DateTaken;
    if dates {
        folder::read_dates_taken(files);
    }
    folder::sort_files(files, by, order);
    dates
}

fn list_for(paths: &[PathBuf], by: SortBy, order: SortOrder) -> Listing {
    if let [single] = paths {
        let path = std::fs::canonicalize(single).unwrap_or_else(|_| single.clone());
        let path = strip_verbatim(path);
        if path.is_dir() {
            return match folder::scan_folder(&path) {
                Ok(mut files) => {
                    let dates_read = sort_new_list(&mut files, by, order);
                    Listing { dir: Some(path), files, dates_read, select: None, error: None }
                }
                Err(e) => Listing {
                    dir: Some(path.clone()),
                    files: Vec::new(),
                    dates_read: false,
                    select: None,
                    error: Some((display_name(&path), Some(e.to_string()))),
                },
            };
        }
        if !path.exists() {
            return Listing {
                dir: None,
                files: Vec::new(),
                dates_read: false,
                select: None,
                error: Some((display_name(&path), None)),
            };
        }
        let dir = path.parent().map(Path::to_path_buf);
        let mut files =
            dir.as_deref().and_then(|d| folder::scan_folder(d).ok()).unwrap_or_default();
        if files.is_empty() && rgview_codecs::is_supported(&path) {
            files = FileEntry::from_path(&path).into_iter().collect();
        }
        let dates_read = sort_new_list(&mut files, by, order);
        return Listing { dir, files, dates_read, select: Some(path), error: None };
    }
    let mut files: Vec<FileEntry> = paths
        .iter()
        .map(|p| strip_verbatim(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .filter(|p| rgview_codecs::is_supported(p))
        .filter_map(|p| FileEntry::from_path(&p))
        .collect();
    let dates_read = sort_new_list(&mut files, by, order);
    let dir = files.first().and_then(|f| f.path.parent().map(Path::to_path_buf));
    Listing { dir, files, dates_read, select: None, error: None }
}

/// `canonicalize` on Windows returns `\\?\C:\...`; show and compare plain paths.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} bytes")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{:.1} MB", b / KB / KB)
    }
}

fn to_slint_image(img: &DecodedImage) -> slint::Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img.pixels, img.width, img.height);
    slint::Image::from_rgba8(buffer)
}

// ----- Render thread ---------------------------------------------------------------------

struct RenderJob {
    /// The frame being shown.
    pyramid: Arc<Pyramid>,
    /// SVG: the drawing.
    vector: Option<VectorImage>,
    frame: usize,
    work: Work,
    generation: u64,
    epoch: u64,
    scale: f32,
    requested: Instant,
}

enum Work {
    /// Software renderer: draw this view on the CPU.
    Render(View),
    /// GPU mode: copy this pyramid level into Slint image buffers, tiled if very large.
    Level(usize),
    /// GPU mode, SVG: draw the visible part of this view sharp from the vector data.
    Vector(View),
}

/// Part of a pyramid level, in that level's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TileRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// How a level of `width` × `height` is split into textures. Most images are one tile.
fn texture_tiles(width: u32, height: u32) -> Vec<TileRect> {
    if width <= MAX_TEXTURE_SIDE && height <= MAX_TEXTURE_SIDE {
        return vec![TileRect { x: 0, y: 0, width, height }];
    }
    let mut tiles = Vec::new();
    for y in (0..height).step_by(TEXTURE_TILE as usize) {
        for x in (0..width).step_by(TEXTURE_TILE as usize) {
            tiles.push(TileRect {
                x,
                y,
                width: (TEXTURE_TILE + TEXTURE_OVERLAP).min(width - x),
                height: (TEXTURE_TILE + TEXTURE_OVERLAP).min(height - y),
            });
        }
    }
    tiles
}

struct TileBuffer {
    rect: TileRect,
    buffer: SharedPixelBuffer<Rgba8Pixel>,
}

struct LevelResult {
    frame: usize,
    level: usize,
    tiles: Vec<TileBuffer>,
    // Timing for the --log diagnostics.
    queued_ms: f64,
    copy_ms: f64,
    posted: Instant,
    size: (u32, u32),
}

fn prepare_level(src: &DecodedImage) -> Vec<TileBuffer> {
    texture_tiles(src.width, src.height)
        .into_iter()
        .map(|rect| {
            let buffer = if rect.width == src.width && rect.height == src.height {
                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    &src.pixels,
                    src.width,
                    src.height,
                )
            } else {
                let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(rect.width, rect.height);
                let row = rect.width as usize * 4;
                let stride = src.width as usize * 4;
                for (i, dst) in buffer.make_mut_bytes().chunks_exact_mut(row).enumerate() {
                    let start = (rect.y as usize + i) * stride + rect.x as usize * 4;
                    dst.copy_from_slice(&src.pixels[start..start + row]);
                }
                buffer
            };
            TileBuffer { rect, buffer }
        })
        .collect()
}

struct RenderResult {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    // Timing for the --log diagnostics.
    queued_ms: f64,
    render_ms: f64,
    copy_ms: f64,
    posted: Instant,
    size: (u32, u32),
}

/// A sharp SVG overlay: the pixels and where they go, in picture pixels.
struct VectorResult {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Draws the visible part of a zoomed-in SVG view straight from the vector data, at screen
/// resolution. Returns the screen rectangle and the pixels.
fn render_vector(vector: &VectorImage, view: &View) -> Option<render::Rendered> {
    let rect = view.visible_rect()?;
    let x = (f64::from(rect.x) - view.pan_x) / view.zoom;
    let y = (f64::from(rect.y) - view.pan_y) / view.zoom;
    let image = vector.render_region(x, y, view.zoom, rect.width, rect.height)?;
    Some(render::Rendered { rect, pixels: image.pixels })
}

fn ms(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64() * 1000.0
}

thread_local! {
    /// Set when a navigated-to image has been handed to Slint; cleared by the next frame.
    static PRESENT_PENDING: std::cell::Cell<Option<(Instant, Instant)>> =
        const { std::cell::Cell::new(None) };
    /// Set when the first image has been handed to Slint (GPU mode): process start and decode
    /// time. Cleared by the next frame.
    static FIRST_IMAGE_PENDING: std::cell::Cell<Option<(Instant, u128)>> =
        const { std::cell::Cell::new(None) };
}

/// Called after each frame is drawn (GPU and OpenGL renderers only). Logs when the first image,
/// or the image handed to Slint after a navigation, reached the screen.
pub fn frame_presented() {
    if let Some((start, decode_ms)) = FIRST_IMAGE_PENDING.with(std::cell::Cell::take) {
        log::info!(
            "first image on screen {} ms after start (decode {decode_ms} ms)",
            start.elapsed().as_millis()
        );
    }
    if let Some((started, applied)) = PRESENT_PENDING.with(std::cell::Cell::take) {
        let now = Instant::now();
        log::info!(
            "navigation breakdown: frame drawn {:.1} ms after set image; {:.1} ms in total",
            ms(applied, now),
            ms(started, now)
        );
    }
}

/// Per-second summary of image updates while panning or zooming, for the --log diagnostics.
struct RenderStats {
    since: Instant,
    updates: u32,
    render_ms: f64,
    copy_ms: f64,
    size: (u32, u32),
}

impl RenderStats {
    fn new() -> Self {
        Self { since: Instant::now(), updates: 0, render_ms: 0.0, copy_ms: 0.0, size: (0, 0) }
    }

    fn add(&mut self, render_ms: f64, copy_ms: f64, size: (u32, u32)) {
        let now = Instant::now();
        if self.updates == 0 {
            self.since = now;
        }
        self.updates += 1;
        self.render_ms += render_ms;
        self.copy_ms += copy_ms;
        self.size = size;
        let elapsed = now.duration_since(self.since).as_secs_f64();
        if elapsed >= 1.0 {
            let n = f64::from(self.updates);
            log::debug!(
                "render stats: {:.1} image updates/s, average render {:.1} ms, copy {:.1} ms, \
                 last size {}x{}",
                n / elapsed,
                self.render_ms / n,
                self.copy_ms / n,
                self.size.0,
                self.size.1
            );
            *self = Self::new();
        }
    }
}

/// The render thread's waiting work: the newest level to prepare and the newest view to draw.
/// Level preparation goes first and is never replaced by a view, so GPU mode always gets the
/// level it asked for.
#[derive(Default)]
struct Slots {
    level: Option<RenderJob>,
    view: Option<RenderJob>,
}

/// One thread that draws the newest requested view; older requests are skipped.
struct RenderThread {
    slots: Arc<(Mutex<Slots>, Condvar)>,
}

impl RenderThread {
    fn spawn() -> Self {
        let slots: Arc<(Mutex<Slots>, Condvar)> = Arc::default();
        let worker_slots = slots.clone();
        std::thread::Builder::new()
            .name("render".into())
            .spawn(move || {
                let (lock, ready) = &*worker_slots;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(job) = guard.level.take().or_else(|| guard.view.take()) {
                                break job;
                            }
                            guard = ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    run_render_job(job);
                }
            })
            .expect("failed to start the render thread");
        Self { slots }
    }

    fn request(&self, job: RenderJob) {
        let (lock, ready) = &*self.slots;
        {
            let mut slots = lock.lock().unwrap_or_else(|e| e.into_inner());
            match job.work {
                Work::Level(_) => slots.level = Some(job),
                Work::Render(_) | Work::Vector(_) => slots.view = Some(job),
            }
        }
        ready.notify_one();
    }
}

fn run_render_job(job: RenderJob) {
    let start = Instant::now();
    let queued_ms = ms(job.requested, start);
    let (generation, epoch) = (job.generation, job.epoch);
    let view = match job.work {
        Work::Level(level) => {
            let src = &job.pyramid.levels()[level];
            let tiles = prepare_level(src);
            let posted = Instant::now();
            let result = LevelResult {
                frame: job.frame,
                level,
                tiles,
                queued_ms,
                copy_ms: ms(start, posted),
                posted,
                size: (src.width, src.height),
            };
            post(move |app| app.ui.viewer.level_ready(epoch, result));
            return;
        }
        Work::Vector(view) => {
            let result =
                job.vector.as_ref().and_then(|v| render_vector(v, &view)).map(|r| VectorResult {
                    buffer: SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                        &r.pixels,
                        r.rect.width,
                        r.rect.height,
                    ),
                    x: (f64::from(r.rect.x) - view.pan_x) / view.zoom,
                    y: (f64::from(r.rect.y) - view.pan_y) / view.zoom,
                    width: f64::from(r.rect.width) / view.zoom,
                    height: f64::from(r.rect.height) / view.zoom,
                });
            log::debug!(
                "SVG drawn sharp at {:.0}% in {:.1} ms",
                view.percent_zoom() * 100.0,
                ms(start, Instant::now())
            );
            post(move |app| app.ui.viewer.vector_ready(epoch, generation, result));
            return;
        }
        Work::Render(view) => view,
    };
    // Software renderer. SVG zoomed in is drawn from the vector data so it stays sharp.
    let rendered = match &job.vector {
        Some(vector) if view.zoom > 1.0 => render_vector(vector, &view),
        _ => render(&job.pyramid, &view),
    };
    let render_done = Instant::now();
    let result = rendered.map(|r| {
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &r.pixels,
            r.rect.width,
            r.rect.height,
        );
        let posted = Instant::now();
        RenderResult {
            buffer,
            x: r.rect.x as f32 / job.scale,
            y: r.rect.y as f32 / job.scale,
            width: r.rect.width as f32 / job.scale,
            height: r.rect.height as f32 / job.scale,
            queued_ms,
            render_ms: ms(start, render_done),
            copy_ms: ms(render_done, posted),
            posted,
            size: (r.rect.width, r.rect.height),
        }
    });
    post(move |app| app.ui.viewer.rendered(generation, epoch, result));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_readable() {
        assert_eq!(format_size(512), "512 bytes");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(3 * 1024 * 1024 + 300 * 1024), "3.3 MB");
    }

    #[test]
    fn short_frame_delays_play_at_ten_frames_a_second() {
        assert_eq!(frame_delay(0), Duration::from_millis(100));
        assert_eq!(frame_delay(10), Duration::from_millis(100));
        assert_eq!(frame_delay(40), Duration::from_millis(40));
    }

    #[test]
    fn ordinary_images_are_one_texture() {
        assert_eq!(
            texture_tiles(6000, 4000),
            vec![TileRect { x: 0, y: 0, width: 6000, height: 4000 }]
        );
        assert_eq!(texture_tiles(8192, 100).len(), 1);
    }

    #[test]
    fn very_large_levels_are_tiled_with_overlap() {
        let tiles = texture_tiles(12000, 5000);
        assert_eq!(tiles.len(), 3 * 2);
        for t in &tiles {
            assert!(t.width <= MAX_TEXTURE_SIDE && t.height <= MAX_TEXTURE_SIDE);
            assert!(t.x + t.width <= 12000 && t.y + t.height <= 5000);
        }
        // Each tile reaches into the next one.
        assert_eq!(tiles[0], TileRect { x: 0, y: 0, width: 4098, height: 4098 });
        assert_eq!(tiles[2], TileRect { x: 8192, y: 0, width: 3808, height: 4098 });
        assert_eq!(tiles[5], TileRect { x: 8192, y: 4096, width: 3808, height: 904 });
    }

    #[test]
    fn tiles_copy_the_right_pixels() {
        let (w, h) = (9000u32, 3u32);
        let pixels: Vec<u8> = (0..w * h * 4).map(|i| (i % 253) as u8).collect();
        let src = DecodedImage::new(w, h, pixels);
        let tiles = prepare_level(&src);
        assert_eq!(tiles.len(), 3);
        for t in &tiles {
            let bytes = t.buffer.as_bytes();
            for row in 0..t.rect.height as usize {
                let s = ((t.rect.y as usize + row) * w as usize + t.rect.x as usize) * 4;
                let len = t.rect.width as usize * 4;
                assert_eq!(&bytes[row * len..(row + 1) * len], &src.pixels[s..s + len]);
            }
        }
    }

    #[test]
    fn verbatim_prefix_is_removed() {
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\C:\Photos")), PathBuf::from(r"C:\Photos"));
        assert_eq!(strip_verbatim(PathBuf::from(r"C:\Photos")), PathBuf::from(r"C:\Photos"));
    }
}
