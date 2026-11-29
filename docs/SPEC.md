# RGView — Product & Engineering Specification

Nov 24, 2026

## 1. Purpose and scope

This spec defines everything a development team needs to build **RGView 1.0, a single free, open-source edition**: a fast, cross-platform image viewer for eight common file types (JPEG, PNG, GIF, WebP, TIFF and SVG) built for a home user who is keen on photography and image creation, with every feature, including the advanced viewing features, free. There is no paid tier, no licence key and no feature gating. It is written as a build brief, not a marketing summary.

- **Target user:** one person on their own home computer with a keen interest in photography and image creation. The spec is not aimed at businesses, studios, teams or IT departments.
- **In scope:** the core viewer, three advanced viewing features, per-user settings, and the open-source licence and distribution model. Future features are out of scope.
- **Out of scope:** the companion apps ExifGlass and FewerPhotos, the website, store listings, and every business-oriented capability: managed deployment, admin policy files, feature locks, enterprise installers (MSI), multi-user or team features, payment or licence keys, app stores, theme and language packs, and command-line setting overrides.
- **Audience for this document:** product owner, desktop engineers, QA and open-source contributors.

Requirement language: **MUST** = release blocker, **SHOULD** = expected unless a documented reason exists, **MAY** = optional. Requirement IDs (e.g. `PRO-PAN-04`) are stable so tests and tickets can reference them. RGView is modelled on the open-source viewer ImageGlass; where ImageGlass's public material does not state a detail, this spec makes a reasoned design decision and marks it *(design decision)* so it can be challenged.

## 2. Product overview: one free, open-source edition

