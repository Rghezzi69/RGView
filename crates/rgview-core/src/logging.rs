// SPDX-License-Identifier: GPL-3.0-or-later
//! `--log` diagnostic log (NFR-LOG-01): `rgview.log` in the settings folder, rolling at 5 MB,
//! keeping three files (`rgview.log`, `rgview.1.log`, `rgview.2.log`).
//!
//! Log calls only format a line and hand it to a writer thread, so logging from the UI thread
//! never touches the disk there.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Instant;

/// Roll over once the current file reaches this size.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Total number of log files kept, including the current one.
pub const MAX_FILES: usize = 3;

/// A log file that rolls over by size.
pub struct RollingFile {
    dir: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    written: u64,
}

impl RollingFile {
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self { dir: dir.into(), max_bytes, file: None, written: 0 }
    }

    /// Path of log file number `index`; 0 is the current file.
    pub fn file_path(dir: &Path, index: usize) -> PathBuf {
        if index == 0 { dir.join("rgview.log") } else { dir.join(format!("rgview.{index}.log")) }
    }

    fn open(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            fs::create_dir_all(&self.dir)?;
            let path = Self::file_path(&self.dir, 0);
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            self.written = file.metadata()?.len();
            self.file = Some(file);
        }
        Ok(self.file.as_mut().expect("just opened"))
    }

    fn roll(&mut self) -> io::Result<()> {
        self.file = None;
        let oldest = Self::file_path(&self.dir, MAX_FILES - 1);
        if oldest.exists() {
            fs::remove_file(&oldest)?;
        }
        for i in (0..MAX_FILES - 1).rev() {
            let from = Self::file_path(&self.dir, i);
            if from.exists() {
                fs::rename(&from, Self::file_path(&self.dir, i + 1))?;
            }
        }
        self.written = 0;
        Ok(())
    }

    /// Appends one line (a newline is added), rolling over first if needed.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        self.open()?;
        let len = line.len() as u64 + 1;
        if self.written > 0 && self.written + len > self.max_bytes {
            self.roll()?;
        }
        let file = self.open()?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        self.written += len;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

enum Message {
    Line(String),
    Flush(mpsc::Sender<()>),
}

struct Logger {
    start: Instant,
    tx: Mutex<mpsc::Sender<Message>>,
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // Full detail from RGView itself; only warnings and errors from libraries, which
        // otherwise fill the 5 MB file within seconds (wgpu logs every adapter it probes).
        if metadata.target().starts_with("rgview") {
            metadata.level() <= log::Level::Debug
        } else {
            metadata.level() <= log::Level::Warn
        }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ms = self.start.elapsed().as_millis();
        let thread = thread::current();
        let line = format!(
            "{:>8} ms {:<5} [{}] {}: {}",
            ms,
            record.level(),
            thread.name().unwrap_or("?"),
            record.target(),
            record.args()
        );
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Message::Line(line));
        }
    }

    fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        let sent = self.tx.lock().map(|tx| tx.send(Message::Flush(ack_tx)).is_ok());
        if let Ok(true) = sent {
            let _ = ack_rx.recv();
        }
    }
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Starts logging to `dir/rgview.log`. `start` is the process start, so times in the log
/// are milliseconds since launch.
pub fn init(dir: &Path, start: Instant) -> Result<(), log::SetLoggerError> {
    let (tx, rx) = mpsc::channel::<Message>();
    let mut file = RollingFile::new(dir, MAX_FILE_BYTES);
    thread::Builder::new()
        .name("log-writer".into())
        .spawn(move || {
            while let Ok(msg) = rx.recv() {
                match msg {
                    Message::Line(line) => {
                        let _ = file.write_line(&line);
                    }
                    Message::Flush(ack) => {
                        let _ = file.flush();
                        let _ = ack.send(());
                    }
                }
            }
        })
        .expect("failed to start the log thread");

    let logger = LOGGER.get_or_init(|| Logger { start, tx: Mutex::new(tx) });
    log::set_logger(logger)?;
    log::set_max_level(log::LevelFilter::Debug);
    Ok(())
}

/// Waits until every queued log line is on disk. Call before the process exits.
pub fn flush() {
    log::logger().flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolls_over_and_keeps_three_files() {
        let dir = std::env::temp_dir().join(format!("rgview-test-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut log = RollingFile::new(&dir, 100);
        // Each line is 50 bytes with its newline, so every 2 lines fill a file.
        for i in 0..9 {
            log.write_line(&format!("{i}{}", "x".repeat(48))).unwrap();
        }
        log.flush().unwrap();
        drop(log);

        let current = fs::read_to_string(RollingFile::file_path(&dir, 0)).unwrap();
        let older = fs::read_to_string(RollingFile::file_path(&dir, 1)).unwrap();
        let oldest = fs::read_to_string(RollingFile::file_path(&dir, 2)).unwrap();
        assert!(current.starts_with('8'));
        assert!(older.starts_with('6'));
        assert!(oldest.starts_with('4'));
        assert!(!RollingFile::file_path(&dir, 3).exists());
        for text in [&current, &older, &oldest] {
            assert!(text.len() <= 100);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_to_an_existing_log() {
        let dir = std::env::temp_dir().join(format!("rgview-test-log2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        RollingFile::new(&dir, 1000).write_line("first").unwrap();
        RollingFile::new(&dir, 1000).write_line("second").unwrap();
        let text = fs::read_to_string(RollingFile::file_path(&dir, 0)).unwrap();
        assert_eq!(text, "first\nsecond\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
