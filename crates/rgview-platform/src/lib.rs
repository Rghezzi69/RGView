// SPDX-License-Identifier: GPL-3.0-or-later
//! Operating-system specific code (memory size and the display's colour profile now; recycle
//! bin, wallpaper, file associations and printing in later phases).
//!
//! This is the only crate allowed to use `unsafe`, and only where an OS API needs it. Every
//! `unsafe` block carries a `SAFETY:` comment.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod desktop;
pub mod instance;
pub mod printing;

/// Brings `window` (a Windows `HWND`) to the front, restoring it if minimised: another RGView
/// handed it files (spec 4.2). Does nothing on other systems.
pub fn bring_to_front(window: isize) {
    imp::bring_to_front(window);
}

/// Gives `window` (a Windows `HWND`) the icon compiled into `rgview.exe`, at the sizes its
/// monitor's scaling needs for the title bar and the taskbar (the hand-tuned 16 and 32 px at
/// 100%). Does nothing on other systems, where Slint sets the window's icon.
pub fn set_window_icon(window: isize) {
    imp::set_window_icon(window);
}

/// Whether `dir` is on a network drive, where native change notifications are unreliable, so
/// the File Watcher polls instead (PRO-FW-03). Does not touch the file system on Windows.
pub fn is_network_path(dir: &Path) -> bool {
    imp::is_network_path(dir)
}

/// Windows 11: gives the title bar of `window` (a Windows `HWND`) the dark (`Some(true)`) or
/// light (`Some(false)`) style, or the system's (`None`), and repaints it. Does nothing on
/// other systems.
pub fn set_title_bar_dark(window: isize, dark: Option<bool>) {
    imp::set_title_bar_dark(window, dark);
}

/// Whether `window` (a Windows `HWND`) is minimised, asked of the OS directly. `false` on
/// other systems, where the caller relies on Slint's own state.
pub fn is_minimised(window: isize) -> bool {
    imp::is_minimised(window)
}

/// The longest gap between the two clicks of a double-click, as set in the OS (PRO-MOUSE-03).
pub fn double_click_time() -> Duration {
    imp::double_click_time()
}

/// Physical memory currently available to programs, in bytes, if the OS reports it.
pub fn available_memory() -> Option<u64> {
    imp::available_memory()
}

/// The colour profile file of the monitor showing `window` (a Windows `HWND`), or of the
/// primary monitor when `window` is `None`. `None` if the OS has no profile set, or on macOS
/// and Linux, where RGView uses sRGB for now (the maintainer's decision, 2026-11-25). Does not touch the
/// file system, so it may run on any thread.
pub fn display_profile_path(window: Option<isize>) -> Option<PathBuf> {
    imp::display_profile_path(window)
}

