// SPDX-License-Identifier: GPL-3.0-or-later
//! File Watcher (spec 5.2): keeps the browsed folder's list in step with the disk.
//!
//! - PRO-FW-02: changes are debounced per path for 300 ms, and a new or changed file is passed
//!   on only once it can be opened for reading and its size has stopped changing, so
//!   half-written exports are never decoded.
//! - PRO-FW-03: native watchers (ReadDirectoryChangesW, FSEvents, inotify); on network drives,
//!   or if the native watcher cannot start, the folder is polled every 2 s instead.
//! - PRO-FW-04: only supported images, and only the folder itself (not subfolders).
//! - PRO-FW-06: changes are handed over in batches, at most one batch every 250 ms, so a burst
//!   of new files does not flood the UI thread.
//!
//! Everything here runs on worker threads; the batches go to a callback that posts them to
//! the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, PollWatcher, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, NoCache, RecommendedCache, new_debouncer_opt};

use crate::folder::FileEntry;

/// PRO-FW-02.
pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// PRO-FW-03.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// PRO-FW-06.
pub const BATCH_INTERVAL: Duration = Duration::from_millis(250);
/// How often files still being written are checked again.
const SETTLE_CHECK: Duration = Duration::from_millis(100);
/// Least time between checks for listed files that vanished in an unpaired rename.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// How long a new or changed file must go unwritten before it is shown.
const SETTLE_QUIET: Duration = Duration::from_millis(250);
/// A file that is still not readable after this long is passed on anyway (it then shows the
/// usual "cannot open" message rather than never appearing).
const SETTLE_LIMIT: Duration = Duration::from_secs(60);

/// One change to the browsed folder, ready to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderChange {
    /// A new image, fully written.
    Added(FileEntry),
    /// An image's contents changed (and it is fully written again).
    Changed(FileEntry),
    /// An image was deleted, or moved out of the folder.
    Removed(PathBuf),
    /// An image was renamed within the folder.
    Renamed { from: PathBuf, to: FileEntry },
}

/// How the folder is being watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchMode {
    Native,
    /// Polling every [`POLL_INTERVAL`] (network drive, or no native watcher).
    Polling,
}

/// Either kind of debouncer; only kept so dropping it stops watching.
type AnyDebouncer = Box<dyn std::any::Any + Send>;

/// Watches one folder until dropped.
pub struct FolderWatcher {
    mode: WatchMode,
    stop: Arc<AtomicBool>,
    // Dropping the debouncer stops watching; the settle thread then ends.
    _debouncer: AnyDebouncer,
}

impl FolderWatcher {
    /// Starts watching `dir`. `on_batch` receives each batch of changes on a worker thread.
    /// Touches the file system: call from a worker thread.
    pub fn start(
        dir: &Path,
        on_batch: impl Fn(Vec<FolderChange>) + Send + 'static,
    ) -> Result<FolderWatcher, String> {
        let (tx, rx) = mpsc::channel::<DebounceEventResult>();
        let stop = Arc::new(AtomicBool::new(false));
        // The images already there, so a later write counts as "changed" rather than "added".
        // Taken before watching starts, so no new file can slip in between unnoticed.
        let known = crate::folder::scan_folder(dir)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|f| (f.path, (f.size, f.modified)))
            .collect();
        let poll = rgview_platform::is_network_path(dir);
        // macOS reports changes under the folder's real path (links resolved), so it is watched
        // under that path too: otherwise the debouncer cannot match a rename's two halves by
        // file ID (found by CI on macOS, 2026-11-29). Windows and Linux report the path as
        // given. Changes are mapped back to `dir` in `settle_loop`.
        let watched = if cfg!(target_os = "macos") {
            std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
        } else {
            dir.to_path_buf()
        };
        let (debouncer, mode) = if poll {
            (start_polling(&watched, tx)?, WatchMode::Polling)
        } else {
            match start_native(&watched, tx.clone()) {
                Ok(d) => (d, WatchMode::Native),
                Err(e) => {
                    log::warn!("native watcher failed ({e}); polling {} instead", dir.display());
                    (start_polling(&watched, tx)?, WatchMode::Polling)
                }
            }
        };
        log::info!("watching {} ({mode:?})", dir.display());
        let dir = dir.to_path_buf();
        let stop_flag = stop.clone();
        thread::Builder::new()
            .name("folder-watch".into())
            .spawn(move || settle_loop(&dir, known, &rx, &stop_flag, &on_batch))
            .map_err(|e| e.to_string())?;
        Ok(FolderWatcher { mode, stop, _debouncer: debouncer })
    }

    pub fn mode(&self) -> WatchMode {
        self.mode
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn start_native(dir: &Path, tx: mpsc::Sender<DebounceEventResult>) -> Result<AnyDebouncer, String> {
    let mut d = new_debouncer_opt::<_, RecommendedWatcher, RecommendedCache>(
        DEBOUNCE,
        None,
        tx,
        RecommendedCache::new(),
        notify::Config::default(),
    )
    .map_err(|e| e.to_string())?;
    d.watch(dir, RecursiveMode::NonRecursive).map_err(|e| e.to_string())?;
    Ok(Box::new(d))
}

fn start_polling(
    dir: &Path,
    tx: mpsc::Sender<DebounceEventResult>,
) -> Result<AnyDebouncer, String> {
    let config = notify::Config::default().with_poll_interval(POLL_INTERVAL);
    let mut d = new_debouncer_opt::<_, PollWatcher, NoCache>(DEBOUNCE, None, tx, NoCache, config)
        .map_err(|e| e.to_string())?;
    d.watch(dir, RecursiveMode::NonRecursive).map_err(|e| e.to_string())?;
    Ok(Box::new(d))
}

/// A change seen by the OS, before the file is known to be ready.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Raw {
    Written(PathBuf),
    Removed(PathBuf),
    Renamed(PathBuf, PathBuf),
}

