// SPDX-License-Identifier: GPL-3.0-or-later
//! Background image loading and caching (spec 4.2 "Caching", section 3.2 "Image cache").
//!
//! Worker threads decode images off the UI thread (RUST-03). Jobs come in three priorities:
//! the image the user is looking at, preloads of its neighbours, and gallery thumbnails. Every
//! job has a cancel flag; jobs that have not started when the user moves on are dropped. Decoded
//! images are kept in an LRU cache whose size follows available memory (25% of free RAM,
//! at most 2 GB, spec section 8).
//!
//! Images are converted to the display's colours as they are decoded (colour management,
//! spec 3.2). When colour management is switched or the display profile changes, the caches
//! are emptied and results decoded with the old colours are dropped.
//!
//! Results are reported through a callback, called on a worker thread (or on the caller's
//! thread for cache hits); the app forwards them to the UI thread.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, select, unbounded};
use lru::LruCache;
use rgview_codecs::{DecodedImage, Format, FrameKind, Picture, VectorImage};
use rgview_render::Pyramid;
use rgview_render::colour::{ColourTarget, Conversion};

/// Longest side of a gallery thumbnail, in pixels.
pub const THUMBNAIL_SIZE: u32 = 192;
/// Thumbnails kept in memory (about 100 KB each).
const THUMBNAIL_CACHE_COUNT: usize = 1000;
/// How often a paused worker checks whether background work may start again.
const PAUSE_CHECK: std::time::Duration = std::time::Duration::from_millis(10);

const MIB: usize = 1024 * 1024;
/// Cache budget limits (spec section 8: 25% of free RAM, at most 2 GB).
pub const MAX_CACHE_BYTES: usize = 2048 * MIB;
const MIN_CACHE_BYTES: usize = 256 * MIB;
const FALLBACK_CACHE_BYTES: usize = 1024 * MIB;

/// The default cache budget for this machine, from the RAM free at start-up.
pub fn default_cache_budget() -> usize {
    budget_for_free_memory(rgview_platform::available_memory())
}

/// A quarter of `free` bytes, kept between 256 MB and 2 GB; 1 GB if the OS does not say.
fn budget_for_free_memory(free: Option<u64>) -> usize {
    free.map_or(FALLBACK_CACHE_BYTES, |free| usize::try_from(free / 4).unwrap_or(usize::MAX))
        .clamp(MIN_CACHE_BYTES, MAX_CACHE_BYTES)
}

/// One frame of an animation, one page of a TIFF, or the only image of a still file.
#[derive(Debug, Clone)]
pub struct LoadedFrame {
    pub pyramid: Arc<Pyramid>,
    /// Milliseconds on screen, as stored in the file (animations only).
    pub delay_ms: u32,
}

/// A decoded file as the viewer shows it: every frame as a pyramid, in display colours.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    pub format: Format,
    pub kind: FrameKind,
    /// At least one.
    pub frames: Vec<LoadedFrame>,
    /// SVG only: the drawing, for sharp zoomed-in views.
    pub vector: Option<VectorImage>,
    /// Something to tell the user, such as frames left out.
    pub note: Option<String>,
}

impl LoadedImage {
    /// A still image with no file, such as one pasted from the clipboard.
    pub fn still(format: Format, pyramid: Arc<Pyramid>) -> Self {
        LoadedImage {
            format,
            kind: FrameKind::Still,
            frames: vec![LoadedFrame { pyramid, delay_ms: 0 }],
            vector: None,
            note: None,
        }
    }

    fn from_picture(picture: Picture, target: &ColourTarget) -> Self {
        let conversion = Conversion::new(picture.icc_profile.as_deref(), target).ok().flatten();
        let frames = picture
            .frames
            .into_iter()
            .map(|mut f| {
                if let Some(c) = &conversion {
                    c.apply(&mut f.image);
                }
                LoadedFrame { pyramid: Arc::new(Pyramid::single(f.image)), delay_ms: f.delay_ms }
            })
            .collect();
        LoadedImage {
            format: picture.format,
            kind: picture.kind,
            frames,
            vector: picture.vector,
            note: picture.note,
        }
    }

    pub fn first(&self) -> &Arc<Pyramid> {
        &self.frames[0].pyramid
    }

    pub fn width(&self) -> u32 {
        self.first().width()
    }

    pub fn height(&self) -> u32 {
        self.first().height()
    }

    /// Memory used by every frame, in bytes.
    pub fn byte_size(&self) -> usize {
        self.frames.iter().map(|f| f.pyramid.byte_size()).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.frames.iter().all(|f| f.pyramid.is_complete())
    }

