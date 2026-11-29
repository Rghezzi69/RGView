// SPDX-License-Identifier: GPL-3.0-or-later
//! One window only (spec 4.2): a second RGView started with files (a double-click in the file
//! manager, Open With, the command line) hands them to the one already running and exits.
//!
//! Windows: a named pipe per user (`\\.\pipe\RGView.<user>`); other users cannot write to it.
//! macOS and Linux: a Unix socket in the user's runtime folder. Nothing leaves the computer.
//! The message is `RGVIEW1` then one path per line, UTF-8.

use std::io::{Read, Write};
use std::path::PathBuf;

const HEADER: &str = "RGVIEW1";

/// The text sent for `paths`.
fn message(paths: &[PathBuf]) -> Vec<u8> {
    let mut text = String::from(HEADER);
    for p in paths {
        text.push('\n');
        text.push_str(&p.to_string_lossy());
    }
    text.into_bytes()
}

/// The paths in a message, or `None` if it is not one of ours.
fn parse(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.split('\n');
    (lines.next()? == HEADER).then(|| lines.filter(|l| !l.is_empty()).map(PathBuf::from).collect())
}

/// Sends `paths` to the RGView already running for this user. True if one took them; false
/// if none is running (then this one carries on).
pub fn hand_over(paths: &[PathBuf]) -> bool {
    imp::send(&message(paths)).is_ok()
}

/// Starts listening for files from later RGViews. `on_paths` runs on a background thread.
pub fn listen(on_paths: impl Fn(Vec<PathBuf>) + Send + 'static) {
    let spawned = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
        imp::serve(&|bytes| match parse(bytes) {
            Some(paths) => on_paths(paths),
            None => log::warn!("single instance: ignored a message that is not RGView's"),
        })
    });
    if let Err(e) = spawned {
        log::warn!("single instance: could not listen: {e}");
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::io::{FromRawHandle, RawHandle};

    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::HSTRING;

    fn pipe_name() -> String {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let user: String = user.chars().filter(|c| c.is_alphanumeric()).collect();
        format!(r"\\.\pipe\RGView.{user}")
    }

    pub fn send(bytes: &[u8]) -> std::io::Result<()> {
        let mut pipe = std::fs::OpenOptions::new().write(true).open(pipe_name())?;
        // Let the running RGView bring its window to the front.
        // SAFETY: takes a process id constant and changes nothing but that permission.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        pipe.write_all(bytes)
    }

    pub fn serve(handle_message: &dyn Fn(&[u8])) {
        let name = HSTRING::from(pipe_name());
        loop {
            // SAFETY: `name` is a valid wide string that outlives the call; no security
            // attributes means the default (only this user and administrators may write).
            let pipe = unsafe {
                CreateNamedPipeW(
                    &name,
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    64 * 1024,
                    0,
                    None,
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                log::warn!("single instance: could not create the pipe");
                return;
            }
            // SAFETY: `pipe` is the handle just created; waiting synchronously (no overlapped).
            let connected = unsafe { ConnectNamedPipe(pipe, None) };
            let ok = match connected {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };
            // SAFETY: the handle is ours and used only through this File from here on, which
            // closes it when dropped.
            let mut file = unsafe { std::fs::File::from_raw_handle(pipe.0 as RawHandle) };
            if !ok {
                continue;
            }
            let mut bytes = Vec::new();
            if file.read_to_end(&mut bytes).is_ok() || !bytes.is_empty() {
                handle_message(&bytes);
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    fn socket_path() -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| {
            // The user's own temporary folder (macOS gives each user one).
            std::env::temp_dir()
        });
        let user = std::env::var("USER").unwrap_or_default();
        dir.join(format!("rgview-{user}.sock"))
    }

    pub fn send(bytes: &[u8]) -> std::io::Result<()> {
        let mut stream = UnixStream::connect(socket_path())?;
        stream.write_all(bytes)
    }

    pub fn serve(handle_message: &dyn Fn(&[u8])) {
        let path = socket_path();
        // A socket left by an RGView that crashed: nobody answers, so remove it.
        if UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("single instance: could not listen on {}: {e}", path.display());
                return;
            }
        };
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut bytes = Vec::new();
            if stream.read_to_end(&mut bytes).is_ok() {
                handle_message(&bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_and_strangers_are_ignored() {
        let paths = vec![PathBuf::from(r"C:\Photos\a b.jpg"), PathBuf::from(r"D:\x\é.png")];
        assert_eq!(parse(&message(&paths)), Some(paths));
        assert_eq!(parse(&message(&[])), Some(Vec::new()));
        assert_eq!(parse(b"GET / HTTP/1.1"), None);
        assert_eq!(parse(&[0xff, 0xfe]), None);
    }
}