/// The contents of [`display_profile_path`]. Reads a file: call from a worker thread.
pub fn display_profile(window: Option<isize>) -> Option<Vec<u8>> {
    let path = display_profile_path(window)?;
    match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            log::warn!("could not read the display profile {}: {e}", path.display());
            None
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        CreateDCW, DeleteDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
        MONITORINFO, MONITORINFOEXW, MonitorFromPoint, MonitorFromWindow,
    };
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::UI::ColorSystem::GetICMProfileW;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows::core::{PCWSTR, PWSTR};

    /// `DRIVE_REMOTE` from the Windows headers.
    const DRIVE_REMOTE: u32 = 4;

    pub fn is_network_path(dir: &std::path::Path) -> bool {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = dir.components().next() else { return false };
        let letter = match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return true,
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
            _ => return false,
        };
        let root: Vec<u16> =
            format!("{}:\\", char::from(letter)).encode_utf16().chain([0]).collect();
        // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
        unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
    }

    /// The system's app theme: `AppsUseLightTheme` = 0 means dark.
    fn system_uses_dark() -> bool {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
        use windows::core::w;
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `value` and `size` are writable and describe a 4-byte buffer, which is what
        // RRF_RT_REG_DWORD asks for; the key and value names are static wide strings.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&raw mut size),
            )
        };
        status.is_ok() && value == 0
    }

    pub fn set_title_bar_dark(window: isize, dark: Option<bool>) {
        use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
        };
        use windows::core::BOOL;
        let hwnd = HWND(window as *mut _);
        let on = BOOL::from(dark.unwrap_or_else(system_uses_dark));
        // SAFETY: `on` is a BOOL that outlives the call and its size is passed; the attribute
        // takes a BOOL. A stale handle makes the call fail harmlessly.
        let set = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const on).cast(),
                std::mem::size_of::<BOOL>() as u32,
            )
        };
        if let Err(e) = set {
            log::debug!("dark title bar not available: {e}");
            return;
        }
        // SAFETY: only asks Windows to redraw the frame; position, size and order are kept.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };
    }

    pub fn bring_to_front(window: isize) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        let hwnd = HWND(window as *mut _);
        // SAFETY: these accept any window handle and fail harmlessly for a stale one; Windows
        // allows the foreground change because the other RGView called
        // AllowSetForegroundWindow before handing over.
        unsafe {
            if is_minimised(window) {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    pub fn set_window_icon(window: isize) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyIcon, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
            SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
        };
        use windows::core::PCWSTR;
        // The icon's resource ID, set in rgview-app's build script.
        const ICON_ID: usize = 1;
        let hwnd = HWND(window as *mut _);
        // SAFETY: GetDpiForWindow accepts any handle (0 for a stale one); GetModuleHandleW(None)
        // returns this program's own module, which lives as long as the process.
        let (dpi, module) = unsafe { (GetDpiForWindow(hwnd), GetModuleHandleW(None)) };
        let Ok(module) = module else { return };
        let dpi = if dpi == 0 { 96 } else { dpi };
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            // SAFETY: plain query of a system metric.
            let size = unsafe { GetSystemMetricsForDpi(metric, dpi) };
            // SAFETY: the resource name is an integer ID (MAKEINTRESOURCE), as LoadImageW
            // allows; Windows picks the closest image in the icon and scales it to `size`.
            let Ok(icon) = (unsafe {
                LoadImageW(
                    Some(module.into()),
                    PCWSTR(ICON_ID as *const u16),
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            }) else {
                log::debug!("window icon not found in the executable");
                return;
            };
            // SAFETY: WM_SETICON takes the icon handle in LPARAM and returns the one it
            // replaces; the window keeps using the new icon, so it is not destroyed here. The old
            // one was loaded by an earlier call (or is null) and is no longer used.
            unsafe {
                let old = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
                if old.0 != 0 {
                    let _ = DestroyIcon(HICON(old.0 as *mut _));
                }
            }
        }
    }

    pub fn is_minimised(window: isize) -> bool {
        // SAFETY: IsIconic only reads the state of the window and accepts any handle,
        // returning false for one that is no longer valid.
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(HWND(window as *mut _)) }
            .as_bool()
    }

    pub fn double_click_time() -> std::time::Duration {
        // SAFETY: takes no arguments and only reads a system setting.
        let ms = unsafe { GetDoubleClickTime() };
        std::time::Duration::from_millis(u64::from(ms.clamp(100, 5000)))
    }

    pub fn available_memory() -> Option<u64> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` is a correctly sized, writable MEMORYSTATUSEX with `dwLength` set,
        // as the API requires; it lives for the whole call.
        let result = unsafe { GlobalMemoryStatusEx(&mut status) };
        result.ok().map(|()| status.ullAvailPhys)
    }

    pub fn display_profile_path(window: Option<isize>) -> Option<PathBuf> {
        // SAFETY: MonitorFromWindow and MonitorFromPoint accept any window handle or point and
        // return a monitor handle (never null with these flags); an HWND that is no longer
        // valid simply gives the nearest monitor.
        let monitor = unsafe {
            match window {
                Some(hwnd) => MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST),
                None => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
            }
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a writable MONITORINFOEXW with `cbSize` set to its full size, which
        // tells the API it may fill in the device name; MONITORINFOEXW starts with MONITORINFO,
        // so the pointer cast is the documented way to pass it.
        let ok =
            unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()).as_bool() };
        if !ok {
            return None;
        }
        // SAFETY: `szDevice` is a NUL-terminated device name filled in above and outlives the
        // call; the other arguments may be null for a display device.
        let hdc = unsafe {
            CreateDCW(PCWSTR::null(), PCWSTR(info.szDevice.as_ptr()), PCWSTR::null(), None)
        };
        if hdc.is_invalid() {
            return None;
        }
        let mut len: u32 = 0;
        // SAFETY: asking for the needed buffer length: `len` is writable and no buffer is
        // passed.
        let _ = unsafe { GetICMProfileW(hdc, &mut len, None) };
        let mut buffer = vec![0u16; len as usize];
        // SAFETY: `buffer` holds `len` UTF-16 units, the length the API asked for, and lives
        // for the whole call.
        let ok = len > 0
            && unsafe { GetICMProfileW(hdc, &mut len, Some(PWSTR(buffer.as_mut_ptr()))) }.as_bool();
        // SAFETY: `hdc` was created by CreateDCW above and is not used afterwards.
        let _ = unsafe { DeleteDC(hdc) };
        if !ok {
            return None;
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..end])))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    pub fn available_memory() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kib * 1024)
    }

    pub fn display_profile_path(_window: Option<isize>) -> Option<PathBuf> {
        None
    }

    /// The mount holding `dir` (the longest matching mount point) is a network file system.
    pub fn is_network_path(dir: &std::path::Path) -> bool {
        const NETWORK: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "fuse.sshfs", "9p"];
        let Ok(mounts) = std::fs::read_to_string("/proc/mounts") else { return false };
        mounts
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let (_, point, kind) = (f.next()?, f.next()?, f.next()?);
                dir.starts_with(point).then_some((point.len(), kind))
            })
            .max_by_key(|&(len, _)| len)
            .is_some_and(|(_, kind)| NETWORK.contains(&kind))
    }

    pub fn double_click_time() -> std::time::Duration {
        std::time::Duration::from_millis(500)
    }

    pub fn is_minimised(_window: isize) -> bool {
        false
    }

    pub fn set_title_bar_dark(_window: isize, _dark: Option<bool>) {}

    pub fn bring_to_front(_window: isize) {}

    pub fn set_window_icon(_window: isize) {}
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use std::path::PathBuf;

    /// macOS: not reported yet; callers fall back to a fixed budget.
    pub fn available_memory() -> Option<u64> {
        None
    }

    pub fn display_profile_path(_window: Option<isize>) -> Option<PathBuf> {
        None
    }

    /// macOS: FSEvents works on network volumes well enough; not checked yet.
    pub fn is_network_path(_dir: &std::path::Path) -> bool {
        false
    }

    pub fn is_minimised(_window: isize) -> bool {
        false
    }

    /// macOS draws the title bar from the system appearance.
    pub fn set_title_bar_dark(_window: isize, _dark: Option<bool>) {}

    pub fn bring_to_front(_window: isize) {}

    pub fn set_window_icon(_window: isize) {}

    pub fn double_click_time() -> std::time::Duration {
        std::time::Duration::from_millis(500)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn reports_some_memory() {
        let bytes = super::available_memory().expect("memory should be reported");
        assert!(bytes > 16 * 1024 * 1024);
    }

    #[test]
    fn local_folders_are_not_network_folders() {
        let dir = std::env::temp_dir();
        assert!(!super::is_network_path(&dir), "{}", dir.display());
        #[cfg(windows)]
        assert!(super::is_network_path(std::path::Path::new(r"\\server\share\photos")));
    }

    #[test]
    fn double_click_time_is_sensible() {
        let t = super::double_click_time();
        assert!(t.as_millis() >= 100 && t.as_millis() <= 5000);
    }

    #[test]
    fn display_profile_lookup_does_not_fail() {
        // Whether a profile is set depends on the machine; asking must simply work.
        if let Some(path) = super::display_profile_path(None) {
            assert!(!path.as_os_str().is_empty());
        }
    }
}