    /// This image with every frame's smaller levels built. Finished pyramids are shared.
    pub fn with_levels(&self) -> Self {
        let frames = self
            .frames
            .iter()
            .map(|f| LoadedFrame {
                pyramid: if f.pyramid.is_complete() {
                    f.pyramid.clone()
                } else {
                    Arc::new(f.pyramid.with_levels())
                },
                delay_ms: f.delay_ms,
            })
            .collect();
        LoadedImage { frames, ..self.clone() }
    }
}

/// A finished job.
#[derive(Debug, Clone)]
pub enum LoadEvent {
    /// A requested image. The error is a message for the user.
    Image {
        path: PathBuf,
        result: Result<Arc<LoadedImage>, rgview_codecs::DecodeProblem>,
        millis: u128,
    },
    /// A gallery thumbnail; `None` if the file could not be decoded.
    Thumbnail { path: PathBuf, thumbnail: Option<Arc<DecodedImage>> },
}

pub type Notify = Arc<dyn Fn(LoadEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Image,
    Thumbnail,
}

#[derive(Default)]
struct JobState {
    /// Drop the job if it has not started.
    cancelled: AtomicBool,
    /// Report the result (otherwise it only goes into the cache).
    wanted: AtomicBool,
    started: AtomicBool,
    /// Image jobs only: the gallery also wants a thumbnail of this file, so make it from this
    /// decode instead of decoding the file a second time.
    thumbnail: AtomicBool,
}

struct Job {
    path: PathBuf,
    kind: Kind,
    state: Arc<JobState>,
}

struct ImageCache {
    lru: LruCache<PathBuf, Arc<LoadedImage>>,
    bytes: usize,
    budget: usize,
}

impl ImageCache {
    fn insert(&mut self, path: PathBuf, image: Arc<LoadedImage>) {
        let size = image.byte_size();
        if let Some(old) = self.lru.put(path, image) {
            self.bytes -= old.byte_size();
        }
        self.bytes += size;
        let evicted = self.evict_over_budget();
        log::debug!(
            "cache: {} images, {} of {} MB ({evicted} evicted)",
            self.lru.len(),
            self.bytes / MIB,
            self.budget / MIB
        );
    }

    /// Drops least recently used images until the cache fits its budget, but never the most
    /// recently used one. Returns how many were dropped.
    fn evict_over_budget(&mut self) -> usize {
        let mut evicted = 0;
        while self.bytes > self.budget && self.lru.len() > 1 {
            if let Some((_, old)) = self.lru.pop_lru() {
                self.bytes -= old.byte_size();
                evicted += 1;
            }
        }
        evicted
    }

    /// Keeps only the images in `keep`.
    fn retain(&mut self, keep: &[PathBuf]) {
        let drop: Vec<PathBuf> =
            self.lru.iter().map(|(p, _)| p.clone()).filter(|p| !keep.contains(p)).collect();
        for path in drop {
            self.remove(&path);
        }
    }

    fn remove(&mut self, path: &Path) {
        if let Some(old) = self.lru.pop(path) {
            self.bytes -= old.byte_size();
        }
    }

    fn clear(&mut self) {
        self.lru.clear();
        self.bytes = 0;
    }
}

/// Colour management state. `target` is `None` until the display profile has been read.
struct Colour {
    enabled: bool,
    display: Option<ColourTarget>,
    /// Changes whenever images decoded before would now look different.
    generation: u64,
}

type Pending = HashMap<(PathBuf, Kind), Arc<JobState>>;

struct Shared {
    // Lock order: `pending`, then `colour`, then `images`, then `thumbnails`.
    pending: Mutex<Pending>,
    colour: Mutex<Colour>,
    images: Mutex<ImageCache>,
    thumbnails: Mutex<LruCache<PathBuf, Arc<DecodedImage>>>,
    notify: Notify,
    /// While set, workers take only images to show now (see `Loader::pause_background`).
    background_paused: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a lock must not take the whole viewer down.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// The colours to decode to now, and their generation. Reads the primary display's profile
    /// the first time (a small file).
    fn colour_target(&self) -> (u64, ColourTarget) {
        let mut colour = lock(&self.colour);
        if !colour.enabled {
            return (colour.generation, ColourTarget::Off);
        }
        if colour.display.is_none() {
            colour.display =
                Some(ColourTarget::for_display(rgview_platform::display_profile(None)));
        }
        (colour.generation, colour.display.clone().unwrap_or_default())
    }

    fn colour_generation(&self) -> u64 {
        lock(&self.colour).generation
    }

    /// Removes a job's entry, unless it has been replaced by a newer job for the same file.
    fn remove_pending(pending: &mut Pending, job: &Job) {
        let key = (job.path.clone(), job.kind);
        if pending.get(&key).is_some_and(|s| Arc::ptr_eq(s, &job.state)) {
            pending.remove(&key);
        }
    }
}

/// Loads images on worker threads and caches the results.
pub struct Loader {
    shared: Arc<Shared>,
    current_tx: Sender<Job>,
    preload_tx: Sender<Job>,
    thumbnail_tx: Sender<Job>,
}

