// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of images being browsed: one folder's supported files (FMT-01), or the files
//! given on the command line. Scanning touches the disk, so call it from a worker thread.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rgview_codecs::DateTaken;

use crate::command::{SortBy, SortOrder};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// EXIF date taken; filled in by [`read_dates_taken`] only when sorting by it.
    pub date_taken: Option<DateTaken>,
}

impl FileEntry {
    /// Reads the entry's metadata. `None` if it is not a readable regular file.
    pub fn from_path(path: &Path) -> Option<FileEntry> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(FileEntry {
            path: path.to_path_buf(),
            name: path.file_name()?.to_string_lossy().into_owned(),
            size: meta.len(),
            modified: meta.modified().ok(),
            date_taken: None,
        })
    }
}

/// The supported images directly inside `dir` (not in subfolders), unsorted.
pub fn scan_folder(dir: &Path) -> io::Result<Vec<FileEntry>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !rgview_codecs::is_supported(&path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        // Follow symbolic links to files; skip folders that happen to be named like images.
        let meta = if meta.is_symlink() { fs::metadata(&path).unwrap_or(meta) } else { meta };
        if !meta.is_file() {
            continue;
        }
        files.push(FileEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path,
            size: meta.len(),
            modified: meta.modified().ok(),
            date_taken: None,
        });
    }
    Ok(files)
}

/// Reads the EXIF date taken of every file, on several threads. Touches the disk: call from a
/// worker thread.
pub fn read_dates_taken(files: &mut [FileEntry]) {
    if files.is_empty() {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8);
    let chunk = files.len().div_ceil(threads).max(16);
    std::thread::scope(|scope| {
        for part in files.chunks_mut(chunk) {
            scope.spawn(move || {
                for f in part {
                    f.date_taken = rgview_codecs::read_date_taken(&f.path);
                }
            });
        }
    });
}

/// Sorts files in place (spec 4.2). Ties fall back to name order so the result is stable.
/// By date taken, files without one (screenshots, drawings) come after the photos in either
/// order. Call [`read_dates_taken`] first.
pub fn sort_files(files: &mut [FileEntry], by: SortBy, order: SortOrder) {
    files.sort_by(|a, b| {
        if by == SortBy::DateTaken {
            match (a.date_taken, b.date_taken) {
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                _ => {}
            }
        }
        let primary = match by {
            SortBy::Name => Ordering::Equal,
            SortBy::DateModified => a.modified.cmp(&b.modified),
            SortBy::DateTaken => a.date_taken.cmp(&b.date_taken),
            SortBy::FileSize => a.size.cmp(&b.size),
        };
        let ordering = primary.then_with(|| natural_cmp(&a.name, &b.name));
        match order {
            SortOrder::Ascending => ordering,
            SortOrder::Descending => ordering.reverse(),
        }
    });
}

/// Natural order: numbers compare by value, so "IMG_2" comes before "IMG_10"; letters
/// compare without regard to case.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let na = take_digits(&mut ai);
                let nb = take_digits(&mut bi);
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                let la = ca.to_lowercase();
                let lb = cb.to_lowercase();
                let ord = la.cmp(lb);
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        s.push(c);
        it.next();
    }
    s
}