There is exactly one product, RGView, released free under GPLv3 with every feature switched on for everyone. ImageGlass, the app RGView is modelled on, splits into a free GPLv3 Classic and a paid Pro tier ($14.90 to Business subscriptions); this spec merges them and keeps only what a home user needs. ([original pricing](https://imageglass.org/pricing), [original Pro page](https://imageglass.org/pro))

### 2.1 Edition model

| Aspect | Decision |
| --- | --- |
| Editions | One: RGView |
| Price | $0; install on as many of your own computers as you like |
| Licence | GPLv3 (section 6) |
| Features | All features in all builds on all platforms; no badges, upsell prompts or read-only previews |
| Activation | None: no licence file, account, key or online check |
| Updates | Every version, for everyone |
| Support | GitHub issues |
| Funding | Voluntary donations and sponsorship only; never tied to features |

### 2.2 Features available to every user

| Group | Features |
| --- | --- |
| Core viewer (section 4) | 8 file types (4.1), smart caching, animation and frames, colour management, zoom, full screen and slideshow, crop/resize/rotate/flip, colour picker, light/dark themes, keyboard shortcuts, file associations (Windows) |
| Advanced viewing (section 5) | Free panning, File Watcher, mouse click actions |

### 2.3 Personas

- **Hobbyist photographer:** shoots JPEG on a camera or phone and exports TIFF or PNG from a photo editor on a home PC or Mac. Checks focus at 100–400%, culls a shoot with the mouse's Back and Forward buttons, and keeps the viewer open on the export folder while editing.
- **Digital creator:** draws, paints or designs illustrations, SVG artwork and animated GIF or WebP. Needs accurate colour, a checkerboard behind transparency, frame-by-frame stepping and a colour picker.
- **Contributor:** builds from source on any platform and gets the identical feature set as the released app.

## 3. Platforms and technical architecture

Build the app in **Rust** as one Cargo workspace, with the **Slint** UI toolkit, shipped as a single native executable per platform. This is a fresh implementation; no ImageGlass C# code is reused. ([Slint licence](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md), [Slint wgpu integration](https://docs.slint.dev/latest/docs/rust/slint/wgpu_28))

### 3.1 Platform targets

| Platform | Minimum | Architectures | Packages |
| --- | --- | --- | --- |
| Windows | 10/11, version 1809 | x64 (native ARM64 after 1.0; ARM PCs run the x64 build through Windows' emulation) | Per-user installer, portable ZIP |
| macOS | 14 Sonoma | Apple Silicon arm64 | DMG |
| Linux | Desktop X11 | x64 | tar.gz |

- **PLAT-01 (MUST):** No external runtime. Every package is self-contained: one native executable plus assets, no runtime install, no codec packs.
- **PLAT-02 (MUST):** Viewing, browsing and built-in tools behave identically on all three platforms. Platform-only features (Open With, file associations, set as wallpaper where unsupported) are hidden, not greyed, where the OS lacks them.
- **PLAT-03 (MUST):** Every feature works on every platform, except file associations and Print, which are Windows-only in v1 *(design decision; Print added by the maintainer, 2026-11-26)*. Save as PDF works on every platform. macOS and Linux printing comes after 1.0.

&#91;embedded content: architecture · entry points, command bus gate, services\]

Every input path funnels through the command bus, which handles confirmations and errors, so keyboard, mouse, menus and toolbar always behave the same and that logic lives in one place.

### 3.2 Components

| Layer | Responsibility | Rust implementation |
| --- | --- | --- |
| Shell / UI | Main window, toolbar, gallery, menus, Settings, tool panels | Slint 1.x (`.slint` markup) on the winit backend; light and dark themes as Slint global colour properties |
| Viewer canvas | Zoom, pan, interpolation, checkerboard, overlays | Renders the visible region at screen resolution into a `slint::Image` (`SharedPixelBuffer`); `fast_image_resize` for scaling; 512 px tiles for large images |
| Command bus | Every user action is an `IG_*` command with an optional argument | `enum Command` plus one dispatcher on the UI thread; menus, hotkeys, toolbar, mouse and built-in tools all produce `Command`s |
| Codecs | Decode/encode the eight supported types (4.1) | `image`, `tiff`, `webp`, `resvg`/`usvg`/`tiny-skia`, `kamadak-exif`, `little_exif` |
| Image cache | Preloads neighbours, sized to available RAM | Worker threads, `crossbeam-channel`, `lru`; a cancellation flag per job so navigation drops stale decodes |
| Colour pipeline | Convert from each image's embedded ICC profile to the display profile | `lcms2` (Little CMS) |
| Settings service | Load, validate and save the user's settings file | `serde` + `serde_json`; `directories` for per-OS folders |
| File system | Folder enumeration, sort, File Watcher, recycle bin | `std::fs`, natural sort, `notify` + `notify-debouncer-full`, `trash` |
| OS integration | Clipboard, wallpaper, file associations | `arboard`, `wallpaper`; `windows` crate for Windows-only features |
| Printing | Print and save as PDF | `printpdf` for PDF; per-OS print dialogs *(highest-risk area: no mature cross-platform Rust printing crate)* |

- **ARCH-01 (MUST):** There is no edition check anywhere in the code base. Builds from source and official releases expose the same features.
- **ARCH-02 (MUST):** A destructive command (delete, overwrite on save) asks for confirmation inside the command bus, so no input path (menu, hotkey, toolbar, mouse) can bypass it. Save As is the exception: the system Save dialog already asks before replacing a file, and its answer is the confirmation *(the maintainer's decision, 2026-11-25)*.
- **ARCH-03 (MUST):** All dependencies are GPLv3-compatible (section 6).

### 3.3 Rust implementation rules

- **RUST-01 (MUST):** Stable Rust, edition 2024. Workspace crates: `rgview-app` (binary and Slint UI), `rgview-core` (commands, settings, folder model, cache), `rgview-codecs`, `rgview-render` (canvas, colour management), `rgview-platform` (OS-specific code). Everything except `rgview-app` is testable without a window.
- **RUST-02 (MUST):** Renderer fallback. Start with the first renderer in the platform's order: OpenGL (FemtoVG), then GPU, then software on Windows; GPU (Metal), then OpenGL, then software on macOS; GPU, then OpenGL, then software on Linux until it can be tested. If the previous launch neither reached its first frame nor closed normally, start on the next renderer in the order and tell the user. The software renderer is always the last resort. On Windows, Slint's GPU renderer cannot hold 60 fps while the mouse wheel is turning, so OpenGL comes first there. A Renderer setting (GPU, OpenGL, Software) overrides it. Some Windows drivers crash under DirectX 12 or Vulkan, so this is required from day one.
- **RUST-03 (MUST):** Decoding, encoding and file I/O never run on the UI thread; results return through `slint::invoke_from_event_loop`.
- **RUST-04 (MUST):** `#![forbid(unsafe_code)]` in every crate except `rgview-platform`. C libraries are limited to Little CMS and libwebp (lossy WebP saving).
- **RUST-05 (MUST):** Each decode runs inside `catch_unwind` with `image::Limits` set (maximum dimensions and memory), so a malformed file shows an error, never a crash (NFR-SEC-01).
- **RUST-06 (MUST):** CI runs `cargo fmt`, `cargo clippy -D warnings`, `cargo test` and `cargo deny check` (licences and security advisories) on every pull request. Targets: Windows x86\_64 and aarch64, macOS aarch64, Linux x86\_64.
- **RUST-07 (SHOULD):** Packaging with `cargo-packager`: Windows per-user NSIS installer plus portable ZIP, macOS `.app` in a DMG, Linux tar.gz *(design decision on tools)*.
- **RUST-08 (MUST):** Slint is used under its GPLv3 option, matching the project licence (section 6).

## 4. Core viewer

The core viewer is the foundation every advanced feature builds on, so it MUST ship first. ([features](https://imageglass.org/docs/features), [formats](https://imageglass.org/docs/supported-formats), [APIs](https://imageglass.org/docs/app-apis))

### 4.1 Formats

The app supports exactly eight file extensions: six read-write and two read-only. Everything else is ignored.

| Extension | Mode | Rust crate | Notes |
| --- | --- | --- | --- |
| `.jpg` | Read-write | `image` | Baseline and progressive; quality 1–100 on save |
| `.png` | Read-write | `image` (`png`) | 8/16-bit, alpha; still images only (no APNG animation) |
| `.gif` | Read-write | `image` (`gif`) | Animated; Save As writes the current frame |
| `.webp` | Read-write | `image` to read; `webp` (libwebp) for lossy save | Lossy and lossless; animated files save the current frame |
| `.tiff` | Read-write | `tiff` | Multi-page; saves the current page with LZW, ZIP or no compression |
| `.tif` | Read-write | `tiff` | Same format as `.tiff`; saving keeps the file's own extension |
| `.jpeg` | Read-only | `image` | Same format as `.jpg`; Save As writes `.jpg` |
| `.svg` | Read-only | `resvg` + `usvg` | Vector-sharp at every zoom; scripts and external resources blocked |

- **FMT-01 (MUST):** Only the eight extensions above are recognised by file associations, folder enumeration, the gallery and File Watcher. No codec plugins and no OS codecs (WIC, ImageIO), so every platform decodes identically.
- **FMT-02 (MUST):** Save As offers `.jpg`, `.png`, `.gif`, `.webp`, `.tiff` and `.tif`. Opening a `.jpeg` or `.svg` and saving converts it to one of these. After the system Save dialog, a small box shows the options for the chosen type only: JPEG quality (default 90), WebP lossy (quality 90) or lossless, TIFF LZW, ZIP or no compression; Enter accepts, Esc cancels; PNG and GIF show no box. The last choices are remembered *(the maintainer's decision, 2026-11-25)*.
- **FMT-03 (MUST):** EXIF, ICC profile and XMP metadata are kept on save wherever the target format can hold them (JPEG, PNG, WebP, TIFF).
- **FMT-04 (MUST):** Pasted clipboard pixels open as an unsaved image; saving defaults to `.png`.

### 4.2 Viewing and navigation

- **Zoom modes:** Fit to window (default), actual size (100%), and Lock zoom. Zoom centres on the cursor. Zoom steps are fixed (1% to 4,000%). Scaling is smooth, switching to pixel-sharp from 200% by default; the switch point is a setting: 100%, 200%, 400% or Never. 100% means one photo pixel per screen pixel by default; an option makes 100% follow the operating system's display scaling instead, and the pixel-sharp switch point and the status-bar zoom figure use the same meaning *(the maintainer's decisions, 2026-11-26)*. Touch pinch-zoom and drag-pan where the OS provides them.
- **Window modes:** normal window, full screen, and slideshow (interval 1–60 s, optional countdown, loops at the end).
- **Navigation:** next/previous, first/last, go to number, next/previous folder. Frame navigation for animated GIF/WebP and multi-page TIFF, with export of one or all frames: `ViewNextFrame` (Page Down), `ViewPreviousFrame` (Page Up), `ToggleAnimation` (Space) *(the maintainer's decision, 2026-11-25)*.
- **Colour management:** View → Colour Management, on by default: a new user, or an `rgview.json` without a `ColourManagement` key, gets it on; only `"ColourManagement": false` turns it off *(the maintainer's decision, 2026-11-26)*. Each image is converted from its embedded ICC profile (sRGB if none) to the display profile: on Windows the profile of the monitor the window is on; on macOS and Linux sRGB until they can be tested *(the maintainer's decision, 2026-11-25)*.
- **Sort:** name (natural order, so 2 comes before 10), date taken (EXIF), date modified, file size; ascending or descending.
- **Opening:** double-click in the file manager, command-line paths, drag-and-drop, or paste an image from the clipboard. One window only; opening another file reuses it.
- **Gallery:** thumbnail strip of the current folder; click to jump.
- **Caching:** preload two images either side, sized to available RAM; navigation cancels stale decodes; trimmed when idle or minimised (NFR-MEM-01).

### 4.3 Built-in tools

| Tool ID | Function |
| --- | --- |
| `Tool_CropImage` | Drag a selection, aspect-ratio presets (free, 1:1, 3:2, 4:3, 16:9), then crop, copy or save |
| `Tool_ImageResizer` | Pixels or %, lock proportions, resampling method, size preview |
| `Tool_ColorPicker` | Pixel readout in HEX, RGB and HSL, as stored in the file; a second line gives the value on screen when colour management changes it; click to copy |
| `Tool_FrameNav` | Pause/resume, step frames, save one frame, export all |

Tools open one at a time in a panel at the right of the image area; Esc or the panel's Close button closes it. Rotate, flip, crop and resize change the picture on screen as unsaved changes: the title shows "(edited)", Save As saves the edited picture, and leaving the image (next or previous image, another file or folder, slideshow, closing) asks "Discard your changes?" inside the command bus. There is no plain Save. The checkerboard is behind the image by default; the background is the theme's, black, grey or white (View → Background). Slideshow interval and countdown are set in View → Slideshow Options… *(the maintainer's decisions, 2026-11-25)*.

Also: rotate 90° left or right, flip, checkerboard behind transparency (`None`, `Client`, `Image`), background colour, open in your editor, set as wallpaper, copy image, copy path, delete to the recycle bin (with confirmation), print one image fit to the page through the system print dialog, and save as PDF.

### 4.4 Customisation and integration

- **Themes:** light, dark, or follow the system. No theme packs.
- **Language:** Australian English. All strings live in one resource file so translations can be added later.
- **Input:** custom keyboard shortcuts, mouse-wheel actions, and mouse click actions (5.3). Each command has at most one shortcut, shown in its menu; any command can have one, and assigning a key already in use asks whether to move it. Wheel actions: Wheel, Ctrl+Wheel, Shift+Wheel and Alt+Wheel each do one of Zoom, Next/previous image, Pan up/down, Pan left/right or Nothing (defaults: zoom, zoom, pan left/right, next/previous image); sideways scrolling pans left/right by default. Default pan keys: Ctrl+arrows pan a tenth of the window (`PanLeft`, `PanRight`, `PanUp`, `PanDown`), Ctrl+Home and Ctrl+End go to the left and right edge; Previous and Next Folder are Ctrl+Page Up and Ctrl+Page Down. Crop and the colour picker are used with the mouse *(the maintainer's decisions, 2026-11-26)*.
- **Settings window:** a full-window page inside the main window (no separate window), page list on the left: General, Viewer, Keyboard, Mouse, Appearance; Close or Esc returns to the photo *(the maintainer's decision, 2026-11-26)*.
- **Command bus:** each user action is one command (about 60), with one optional argument. This spec keeps ImageGlass's `IG_` names for traceability; in RGView each is a `Command` enum variant without the prefix (`IG_ViewNext` becomes `Command::ViewNext`), and that unprefixed name is what users see in Settings.
- **Command line:** `rgview "<paths>"` opens files or a folder; `--log` writes a diagnostic log to the settings folder; `--set-default-viewer` (Windows) registers the file associations for the current user and opens Windows' Default apps so the user confirms RGView as the default (Windows does not let an app take it); `--unset-default-viewer` removes them. Settings → General has the same "Make RGView the Default Viewer…" button *(the maintainer's decisions, 2026-11-26)*.
- **One window:** a second RGView (double-click, Open With, command line) hands its files to the running one and exits; the running one comes to the front (named pipe per user on Windows, a socket in the user's runtime folder elsewhere; no network).
- **Wallpaper, PDF, printing** *(the maintainer's decisions, 2026-11-26)*: Set as Wallpaper uses the file as saved (JPEG, PNG) with Fill; other types, unsaved edits and pasted pictures use an upright PNG copy in the settings folder. Save as PDF and printing put the photo on A4 turned to match it, fitted inside 10 mm margins and centred (printing fits the printer's printable area), converted to sRGB from its own profile; the PDF keeps at most 300 dpi at the printed size.

## 5. Advanced features

### 5.1 Free panning

**Goal:** let the user move any part of the image to the centre of the viewport, including corners, at any zoom.

| Setting | Type | Default | Meaning |
| --- | --- | --- | --- |
| `EnableFreePan` | bool | `true` *(design decision)* | Image can be dragged until any image point reaches the viewport centre |

- **PRO-PAN-01 (MUST):** With free panning off, panning is clamped: an image larger than the viewport cannot be dragged past its edges; a smaller one stays centred.
- **PRO-PAN-02 (MUST):** With free panning on, the image can be dragged until its nearest edge reaches, but does not pass, the viewport centre. No rubber-band resistance.
- **PRO-PAN-04 (MUST):** Cursor-anchored zoom keeps the point under the cursor fixed even when that point is near an edge. This is the feature's main payoff and needs an explicit test.
- **PRO-PAN-05 (SHOULD):** Zoom changes with no cursor (keyboard, `IG_SetZoom`) keep the image point at the viewport centre fixed.
- **PRO-PAN-06 (MUST):** `IG_PanToLeft/Right/Top/Bottom` go to the clamp limit, so with free panning they bring that edge to the centre.
- **PRO-PAN-07 (MUST):** Moving to a new image resets pan; Lock zoom keeps the relative pan position *(design decision)*.
- **UI:** Settings → Viewer → “Free panning” toggle.

### 5.2 File Watcher

**Goal:** keep the gallery and current image in sync with the folder without manual reloads, for tethered shooting, edits exported from a photo editor, and scans.

| Event | Required behaviour |
| --- | --- |
| File created | Insert into the list at its sort position; thumbnail generated in background; current image unchanged |
| File changed (current image) | Reload after the write settles, keeping zoom and pan |
| File changed (other) | Invalidate its cache entry and thumbnail |
| File deleted (current image) | Show the next image (or previous if last); empty-folder state if none left |
| File deleted (other) | Remove from list and gallery |
| File renamed | Update path in place; re-sort; current image stays selected |

- **PRO-FW-01 (MUST):** Toggle with `IG_SetFileWatcher` (`true` / `false`) and Settings → General → “Watch folder for changes”; persisted as `EnableFileWatcher` *(design decision on key name)*.
- **PRO-FW-02 (MUST):** Debounce per path for 300 ms and wait until the file can be opened for reading, so half-written exports are never decoded.
- **PRO-FW-03 (MUST):** Use native watchers (ReadDirectoryChangesW, FSEvents, inotify). On network or unsupported file systems, fall back to polling every 2 s, with a status-bar note.
- **PRO-FW-04 (MUST):** Only files whose extensions are enabled are added. Watching is non-recursive.
- **PRO-FW-05 (SHOULD):** Optional “Jump to newest file” when a file is created, for tethered shooting *(design decision)*.
- **PRO-FW-06 (MUST):** A burst of 1,000 new files must not freeze the UI; batch list updates every 250 ms.

### 5.3 Mouse click actions

**Goal:** let the user bind mouse buttons to any command, including opening the image in the user's chosen editor.

| Button | Default binding *(design decision)* |
| --- | --- |
| Left click | None (reserved for drag-pan) |
| Left double-click | `IG_ToggleFullScreen` |
| Right click | `IG_OpenContextMenu` |
| Wheel click | `IG_SetZoomForMouseClick` |
| Back (XButton1) | `IG_ViewPrevious` |
| Forward (XButton2) | `IG_ViewNext` |

- **PRO-MOUSE-01 (MUST):** Each binding is one command with an optional argument (for example `IG_Rotate` with `Left`). To launch another program, bind `IG_OpenEditingApp`, which opens the image in the editor chosen in Settings.
- **PRO-MOUSE-02 (MUST):** A click fires only if the pointer moved under 4 px since mouse-down, so panning never triggers it.
- **PRO-MOUSE-03 (MUST):** If a double-click binding exists, delay single-click actions by the OS double-click time; otherwise fire immediately.
- **PRO-MOUSE-04 (MUST):** A button bound to IG\_Delete asks for confirmation before deleting, unless the user turns that off.
- **PRO-MOUSE-05 (MUST):** “Restore defaults” link resets all six bindings.
- **UI:** Settings → Mouse: one row per button with a drop-down of the most useful commands, and a Restore defaults link. Until the Settings window exists, the same box opens from Tools → Mouse Buttons…; free panning, the File Watcher and "Jump to newest file" are menu items (View → Free Panning; Tools → Watch Folder for Changes, Jump to Newest File) *(the maintainer's decisions, 2026-11-26)*.
- **Defaults defined:** `OpenContextMenu` shows a short menu (Open in Editor, Copy Image, Copy Path, Rotate Left, Rotate Right, Save As…, Delete…). `SetZoomForMouseClick` zooms a fitted image to 100% keeping the clicked point under the pointer, and otherwise returns to Fit to window. The first `OpenEditingApp` asks for the editor program with the system Open dialog and remembers it; Tools → Choose Editor… changes it *(the maintainer's decisions, 2026-11-26)*.

## 6. Open-source licence and distribution

The whole product is released under **GPLv3**, with all source, including the former Pro features, in one public repository. GPLv3 matches Slint's free open-source licence option and keeps every fork open source. Slint also offers a royalty-free licence for desktop apps of any licence (with an attribution notice), so MIT or Apache-2.0 would also work if you prefer. ([ImageGlass GitHub](https://github.com/d2phap/ImageGlass))

### 6.1 Licence and code

- **OSS-01 (MUST):** Licence GPLv3 (`LICENSE` at the repo root); every source file carries an SPDX header `SPDX-License-Identifier: GPL-3.0-or-later`.
- **OSS-02 (MUST):** No closed modules, private branches or build flags that remove features. The public `main` branch builds the exact released app.
- **OSS-03 (MUST):** All third-party dependencies are GPLv3-compatible and listed with their licences in Help → About → Third-party notices (e.g. Slint under its GPLv3 option, image, tiff, resvg, lcms2, notify); cargo deny enforces an allow-list of licences in CI.
- **OSS-05 (MUST):** Remove the licence machinery entirely: no `*.iglicense.json`, no signature check, no `IG_ManageLicense` command, no upsell UI. About shows version, licence name and a link to the source.

### 6.2 Project housekeeping

| Item | Decision |
| --- | --- |
| Repository | Public GitHub repository; `main` builds the released app |
| Required files | `LICENSE`, `README.md`, `CHANGELOG.md` |
| Contributions | Welcome by pull request; no formal sign-off process unless regular contributors appear |
| Security reports | GitHub private vulnerability reporting |
| Funding | None needed; an optional donations link |

### 6.3 Distribution

| Platform | Package | Built with |
| --- | --- | --- |
| Windows | Per-user NSIS installer and portable ZIP | `cargo-packager` |
| macOS | `.app` in a DMG | `cargo-packager` |
| Linux | tar.gz | `cargo build` plus a packaging script |

- **OSS-06 (SHOULD):** Code signing is optional for v1. Unsigned Windows builds show a SmartScreen warning on first run, and unsigned Mac builds must be opened with right-click → Open. Sign later if the app is shared widely; Apple's Developer Program costs about A$149 a year.
- **OSS-07 (MUST):** Each GitHub release carries the source and SHA-256 checksums beside the binaries.
- **OSS-08 (MUST):** Installing never needs administrator rights.
- **Uninstalling (Windows):** removes the program and RGView's default-viewer registration (as `--unset-default-viewer` does) and keeps the user's settings *(the maintainer's decision, 2026-11-29)*.

## 7. Settings storage

All settings live in one per-user file, `rgview.json`, which the app reads at startup and writes when the user changes something. There are no system-wide policy files and no locked settings.

| Platform | Settings folder |
| --- | --- |
| Windows | `%LocalAppData%\RGView` |
| macOS | `~/Library/Application Support/RGView` |
| Linux | `~/.local/share/RGView` (or `$XDG_DATA_HOME/RGView`) |

- **CFG-01 (MUST):** Effective settings = built-in defaults, overridden by `rgview.json`.
- **CFG-02 (MUST):** Save only keys that differ from the defaults. Writes are atomic (temp file, then rename).
- **CFG-03 (MUST):** If the file cannot be parsed or holds a wrong value type, rename it `rgview.json.bad`, start with defaults and tell the user once. The viewer always opens.
- **CFG-04 (SHOULD):** Accept `//` comments and trailing commas *(design decision)*.
- **CFG-05 (MUST):** On upgrade from an older settings format, ask before resetting; “No” quits without changes.
- **CFG-06 (MUST):** Settings → General shows the settings folder with an Open folder button.

Example `rgview.json`:

```json
{
  "ZoomMode": "Fit",
  "EnableFreePan": true,
  "EnableFileWatcher": true,
  "ShowGallery": true,
  "CheckerboardMode": "Image",
  "Theme": "System"
}
```

## 8. Non-functional requirements

The targets below are this spec's own *(design decisions)*: the vendor promises “quick startup and a light footprint” but publishes no numbers. Reference machine: 4-core CPU, 16 GB RAM, integrated GPU, NVMe SSD.

| Area | Requirement | Target |
| --- | --- | --- |
| Startup | Launch to first image displayed (12 MP JPEG) | GPU and OpenGL renderers: ≤ 1.5 s warm, ≤ 2 s cold. Software renderer: ≤ 600 ms |
| Navigation | Next image when preloaded | ≤ 50 ms |
| Navigation | Next image, not cached, 24 MP JPEG | ≤ 250 ms |
| Large images | Open a 100 MP TIFF or 50,000 px PNG without failure | Tiled, first view ≤ 2 s |
| Pan and zoom | Frame rate while dragging or wheel-zooming, full screen, GPU and OpenGL renderers | 60 fps |
| Memory | Idle with one 12 MP photo, after the cache trim, OpenGL renderer | ≤ 250 MB at Fit to window; ≤ 400 MB at 100% *(the maintainer's decision, 2026-11-26)* |
| Cache | Cache budget (automatic, NFR-MEM-01) | 25% of free RAM, min 256 MB, max 2 GB |
| Folder size | Open and sort a folder of 50,000 files | ≤ 3 s, UI responsive throughout |
| Package size | Installer per platform | ≤ 30 MB |

- **NFR-MEM-01 (MUST):** The cache gives memory back. After 60 s with no navigation, or when the window is minimised, it is trimmed to the photo on screen and the two either side. The free RAM is checked again at each trim and about once a minute while browsing; the budget follows it (25% of free RAM, counting the cache's own memory as available, 256 MB minimum, 2 GB maximum), so if other programs need memory the budget shrinks and the oldest photos are dropped at once *(the maintainer's decisions, 2026-11-26)*.
- **NFR-SEC-01 (MUST):** Decoders run with crash isolation, so a malformed file shows an error, never a crash.
- **NFR-SEC-02 (MUST):** `cargo deny` checks security advisories on every push; the bundled C libraries (Little CMS, libwebp) are updated within 14 days of a published security fix.
- **NFR-PRIV-01 (MUST):** No telemetry and no network access. Help → Check for updates opens the GitHub releases page in the browser.
- **NFR-A11Y-01 (MUST):** Full keyboard operation; screen-reader names on every control; Settings meets WCAG 2.2 AA contrast in both themes.
- **NFR-I18N-01 (MUST):** Australian English; all strings in one resource file so translations can be added later. Every text is marked for translation in the Slint files (messages built in Rust live in `ui/strings.slint`), and one catalogue, `translations/rgview.pot`, is generated from them with Slint's extractor and kept in the repository; a translation is a `.po` file beside it. Terms: colour, Recycle Bin, Settings *(the maintainer's decision, 2026-11-26)*.
- **NFR-DPI-01 (MUST):** Per-monitor DPI; crisp at 100–300% scaling; true 1:1 pixels at 100% zoom regardless of OS scaling by default, with an option for 100% to follow OS scaling (see 4.2).
- **NFR-LOG-01 (MUST):** `--log` writes a timing and diagnostic log to the settings folder; rolling 5 MB × 3 files.
- **NFR-REL-01 (MUST):** Settings writes are atomic, so a crash never corrupts `rgview.json`.

## 9. Acceptance criteria, test plan and open questions

Release 1 is done when every MUST in sections 3–9 has a passing automated or scripted test on all three platforms.

### 9.1 Key acceptance tests

| ID | Scenario | Expected result |
| --- | --- | --- |
| AT-01 | Free pan off: zoom to 800% with cursor on the top-left corner pixel | Image clamps; corner cannot reach centre |
| AT-02 | `EnableFreePan=true`: same as AT-01 | Corner pixel stays under cursor; can be dragged to viewport centre |
| AT-03 | Slideshow at a 3 s interval through 100 images | Advances on time, loops at the end, Esc exits, memory stays flat |
| AT-04 | Open a JPEG with an embedded Adobe RGB profile on an sRGB display | Colours match a reference render (ΔE under 2); with colour management off they visibly differ |
| AT-05 | Watcher on; tethering app writes 50 × 30 MB TIFF files at 2/s | Each appears once, fully written; no decode errors; UI stays responsive |
| AT-06 | Watcher on; delete the current image in the OS file manager | Viewer shows the next image within 500 ms |
| AT-07 | Bind the Back button to `IG_OpenEditingApp` | Editor opens with the current file; dragging to pan never fires the binding |
| AT-08 | Press Delete on the current image | Confirmation shown; file goes to the recycle bin; next image shown |
| AT-09 | Corrupt `rgview.json` (delete a closing brace) and launch | App opens with defaults, keeps `rgview.json.bad`, shows one notice |
| AT-10 | Build from the public tag on each platform and compare with the official release | Identical feature set; no licence prompts, badges or upsell text anywhere |
| AT-11 | Run the CI licence scan on the release build | Every bundled dependency is GPLv3-compatible and listed in Third-party notices; every source file has an SPDX header |
| AT-12 | Print a landscape photo, then Save as PDF | System print dialog opens; image fits the page without cropping; the PDF opens at the right size |

### 9.2 Test plan

- **Unit:** settings load (defaults, file × valid/malformed), pan-clamp geometry, one decode/encode round trip per supported extension.
- **Integration:** the same Command from every input path (menu, hotkey, toolbar, mouse); watcher event sequences, including rename storms and network shares.
- **Visual regression:** golden images for colour management and scaling.
- **Performance:** check the NFR table by hand on your PC before each release.
- **Install:** Windows installer and ZIP, Mac DMG and Linux tar.gz on clean machines as a standard (non-admin) user.
- **Licence and advisories:** `cargo deny` on every push.

### 9.3 Open questions

- [x] Persisted key names for File Watcher and mouse bindings: `EnableFileWatcher`, `JumpToNewestFile`, a `MouseClickActions` object (keys `LeftClick`, `LeftDoubleClick`, `RightClick`, `WheelClick`, `XButton1`, `XButton2`; values are command names or `"None"`), `ConfirmMouseDelete` and `EditorPath` *(the maintainer's decision, 2026-11-26)*.

## Sources

- [ImageGlass home](https://imageglass.org/) · [Pro](https://imageglass.org/pro) · [Pricing](https://imageglass.org/pricing)
- [Features](https://imageglass.org/docs/features) · [Supported formats](https://imageglass.org/docs/supported-formats) · [App APIs](https://imageglass.org/docs/app-apis)
- [Configuration files](https://imageglass.org/docs/app-configs) · [Enterprise deployment](https://imageglass.org/docs/enterprise-deployment) · [Command line](https://imageglass.org/docs/command-line-utilities)
- [ImageGlass 10 announcement](https://imageglass.org/news/introducing-imageglass-10-rebuilt-for-speed-and-cross-platform-support-107) · [GitHub repository](https://github.com/d2phap/ImageGlass)
- [Slint licence](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md) · [Slint licensing FAQ](https://raw.githubusercontent.com/slint-ui/slint/HEAD/FAQ.md) · [Slint wgpu integration](https://docs.slint.dev/latest/docs/rust/slint/wgpu_28)