impl Loader {
    pub fn new(cache_budget: usize, notify: Notify, colour_management: bool) -> Self {
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            colour: Mutex::new(Colour { enabled: colour_management, display: None, generation: 0 }),
            images: Mutex::new(ImageCache {
                lru: LruCache::unbounded(),
                bytes: 0,
                budget: cache_budget,
            }),
            thumbnails: Mutex::new(LruCache::new(
                NonZeroUsize::new(THUMBNAIL_CACHE_COUNT).expect("non-zero"),
            )),
            notify,
            background_paused: AtomicBool::new(false),
        });
        let (current_tx, current_rx) = unbounded();
        let (preload_tx, preload_rx) = unbounded();
        let (thumbnail_tx, thumbnail_rx) = unbounded();
        let cores = thread::available_parallelism().map_or(2, |n| n.get());
        let workers = cores.saturating_sub(1).clamp(2, 4);
        for i in 0..workers {
            let queues = Queues {
                current: current_rx.clone(),
                preload: preload_rx.clone(),
                thumbnail: thumbnail_rx.clone(),
            };
            let shared = shared.clone();
            thread::Builder::new()
                .name(format!("decoder-{i}"))
                .spawn(move || worker(&shared, &queues))
                .expect("failed to start a decoder thread");
        }
        log::info!("loader: {workers} workers, cache budget {} MB", cache_budget / MIB);
        Self { shared, current_tx, preload_tx, thumbnail_tx }
    }

    /// The image to show now. Reports a [`LoadEvent::Image`] for it. Any other image that was
    /// requested with `load` and has not started decoding is dropped.
    pub fn load(&self, path: &Path) {
        let mut pending = lock(&self.shared.pending);
        for ((p, kind), state) in pending.iter() {
            if *kind == Kind::Image && p != path && state.wanted.swap(false, Ordering::SeqCst) {
                state.cancelled.store(true, Ordering::SeqCst);
            }
        }
        let cached = lock(&self.shared.images).lru.get(path).cloned();
        if let Some(image) = cached {
            drop(pending);
            (self.shared.notify)(LoadEvent::Image {
                path: path.to_path_buf(),
                result: Ok(image),
                millis: 0,
            });
            return;
        }
        let state = match pending.get(&(path.to_path_buf(), Kind::Image)) {
            Some(state) => state.clone(),
            None => {
                let state = Arc::new(JobState::default());
                pending.insert((path.to_path_buf(), Kind::Image), state.clone());
                state
            }
        };
        state.cancelled.store(false, Ordering::SeqCst);
        state.wanted.store(true, Ordering::SeqCst);
        // Queue at top priority even if a preload of it is waiting; whichever copy a worker
        // takes first runs, the other is skipped.
        let _ = self.current_tx.send(Job { path: path.to_path_buf(), kind: Kind::Image, state });
    }

    /// Decodes these images into the cache in the background. Earlier preloads not in this
    /// list that have not started are dropped.
    pub fn preload(&self, paths: &[PathBuf]) {
        let keep: HashSet<&PathBuf> = paths.iter().collect();
        let mut pending = lock(&self.shared.pending);
        for ((p, kind), state) in pending.iter() {
            if *kind == Kind::Image && !state.wanted.load(Ordering::SeqCst) && !keep.contains(p) {
                state.cancelled.store(true, Ordering::SeqCst);
            }
        }
        for path in paths {
            if lock(&self.shared.images).lru.contains(path) {
                continue;
            }
            if let Some(state) = pending.get(&(path.clone(), Kind::Image)) {
                state.cancelled.store(false, Ordering::SeqCst);
                continue;
            }
            let state = Arc::new(JobState::default());
            pending.insert((path.clone(), Kind::Image), state.clone());
            let _ = self.preload_tx.send(Job { path: path.clone(), kind: Kind::Image, state });
        }
    }

    /// Requests a gallery thumbnail. Reports a [`LoadEvent::Thumbnail`].
    pub fn thumbnail(&self, path: &Path) {
        let mut pending = lock(&self.shared.pending);
        let cached = lock(&self.shared.thumbnails).get(path).cloned();
        if let Some(thumbnail) = cached {
            drop(pending);
            (self.shared.notify)(LoadEvent::Thumbnail {
                path: path.to_path_buf(),
                thumbnail: Some(thumbnail),
            });
            return;
        }
        if let Some(state) = pending.get(&(path.to_path_buf(), Kind::Thumbnail)) {
            state.cancelled.store(false, Ordering::SeqCst);
            return;
        }
        if let Some(state) = pending.get(&(path.to_path_buf(), Kind::Image)) {
            // The file is already being decoded (or waiting to be) for viewing or preloading.
            state.thumbnail.store(true, Ordering::SeqCst);
            return;
        }
        let state = Arc::new(JobState::default());
        pending.insert((path.to_path_buf(), Kind::Thumbnail), state.clone());
        let _ =
            self.thumbnail_tx.send(Job { path: path.to_path_buf(), kind: Kind::Thumbnail, state });
    }

    /// Drops waiting thumbnail jobs for files no longer visible in the gallery.
    pub fn keep_thumbnails(&self, visible: &HashSet<PathBuf>) {
        let pending = lock(&self.shared.pending);
        for ((p, kind), state) in pending.iter() {
            if !visible.contains(p) {
                match kind {
                    Kind::Thumbnail => state.cancelled.store(true, Ordering::SeqCst),
                    Kind::Image => state.thumbnail.store(false, Ordering::SeqCst),
                }
            }
        }
    }

    /// Drops every waiting job, for example when another folder is opened.
    pub fn cancel_all(&self) {
        let pending = lock(&self.shared.pending);
        for state in pending.values() {
            state.wanted.store(false, Ordering::SeqCst);
            state.thumbnail.store(false, Ordering::SeqCst);
            state.cancelled.store(true, Ordering::SeqCst);
        }
    }

    /// While paused, preloads and thumbnails wait and only images to show now are decoded.
    /// Used at start-up, so background decoding does not slow the renderer's set-up.
    pub fn pause_background(&self, paused: bool) {
        self.shared.background_paused.store(paused, Ordering::SeqCst);
    }

    /// Switches colour management on or off. Returns true if images must be loaded again.
    pub fn set_colour_management(&self, on: bool) -> bool {
        self.change_colour(|c| {
            let changed = c.enabled != on;
            c.enabled = on;
            changed
        })
    }

    /// The window moved to a monitor with this profile (`None`: no profile, so sRGB). Returns
    /// true if images must be loaded again.
    pub fn set_display_profile(&self, profile: Option<Vec<u8>>) -> bool {
        let target = ColourTarget::for_display(profile);
        self.change_colour(|c| {
            let changed = c.display.as_ref() != Some(&target);
            c.display = Some(target);
            changed && c.enabled
        })
    }

    /// Applies a colour change; if it changes how images look, forgets every decoded image and
    /// drops all jobs, so nothing decoded with the old colours is shown or cached.
    fn change_colour(&self, change: impl FnOnce(&mut Colour) -> bool) -> bool {
        let mut pending = lock(&self.shared.pending);
        let mut colour = lock(&self.shared.colour);
        if !change(&mut colour) {
            return false;
        }
        colour.generation += 1;
        for state in pending.values() {
            state.wanted.store(false, Ordering::SeqCst);
            state.thumbnail.store(false, Ordering::SeqCst);
            state.cancelled.store(true, Ordering::SeqCst);
        }
        pending.clear();
        lock(&self.shared.images).clear();
        lock(&self.shared.thumbnails).clear();
        log::info!("colour settings changed; cached images dropped");
        true
    }

    /// Forgets a cached image and thumbnail, for example after the file changed.
    pub fn invalidate(&self, path: &Path) {
        lock(&self.shared.images).remove(path);
        lock(&self.shared.thumbnails).pop(path);
    }

    pub fn is_cached(&self, path: &Path) -> bool {
        lock(&self.shared.images).lru.contains(path)
    }

    /// Bytes of decoded images in the cache.
    pub fn cache_bytes(&self) -> usize {
        lock(&self.shared.images).bytes
    }

    /// The cache budget now.
    pub fn cache_budget(&self) -> usize {
        lock(&self.shared.images).budget
    }

    /// Idle or minimised: keeps only `keep` (the photo on screen and its neighbours) in the
    /// cache, so the memory goes back to the system. Returns the bytes before and after.
    pub fn trim_cache(&self, keep: &[PathBuf]) -> (usize, usize) {
        let mut cache = lock(&self.shared.images);
        let before = cache.bytes;
        cache.retain(keep);
        let after = cache.bytes;
        if after < before {
            log::info!(
                "cache trimmed to {} images: {} MB (was {} MB)",
                cache.lru.len(),
                after / MIB,
                before / MIB
            );
        }
        (before, after)
    }

    /// Sets the budget again from the RAM free now (spec section 8), counting the cache's own
    /// memory as available to it, so a full cache does not shrink its own budget. Shrinks the
    /// cache at once if other programs have taken memory; grows the budget back, up to the
    /// limits, when they give it back. Returns the new budget.
    pub fn update_budget(&self) -> usize {
        let free = rgview_platform::available_memory();
        let mut cache = lock(&self.shared.images);
        let budget = budget_for_free_memory(free.map(|f| f + cache.bytes as u64));
        // Free memory always moves a little; only changes of more than 5% count.
        if budget.abs_diff(cache.budget) > cache.budget / 20 {
            let old = cache.budget;
            cache.budget = budget;
            let evicted = cache.evict_over_budget();
            log::info!(
                "cache budget {} MB (was {} MB; {} MB free); {evicted} images dropped",
                budget / MIB,
                old / MIB,
                free.unwrap_or(0) / MIB as u64
            );
        }
        cache.budget
    }

    /// Converts an image with no file (pasted pixels, assumed sRGB) to the display's colours.
    pub fn colour_manage(&self, image: &mut DecodedImage) {
        let (_, target) = self.shared.colour_target();
        rgview_render::colour::convert(image, None, &target);
    }
}

