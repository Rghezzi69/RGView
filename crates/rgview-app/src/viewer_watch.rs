// SPDX-License-Identifier: GPL-3.0-or-later
//! The viewer's side of the File Watcher (spec 5.2): applies each batch of folder changes to
//! the list, the gallery and the image on screen.
//!
//! | Change                  | What happens                                                   |
//! | ----------------------- | -------------------------------------------------------------- |
//! | created                 | inserted at its sort position; the image on screen stays       |
//! | changed (on screen)     | loaded again, keeping zoom and pan                             |
//! | changed (other)         | its cached pixels and thumbnail are dropped                    |
//! | deleted (on screen)     | the next image is shown (the previous if it was the last)      |
//! | deleted (other)         | removed from the list and gallery                              |
//! | renamed                 | path updated in place and the list re-sorted; selection stays  |
//!
//! "Jump to newest file" (PRO-FW-05) shows a newly created file, unless the image on screen
//! has unsaved edits.

use rgview_core::watcher::{FolderChange, FolderWatcher, WatchMode};

use super::*;

#[derive(Default)]
pub(super) struct WatchState {
    /// Watching is switched on (setting `EnableFileWatcher`).
    pub(super) enabled: bool,
    pub(super) jump_to_newest: bool,
    watcher: Option<FolderWatcher>,
    /// Changes whenever watching starts or stops, so batches from an old watcher are ignored.
    token: u64,
    /// The image on screen is being loaded again after it changed on disk: keep the view.
    pub(super) keep_view: bool,
}

impl Viewer {
    /// Switches watching on or off (PRO-FW-01).
    pub fn set_watching(&mut self, on: bool) {
        self.watch.enabled = on;
        self.restart_watcher();
        self.update_status();
    }

    pub fn set_jump_to_newest(&mut self, on: bool) {
        self.watch.jump_to_newest = on;
    }

    /// Watches the folder being browsed, if watching is on; stops any earlier watcher.
    pub(super) fn restart_watcher(&mut self) {
        self.watch.token += 1;
        self.watch.watcher = None;
        let (true, Some(dir)) = (self.watch.enabled, self.dir.clone()) else {
            return;
        };
        let token = self.watch.token;
        std::thread::Builder::new()
            .name("watch-start".into())
            .spawn(move || {
                let started = FolderWatcher::start(&dir, move |changes| {
                    post(move |app| app.ui.viewer.folder_changed(token, changes));
                });
                post(move |app| app.ui.viewer.watcher_started(token, &dir, started));
            })
            .expect("failed to start watching");
    }

    fn watcher_started(&mut self, token: u64, dir: &Path, started: Result<FolderWatcher, String>) {
        if token != self.watch.token {
            return; // switched off, or another folder opened, meanwhile
        }
        match started {
            Ok(w) => self.watch.watcher = Some(w),
            Err(e) => {
                log::warn!("could not watch {}: {e}", dir.display());
                self.set_status(&text!(invoke_cannot_watch, e));
            }
        }
        self.update_status();
    }

    /// Text for the status bar when the folder is polled rather than watched natively
    /// (PRO-FW-03).
    pub(super) fn watch_note(&self) -> Option<String> {
        let w = self.watch.watcher.as_ref()?;
        (w.mode() == WatchMode::Polling).then(|| text!(invoke_polling_note))
    }