/// `path` as it would be written under `dir`, the folder as RGView opened it, when the system
/// reported it under `real_dir`, the same folder with links resolved.
fn as_opened(dir: &Path, real_dir: Option<&Path>, path: &Path) -> PathBuf {
    match real_dir.and_then(|real| path.strip_prefix(real).ok()) {
        Some(rest) => dir.join(rest),
        None => path.to_path_buf(),
    }
}

/// Turns debounced events into raw changes for supported images directly inside `dir`.
fn raw_changes(dir: &Path, kind: EventKind, paths: &[PathBuf]) -> Vec<Raw> {
    let ours = |p: &Path| p.parent() == Some(dir) && rgview_codecs::is_supported(p);
    match kind {
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if paths.len() == 2 => {
            let (from, to) = (&paths[0], &paths[1]);
            match (ours(from), ours(to)) {
                (true, true) => vec![Raw::Renamed(from.clone(), to.clone())],
                (true, false) => vec![Raw::Removed(from.clone())],
                (false, true) => vec![Raw::Written(to.clone())],
                (false, false) => Vec::new(),
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) | EventKind::Remove(_) => {
            paths.iter().filter(|p| ours(p)).map(|p| Raw::Removed(p.clone())).collect()
        }
        EventKind::Create(_)
        | EventKind::Modify(ModifyKind::Name(_))
        | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any | ModifyKind::Other)
        | EventKind::Any => {
            paths.iter().filter(|p| ours(p)).map(|p| Raw::Written(p.clone())).collect()
        }
        // Metadata (times, permissions) and access events do not change the picture.
        _ => Vec::new(),
    }
}

/// A file waiting to finish being written.
struct Settling {
    /// The rename that brought it here, if any (`from`).
    renamed_from: Option<PathBuf>,
    first_seen: Instant,
    last_size: Option<u64>,
}

/// A file's size and modified time as last reported.
type Stamp = (u64, Option<std::time::SystemTime>);

