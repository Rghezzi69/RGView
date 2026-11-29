<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# RGView

RGView is a free, open-source image viewer for people who enjoy photography and making
pictures. It opens JPEG, PNG, GIF, WebP, TIFF and SVG files quickly, shows their colours
accurately, and stays out of the way.

Every feature is free for everyone: there is no paid version, no account, no licence key and no
advertising. RGView never connects to the internet.

## What it does

- **Fast browsing:** the next and previous photos are ready before you ask for them, a gallery
  strip shows the folder, and photos sort by name, date taken, date modified or size.
- **Accurate colour:** uses the colour profile in each file and your monitor's profile.
- **Zoom and pan:** fit to the window or true 1:1 pixels, with free panning to bring any corner
  of the photo to the centre.
- **Animation:** plays animated GIF and WebP files, and steps through them frame by frame.
- **Simple editing:** crop, resize, rotate and flip, then save as JPEG, PNG, WebP or TIFF.
- **Colour picker:** shows a pixel's colour as the file stores it.
- **File Watcher:** shows new photos as they arrive in the folder, for example from a camera
  tethering program, and keeps the list up to date when files change.
- **Full screen and slideshow.**
- **Your way of working:** keyboard shortcuts, mouse buttons and wheel actions you can change;
  light and dark themes.
- **Desktop:** print (Windows), save as PDF, set as wallpaper, and make RGView your default
  viewer (Windows).

## Download

Get the latest version from the [releases page](https://github.com/Rghezzi69/RGView/releases).

| System | Download |
| --- | --- |
| Windows 10 and 11 (x64) | The `…-setup.exe` installer (no administrator rights needed), or the `.zip` to run without installing |
| Windows on ARM | The x64 version; Windows runs it through its built-in emulation |
| macOS 14 or later (Apple Silicon) | The `.dmg` (not yet tested by hand) |
| Linux x64 with X11 | The `.tar.gz` (not yet tested by hand) |

RGView is not code-signed yet. On Windows, SmartScreen may warn you the first time you run it:
choose **More info → Run anyway**. On macOS, open it with **right-click → Open** the first time.

To make RGView your default viewer on Windows, open **Settings → General → Make RGView the
Default Viewer…** and choose RGView in the Windows page that opens.

Your settings are kept in one file, `rgview.json`, in your user settings folder.

## Building from source

You need [Rust](https://rustup.rs) (stable) and, on Windows, the Visual Studio C++ build tools.
On Linux, install the development packages for fontconfig, xkbcommon, xcb and OpenGL (see
`.github/workflows/ci.yml` for the exact list).

```
cargo build --release -p rgview-app
cargo run --release -p rgview-app -- "path/to/photos"
cargo test --workspace
```

A build from source has exactly the same features as the released version.

After changing dependencies, regenerate the third-party notices shown in Help → About (CI
checks they are up to date). Install `cargo-about` once, with its `cli` feature, which version
0.9.3 needs for the command itself:

```
cargo install cargo-about --locked --version 0.9.3 --features cli
cargo about generate -m crates/rgview-app/Cargo.toml about.hbs -o crates/rgview-app/third-party-notices.txt
```

The installers are built with `cargo-packager` (`cargo install cargo-packager --locked`):
build first with `cargo build --release -p rgview-app`, then run
`cargo packager --release -p rgview-app -f nsis` on Windows or `-f dmg` on macOS. The portable
ZIP and the Linux tar.gz come from `tools/package.sh`. The published packages use the `dist`
profile instead (full LTO, about 5 MB smaller): `--profile dist` in place of `--release` for both
commands, and `tools/package.sh zip dist`. Building it needs about 2.5 GB of memory with
`--jobs 1`.

## Contributing

Bug reports and suggestions are welcome as [GitHub issues](https://github.com/Rghezzi69/RGView/issues),
and changes as pull requests. Please report security problems privately through GitHub's
**Report a vulnerability** button on the Security tab rather than in a public issue.

## Licence

RGView is free software: you can redistribute it and change it under the terms of the
[GNU General Public License, version 3 or later](LICENSE). The libraries it uses, and their
licences, are listed in **Help → About → Third-party Notices**.