    fn folder_changed(&mut self, token: u64, changes: Vec<FolderChange>) {
        if token != self.watch.token || self.dir.is_none() {
            return;
        }
        let mut current = self.index.and_then(|i| self.files.get(i)).map(|f| f.path.clone());
        // Where to go if the image on screen is deleted: the one after it, or before if last.
        let mut after_removal: Option<Option<PathBuf>> = None;
        let mut current_changed = false;
        let mut newest: Option<PathBuf> = None;

        for change in changes {
            match change {
                FolderChange::Added(entry) | FolderChange::Changed(entry) => {
                    let path = entry.path.clone();
                    self.loader.invalidate(&path);
                    self.thumbs.remove(&path);
                    match self.files.iter().position(|f| f.path == path) {
                        Some(pos) => {
                            if current.as_ref() == Some(&path) {
                                current_changed = true;
                                if let Some(shown) = &mut self.shown {
                                    shown.file_size = Some(entry.size);
                                }
                            }
                            self.files[pos] = entry;
                        }
                        None => {
                            log::info!("new file {}", path.display());
                            self.files.push(entry);
                            newest = Some(path);
                        }
                    }
                }
                FolderChange::Removed(path) => {
                    self.loader.invalidate(&path);
                    self.thumbs.remove(&path);
                    let Some(pos) = self.files.iter().position(|f| f.path == path) else {
                        continue; // already gone (deleted from RGView)
                    };
                    self.files.remove(pos);
                    if current.as_ref() == Some(&path) {
                        log::info!("the image on screen was deleted: {}", path.display());
                        let next = self
                            .files
                            .get(pos)
                            .or_else(|| pos.checked_sub(1).and_then(|p| self.files.get(p)));
                        after_removal = Some(next.map(|f| f.path.clone()));
                        current = None;
                    } else if newest.as_ref() == Some(&path) {
                        newest = None;
                    }
                    // The image chosen to follow a deleted one may itself be deleted.
                    if let Some(Some(next)) = &after_removal
                        && next == &path
                    {
                        let next = self
                            .files
                            .get(pos)
                            .or_else(|| pos.checked_sub(1).and_then(|p| self.files.get(p)));
                        after_removal = Some(next.map(|f| f.path.clone()));
                    }
                }
                FolderChange::Renamed { from, to } => {
                    self.loader.invalidate(&from);
                    if let Some(thumb) = self.thumbs.remove(&from) {
                        self.thumbs.insert(to.path.clone(), thumb);
                    }
                    let new_path = to.path.clone();
                    match self.files.iter().position(|f| f.path == from) {
                        Some(pos) => self.files[pos] = to,
                        None => {
                            self.files.push(to);
                            newest = Some(new_path.clone());
                        }
                    }
                    if current.as_ref() == Some(&from) {
                        current = Some(new_path.clone());
                        self.renamed_on_screen(&from, &new_path);
                    }
                }
            }
        }

        folder::sort_files(&mut self.files, self.sort_by, self.sort_order);
        let position = |p: &PathBuf| self.files.iter().position(|f| &f.path == p);

        if let Some(next) = after_removal {
            // Spec 5.2: show the next image, or the empty-folder state if none is left.
            self.index = None;
            self.requested = None;
            match next.as_ref().and_then(position) {
                Some(i) => self.show_index(i),
                None => {
                    self.leave_image();
                    self.clear_image();
                    self.show_empty_folder();
                }
            }
        } else if let Some(i) = newest
            .as_ref()
            .filter(|_| self.watch.jump_to_newest && !self.is_edited())
            .and_then(position)
        {
            // PRO-FW-05: tethered shooting shows each new photo as it arrives.
            self.show_index(i);
        } else if current.is_none() && self.shown.is_none() && !self.files.is_empty() {
            // The folder was empty: show what arrived.
            let i = newest.as_ref().and_then(position).unwrap_or(0);
            self.show_index(i);
        } else {
            self.index = current.as_ref().and_then(position);
            if current_changed && let Some(path) = current {
                // Load it again after the write settled; keep zoom and pan (spec 5.2).
                self.watch.keep_view = true;
                self.requested = Some(path.clone());
                self.loader.load(&path);
            }
            if let Some(i) = self.index {
                self.preload_neighbours(i);
            }
        }
        if let (Some(w), Some(i)) = (self.window(), self.index) {
            w.set_gallery_current(i as i32);
        }
        self.refresh_gallery();
        self.update_status();
    }

    /// The image on screen was renamed outside RGView: follow it.
    fn renamed_on_screen(&mut self, from: &Path, path: &Path) {
        self.requested = Some(path.to_path_buf());
        match &mut self.shown {
            Some(shown) if shown.path.as_deref() == Some(from) => {
                shown.path = Some(path.to_path_buf());
                shown.name = display_name(path);
            }
            // Still loading under the old name: load it under the new one.
            _ => self.loader.load(path),
        }
    }
}