/// The next (or previous) sibling folder, in natural name order, that contains at least one
/// supported image. `None` at the end of the list or if `dir` has no parent.
pub fn adjacent_folder(dir: &Path, forward: bool) -> io::Result<Option<PathBuf>> {
    let Some(parent) = dir.parent() else { return Ok(None) };
    let mut siblings: Vec<PathBuf> = fs::read_dir(parent)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    siblings.sort_by(|a, b| natural_cmp(&file_name(a), &file_name(b)));
    let Some(pos) = siblings.iter().position(|p| p == dir) else { return Ok(None) };
    let candidates: Box<dyn Iterator<Item = &PathBuf>> = if forward {
        Box::new(siblings[pos + 1..].iter())
    } else {
        Box::new(siblings[..pos].iter().rev())
    };
    for candidate in candidates {
        if has_supported_image(candidate) {
            return Ok(Some(candidate.clone()));
        }
    }
    Ok(None)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn has_supported_image(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|e| {
            let p = e.path();
            rgview_codecs::is_supported(&p) && p.is_file()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn natural_order() {
        let mut names =
            vec!["IMG_10.jpg", "img_2.jpg", "IMG_1.jpg", "a.png", "IMG_02.jpg", "B.png"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec!["a.png", "B.png", "IMG_1.jpg", "IMG_02.jpg", "img_2.jpg", "IMG_10.jpg"]
        );
    }

    #[test]
    fn natural_order_handles_huge_numbers() {
        assert_eq!(
            natural_cmp("x99999999999999999999999", "x100000000000000000000000"),
            Ordering::Less
        );
    }

    fn entry(name: &str, size: u64, secs: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(name),
            name: name.into(),
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            date_taken: None,
        }
    }

    fn names(files: &[FileEntry]) -> Vec<&str> {
        files.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn sorts_by_each_key_and_order() {
        let mut files =
            vec![entry("c10.jpg", 5, 100), entry("c2.jpg", 50, 300), entry("a.jpg", 20, 200)];
        sort_files(&mut files, SortBy::Name, SortOrder::Ascending);
        assert_eq!(names(&files), ["a.jpg", "c2.jpg", "c10.jpg"]);
        sort_files(&mut files, SortBy::Name, SortOrder::Descending);
        assert_eq!(names(&files), ["c10.jpg", "c2.jpg", "a.jpg"]);
        sort_files(&mut files, SortBy::FileSize, SortOrder::Ascending);
        assert_eq!(names(&files), ["c10.jpg", "a.jpg", "c2.jpg"]);
        sort_files(&mut files, SortBy::DateModified, SortOrder::Descending);
        assert_eq!(names(&files), ["c2.jpg", "a.jpg", "c10.jpg"]);
    }

    #[test]
    fn date_taken_sorts_photos_first_in_either_order() {
        let taken =
            |y| Some(DateTaken { year: y, month: 1, day: 1, hour: 0, minute: 0, second: 0 });
        let mut files = vec![entry("b.png", 1, 1), entry("c.jpg", 1, 1), entry("a.jpg", 1, 1)];
        files[1].date_taken = taken(2020);
        files[2].date_taken = taken(2024);
        sort_files(&mut files, SortBy::DateTaken, SortOrder::Ascending);
        assert_eq!(names(&files), ["c.jpg", "a.jpg", "b.png"]);
        sort_files(&mut files, SortBy::DateTaken, SortOrder::Descending);
        assert_eq!(names(&files), ["a.jpg", "c.jpg", "b.png"]);
    }

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir()
                .join(format!("rgview-test-folder-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn file(&self, rel: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"x").unwrap();
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_keeps_only_supported_files_and_is_not_recursive() {
        let t = TempTree::new("scan");
        for f in ["a.jpg", "b.JPEG", "c.png", "d.gif", "e.txt", "sub/f.jpg"] {
            t.file(f);
        }
        fs::create_dir_all(t.0.join("folder.jpg")).unwrap();
        let mut files = scan_folder(&t.0).unwrap();
        sort_files(&mut files, SortBy::Name, SortOrder::Ascending);
        assert_eq!(names(&files), ["a.jpg", "b.JPEG", "c.png", "d.gif"]);
    }

    #[test]
    fn adjacent_folders_skip_folders_without_images() {
        let t = TempTree::new("adjacent");
        t.file("shoot1/a.jpg");
        t.file("shoot2/notes.txt");
        t.file("shoot10/b.png");
        let s1 = t.0.join("shoot1");
        let s10 = t.0.join("shoot10");
        assert_eq!(adjacent_folder(&s1, true).unwrap(), Some(s10.clone()));
        assert_eq!(adjacent_folder(&s10, false).unwrap(), Some(s1.clone()));
        assert_eq!(adjacent_folder(&s10, true).unwrap(), None);
        assert_eq!(adjacent_folder(&s1, false).unwrap(), None);
    }
}
