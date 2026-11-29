// SPDX-License-Identifier: GPL-3.0-or-later
// Compiles the Slint UI. The Fluent style is used on every platform so the app looks and
// behaves the same everywhere (PLAT-02).
//
// On Windows it also puts the icon and the version information into rgview.exe, so Explorer,
// the taskbar and Default apps show them (the maintainer's decision, 2026-11-29).

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint UI failed to compile");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// The resource ID of the icon; `rgview-platform` loads it by this number for the window.
const ICON_ID: &str = "1";

fn windows_resources() {
    let icon = "../../assets/icon/rgview.ico";
    println!("cargo:rerun-if-changed={icon}");
    let version = env!("CARGO_PKG_VERSION");
    let mut parts = version.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    let packed = (parts.next().unwrap_or(0) << 48)
        | (parts.next().unwrap_or(0) << 32)
        | (parts.next().unwrap_or(0) << 16);
    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id(icon, ICON_ID)
        .set("ProductName", "RGView")
        .set("FileDescription", "RGView image viewer")
        .set("ProductVersion", version)
        .set("FileVersion", version)
        .set("InternalName", "rgview")
        .set("OriginalFilename", "rgview.exe")
        .set(
            "LegalCopyright",
            "Copyright © 2026 the RGView authors. Licensed under GPL-3.0-or-later.",
        )
        .set_version_info(winresource::VersionInfo::FILEVERSION, packed)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed)
        .set_language(0x0c09); // English (Australia)
    res.compile().expect("Windows resources (icon and version information) failed to compile");
}