struct Queues {
    current: Receiver<Job>,
    preload: Receiver<Job>,
    thumbnail: Receiver<Job>,
}

impl Queues {
    /// The next job, highest priority first. `None` when the loader is gone. While
    /// `background_paused` is set, only images to show now are taken. A background job that
    /// reaches this worker during a pause (it was already waiting on every queue when the pause
    /// began) is kept in `held` until the pause ends; found by CI on Linux, 2026-11-29.
    fn next(&self, background_paused: &AtomicBool, held: &mut Vec<Job>) -> Option<Job> {
        loop {
            while background_paused.load(Ordering::SeqCst) {
                select! {
                    recv(self.current) -> job => return job.ok(),
                    default(PAUSE_CHECK) => {}
                }
            }
            if let Ok(job) = self.current.try_recv() {
                return Some(job);
            }
            if !held.is_empty() {
                return Some(held.remove(0));
            }
            for q in [&self.preload, &self.thumbnail] {
                if let Ok(job) = q.try_recv() {
                    return Some(job);
                }
            }
            let background = select! {
                recv(self.current) -> job => return job.ok(),
                recv(self.preload) -> job => job.ok()?,
                recv(self.thumbnail) -> job => job.ok()?,
            };
            if !background_paused.load(Ordering::SeqCst) {
                return Some(background);
            }
            held.push(background);
        }
    }
}