/// Receives debounced events, waits for new or changed files to be ready, and hands changes
/// over in batches. `known` holds the images in the folder with their last reported stamp: a
/// write event that leaves both the same (Windows sends late ones after a file is closed) is
/// not a change, so the image is not decoded again (found by AT-05, 2026-11-26).
fn settle_loop(
    dir: &Path,
    mut known: HashMap<PathBuf, Stamp>,
    rx: &mpsc::Receiver<DebounceEventResult>,
    stop: &AtomicBool,
    on_batch: &impl Fn(Vec<FolderChange>),
) {
    let mut settling: HashMap<PathBuf, Settling> = HashMap::new();
    let mut ready: Vec<FolderChange> = Vec::new();
    let mut last_batch: Option<Instant> = None;
    // The folder with any links resolved. macOS reports changes under this path (for example
    // /private/var/… for a folder opened as /var/…); they are mapped back to the path RGView
    // opened, so they match the file list (found by the first CI run on macOS, 2026-11-29).
    let real_dir = std::fs::canonicalize(dir).ok().filter(|r| r != dir);
    let mut last_sweep: Option<Instant> = None;
    let mut sweep_due = false;

    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let wait = if settling.is_empty() && ready.is_empty() {
            Duration::from_millis(500)
        } else {
            SETTLE_CHECK
        };
        match rx.recv_timeout(wait) {
            Ok(Ok(events)) => {
                // A rename reported without its other half (macOS reports each name on its
                // own, and the old name can go missing: found by CI, 2026-11-29). Afterwards,
                // listed files that no longer exist are reported as removed.
                // On macOS the new name may come as a plain "created", so that counts too, at
                // most once a second to keep large folders cheap.
                let unpaired_rename = events.iter().any(|e| {
                    matches!(
                        e.kind,
                        EventKind::Modify(ModifyKind::Name(RenameMode::Any | RenameMode::To))
                    ) || (cfg!(target_os = "macos") && matches!(e.kind, EventKind::Create(_)))
                });
                sweep_due |= unpaired_rename;
                for event in events {
                    let paths: Vec<PathBuf> = event
                        .paths
                        .iter()
                        .map(|p| as_opened(dir, real_dir.as_deref(), p))
                        .collect();
                    for raw in raw_changes(dir, event.kind, &paths) {
                        match raw {
                            Raw::Written(p) => {
                                settling.entry(p).or_insert_with(|| Settling {
                                    renamed_from: None,
                                    first_seen: Instant::now(),
                                    last_size: None,
                                });
                            }
                            Raw::Removed(p) => {
                                settling.remove(&p);
                                if known.remove(&p).is_some() {
                                    ready.push(FolderChange::Removed(p));
                                }
                            }
                            Raw::Renamed(from, to) => {
                                settling.remove(&from);
                                settling.insert(
                                    to,
                                    Settling {
                                        renamed_from: Some(from),
                                        first_seen: Instant::now(),
                                        last_size: None,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            Ok(Err(errors)) => {
                for e in errors {
                    log::warn!("folder watcher: {e}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        if sweep_due && last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_INTERVAL) {
            sweep_due = false;
            last_sweep = Some(Instant::now());
            let gone: Vec<PathBuf> = known
                .keys()
                .filter(|p| !settling.contains_key(*p) && !p.exists())
                .cloned()
                .collect();
            for p in gone {
                known.remove(&p);
                ready.push(FolderChange::Removed(p));
            }
        }

        // Files that have finished being written.
        let mut done = Vec::new();
        for (path, s) in &mut settling {
            match readiness(path, s) {
                Readiness::Ready(entry) => done.push((path.clone(), Some(entry))),
                Readiness::Gone => done.push((path.clone(), None)),
                Readiness::Waiting if s.first_seen.elapsed() > SETTLE_LIMIT => {
                    log::warn!("{} still not readable; showing it anyway", path.display());
                    done.push((path.clone(), FileEntry::from_path(path)));
                }
                Readiness::Waiting => {}
            }
        }
        for (path, entry) in done {
            let Some(s) = settling.remove(&path) else { continue };
            match (entry, s.renamed_from) {
                (Some(mut entry), Some(from)) if known.remove(&from).is_some() => {
                    entry.date_taken = rgview_codecs::read_date_taken(&entry.path);
                    known.insert(path, (entry.size, entry.modified));
                    ready.push(FolderChange::Renamed { from, to: entry });
                }
                (Some(mut entry), _) => {
                    let stamp = (entry.size, entry.modified);
                    match known.insert(path, stamp) {
                        Some(old) if old == stamp => {} // nothing new in the file
                        Some(_) => {
                            entry.date_taken = rgview_codecs::read_date_taken(&entry.path);
                            ready.push(FolderChange::Changed(entry));
                        }
                        None => {
                            entry.date_taken = rgview_codecs::read_date_taken(&entry.path);
                            ready.push(FolderChange::Added(entry));
                        }
                    }
                }
                (None, from) => {
                    // Written and then deleted again before it settled.
                    if let Some(from) = from.filter(|f| known.remove(f).is_some()) {
                        ready.push(FolderChange::Removed(from));
                    }
                    if known.remove(&path).is_some() {
                        ready.push(FolderChange::Removed(path));
                    }
                }
            }
        }

        if !ready.is_empty() && last_batch.is_none_or(|t| t.elapsed() >= BATCH_INTERVAL) {
            log::debug!("folder watcher: {} changes", ready.len());
            on_batch(std::mem::take(&mut ready));
            last_batch = Some(Instant::now());
        }
    }
}

enum Readiness {
    Ready(FileEntry),
    Waiting,
    Gone,
}

/// A file is ready once it opens for reading, its size is the same as at the last check, and
/// it has not been written for [`SETTLE_QUIET`]. Windows refuses to open a file another program
/// is still writing; macOS and Linux do not, so there the quiet time is what stops a writer's
/// short pause from showing half a file (found by CI on macOS, 2026-11-29).
fn readiness(path: &Path, s: &mut Settling) -> Readiness {
    let Ok(meta) = std::fs::metadata(path) else { return Readiness::Gone };
    if !meta.is_file() {
        return Readiness::Gone;
    }
    let size = meta.len();
    let stable = s.last_size == Some(size);
    s.last_size = Some(size);
    // A modified time in the future (a clock out of step) counts as quiet.
    let quiet = meta
        .modified()
        .ok()
        .and_then(|m| std::time::SystemTime::now().duration_since(m).ok())
        .is_none_or(|age| age >= SETTLE_QUIET);
    if !stable || !quiet || std::fs::File::open(path).is_err() {
        return Readiness::Waiting;
    }
    FileEntry::from_path(path).map_or(Readiness::Gone, Readiness::Ready)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("rgview-watch-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    type Seen = Arc<Mutex<Vec<(Instant, Vec<FolderChange>)>>>;

    fn watch(dir: &Path) -> (FolderWatcher, Seen) {
        let seen: Seen = Arc::default();
        let s = seen.clone();
        let w = FolderWatcher::start(dir, move |batch| {
            s.lock().unwrap().push((Instant::now(), batch));
        })
        .unwrap();
        (w, seen)
    }

    fn all(seen: &Seen) -> Vec<FolderChange> {
        seen.lock().unwrap().iter().flat_map(|(_, b)| b.clone()).collect()
    }

    /// Waits until `check` passes on the changes so far, or panics after a few seconds.
    fn wait_for(seen: &Seen, what: &str, check: impl Fn(&[FolderChange]) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if check(&all(seen)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("{what}: got {:?}", all(seen));
    }

    fn name(p: &Path) -> String {
        p.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn changes_reported_under_the_real_path_map_back_to_the_opened_folder() {
        // macOS: a folder opened as /var/… is reported as /private/var/….
        let (dir, real) = (Path::new("/var/photos"), Path::new("/private/var/photos"));
        assert_eq!(as_opened(dir, Some(real), &real.join("a.jpg")), dir.join("a.jpg"));
        assert_eq!(as_opened(dir, Some(real), &dir.join("b.jpg")), dir.join("b.jpg"));
        assert_eq!(as_opened(dir, None, &dir.join("c.jpg")), dir.join("c.jpg"));
        let elsewhere = Path::new("/somewhere/else.jpg");
        assert_eq!(as_opened(dir, Some(real), elsewhere), elsewhere);
    }

    #[test]
    fn raw_events_keep_only_supported_images_in_the_folder() {
        let dir = Path::new("/photos");
        let create = EventKind::Create(notify::event::CreateKind::File);
        let jpg = dir.join("a.jpg");
        assert_eq!(
            raw_changes(dir, create, std::slice::from_ref(&jpg)),
            vec![Raw::Written(jpg.clone())]
        );
        assert!(raw_changes(dir, create, &[dir.join("notes.txt")]).is_empty());
        assert!(raw_changes(dir, create, &[dir.join("sub").join("b.jpg")]).is_empty());
        let rename = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
        // Renamed to another type: it leaves the list.
        assert_eq!(
            raw_changes(dir, rename, &[jpg.clone(), dir.join("a.bak")]),
            vec![Raw::Removed(jpg.clone())]
        );
        // A temporary name renamed to an image: it arrives.
        assert_eq!(
            raw_changes(dir, rename, &[dir.join("a.tmp"), jpg.clone()]),
            vec![Raw::Written(jpg)]
        );
    }

    #[test]
    fn create_change_rename_and_delete_are_reported() {
        let tmp = TempDir::new("events");
        let (_w, seen) = watch(&tmp.0);
        let a = tmp.0.join("a.png");
        std::fs::write(&a, b"one").unwrap();
        wait_for(&seen, "added", |c| {
            c.iter().any(|x| matches!(x, FolderChange::Added(e) if e.path == a))
        });
        // Not an image: ignored.
        std::fs::write(tmp.0.join("notes.txt"), b"x").unwrap();

        std::fs::write(&a, b"two, longer").unwrap();
        wait_for(&seen, "changed", |c| {
            c.iter().any(|x| matches!(x, FolderChange::Changed(e) if e.path == a && e.size == 11))
        });

        let b = tmp.0.join("b.png");
        std::fs::rename(&a, &b).unwrap();
        wait_for(&seen, "renamed or removed and added", |c| {
            let renamed = c.iter().any(
                |x| matches!(x, FolderChange::Renamed { from, to } if from == &a && to.path == b),
            );
            let moved = c.iter().any(|x| x == &FolderChange::Removed(a.clone()))
                && c.iter().filter(|x| matches!(x, FolderChange::Added(e) if e.path == b)).count()
                    == 1;
            renamed || moved
        });

        std::fs::remove_file(&b).unwrap();
        wait_for(&seen, "removed", |c| c.iter().any(|x| x == &FolderChange::Removed(b.clone())));
        assert!(
            all(&seen).iter().all(|c| match c {
                FolderChange::Added(e) | FolderChange::Changed(e) => name(&e.path) != "notes.txt",
                _ => true,
            }),
            "text file reported"
        );
    }

    #[test]
    fn a_burst_of_files_arrives_once_each_in_few_batches() {
        // PRO-FW-06 (scaled down): 200 new files, each reported once, in batches at least
        // 250 ms apart.
        let tmp = TempDir::new("burst");
        let (_w, seen) = watch(&tmp.0);
        for i in 0..200 {
            std::fs::write(tmp.0.join(format!("img {i:03}.jpg")), b"jpeg").unwrap();
        }
        wait_for(&seen, "all added", |c| {
            c.iter().filter(|x| matches!(x, FolderChange::Added(_))).count() >= 200
        });
        thread::sleep(Duration::from_millis(600));
        let batches = seen.lock().unwrap().clone();
        let added: Vec<_> = batches
            .iter()
            .flat_map(|(_, b)| b)
            .filter_map(|c| match c {
                FolderChange::Added(e) => Some(e.path.clone()),
                _ => None,
            })
            .collect();
        let mut unique = added.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), added.len(), "a file was added twice");
        for pair in batches.windows(2) {
            let gap = pair[1].0 - pair[0].0;
            assert!(gap >= BATCH_INTERVAL - Duration::from_millis(20), "batches {gap:?} apart");
        }
    }

    #[test]
    fn a_streamed_file_is_reported_exactly_once() {
        // AT-05's pattern: a tethering app writes each file in 1 MB pieces over about 0.3 s.
        // Late write events after the file closes must not report it again as changed.
        let tmp = TempDir::new("streamed");
        let (_w, seen) = watch(&tmp.0);
        for n in 0..4 {
            let path = tmp.0.join(format!("shot {n}.tif"));
            let mut file = std::fs::File::create(&path).unwrap();
            for _ in 0..8 {
                use std::io::Write;
                file.write_all(&[7u8; 1 << 20]).unwrap();
                file.flush().unwrap();
                thread::sleep(Duration::from_millis(35));
            }
            drop(file);
            thread::sleep(Duration::from_millis(200));
        }
        wait_for(&seen, "four added", |c| c.len() >= 4);
        thread::sleep(Duration::from_millis(1500));
        let changes = all(&seen);
        assert_eq!(changes.len(), 4, "{changes:#?}");
        assert!(changes.iter().all(|c| matches!(c, FolderChange::Added(e) if e.size == 8 << 20)));
    }

    #[test]
    fn a_file_still_being_written_waits() {
        // PRO-FW-02: the file grows for a while; it is reported once, at its final size.
        let tmp = TempDir::new("growing");
        let (_w, seen) = watch(&tmp.0);
        let path = tmp.0.join("big.tif");
        let mut file = std::fs::File::create(&path).unwrap();
        for _ in 0..8 {
            use std::io::Write;
            file.write_all(&[0u8; 64 * 1024]).unwrap();
            file.flush().unwrap();
            thread::sleep(Duration::from_millis(150));
        }
        drop(file);
        wait_for(&seen, "added", |c| !c.is_empty());
        thread::sleep(Duration::from_millis(800));
        let changes = all(&seen);
        let first = changes.iter().find_map(|c| match c {
            FolderChange::Added(e) => Some(e.size),
            _ => None,
        });
        // Added once; if a later write slipped past the debounce, a Changed follows with the
        // final size, never a second Added.
        assert!(first.is_some(), "{changes:?}");
        let last_size = changes.iter().rev().find_map(|c| match c {
            FolderChange::Added(e) | FolderChange::Changed(e) => Some(e.size),
            _ => None,
        });
        assert_eq!(last_size, Some(8 * 64 * 1024));
        assert_eq!(changes.iter().filter(|c| matches!(c, FolderChange::Added(_))).count(), 1);
    }
}
