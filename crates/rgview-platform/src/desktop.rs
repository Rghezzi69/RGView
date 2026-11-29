// SPDX-License-Identifier: GPL-3.0-or-later
//! Desktop integration (Phase 6): set as wallpaper (PLAT-02), opening a web page or a system
//! settings page, and the Windows file associations (PLAT-03; the maintainer's decisions, 2026-11-26).
//!
//! These touch the file system, the registry or other programs: worker threads only.

use std::path::Path;

/// Makes `image` the desktop picture, placed to fill the screen (Windows "Fill"; the closest on
/// macOS and Linux).
pub fn set_wallpaper(image: &Path) -> Result<(), String> {
    let path = image.to_str().ok_or("the file name cannot be passed to the system")?;
    wallpaper::set_from_path(path).map_err(|e| e.to_string())?;
    wallpaper::set_mode(wallpaper::Mode::Crop).map_err(|e| e.to_string())
}

/// Opens a web address or a system page (`ms-settings:` on Windows) with the system's handler.
pub fn open(target: &str) -> std::io::Result<()> {
    imp::open(target)
}

/// Whether file associations can be set here (Windows only in v1, PLAT-03).
pub const ASSOCIATIONS_SUPPORTED: bool = cfg!(windows);

/// The words Windows shows for RGView in Default apps and Explorer.
pub struct AssociationTexts<'a> {
    /// "Image (RGView)": the file type's name.
    pub type_name: &'a str,
    /// "Views photos and images": RGView's description in Default apps.
    pub description: &'a str,
}

/// Registers RGView, for the current user only, as an app that opens `extensions` (without
/// dots): it appears in Explorer's "Open with" list and in Windows' Default apps, where the
/// user makes it the default (Windows does not let an app do that itself).
pub fn register_file_types(
    exe: &Path,
    extensions: &[&str],
    texts: &AssociationTexts<'_>,
) -> std::io::Result<()> {
    imp::register(exe, extensions, texts)
}

/// Removes everything [`register_file_types`] added.
pub fn unregister_file_types(extensions: &[&str]) -> std::io::Result<()> {
    imp::unregister(extensions)
}

/// Opens Windows' Default apps page at RGView, so the user can confirm it as the default.
pub fn open_default_apps() -> std::io::Result<()> {
    open("ms-settings:defaultapps?registeredAppUser=RGView")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::{
        SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    /// ShellExecute, which understands `ms-settings:` addresses with a query (passing them to
    /// `explorer.exe` opens the Documents folder instead).
    pub fn open(target: &str) -> std::io::Result<()> {
        let target = HSTRING::from(target);
        // SAFETY: the strings are wide and NUL-terminated and outlive the call; no window.
        let result = unsafe {
            ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
        };
        // Values above 32 mean success.
        if result.0 as isize > 32 {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("ShellExecute error {}", result.0 as isize)))
        }
    }

    const PROG_ID: &str = "RGView.Image";
    const CLASSES: &str = r"Software\Classes";
    const CAPABILITIES: &str = r"Software\RGView\Capabilities";

    /// Sets `name` (empty for the key's default value) under HKCU\`key` to `value`.
    fn set(key: &str, name: &str, value: &str) -> std::io::Result<()> {
        let mut hkey = HKEY::default();
        let key = HSTRING::from(key);
        // SAFETY: `key` is a wide string that outlives the call and `hkey` is written by it.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &key,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
        }
        .ok()
        .map_err(std::io::Error::other)?;
        let data: Vec<u8> =
            value.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        let name = HSTRING::from(name);
        // SAFETY: `hkey` was opened above with write access; `data` is a NUL-terminated
        // UTF-16 string as REG_SZ needs, and outlives the call.
        let result = unsafe { RegSetValueExW(hkey, &name, None, REG_SZ, Some(&data)) };
        // SAFETY: `hkey` was opened above and is not used again.
        let _ = unsafe { RegCloseKey(hkey) };
        result.ok().map_err(std::io::Error::other)
    }

    fn delete_tree(key: &str) {
        let key = HSTRING::from(key);
        // SAFETY: `key` is a wide string that outlives the call; a missing key is not an error
        // worth reporting here.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &key) };
    }

    fn delete_value(key: &str, name: &str) {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        // SAFETY: both are wide strings that outlive the call.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) };
    }

    fn changed() {
        // SAFETY: tells Explorer that file associations changed; no pointers are passed.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }

    pub fn register(
        exe: &Path,
        extensions: &[&str],
        texts: &AssociationTexts<'_>,
    ) -> std::io::Result<()> {
        let exe = exe.display().to_string();
        let open = format!("\"{exe}\" \"%1\"");
        let prog = format!(r"{CLASSES}\{PROG_ID}");
        set(&prog, "", texts.type_name)?;
        set(&format!(r"{prog}\DefaultIcon"), "", &format!("{exe},0"))?;
        set(&format!(r"{prog}\shell\open\command"), "", &open)?;
        let app = format!(r"{CLASSES}\Applications\rgview.exe");
        set(&format!(r"{app}\shell\open\command"), "", &open)?;
        set(&app, "FriendlyAppName", "RGView")?;
        set(CAPABILITIES, "ApplicationName", "RGView")?;
        set(CAPABILITIES, "ApplicationDescription", texts.description)?;
        for ext in extensions {
            set(&format!(r"{CLASSES}\.{ext}\OpenWithProgids"), PROG_ID, "")?;
            set(&format!(r"{app}\SupportedTypes"), &format!(".{ext}"), "")?;
            set(&format!(r"{CAPABILITIES}\FileAssociations"), &format!(".{ext}"), PROG_ID)?;
        }
        set(r"Software\RegisteredApplications", "RGView", CAPABILITIES)?;
        changed();
        Ok(())
    }

    pub fn unregister(extensions: &[&str]) -> std::io::Result<()> {
        for ext in extensions {
            delete_value(&format!(r"{CLASSES}\.{ext}\OpenWithProgids"), PROG_ID);
        }
        delete_tree(&format!(r"{CLASSES}\{PROG_ID}"));
        delete_tree(&format!(r"{CLASSES}\Applications\rgview.exe"));
        // RGView keeps nothing else under Software\RGView (its settings are in a file).
        delete_tree(r"Software\RGView");
        delete_value(r"Software\RegisteredApplications", "RGView");
        changed();
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn open(target: &str) -> std::io::Result<()> {
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(program).arg(target).spawn().map(|_| ())
    }

    fn unsupported() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Unsupported, "file associations are Windows only")
    }

    pub fn register(_: &Path, _: &[&str], _: &AssociationTexts<'_>) -> std::io::Result<()> {
        Err(unsupported())
    }

    pub fn unregister(_: &[&str]) -> std::io::Result<()> {
        Err(unsupported())
    }
}