fn worker(shared: &Shared, queues: &Queues) {
    let mut held = Vec::new();
    while let Some(job) = queues.next(&shared.background_paused, &mut held) {
        match claim(shared, &job) {
            Claim::Run => match job.kind {
                Kind::Image => run_image(shared, &job),
                Kind::Thumbnail => run_thumbnail(shared, &job),
            },
            Claim::ThumbnailOnly => run_thumbnail(shared, &job),
            Claim::Skip => {}
        }
    }
}

enum Claim {
    Run,
    /// A cancelled image job whose thumbnail the gallery still wants.
    ThumbnailOnly,
    Skip,
}

/// Marks the job as started, unless it was cancelled, replaced or already taken.
fn claim(shared: &Shared, job: &Job) -> Claim {
    let mut pending = lock(&shared.pending);
    let key = (job.path.clone(), job.kind);
    match pending.get(&key) {
        Some(state) if Arc::ptr_eq(state, &job.state) => {
            if state.started.load(Ordering::SeqCst) {
                return Claim::Skip;
            }
            if state.cancelled.load(Ordering::SeqCst) {
                let thumbnail = job.kind == Kind::Image && state.thumbnail.load(Ordering::SeqCst);
                pending.remove(&key);
                return if thumbnail { Claim::ThumbnailOnly } else { Claim::Skip };
            }
            state.started.store(true, Ordering::SeqCst);
            Claim::Run
        }
        _ => Claim::Skip,
    }
}

fn run_image(shared: &Shared, job: &Job) {
    let start = Instant::now();
    let (generation, target) = shared.colour_target();
    let decoded = rgview_codecs::decode_file(&job.path);
    let decode_ms = start.elapsed().as_millis();
    let picture = match decoded {
        Ok(p) => p,
        Err(e) => {
            log::warn!("could not decode {}: {e}", job.path.display());
            let (wanted, thumbnail) = finish(shared, job, None, generation);
            if wanted {
                (shared.notify)(LoadEvent::Image {
                    path: job.path.clone(),
                    result: Err(e.problem()),
                    millis: decode_ms,
                });
            }
            if thumbnail {
                (shared.notify)(LoadEvent::Thumbnail { path: job.path.clone(), thumbnail: None });
            }
            return;
        }
    };
    let colour_start = Instant::now();
    let mut image = Arc::new(LoadedImage::from_picture(picture, &target));
    log::debug!(
        "decoded {} ({}x{}, {} frame(s)) in {decode_ms} ms, colour {} ms",
        job.path.display(),
        image.width(),
        image.height(),
        image.frames.len(),
        colour_start.elapsed().as_millis()
    );

    if !image.is_complete() && image.frames.len() == 1 {
        // If someone is waiting for this image, show it now from the full image and build
        // the smaller levels afterwards (they make zoomed-out views sharper and faster).
        let wanted = {
            let _pending = lock(&shared.pending);
            let wanted =
                job.state.wanted.load(Ordering::SeqCst) && shared.colour_generation() == generation;
            if wanted {
                lock(&shared.images).insert(job.path.clone(), image.clone());
            }
            wanted
        };
        if wanted {
            (shared.notify)(LoadEvent::Image {
                path: job.path.clone(),
                result: Ok(image.clone()),
                millis: decode_ms,
            });
        }
    }
    if !image.is_complete() {
        let levels_start = Instant::now();
        image = Arc::new(image.with_levels());
        log::debug!("pyramid built in {} ms", levels_start.elapsed().as_millis());
    }

    let (wanted, thumbnail) = finish(shared, job, Some(&image), generation);
    if wanted {
        (shared.notify)(LoadEvent::Image {
            path: job.path.clone(),
            result: Ok(image.clone()),
            millis: decode_ms,
        });
    }
    if thumbnail {
        let t = Arc::new(rgview_render::render::thumbnail(image.first(), THUMBNAIL_SIZE));
        lock(&shared.thumbnails).put(job.path.clone(), t.clone());
        (shared.notify)(LoadEvent::Thumbnail { path: job.path.clone(), thumbnail: Some(t) });
    }
}

/// Caches a finished image and removes its job. Returns whether the image is still wanted
/// and whether the gallery asked for its thumbnail. A result decoded with colour settings
/// that have changed since is dropped.
fn finish(
    shared: &Shared,
    job: &Job,
    image: Option<&Arc<LoadedImage>>,
    generation: u64,
) -> (bool, bool) {
    let mut pending = lock(&shared.pending);
    Shared::remove_pending(&mut pending, job);
    if shared.colour_generation() != generation {
        return (false, false);
    }
    if let Some(image) = image {
        lock(&shared.images).insert(job.path.clone(), image.clone());
    }
    (job.state.wanted.load(Ordering::SeqCst), job.state.thumbnail.load(Ordering::SeqCst))
}

fn run_thumbnail(shared: &Shared, job: &Job) {
    let (generation, target) = shared.colour_target();
    let cached = lock(&shared.images).lru.peek(&job.path).cloned();
    let thumbnail = match cached {
        Some(image) => Some(rgview_render::render::thumbnail(image.first(), THUMBNAIL_SIZE)),
        None => rgview_codecs::decode_file(&job.path).ok().map(|picture| {
            let icc = picture.icc_profile.clone();
            let first = picture.frames.into_iter().next().expect("at least one frame").image;
            // Shrink first, then convert the colours of the small copy.
            let mut t = rgview_render::render::thumbnail(&Pyramid::build(first), THUMBNAIL_SIZE);
            rgview_render::colour::convert(&mut t, icc.as_deref(), &target);
            t
        }),
    }
    .map(Arc::new);
    {
        let mut pending = lock(&shared.pending);
        if job.kind == Kind::Thumbnail {
            Shared::remove_pending(&mut pending, job);
        }
        if shared.colour_generation() != generation {
            return;
        }
        if let Some(t) = &thumbnail {
            lock(&shared.thumbnails).put(job.path.clone(), t.clone());
        }
    }
    (shared.notify)(LoadEvent::Thumbnail { path: job.path.clone(), thumbnail });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir()
                .join(format!("rgview-test-loader-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn png(&self, name: &str, w: u32, h: u32) -> PathBuf {
            let p = self.0.join(name);
            image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255])).save(&p).unwrap();
            p
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn loader() -> (Loader, mpsc::Receiver<LoadEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move |e| {
            let _ = lock(&tx).send(e);
        });
        (Loader::new(64 * MIB, notify, true), rx)
    }

    fn wait(rx: &mpsc::Receiver<LoadEvent>) -> LoadEvent {
        rx.recv_timeout(Duration::from_secs(20)).expect("event")
    }

    #[test]
    fn loads_reports_and_caches() {
        let dir = TempDir::new("load");
        let a = dir.png("a.png", 64, 32);
        let (loader, rx) = loader();
        loader.load(&a);
        match wait(&rx) {
            LoadEvent::Image { path, result: Ok(p), .. } => {
                assert_eq!(path, a);
                assert_eq!((p.width(), p.height()), (64, 32));
                assert_eq!(p.kind, FrameKind::Still);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(loader.is_cached(&a));
        // A second request is answered from the cache straight away.
        loader.load(&a);
        assert!(matches!(wait(&rx), LoadEvent::Image { millis: 0, result: Ok(_), .. }));
    }

    #[test]
    fn bad_file_reports_an_error() {
        let dir = TempDir::new("bad");
        let bad = dir.0.join("bad.jpg");
        std::fs::write(&bad, b"not a jpeg at all").unwrap();
        let (loader, rx) = loader();
        loader.load(&bad);
        assert!(matches!(wait(&rx), LoadEvent::Image { result: Err(_), .. }));
        assert!(!loader.is_cached(&bad));
    }

    #[test]
    fn preloads_fill_the_cache_without_reporting() {
        let dir = TempDir::new("preload");
        let files: Vec<PathBuf> = (0..4).map(|i| dir.png(&format!("{i}.png"), 40, 40)).collect();
        let (loader, rx) = loader();
        loader.preload(&files);
        for _ in 0..200 {
            if files.iter().all(|f| loader.is_cached(f)) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(files.iter().all(|f| loader.is_cached(f)));
        assert!(rx.try_recv().is_err(), "preloads must not report");
    }

    #[test]
    fn thumbnails_are_small() {
        let dir = TempDir::new("thumb");
        let a = dir.png("a.png", 800, 400);
        let (loader, rx) = loader();
        loader.thumbnail(&a);
        match wait(&rx) {
            LoadEvent::Thumbnail { thumbnail: Some(t), .. } => {
                assert_eq!((t.width, t.height), (THUMBNAIL_SIZE, THUMBNAIL_SIZE / 2));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn large_image_is_reported_before_and_after_its_levels_are_built() {
        let dir = TempDir::new("levels");
        let a = dir.png("a.png", 2100, 300);
        let (loader, rx) = loader();
        loader.load(&a);
        let first = match wait(&rx) {
            LoadEvent::Image { result: Ok(p), .. } => p,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(first.first().levels().len(), 1);
        let second = match wait(&rx) {
            LoadEvent::Image { result: Ok(p), .. } => p,
            other => panic!("unexpected {other:?}"),
        };
        assert!(second.is_complete());
        assert!(Arc::ptr_eq(first.first().full(), second.first().full()));
        assert_eq!(
            lock(&loader.shared.images).lru.peek(&a).map(|p| p.first().levels().len()),
            Some(second.first().levels().len())
        );
    }

    #[test]
    fn animated_files_load_every_frame() {
        let dir = TempDir::new("anim");
        let path = dir.0.join("a.gif");
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut enc = image::codecs::gif::GifEncoder::new(file);
            for v in [0u8, 120, 240] {
                let img = image::RgbaImage::from_pixel(6, 4, image::Rgba([v, v, v, 255]));
                enc.encode_frame(image::Frame::new(img)).unwrap();
            }
        }
        let (loader, rx) = loader();
        loader.load(&path);
        match wait(&rx) {
            LoadEvent::Image { result: Ok(p), .. } => {
                assert_eq!(p.kind, FrameKind::Animation);
                assert_eq!(p.frames.len(), 3);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn thumbnail_of_a_preloading_image_comes_from_the_same_decode() {
        let dir = TempDir::new("shared");
        let files: Vec<PathBuf> = (0..3).map(|i| dir.png(&format!("{i}.png"), 300, 200)).collect();
        let (loader, rx) = loader();
        loader.preload(&files);
        let mut pending_images = 0;
        for f in &files {
            if lock(&loader.shared.pending).contains_key(&(f.clone(), Kind::Image)) {
                pending_images += 1;
            }
            loader.thumbnail(f);
        }
        let mut got = HashSet::new();
        while got.len() < files.len() {
            if let LoadEvent::Thumbnail { path, thumbnail: Some(t) } = wait(&rx) {
                assert_eq!((t.width, t.height), (THUMBNAIL_SIZE, 128));
                got.insert(path);
            }
        }
        // No separate thumbnail job was queued for files that were already being decoded.
        assert!(pending_images > 0 || files.iter().all(|f| loader.is_cached(f)));
        assert!(
            !lock(&loader.shared.pending).keys().any(|(_, kind)| *kind == Kind::Thumbnail),
            "thumbnail jobs left behind"
        );
    }

    #[test]
    fn paused_background_work_waits_but_images_to_show_do_not() {
        let dir = TempDir::new("pause");
        let a = dir.png("a.png", 40, 40);
        let b = dir.png("b.png", 40, 40);
        let (loader, rx) = loader();
        loader.pause_background(true);
        loader.preload(std::slice::from_ref(&b));
        loader.load(&a);
        assert!(matches!(wait(&rx), LoadEvent::Image { result: Ok(_), .. }));
        thread::sleep(Duration::from_millis(100));
        assert!(!loader.is_cached(&b), "preload ran while paused");
        loader.pause_background(false);
        for _ in 0..200 {
            if loader.is_cached(&b) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(loader.is_cached(&b));
    }

    #[test]
    fn colour_changes_empty_the_cache_and_a_reload_works() {
        let dir = TempDir::new("colour");
        let a = dir.png("a.png", 40, 40);
        let (loader, rx) = loader();
        loader.load(&a);
        assert!(matches!(wait(&rx), LoadEvent::Image { result: Ok(_), .. }));
        assert!(loader.is_cached(&a));
        assert!(!loader.set_colour_management(true), "no change");
        assert!(loader.set_colour_management(false));
        assert!(!loader.is_cached(&a));
        loader.load(&a);
        assert!(matches!(wait(&rx), LoadEvent::Image { result: Ok(_), .. }));
        assert!(loader.is_cached(&a));
        // While off, a display profile change makes no difference to what is shown.
        assert!(!loader.set_display_profile(None));
    }

    #[test]
    fn results_decoded_before_a_colour_change_are_dropped() {
        let dir = TempDir::new("stale");
        let a = dir.png("a.png", 40, 40);
        let (loader, _rx) = loader();
        let state = Arc::new(JobState { wanted: AtomicBool::new(true), ..Default::default() });
        let job = Job { path: a.clone(), kind: Kind::Image, state };
        let generation = loader.shared.colour_generation();
        loader.set_colour_management(false);
        let image = Arc::new(LoadedImage::still(
            Format::Png,
            Arc::new(Pyramid::single(DecodedImage::new(1, 1, vec![0; 4]))),
        ));
        assert_eq!(finish(&loader.shared, &job, Some(&image), generation), (false, false));
        assert!(!loader.is_cached(&a));
    }

    #[test]
    fn cache_evicts_least_recently_used_over_budget() {
        let mut cache =
            ImageCache { lru: LruCache::unbounded(), bytes: 0, budget: 100 * 100 * 4 * 2 };
        let make = || {
            Arc::new(LoadedImage::still(
                Format::Png,
                Arc::new(Pyramid::build(DecodedImage::new(100, 100, vec![0; 100 * 100 * 4]))),
            ))
        };
        cache.insert("a".into(), make());
        cache.insert("b".into(), make());
        cache.insert("c".into(), make());
        assert_eq!(cache.lru.len(), 2);
        assert!(!cache.lru.contains(Path::new("a")));
        assert_eq!(cache.bytes, 2 * 100 * 100 * 4);
    }

    #[test]
    fn trimming_keeps_only_the_photo_on_screen_and_its_neighbours() {
        let one = 100 * 100 * 4;
        let mut cache = ImageCache { lru: LruCache::unbounded(), bytes: 0, budget: 10 * one };
        let make = || {
            Arc::new(LoadedImage::still(
                Format::Png,
                Arc::new(Pyramid::build(DecodedImage::new(100, 100, vec![0; one]))),
            ))
        };
        for name in ["1", "2", "3", "4", "5", "6", "7"] {
            cache.insert(name.into(), make());
        }
        let keep: Vec<PathBuf> = ["3", "4", "5", "missing"].iter().map(PathBuf::from).collect();
        cache.retain(&keep);
        let mut left: Vec<_> = cache.lru.iter().map(|(p, _)| p.clone()).collect();
        left.sort();
        assert_eq!(left, vec![PathBuf::from("3"), "4".into(), "5".into()]);
        assert_eq!(cache.bytes, 3 * one);
    }

    #[test]
    fn a_smaller_budget_drops_the_oldest_at_once() {
        // Other programs took memory: the re-checked budget is lower than the cache.
        let one = 100 * 100 * 4;
        let mut cache = ImageCache { lru: LruCache::unbounded(), bytes: 0, budget: 10 * one };
        for name in ["a", "b", "c", "d"] {
            cache.insert(
                name.into(),
                Arc::new(LoadedImage::still(
                    Format::Png,
                    Arc::new(Pyramid::build(DecodedImage::new(100, 100, vec![0; one]))),
                )),
            );
        }
        cache.budget = 2 * one;
        assert_eq!(cache.evict_over_budget(), 2);
        assert!(cache.lru.contains(Path::new("c")) && cache.lru.contains(Path::new("d")));
        // Even a budget below one photo keeps the most recent one.
        cache.budget = 1;
        cache.evict_over_budget();
        assert_eq!(cache.lru.len(), 1);
        assert!(cache.lru.contains(Path::new("d")));
    }

    #[test]
    fn budget_follows_the_spec_limits() {
        let b = default_cache_budget();
        assert!((MIN_CACHE_BYTES..=MAX_CACHE_BYTES).contains(&b));
    }

    #[test]
    fn budget_scales_with_free_memory() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let mb = |free: Option<u64>| budget_for_free_memory(free) / MIB;
        // A quarter of what is free...
        assert_eq!(mb(Some(6 * GIB)), 1536);
        assert_eq!(mb(Some(4 * GIB)), 1024);
        assert_eq!(mb(Some(2 * GIB)), 512);
        // ...at most 2 GB on a machine with lots free...
        assert_eq!(mb(Some(32 * GIB)), 2048);
        // ...at least 256 MB when little is free, and 1 GB if the OS does not say.
        assert_eq!(mb(Some(GIB / 2)), 256);
        assert_eq!(mb(None), 1024);
    }
}
